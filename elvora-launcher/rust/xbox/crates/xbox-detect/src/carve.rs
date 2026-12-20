//! Carving an RPF9 payload: its zlib streams, the gaps between them and the trailer.
//!
//! The table of contents is enciphered, so file starts, names and lengths cannot be read from it.
//! What can be read is the payload itself: streams start with a zlib header (`78 01`, `78 5E`,
//! `78 9C`, `78 DA`) and are stored end to end, with Bink 2 video (`KB2`), texture pools (`RDS5`)
//! and nested RPF9 archives (`9FPR`) among the other bytes. This walker inflates each stream to
//! measure it, continues after the bytes the stream consumed, and records the gaps it cannot
//! attribute as unread. It keeps a per-stream index so the streams can be read individually. It
//! never writes to the archive and never decrypts.

use crate::rpf::{self, Header};
use binary_reader::{BinaryReader, ReadError};
use flate2::{Decompress, FlushDecompress, Status};
use std::collections::BTreeMap;
use std::io::{Read, Seek};
use std::path::Path;

/// Bytes read per step while scanning and inflating.
const CHUNK: usize = 1 << 20;
const INFLATE_CHUNK: usize = 64 << 10;
/// A single stream cannot claim more than this; past it the candidate is treated as unread bytes.
const MAX_INFLATED: u64 = 32 << 30;
/// A stream is not larger than a few pages; a bigger stored size is not read on demand.
const MAX_STORED_STREAM: u64 = 64 << 20;

/// One stored resource: consecutive streams with no gap between them. A resource whose bytes
/// span several zlib chunks appears as one run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Resource {
    /// Index of the first stream in `Carve::streams`.
    pub first: usize,
    /// Number of streams in the run.
    pub streams: usize,
}

/// One zlib stream found in the payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stream {
    /// Archive offset of the first compressed byte.
    pub offset: u64,
    /// Compressed bytes the stream consumed.
    pub stored: u64,
    /// Bytes the stream inflates to.
    pub inflated: u64,
    /// First bytes of the inflated data, classified.
    pub kind: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Carve {
    /// First payload byte.
    pub start: u64,
    /// First trailer byte.
    pub end: u64,
    /// Payload bytes examined (all of them unless a budget stopped the walk).
    pub scanned: u64,
    /// Set when a budget stopped the walk before `end`.
    pub limit_reached: bool,
    /// Every stream in archive order.
    pub streams: Vec<Stream>,
    /// Compressed bytes the streams consumed.
    pub stored: u64,
    /// Bytes the streams inflate to.
    pub inflated: u64,
    pub zero_padding: u64,
    pub unread: u64,
    pub unread_ranges: u64,
    /// `KB2x` signatures found in unread bytes.
    pub bink2: u64,
    /// `9FPR` headers sitting on 4 KiB boundaries in unread bytes.
    pub nested_archives: Vec<u64>,
}

impl Carve {
    pub fn payload(&self) -> u64 {
        self.end.saturating_sub(self.start)
    }

    pub fn stream_count(&self) -> usize {
        self.streams.len()
    }

    /// Whether every payload byte is either a stream, zero padding or counted as unread.
    pub fn accounted(&self) -> u64 {
        self.stored + self.zero_padding + self.unread
    }

    /// Streams and inflated bytes per kind, in kind order.
    pub fn kinds(&self) -> BTreeMap<&'static str, (u64, u64)> {
        let mut kinds: BTreeMap<&'static str, (u64, u64)> = BTreeMap::new();
        for stream in &self.streams {
            let entry = kinds.entry(stream.kind).or_default();
            entry.0 += 1;
            entry.1 += stream.inflated;
        }
        kinds
    }

    /// Splits the index into maximal continuation runs. Most runs are one stored resource, but two
    /// resources can also be stored back to back, so a decoder should stop as soon as its own
    /// format parses and not assume the whole run belongs to it.
    pub fn resources(&self) -> Vec<Resource> {
        let mut resources = Vec::new();
        let mut first = 0;
        for index in 1..=self.streams.len() {
            let joined = index < self.streams.len() && continues(&self.streams, index - 1);
            if !joined {
                if index > first {
                    resources.push(Resource {
                        first,
                        streams: index - first,
                    });
                }
                first = index;
            }
        }
        resources
    }

    pub fn run(&self, resource: Resource) -> &[Stream] {
        &self.streams[resource.first..resource.first + resource.streams]
    }

    /// The index as tab-separated rows: offset, stored, inflated, kind.
    pub fn index_tsv(&self) -> String {
        let mut text = String::from("# offset\tstored\tinflated\tkind\n");
        for stream in &self.streams {
            text.push_str(&format!(
                "0x{:X}\t{}\t{}\t{}\n",
                stream.offset, stream.stored, stream.inflated, stream.kind
            ));
        }
        text
    }
}

struct Gap {
    all_zero: bool,
    bink2: u64,
    nested: Vec<u64>,
}

/// A buffered, read-only window that walks forward without re-reading what it already saw.
struct Scanner<'a, S> {
    reader: &'a mut BinaryReader<S>,
    start: u64,
    end: u64,
    base: u64,
    buffer: Vec<u8>,
    length: usize,
    /// Reused by every stream: allocating and zeroing a 64 KiB pair per stream made capture
    /// noticeably slower than the scan itself.
    input: Vec<u8>,
    output: Vec<u8>,
}

impl<'a, S: Read + Seek> Scanner<'a, S> {
    fn new(reader: &'a mut BinaryReader<S>, start: u64, end: u64) -> Self {
        Scanner {
            reader,
            start,
            end,
            base: start,
            buffer: vec![0u8; CHUNK],
            length: 0,
            input: vec![0u8; INFLATE_CHUNK],
            output: vec![0u8; INFLATE_CHUNK],
        }
    }

    fn load(&mut self, at: u64) -> Result<(), ReadError> {
        let length = (self.end - at).min(CHUNK as u64) as usize;
        self.reader.read_exact_at(at, &mut self.buffer[..length])?;
        self.base = at;
        self.length = length;
        Ok(())
    }

    fn ensure(&mut self, at: u64) -> Result<(), ReadError> {
        if at < self.base || at >= self.base + self.length as u64 {
            self.load(at)?;
        }
        Ok(())
    }

    fn find(&mut self, from: u64, needle: u8) -> Result<Option<u64>, ReadError> {
        let mut at = from.max(self.start);
        while at < self.end {
            self.ensure(at)?;
            let offset = (at - self.base) as usize;
            if let Some(index) = self.buffer[offset..self.length]
                .iter()
                .position(|byte| *byte == needle)
            {
                return Ok(Some(at + index as u64));
            }
            at = self.base + self.length as u64;
        }
        Ok(None)
    }

    /// Whether a zlib header sits at `at`; checked in the buffer, so a false hit costs no read.
    fn zlib_header(&mut self, at: u64) -> Result<bool, ReadError> {
        if at + 2 > self.end {
            return Ok(false);
        }
        self.ensure(at)?;
        let offset = (at - self.base) as usize;
        if offset + 2 > self.length {
            return Ok(false);
        }
        let (cmf, flg) = (self.buffer[offset], self.buffer[offset + 1]);
        Ok(cmf == 0x78
            && matches!(flg, 0x01 | 0x5E | 0x9C | 0xDA)
            && ((u16::from(cmf) << 8) | u16::from(flg)) % 31 == 0)
    }

    /// Inflates the stream at `at` to measure it. `capture` also retains the decoded bytes so a
    /// one-pass extractor can avoid inflating the same stream again. `None` when it is not a
    /// valid zlib stream.
    fn stream_at(
        &mut self,
        at: u64,
        limit: u64,
        max_inflated: u64,
        capture: bool,
        bytes: &mut Vec<u8>,
    ) -> Result<Option<(u64, u64, &'static str)>, ReadError> {
        let mut decompressor = Decompress::new(true);
        let mut head = [0u8; 32];
        let mut head_len = 0usize;
        bytes.clear();
        let mut from = at;
        loop {
            if from + 2 > limit {
                return Ok(None);
            }
            let length = ((limit - from).min(self.input.len() as u64)) as usize;
            self.reader.read_exact_at(from, &mut self.input[..length])?;
            let before_in = decompressor.total_in();
            let before_out = decompressor.total_out();
            let status = match decompressor.decompress(
                &self.input[..length],
                &mut self.output,
                FlushDecompress::None,
            ) {
                Ok(status) => status,
                Err(_) => return Ok(None),
            };
            let produced = (decompressor.total_out() - before_out) as usize;
            if head_len < head.len() {
                let take = produced.min(head.len() - head_len);
                head[head_len..head_len + take].copy_from_slice(&self.output[..take]);
                head_len += take;
            }
            if capture {
                bytes.extend_from_slice(&self.output[..produced]);
            }
            let consumed = decompressor.total_in() - before_in;
            match status {
                Status::StreamEnd => {
                    return Ok(Some((
                        decompressor.total_in(),
                        decompressor.total_out(),
                        kind_of(&head[..head_len]),
                    )))
                }
                _ => {
                    if produced == 0 && consumed == 0 {
                        return Ok(None);
                    }
                    if decompressor.total_out() > max_inflated {
                        return Ok(None);
                    }
                    from += consumed;
                }
            }
        }
    }

    /// Describes the bytes between two streams: zeros, Bink 2 signatures, nested RPF9 headers.
    fn examine_gap(&mut self, from: u64, to: u64) -> Result<Gap, ReadError> {
        let mut gap = Gap {
            all_zero: true,
            bink2: 0,
            nested: Vec::new(),
        };
        let mut at = from;
        while at < to {
            let length = (to - at).min(CHUNK as u64) as usize;
            self.reader.read_exact_at(at, &mut self.buffer[..length])?;
            let bytes = &self.buffer[..length];
            if gap.all_zero && bytes.iter().any(|byte| *byte != 0) {
                gap.all_zero = false;
            }
            if !gap.all_zero {
                let mut index = 0;
                while index + 4 <= bytes.len() {
                    if bytes[index] == b'K'
                        && bytes[index + 1] == b'B'
                        && bytes[index + 2] == b'2'
                        && bytes[index + 3].is_ascii_lowercase()
                    {
                        gap.bink2 += 1;
                        index += 4;
                    } else {
                        index += 1;
                    }
                }
            }
            let absolute_end = at + length as u64;
            let mut boundary = (at + 4095) & !4095;
            while boundary + 4 <= to {
                if boundary + 4 <= absolute_end {
                    let index = (boundary - at) as usize;
                    if &bytes[index..index + 4] == b"9FPR" {
                        gap.nested.push(boundary);
                    }
                } else {
                    // The boundary straddles the end of this chunk; read its four bytes directly.
                    let mut magic = [0u8; 4];
                    self.reader.read_exact_at(boundary, &mut magic)?;
                    if &magic == b"9FPR" {
                        gap.nested.push(boundary);
                    }
                }
                boundary += 4096;
            }
            at += length as u64;
        }
        Ok(gap)
    }
}

/// Classifies an inflated stream by its first bytes.
fn kind_of(head: &[u8]) -> &'static str {
    if head.starts_with(b"KB2") {
        "Bink 2 video"
    } else if head.starts_with(&[0x42, 0x40, 0x00, 0x00]) {
        "mesh blob"
    } else if head.starts_with(b"RBF0") {
        "RBF0"
    } else if head.starts_with(b"RDS5") {
        "TTDB pool"
    } else if head.starts_with(b"PSIN") {
        "PSIN"
    } else if head.len() >= 0x14 && &head[0x10..0x14] == b"0DRP" {
        "page directory"
    } else if head.len() >= 0x18 && head[0x14..0x18] == [0x15, 0x00, 0x01, 0x00] {
        "data page"
    } else if head.starts_with(b"<?xml") || head.starts_with(&[0xEF, 0xBB, 0xBF]) {
        "XML"
    } else if head.starts_with(b"RSC") {
        "resource"
    } else {
        "other"
    }
}

/// Walks the payload and records its streams. `max_bytes` 0 reads the whole payload.
pub fn carve<S: Read + Seek>(
    reader: &mut BinaryReader<S>,
    header: &Header,
    max_bytes: u64,
) -> Result<Carve, ReadError> {
    carve_bounded(reader, header, max_bytes, MAX_INFLATED)
}

/// Like [`carve`], but a single zlib stream that inflates past `max_stream_inflated` is skipped.
/// This keeps a diagnostic probe within a fixed memory and CPU bound even when a payload contains
/// a stream that claims a very large output.
pub fn carve_bounded<S: Read + Seek>(
    reader: &mut BinaryReader<S>,
    header: &Header,
    max_bytes: u64,
    max_stream_inflated: u64,
) -> Result<Carve, ReadError> {
    carve_inner(
        reader,
        header,
        max_bytes,
        max_stream_inflated,
        false,
        &mut |_, _| {},
        &mut || None,
    )
}

/// Like [`carve`], but also hands each stream and its already-inflated bytes to `on_stream`.
/// This lets an extractor reuse the inflation the scanner already performed instead of reading
/// and inflating every stream a second time.
pub fn carve_with<S, F>(
    reader: &mut BinaryReader<S>,
    header: &Header,
    max_bytes: u64,
    mut on_stream: F,
) -> Result<Carve, ReadError>
where
    S: Read + Seek,
    F: FnMut(Stream, Vec<u8>),
{
    carve_inner(
        reader,
        header,
        max_bytes,
        MAX_INFLATED,
        true,
        &mut on_stream,
        &mut || None,
    )
}

/// Like [`carve_with`], but reuses buffers returned by `recycle`. A one-pass extractor can hand
/// each stream's buffer back after it has been decoded and written, so the producer does not
/// allocate (and the allocator does not fault in) a fresh buffer for every stream.
pub fn carve_with_recycle<S, F, R>(
    reader: &mut BinaryReader<S>,
    header: &Header,
    max_bytes: u64,
    mut on_stream: F,
    mut recycle: R,
) -> Result<Carve, ReadError>
where
    S: Read + Seek,
    F: FnMut(Stream, Vec<u8>),
    R: FnMut() -> Option<Vec<u8>>,
{
    carve_inner(
        reader,
        header,
        max_bytes,
        MAX_INFLATED,
        true,
        &mut on_stream,
        &mut recycle,
    )
}

fn carve_inner<S, F, R>(
    reader: &mut BinaryReader<S>,
    header: &Header,
    max_bytes: u64,
    max_stream_inflated: u64,
    capture: bool,
    on_stream: &mut F,
    recycle: &mut R,
) -> Result<Carve, ReadError>
where
    S: Read + Seek,
    F: FnMut(Stream, Vec<u8>),
    R: FnMut() -> Option<Vec<u8>>,
{
    let start = header.payload_start();
    let end = header.payload_end();
    let span = end.saturating_sub(start);
    let scanned = if max_bytes == 0 {
        span
    } else {
        span.min(max_bytes)
    };
    let scan_end = start + scanned;
    let mut result = Carve {
        start,
        end,
        scanned,
        limit_reached: scanned < span,
        ..Carve::default()
    };
    let mut scanner = Scanner::new(reader, start, scan_end);
    let mut gap_start = start;
    let mut at = start;
    let mut spare: Option<Vec<u8>> = None;
    while at < scan_end {
        let Some(candidate) = scanner.find(at, 0x78)? else {
            break;
        };
        if !scanner.zlib_header(candidate)? {
            at = candidate + 1;
            continue;
        }
        let mut bytes = if capture {
            match spare.take() {
                Some(bytes) => bytes,
                None => recycle().unwrap_or_default(),
            }
        } else {
            Vec::new()
        };
        let Some((stored, inflated, kind)) = scanner.stream_at(
            candidate,
            scan_end,
            max_stream_inflated,
            capture,
            &mut bytes,
        )?
        else {
            if capture {
                spare = Some(bytes);
            }
            at = candidate + 1;
            continue;
        };
        if candidate > gap_start {
            let gap = scanner.examine_gap(gap_start, candidate)?;
            result.record_gap(candidate - gap_start, &gap);
        }
        result.stored += stored;
        result.inflated += inflated;
        let stream = Stream {
            offset: candidate,
            stored,
            inflated,
            kind,
        };
        on_stream(stream.clone(), bytes);
        result.streams.push(stream);
        at = candidate + stored.max(2);
        gap_start = at;
    }
    if gap_start < scan_end {
        let gap = scanner.examine_gap(gap_start, scan_end)?;
        result.record_gap(scan_end - gap_start, &gap);
    }
    Ok(result)
}

impl Carve {
    fn record_gap(&mut self, length: u64, gap: &Gap) {
        self.bink2 += gap.bink2;
        self.nested_archives.extend_from_slice(&gap.nested);
        if gap.all_zero {
            self.zero_padding += length;
        } else {
            self.unread += length;
            self.unread_ranges += 1;
        }
    }
}

/// Appends the inflated bytes of one indexed stream to `output`, inflating directly from the
/// archive in buffered steps. Compressed bytes are never copied into a temporary `Vec`, and
/// decompressed bytes go straight into `output`. The output is pre-sized from the stream's
/// indexed inflated length, and on failure, truncation or cap overflow `output` is left exactly
/// as it was. `Ok(None)` means the stream is invalid or truncated, has no zlib end marker, is
/// too large to store, or would exceed `max_inflated`.
pub fn inflate_stream_into<S: Read + Seek>(
    reader: &mut BinaryReader<S>,
    stream: &Stream,
    max_inflated: u64,
    output: &mut Vec<u8>,
) -> Result<Option<()>, ReadError> {
    let start = output.len();
    if start as u64 > max_inflated || stream.stored == 0 || stream.stored > MAX_STORED_STREAM {
        return Ok(None);
    }
    let Some(end) = stream.offset.checked_add(stream.stored) else {
        return Ok(None);
    };
    if end > reader.len() {
        return Ok(None);
    }
    let remaining = max_inflated - start as u64;
    // Reserve from the indexed length, capped so corrupt metadata cannot request a huge buffer
    // up front. The inflater still grows normally if the real output is larger.
    let reserve = stream.inflated.min(remaining).min(32 << 20) as usize;
    output.reserve(reserve);
    let mut input = vec![0_u8; INFLATE_CHUNK];
    let mut decompressor = Decompress::new(true);
    let mut from = stream.offset;
    // Start with a small writable window that fits the indexed length, then grow it up to one
    // chunk so corrupt metadata understating the inflated size cannot cause byte-wise loops.
    let mut grow_cap = stream.inflated.clamp(1, INFLATE_CHUNK as u64) as usize;
    while from < end {
        let take = (end - from).min(input.len() as u64) as usize;
        reader.read_exact_at(from, &mut input[..take])?;
        let mut consumed_chunk = 0usize;
        loop {
            let before_in = decompressor.total_in();
            let before_out = decompressor.total_out();
            let produced_so_far = (output.len() - start) as u64;
            let room = remaining.saturating_sub(produced_so_far);
            // One extra byte lets an inflater that would exceed the cap produce output and be
            // detected instead of silently stopping exactly at the cap.
            let grow = room.saturating_add(1).min(grow_cap as u64) as usize;
            let out_start = output.len();
            output.resize(out_start + grow, 0);
            let status = match decompressor.decompress(
                &input[consumed_chunk..take],
                &mut output[out_start..],
                FlushDecompress::None,
            ) {
                Ok(status) => status,
                Err(error) => {
                    output.truncate(start);
                    return Err(ReadError::Io(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        error.to_string(),
                    )));
                }
            };
            let produced = (decompressor.total_out() - before_out) as usize;
            let consumed = (decompressor.total_in() - before_in) as usize;
            output.truncate(out_start + produced);
            if (output.len() - start) as u64 > remaining {
                output.truncate(start);
                return Ok(None);
            }
            consumed_chunk += consumed;
            match status {
                Status::StreamEnd => {
                    // The indexed stored extent ends with this stream's end marker. Trailing
                    // stored bytes after StreamEnd are not part of the compressed stream.
                    return Ok(Some(()));
                }
                _ if produced == 0 && consumed == 0 => {
                    if consumed_chunk >= take {
                        break;
                    }
                    output.truncate(start);
                    return Ok(None);
                }
                _ => grow_cap = grow_cap.saturating_mul(2).min(INFLATE_CHUNK),
            }
        }
        from += take as u64;
    }
    // Stored bytes ended without a zlib end marker: the stream is truncated or corrupt.
    output.truncate(start);
    Ok(None)
}

/// Inflates one indexed stream again, without carrying it during the walk.
pub fn inflate_stream<S: Read + Seek>(
    reader: &mut BinaryReader<S>,
    stream: &Stream,
    max_inflated: u64,
) -> Result<Option<Vec<u8>>, ReadError> {
    let mut output = Vec::new();
    match inflate_stream_into(reader, stream, max_inflated, &mut output)? {
        Some(()) => Ok(Some(output)),
        None => Ok(None),
    }
}

/// Inflates several consecutive streams and joins them in archive order, capped at
/// `max_inflated` bytes; `None` when the cap or a stream's own limit is exceeded. Each part is
/// inflated directly into the joined buffer, with no temporary per-stream allocation.
pub fn inflate_run<S: Read + Seek>(
    reader: &mut BinaryReader<S>,
    streams: &[Stream],
    max_inflated: u64,
) -> Result<Option<Vec<u8>>, ReadError> {
    let total: u64 = streams.iter().map(|stream| stream.inflated).sum();
    if total > max_inflated {
        return Ok(None);
    }
    let mut joined = Vec::with_capacity(total.min(256 << 20) as usize);
    for stream in streams {
        let remaining = max_inflated - joined.len() as u64;
        if inflate_stream_into(reader, stream, remaining, &mut joined)?.is_none() {
            return Ok(None);
        }
    }
    Ok(Some(joined))
}

/// Whether the stream after `index` is a continuation of it: it starts on the 16-byte boundary
/// after the stream's stored bytes and is not itself a resource head. RPF9 chains its 64 KiB
/// parts this way, with the bytes between parts zero-filled; joining on an exact zero gap misses
/// every part whose compressed size is not already 16-byte aligned.
pub fn continues(streams: &[Stream], index: usize) -> bool {
    let Some(next) = streams.get(index + 1) else {
        return false;
    };
    continues_after(&streams[index], next)
}

/// Whether `next` is the continuation stream after `stream`, without requiring the full index.
pub fn continues_after(stream: &Stream, next: &Stream) -> bool {
    let end = stream.offset + stream.stored;
    next.offset == (end + 15) & !15 && next.kind == "other"
}

/// Opens `path` read-only and carves its top-level RPF9 payload. `Ok(None)` when it is not RPF9.
pub fn carve_path(path: &Path, max_bytes: u64) -> Result<Option<Carve>, ReadError> {
    let mut reader = BinaryReader::open(path)?;
    let Some(header) = rpf::read_at(&mut reader, 0)? else {
        return Ok(None);
    };
    Ok(Some(carve(&mut reader, &header, max_bytes)?))
}

/// Like [`carve_path`], but hands each stream and its inflated bytes to `on_stream`.
pub fn carve_path_with<F>(
    path: &Path,
    max_bytes: u64,
    on_stream: F,
) -> Result<Option<Carve>, ReadError>
where
    F: FnMut(Stream, Vec<u8>),
{
    let mut reader = BinaryReader::open(path)?;
    let Some(header) = rpf::read_at(&mut reader, 0)? else {
        return Ok(None);
    };
    Ok(Some(carve_with(
        &mut reader,
        &header,
        max_bytes,
        on_stream,
    )?))
}

/// Like [`carve_path_with`], but reuses buffers returned by `recycle`.
pub fn carve_path_with_recycle<F, R>(
    path: &Path,
    max_bytes: u64,
    on_stream: F,
    recycle: R,
) -> Result<Option<Carve>, ReadError>
where
    F: FnMut(Stream, Vec<u8>),
    R: FnMut() -> Option<Vec<u8>>,
{
    let mut reader = BinaryReader::open(path)?;
    let Some(header) = rpf::read_at(&mut reader, 0)? else {
        return Ok(None);
    };
    Ok(Some(carve_with_recycle(
        &mut reader,
        &header,
        max_bytes,
        on_stream,
        recycle,
    )?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::io::Write;

    fn zlib(data: &[u8]) -> Vec<u8> {
        let mut encoder =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    fn header(file_length: u64, payload_start: u64, trailer: u32) -> Header {
        Header {
            file_length,
            header_length: payload_start as u32,
            split_offset: 0x40,
            trailer_size: trailer,
            archive_id: 0,
            generation_word: 0x0004_7A00,
            generation_constant: 0x150,
            version: 0x0001_0006,
            declared_count: 0,
            key_id: 0,
            flags: 0x0001_0F01,
            generation_tag: 0x10,
            sentinel: None,
            tag: None,
        }
    }

    /// 0x80 header, four zeros, one stream, eight zeros, one stream, three stray bytes and a
    /// 16-byte trailer.
    fn archive() -> (Vec<u8>, usize, usize) {
        let first = zlib(b"hello");
        let second = zlib(b"world!!!");
        let mut bytes = vec![0u8; 0x80];
        bytes.extend_from_slice(&[0u8; 4]);
        bytes.extend_from_slice(&first);
        bytes.extend_from_slice(&[0u8; 8]);
        bytes.extend_from_slice(&second);
        bytes.extend_from_slice(&[0xAA; 3]);
        bytes.extend_from_slice(&[0u8; 16]);
        (bytes, first.len(), second.len())
    }

    #[test]
    fn counts_streams_padding_unread_bytes_and_the_trailer() {
        let (bytes, first, second) = archive();
        let length = bytes.len() as u64;
        let parsed = header(length, 0x80, 0x10);
        let mut reader = BinaryReader::new(Cursor::new(bytes)).unwrap();
        let carved = carve(&mut reader, &parsed, 0).unwrap();
        assert_eq!(carved.start, 0x80);
        assert_eq!(carved.end, length - 0x10);
        assert_eq!(carved.stream_count(), 2);
        assert_eq!(carved.stored, (first + second) as u64);
        assert_eq!(carved.inflated, 13);
        assert_eq!(carved.zero_padding, 4 + 8);
        assert_eq!((carved.unread, carved.unread_ranges), (3, 1));
        assert_eq!(carved.kinds().get("other"), Some(&(2, 13)));
        assert_eq!(carved.streams[0].offset, 0x84);
        assert_eq!(carved.streams[0].inflated, 5);
        assert_eq!(carved.streams[1].inflated, 8);
        assert!(!carved.limit_reached);
        assert_eq!(carved.accounted(), carved.scanned);
    }

    #[test]
    fn an_indexed_stream_can_be_inflated_again() {
        let (bytes, _, _) = archive();
        let length = bytes.len() as u64;
        let parsed = header(length, 0x80, 0x10);
        let mut reader = BinaryReader::new(Cursor::new(bytes)).unwrap();
        let carved = carve(&mut reader, &parsed, 0).unwrap();
        let first = inflate_stream(&mut reader, &carved.streams[0], 1 << 20)
            .unwrap()
            .expect("the first stream");
        let second = inflate_stream(&mut reader, &carved.streams[1], 1 << 20)
            .unwrap()
            .expect("the second stream");
        assert_eq!(first, b"hello");
        assert_eq!(second, b"world!!!");
        assert!(carved
            .index_tsv()
            .contains(&format!("0x{:X}\t", carved.streams[0].offset)));
    }

    #[test]
    fn inflate_stream_into_appends_directly_and_leaves_output_unchanged_on_cap() {
        let (bytes, _, _) = archive();
        let length = bytes.len() as u64;
        let parsed = header(length, 0x80, 0x10);
        let mut reader = BinaryReader::new(Cursor::new(bytes)).unwrap();
        let carved = carve(&mut reader, &parsed, 0).unwrap();
        let mut output = Vec::with_capacity(64);
        output.extend_from_slice(b"prefix:");
        let position = output.as_ptr();
        assert_eq!(
            inflate_stream_into(&mut reader, &carved.streams[0], 1 << 20, &mut output).unwrap(),
            Some(())
        );
        assert_eq!(output, b"prefix:hello");
        assert_eq!(
            output.as_ptr(),
            position,
            "appending into pre-sized output does not reallocate"
        );

        let before = output.clone();
        assert_eq!(
            inflate_stream_into(&mut reader, &carved.streams[1], 4, &mut output).unwrap(),
            None,
            "8 inflated bytes do not fit in a 4-byte cap"
        );
        assert_eq!(output, before, "cap refusal leaves the output untouched");
        assert_eq!(
            inflate_stream_into(&mut reader, &carved.streams[1], 20, &mut output).unwrap(),
            Some(())
        );
        assert_eq!(output, b"prefix:helloworld!!!");

        let invalid = Stream {
            offset: 0,
            stored: 1 << 30,
            inflated: 1,
            kind: "other",
        };
        let before = output.clone();
        assert_eq!(
            inflate_stream_into(&mut reader, &invalid, 1 << 20, &mut output).unwrap(),
            None
        );
        assert_eq!(output, before);
    }

    #[test]
    fn inflate_stream_into_rejects_truncated_zlib_without_touching_output() {
        let (bytes, _, _) = archive();
        let length = bytes.len() as u64;
        let parsed = header(length, 0x80, 0x10);
        let mut reader = BinaryReader::new(Cursor::new(bytes)).unwrap();
        let carved = carve(&mut reader, &parsed, 0).unwrap();
        let mut truncated = carved.streams[1].clone();
        truncated.stored -= 2;
        let mut output = b"keep:".to_vec();
        let before = output.clone();
        assert_eq!(
            inflate_stream_into(&mut reader, &truncated, 1 << 20, &mut output).unwrap(),
            None,
            "a valid prefix without the zlib end marker is not accepted"
        );
        assert_eq!(output, before);
        assert_eq!(
            inflate_stream(&mut reader, &truncated, 1 << 20).unwrap(),
            None
        );
    }

    #[test]
    fn inflating_several_streams_joins_them_in_order() {
        let (bytes, _, _) = archive();
        let length = bytes.len() as u64;
        let parsed = header(length, 0x80, 0x10);
        let mut reader = BinaryReader::new(Cursor::new(bytes)).unwrap();
        let carved = carve(&mut reader, &parsed, 0).unwrap();
        let joined = inflate_run(&mut reader, &carved.streams, 1 << 20)
            .unwrap()
            .expect("both streams");
        assert_eq!(joined, b"helloworld!!!");
    }

    #[test]
    fn a_continuation_starts_on_the_next_16_byte_boundary() {
        let stream = |offset, stored, kind| Stream {
            offset,
            stored,
            inflated: 0,
            kind,
        };
        let aligned = [
            stream(0x100, 0x12, "mesh blob"),
            stream(0x120, 0x10, "other"),
        ];
        assert!(continues(&aligned, 0));
        let overlapping = [
            stream(0x100, 0x12, "mesh blob"),
            stream(0x112, 0x10, "other"),
        ];
        assert!(!continues(&overlapping, 0));
        let head = [
            stream(0x100, 0x10, "mesh blob"),
            stream(0x110, 0x10, "PSIN"),
        ];
        assert!(!continues(&head, 0));
        assert!(!continues(&head, 1));
    }

    #[test]
    fn page_directories_are_recognised_at_their_offset() {
        let mut directory = vec![0u8; 0x20];
        directory[0x10..0x14].copy_from_slice(b"0DRP");
        assert_eq!(kind_of(&directory), "page directory");
        let mut data = vec![0u8; 0x20];
        data[0x14..0x18].copy_from_slice(&[0x15, 0x00, 0x01, 0x00]);
        assert_eq!(kind_of(&data), "data page");
    }

    #[test]
    fn a_budget_stops_the_walk_and_is_reported() {
        let (bytes, _, _) = archive();
        let length = bytes.len() as u64;
        let parsed = header(length, 0x80, 0x10);
        let mut reader = BinaryReader::new(Cursor::new(bytes)).unwrap();
        let carved = carve(&mut reader, &parsed, 4).unwrap();
        assert_eq!(carved.scanned, 4);
        assert!(carved.streams.is_empty());
        assert_eq!(carved.zero_padding, 4);
        assert!(carved.limit_reached);
    }

    #[test]
    fn a_stream_that_does_not_inflate_is_left_as_unread_bytes() {
        let mut bytes = vec![0u8; 0x80];
        // A valid two-byte zlib header followed by garbage.
        bytes.extend_from_slice(&[0x78, 0x9C]);
        bytes.extend_from_slice(&[0xFF; 64]);
        bytes.extend_from_slice(&[0u8; 16]);
        let length = bytes.len() as u64;
        let parsed = header(length, 0x80, 0x10);
        let mut reader = BinaryReader::new(Cursor::new(bytes)).unwrap();
        let carved = carve(&mut reader, &parsed, 0).unwrap();
        assert_eq!(carved.stream_count(), 0);
        assert_eq!(carved.unread, 66);
    }
}
