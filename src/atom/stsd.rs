use super::*;
use crate::SampleRate;

pub const HEADER_SIZE: u64 = 8;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stsd {
    pub state: State,
    pub audio: Option<AudioInfo>,
    pub text: Option<Text>,
}

impl Atom for Stsd {
    const FOURCC: Fourcc = SAMPLE_TABLE_SAMPLE_DESCRIPTION;
}

impl ParseAtom for Stsd {
    fn parse_atom(
        reader: &mut (impl Read + Seek),
        cfg: &ParseConfig<'_>,
        size: Size,
    ) -> crate::Result<Self> {
        let bounds = find_bounds(reader, size)?;
        let (version, _) = head::parse_full(reader)?;

        if version != 0 {
            return unknown_version("sample table sample description (stsd)", version);
        }
        reader.skip(4)?; // number of entries

        expect_min_size("Sample table sampel description (stsd)", size, HEADER_SIZE)?;

        let mut stsd = Self {
            state: State::Existing(bounds),
            ..Default::default()
        };
        let mut parsed_bytes = HEADER_SIZE;

        while parsed_bytes < size.content_len() {
            let remaining_bytes = size.content_len() - parsed_bytes;
            let head = head::parse(reader, remaining_bytes)?;

            match head.fourcc() {
                MP4_AUDIO if !cfg.write => {
                    let mp4a = Mp4a::parse(reader, cfg, head.size())?;
                    stsd.audio = Some(AudioInfo {
                        channel_config: mp4a.channel_config,
                        sample_rate: mp4a.sample_rate,
                        max_bitrate: mp4a.max_bitrate,
                        avg_bitrate: mp4a.avg_bitrate,
                        ..Default::default()
                    });
                }
                APPLE_LOSSLESS if !cfg.write => {
                    if let Some(rate) = alac_sample_rate(reader, head.content_len())? {
                        stsd.audio =
                            Some(AudioInfo { sample_rate: Some(rate), ..Default::default() });
                    }
                }
                TEXT_MEDIA if cfg.write => stsd.text = Some(Text::parse(reader, cfg, head.size())?),
                _ => reader.skip(head.content_len() as i64)?,
            }

            parsed_bytes += head.len();
        }

        Ok(stsd)
    }
}

// The sample entry's 16.16 rate cannot represent high sample rates. Read the
// full 32-bit value from ALACSpecificConfig in the nested alac atom instead.
fn alac_sample_rate(
    reader: &mut (impl Read + Seek),
    len: u64,
) -> crate::Result<Option<SampleRate>> {
    if len < mp4a::HEADER_SIZE {
        reader.skip(len as i64)?;
        return Ok(None);
    }
    reader.skip(8)?; // reserved and data reference index
    let header_len = match reader.read_be_u16()? {
        0 => mp4a::HEADER_SIZE,
        1 if len >= mp4a::HEADER_SIZE + 16 => mp4a::HEADER_SIZE + 16,
        _ => len,
    };
    reader.skip((header_len - 10) as i64)?;

    let mut remaining = len - header_len;
    while remaining >= Head::NORMAL_SIZE {
        let head = head::parse(reader, remaining)?;
        remaining -= head.len();
        if head.fourcc() == APPLE_LOSSLESS && head.content_len() >= 28 {
            let (version, _) = head::parse_full(reader)?;
            reader.skip(20)?; // ALACSpecificConfig fields before sampleRate
            let hz = reader.read_be_u32()?;
            reader.skip((head.content_len() - 28 + remaining) as i64)?;
            if version == 0 {
                return Ok(SampleRate::from_hz(hz));
            }
            return Ok(None);
        }
        reader.skip(head.content_len() as i64)?;
    }
    reader.skip(remaining as i64)?;
    Ok(None)
}

impl AtomSize for Stsd {
    fn size(&self) -> Size {
        let content_len = HEADER_SIZE + self.text.len_or_zero();
        Size::from(content_len)
    }
}

impl WriteAtom for Stsd {
    fn write_atom(&self, writer: &mut impl Write, changes: &[Change<'_>]) -> crate::Result<()> {
        self.write_head(writer)?;
        head::write_full(writer, 0, [0; 3])?;

        if self.text.is_some() {
            writer.write_be_u32(1)?;
        } else {
            writer.write_be_u32(0)?;
        }

        if let Some(a) = &self.text {
            a.write(writer, changes)?;
        }
        Ok(())
    }
}

impl LeafAtomCollectChanges for Stsd {
    fn state(&self) -> &State {
        &self.state
    }

    fn atom_ref(&self) -> AtomRef<'_> {
        AtomRef::Stsd(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_rate(hz: u32, version: u16, config_len: usize) -> Option<SampleRate> {
        let mut entry = vec![0; if version == 1 { 44 } else { 28 }];
        entry[8..10].copy_from_slice(&version.to_be_bytes());
        entry.extend_from_slice(b"\0\0\0\x08free");
        entry.extend_from_slice(&(8 + config_len as u32).to_be_bytes());
        entry.extend_from_slice(b"alac");
        let mut config = [0; 28];
        config[24..].copy_from_slice(&hz.to_be_bytes());
        entry.extend_from_slice(&config[..config_len]);
        entry.extend_from_slice(b"\0\0\0\x08free");

        let mut data = Vec::new();
        data.extend_from_slice(&(24 + entry.len() as u32).to_be_bytes());
        data.extend_from_slice(b"stsd");
        data.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 1]);
        data.extend_from_slice(&(8 + entry.len() as u32).to_be_bytes());
        data.extend_from_slice(b"alac");
        data.extend_from_slice(&entry);
        let len = data.len() as u64;
        let mut reader = Cursor::new(data);
        let cfg = ParseConfig { cfg: &ReadConfig::DEFAULT, write: false };
        let head = head::parse(&mut reader, len).unwrap();
        let stsd = Stsd::parse(&mut reader, &cfg, head.size()).unwrap();
        assert_eq!(reader.position(), len);
        stsd.audio.and_then(|i| i.sample_rate)
    }

    #[test]
    fn alac_rates() {
        assert_eq!(read_rate(44100, 0, 28), Some(SampleRate::Hz44100));
        assert_eq!(read_rate(96000, 1, 28), Some(SampleRate::Hz96000));
        assert_eq!(read_rate(192000, 0, 28), None);
        assert_eq!(read_rate(44100, 0, 24), None);
    }
}
