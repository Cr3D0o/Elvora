//! Decoder for a game's theme song (`sce_sys/snd0.at9`).
//!
//! The file is ATRAC9 audio in a RIFF WAVE container. This module parses the RIFF chunks the
//! launcher reads (`fmt `, `fact`, `smpl` and `data`) and decodes the ATRAC9 superframes with the
//! pure-Rust `atrac9` decoder. The converted PCM is interleaved `f32` at the stream's sample rate.

use atrac9::{Atrac9Config, Decoder};
use std::fmt;
use std::ops::Range;

/// KSDATAFORMAT_SUBTYPE_ATRAC9, 47E142D2-36BA-4D8D-88FC-61654F8C836C.
pub const ATRAC9_FORMAT: [u8; 16] = [
    0xd2, 0x42, 0xe1, 0x47, 0xba, 0x36, 0x8d, 0x4d, 0x88, 0xfc, 0x61, 0x65, 0x4f, 0x8c, 0x83, 0x6c,
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    message: String,
}

impl Error {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.message.fmt(formatter)
    }
}

impl std::error::Error for Error {}

/// The RIFF header fields the theme-song player needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub channels: usize,
    pub sample_rate: u32,
    pub block_align: usize,
    pub config: [u8; 4],
    pub total_frames: usize,
    /// Encoder delay: frames at the start that are not part of the song.
    pub delay: usize,
    /// Loop bounds in frames (end exclusive), when the file carries a valid loop.
    pub loop_frames: Option<Range<usize>>,
    /// Byte range of the `data` chunk's body in the source file.
    pub data: Range<usize>,
}

/// A decoded theme song: interleaved float samples and the loop to repeat.
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedSong {
    pub sample_rate: u32,
    pub channels: usize,
    pub samples: Vec<f32>,
    /// Repeat range in frames, or `None` to repeat the whole song.
    pub loop_frames: Option<Range<usize>>,
}

impl DecodedSong {
    pub fn frames(&self) -> usize {
        self.samples.len().checked_div(self.channels).unwrap_or(0)
    }
}

fn u16_at(bytes: &[u8], at: usize) -> usize {
    usize::from(bytes[at]) | (usize::from(bytes[at + 1]) << 8)
}

fn u32_at(bytes: &[u8], at: usize) -> usize {
    u16_at(bytes, at) | (u16_at(bytes, at + 2) << 16)
}

/// Parse the RIFF WAVE header of a theme song. This applies the same checks as the old Swift
/// parser: WAVE_FORMAT_EXTENSIBLE with the ATRAC9 GUID, a non-empty `data` chunk, and a loop only
/// when its end falls inside the declared length.
pub fn parse_header(bytes: &[u8]) -> Result<Header, Error> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(Error::new("not a RIFF WAVE file"));
    }
    let mut format: Option<Range<usize>> = None;
    let mut fact: Option<Range<usize>> = None;
    let mut sampler: Option<Range<usize>> = None;
    let mut data: Option<Range<usize>> = None;
    let mut offset = 12usize;
    while offset + 8 <= bytes.len() {
        let id = &bytes[offset..offset + 4];
        let size = u32_at(bytes, offset + 4);
        let body_start = offset + 8;
        let body_end = body_start
            .checked_add(size)
            .map_or(bytes.len(), |end| end.min(bytes.len()));
        let body = body_start..body_end;
        match id {
            b"fmt " => format = Some(body),
            b"fact" => fact = Some(body),
            b"smpl" => sampler = Some(body),
            b"data" => data = Some(body),
            _ => {}
        }
        // Chunks are padded to an even length.
        offset = body_end.saturating_add(size & 1);
    }
    let format = format
        .filter(|range| range.len() >= 52)
        .ok_or_else(|| Error::new("not ATRAC9"))?;
    let format_start = format.start;
    if u16_at(bytes, format_start) != 0xfffe
        || bytes.get(format_start + 24..format_start + 40) != Some(&ATRAC9_FORMAT)
    {
        return Err(Error::new("not ATRAC9"));
    }
    let data = data
        .filter(|range| !range.is_empty())
        .ok_or_else(|| Error::new("no audio data"))?;
    let channels = u16_at(bytes, format_start + 2);
    let sample_rate = u32_at(bytes, format_start + 4) as u32;
    let block_align = u16_at(bytes, format_start + 12);
    let config_start = format_start + 44;
    if config_start + 4 > bytes.len() || !format.contains(&config_start) {
        return Err(Error::new("not ATRAC9"));
    }
    let config = [
        bytes[config_start],
        bytes[config_start + 1],
        bytes[config_start + 2],
        bytes[config_start + 3],
    ];
    if channels == 0 || sample_rate == 0 || block_align == 0 {
        return Err(Error::new("an empty format"));
    }
    let mut header = Header {
        channels,
        sample_rate,
        block_align,
        config,
        total_frames: 0,
        delay: 0,
        loop_frames: None,
        data,
    };
    if let Some(fact) = fact.filter(|range| range.len() >= 8) {
        header.total_frames = u32_at(bytes, fact.start);
        header.delay = u32_at(bytes, fact.start + 4);
    }
    if let Some(sampler) = sampler.filter(|range| range.len() >= 60) {
        if u32_at(bytes, sampler.start + 28) > 0 {
            let start = u32_at(bytes, sampler.start + 44);
            let end = u32_at(bytes, sampler.start + 48).saturating_add(1);
            if start < end && (header.total_frames == 0 || end <= header.total_frames) {
                header.loop_frames = Some(start..end);
            }
        }
    }
    Ok(header)
}

/// Decode a theme song: parse its RIFF header, decode the ATRAC9 superframes, drop the encoder
/// delay and cut the output to the declared length. Mirrors the launcher's original decoder.
pub fn decode(bytes: &[u8]) -> Result<DecodedSong, Error> {
    let header = parse_header(bytes)?;
    let config =
        Atrac9Config::parse(header.config).map_err(|_| Error::new("unusable ATRAC9 config"))?;
    if config.channel_count() != header.channels
        || config.sample_rate() != header.sample_rate as usize
    {
        return Err(Error::new("ATRAC9 config does not match the file"));
    }
    if config.superframe_bytes() != header.block_align {
        return Err(Error::new("ATRAC9 block size does not match the file"));
    }
    let mut decoder = Decoder::new(config);
    let mut pcm = vec![0f32; config.superframe_pcm_values()];
    let channels = header.channels;
    let capacity = if header.total_frames > 0 {
        header
            .total_frames
            .saturating_add(header.delay)
            .saturating_mul(channels)
    } else {
        header.data.len().saturating_mul(8)
    };
    let mut samples: Vec<f32> = Vec::with_capacity(capacity.min(1 << 28));
    let mut superframe = header.data.start;
    while superframe + header.block_align <= header.data.end {
        let chunk = &bytes[superframe..superframe + header.block_align];
        let info = decoder
            .decode_superframe_f32(chunk, &mut pcm)
            .map_err(|error| {
                Error::new(format!("ATRAC9 frame at {superframe} failed ({error})"))
            })?;
        samples.extend_from_slice(&pcm[..info.pcm_values_written]);
        superframe += header.block_align;
    }
    if samples.is_empty() {
        return Err(Error::new("ATRAC9 data has no complete superframe"));
    }
    let skip = samples.len().min(header.delay.saturating_mul(channels));
    let mut song = samples.split_off(skip);
    if header.total_frames > 0 {
        let limit = header.total_frames.saturating_mul(channels);
        if song.len() > limit {
            song.truncate(limit);
        }
    }
    let frames = song.len() / channels;
    let loop_frames = header.loop_frames.filter(|range| range.end <= frames);
    Ok(DecodedSong {
        sample_rate: header.sample_rate,
        channels,
        samples: song,
        loop_frames,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u16le(value: usize) -> [u8; 2] {
        [(value & 0xff) as u8, ((value >> 8) & 0xff) as u8]
    }

    fn u32le(value: usize) -> [u8; 4] {
        let low = u16le(value & 0xffff);
        let high = u16le((value >> 16) & 0xffff);
        [low[0], low[1], high[0], high[1]]
    }

    fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(id);
        out.extend_from_slice(&u32le(body.len()));
        out.extend_from_slice(body);
        if body.len() % 2 == 1 {
            out.push(0);
        }
        out
    }

    fn riff(guid: [u8; 16], loop_frames: Option<(usize, usize)>, data: &[u8]) -> Vec<u8> {
        let mut format = Vec::new();
        format.extend_from_slice(&u16le(0xfffe));
        format.extend_from_slice(&u16le(2));
        format.extend_from_slice(&u32le(48000));
        format.extend_from_slice(&u32le(18000));
        format.extend_from_slice(&u16le(0x180));
        format.extend_from_slice(&u16le(0));
        format.extend_from_slice(&u16le(34));
        format.extend_from_slice(&u16le(1024));
        format.extend_from_slice(&u32le(3));
        format.extend_from_slice(&guid);
        format.extend_from_slice(&u32le(1));
        format.extend_from_slice(&[0xfe, 0x74, 0x0b, 0xf0]);
        format.extend_from_slice(&u32le(0));
        let mut fact = Vec::new();
        fact.extend_from_slice(&u32le(50000));
        fact.extend_from_slice(&u32le(256));
        fact.extend_from_slice(&u32le(256));
        let mut smpl = Vec::new();
        for value in [0usize, 0, 20833, 60, 0, 0, 0] {
            smpl.extend_from_slice(&u32le(value));
        }
        if let Some((start, end)) = loop_frames {
            for value in [1usize, 0, 0, 0, start, end, 0, 0] {
                smpl.extend_from_slice(&u32le(value));
            }
        } else {
            smpl.extend_from_slice(&u32le(0));
            smpl.extend_from_slice(&u32le(0));
        }
        let mut body = Vec::new();
        body.extend_from_slice(b"WAVE");
        body.extend_from_slice(&chunk(b"fmt ", &format));
        body.extend_from_slice(&chunk(b"fact", &fact));
        body.extend_from_slice(&chunk(b"smpl", &smpl));
        body.extend_from_slice(&chunk(b"data", data));
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&u32le(body.len()));
        out.extend_from_slice(&body);
        out
    }

    #[test]
    fn parses_the_header_of_a_theme_song() {
        let header =
            parse_header(&riff(ATRAC9_FORMAT, Some((1000, 40000)), &[0u8; 768])).expect("header");
        assert_eq!(header.channels, 2);
        assert_eq!(header.sample_rate, 48000);
        assert_eq!(header.block_align, 384);
        assert_eq!(header.config, [0xfe, 0x74, 0x0b, 0xf0]);
        assert_eq!(header.total_frames, 50000);
        assert_eq!(header.delay, 256);
        assert_eq!(header.loop_frames, Some(1000..40001));
        assert_eq!(header.data.len(), 768);
    }

    #[test]
    fn drops_absent_or_impossible_loops() {
        assert_eq!(
            parse_header(&riff(ATRAC9_FORMAT, None, &[0u8; 768]))
                .expect("header")
                .loop_frames,
            None
        );
        assert_eq!(
            parse_header(&riff(ATRAC9_FORMAT, Some((40000, 1000)), &[0u8; 768]))
                .expect("header")
                .loop_frames,
            None
        );
        assert_eq!(
            parse_header(&riff(ATRAC9_FORMAT, Some((0, 90000)), &[0u8; 768]))
                .expect("header")
                .loop_frames,
            None
        );
    }

    #[test]
    fn refuses_other_files_and_truncated_headers() {
        assert!(parse_header(b"not a riff file at all").is_err());
        assert!(parse_header(&riff([7u8; 16], Some((1000, 40000)), &[0u8; 768])).is_err());
        let full = riff(ATRAC9_FORMAT, Some((1000, 40000)), &[0u8; 768]);
        assert!(parse_header(&full[..60]).is_err());
    }

    #[test]
    fn malformed_audio_fails_to_decode() {
        let file = riff(ATRAC9_FORMAT, Some((1000, 40000)), &[0u8; 768]);
        assert!(decode(&file).is_err());
        let short = riff(ATRAC9_FORMAT, Some((1000, 40000)), &[0u8; 10]);
        assert!(decode(&short).is_err());
    }

    #[test]
    fn decodes_valid_synthetic_atrac9_superframes() {
        // Two 384-byte superframes (48 kHz stereo, config fe 74 0b f0), generated with the
        // atrac9 crate's MIT-licensed synthetic test-bitstream writer. This is not game audio.
        let data = include_bytes!("../tests/fixtures/atrac9-synthetic.bin");
        let file = riff(ATRAC9_FORMAT, None, data);
        let song = decode(&file).expect("valid synthetic ATRAC9 file");
        assert_eq!(song.sample_rate, 48000);
        assert_eq!(song.channels, 2);
        assert_eq!(song.frames(), 1792);
        assert_eq!(song.loop_frames, None);
        assert!(song
            .samples
            .iter()
            .all(|sample| sample.is_finite() && sample.abs() <= 1.0));
        assert!(song.samples.iter().filter(|sample| **sample != 0.0).count() > 100);
    }
}
