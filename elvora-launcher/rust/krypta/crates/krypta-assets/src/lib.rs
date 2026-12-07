//! KRYPTA's RPF9 decoded-resource extraction.
//!
//! RPF9's tables of contents are enciphered, so this is not a reconstruction of the original
//! directory tree. It extracts the zlib-carved resources with the same naming, joining, manifest
//! and decoding rules as Elvora's existing `xbox-extract`, reusing `xbox-detect` for the parser
//! and decoders. The archive is only ever opened read-only.

use binary_reader::BinaryReader;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use xbox_detect::asset;
use xbox_detect::carve::{self, Stream};
use xbox_detect::decode;

/// A single resource is never inflated past this; the largest real page is a few MiB.
pub const MAX_RESOURCE: u64 = 256 << 20;

/// Which decoded resource kinds are written. Raw is deliberately off by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Kinds {
    pub mesh: bool,
    pub rbf0: bool,
    pub psi: bool,
    pub meta: bool,
    pub xml: bool,
    pub raw: bool,
}

impl Default for Kinds {
    fn default() -> Self {
        Self::none()
    }
}

impl Kinds {
    pub fn none() -> Self {
        Self {
            mesh: false,
            rbf0: false,
            psi: false,
            meta: false,
            xml: false,
            raw: false,
        }
    }

    pub fn all() -> Self {
        Self {
            mesh: true,
            rbf0: true,
            psi: true,
            meta: true,
            xml: true,
            raw: false,
        }
    }

    /// Apply a comma-separated `--only` list. Returns false for an unknown kind.
    pub fn select(&mut self, kinds: &str) -> bool {
        let mut any = false;
        for kind in kinds.split(',').map(str::trim) {
            match kind {
                "mesh" | "meshes" => self.mesh = true,
                "rbf0" => self.rbf0 = true,
                "psi" | "psin" => self.psi = true,
                "meta" => self.meta = true,
                "xml" => self.xml = true,
                "raw" => self.raw = true,
                "all" => *self = Self::all(),
                _ => return false,
            }
            any = true;
        }
        any
    }
}

/// Extraction limits and kind selection.
#[derive(Debug, Clone)]
pub struct ExtractOptions {
    /// Carve only this many compressed payload bytes; zero means the whole payload.
    pub limit: u64,
    /// Stop after writing roughly this many decoded bytes; zero means no limit.
    pub max_bytes: u64,
    pub kinds: Kinds,
}

impl Default for ExtractOptions {
    fn default() -> Self {
        Self {
            limit: 0,
            max_bytes: 0,
            kinds: Kinds::all(),
        }
    }
}

/// Files and decoded bytes for one resource kind.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct KindTotals {
    pub files: u64,
    pub bytes: u64,
}

/// A serializable summary of one extraction.
#[derive(Debug, Clone, Serialize)]
pub struct ExtractReport {
    pub archive: String,
    pub output: String,
    pub manifest: String,
    pub streams: usize,
    pub stored: u64,
    pub inflated: u64,
    pub unread: u64,
    pub unread_ranges: u64,
    pub files: u64,
    pub bytes: u64,
    pub blank: u64,
    pub named: usize,
    pub stopped: bool,
    pub by_kind: BTreeMap<String, KindTotals>,
    pub warnings: Vec<String>,
}

/// Parse a byte count with an optional `KiB`, `MiB` or `GiB` suffix, or a `0x` prefix.
pub fn parse_bytes(text: &str) -> Option<u64> {
    let text = text.trim();
    if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        return u64::from_str_radix(hex, 16).ok();
    }
    let (number, multiplier) = [("KiB", 1u64 << 10), ("MiB", 1 << 20), ("GiB", 1 << 30)]
        .iter()
        .find_map(|(suffix, multiplier)| {
            text.strip_suffix(suffix)
                .map(|number| (number, *multiplier))
        })
        .unwrap_or((text, 1));
    number.trim().parse::<u64>().ok()?.checked_mul(multiplier)
}

fn sanitize(name: &str) -> String {
    let mut out = String::new();
    for character in name.chars() {
        if character.is_ascii_alphanumeric() || character == '_' || character == '-' {
            out.push(character.to_ascii_lowercase());
        } else {
            out.push('_');
        }
        if out.len() >= 96 {
            break;
        }
    }
    out.trim_matches('_').to_string()
}

struct Output {
    root: PathBuf,
    manifest: String,
    files: u64,
    bytes: u64,
    blank: u64,
    stopped: bool,
    max_bytes: u64,
    used: HashMap<String, u32>,
    by_kind: BTreeMap<&'static str, (u64, u64)>,
    named: usize,
}

impl Output {
    fn new(root: PathBuf, max_bytes: u64) -> Self {
        Self {
            root,
            manifest: String::from("# file\tkind\tname\toffset\tstored\tinflated\tchunks\n"),
            files: 0,
            bytes: 0,
            blank: 0,
            stopped: false,
            max_bytes,
            used: HashMap::new(),
            by_kind: BTreeMap::new(),
            named: 0,
        }
    }

    fn room(&self, length: u64) -> bool {
        self.max_bytes == 0 || self.bytes + length <= self.max_bytes
    }

    fn stem(&mut self, name: Option<&str>, offset: u64) -> String {
        let base = name.map(sanitize).unwrap_or_default();
        if base.is_empty() {
            return format!("{offset:08x}");
        }
        let seen = self.used.entry(base.clone()).or_insert(0);
        *seen += 1;
        if *seen == 1 {
            base
        } else {
            format!("{base}-{offset:08x}")
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn write(
        &mut self,
        directory: &str,
        stem: &str,
        extension: &str,
        kind: &'static str,
        name: Option<&str>,
        offset: u64,
        stored: u64,
        inflated: u64,
        chunks: usize,
        bytes: &[u8],
    ) -> std::io::Result<()> {
        let directory = self.root.join(directory);
        std::fs::create_dir_all(&directory)?;
        let path = directory.join(format!("{stem}.{extension}"));
        std::fs::write(&path, bytes)?;
        let relative = path
            .strip_prefix(&self.root)
            .unwrap_or(&path)
            .display()
            .to_string();
        self.files += 1;
        self.bytes += bytes.len() as u64;
        if name.is_some() {
            self.named += 1;
        }
        let entry = self.by_kind.entry(kind).or_default();
        entry.0 += 1;
        entry.1 += bytes.len() as u64;
        self.manifest.push_str(&format!(
            "{relative}\t{kind}\t{}\t0x{:X}\t{}\t{}\t{chunks}\n",
            name.unwrap_or("-"),
            offset,
            stored,
            inflated
        ));
        Ok(())
    }
}

fn inflate(
    reader: &mut BinaryReader<std::fs::File>,
    stream: &Stream,
) -> Result<Option<Vec<u8>>, String> {
    carve::inflate_stream(reader, stream, MAX_RESOURCE).map_err(|error| error.to_string())
}

/// Inflates `head`, then appends 16-byte-aligned continuation chunks while `stop` says so.
fn joined(
    reader: &mut BinaryReader<std::fs::File>,
    streams: &[Stream],
    head: usize,
    mut merge: impl FnMut(&[u8]) -> bool,
) -> Result<(Vec<u8>, usize), String> {
    let mut bytes = match inflate(reader, &streams[head])? {
        Some(bytes) => bytes,
        None => return Ok((Vec::new(), 1)),
    };
    let mut chunk = head;
    while merge(&bytes) && carve::continues(streams, chunk) {
        let next = chunk + 1;
        match inflate(reader, &streams[next])? {
            Some(more) => bytes.extend_from_slice(&more),
            None => break,
        }
        chunk = next;
        if bytes.len() as u64 >= MAX_RESOURCE {
            break;
        }
    }
    Ok((bytes, chunk - head + 1))
}

/// Total compressed and inflated bytes across the streams a resource occupies.
fn span(streams: &[Stream], first: usize, chunks: usize) -> (u64, u64) {
    streams[first..first + chunks]
        .iter()
        .fold((0, 0), |(stored, inflated), stream| {
            (stored + stream.stored, inflated + stream.inflated)
        })
}

/// A stream that begins an XML document (with or without a UTF-8 byte order mark).
fn xml_start(bytes: &[u8]) -> bool {
    bytes
        .strip_prefix(&[0xEF, 0xBB, 0xBF])
        .unwrap_or(bytes)
        .starts_with(b"<?xml")
}

/// Extract one RPF9 archive into `out`, preserving the existing extractor's output shape.
pub fn extract(
    archive: &Path,
    out: &Path,
    options: &ExtractOptions,
) -> Result<ExtractReport, String> {
    let carved = match carve::carve_path(archive, options.limit) {
        Ok(Some(carved)) => carved,
        Ok(None) => return Err(format!("{}: not an RPF9 archive", archive.display())),
        Err(error) => return Err(format!("{}: {error}", archive.display())),
    };
    if let Err(error) = std::fs::create_dir_all(out) {
        return Err(format!("{}: {error}", out.display()));
    }
    let mut reader = match BinaryReader::open(archive) {
        Ok(reader) => reader,
        Err(error) => return Err(format!("{}: {error}", archive.display())),
    };
    let mut output = Output::new(out.to_path_buf(), options.max_bytes);
    let mut warnings = Vec::new();
    let streams = &carved.streams;
    let mut pending: Option<String> = None;
    let mut index = 0;
    while index < streams.len() {
        let stream = &streams[index];
        let mut chunks = 1;
        let bytes = if stream.kind == "mesh blob" && options.kinds.mesh {
            let (bytes, joined) = match joined(&mut reader, streams, index, |_| true) {
                Ok(result) => result,
                Err(error) => {
                    warnings.push(format!("stream 0x{:X}: {error}", stream.offset));
                    index += 1;
                    continue;
                }
            };
            chunks = joined;
            bytes
        } else if stream.kind == "RBF0" && options.kinds.rbf0 {
            let (bytes, joined) = match joined(&mut reader, streams, index, |bytes| {
                decode::rbf0(bytes) == Err(decode::RbfError::Truncated)
            }) {
                Ok(result) => result,
                Err(error) => {
                    warnings.push(format!("stream 0x{:X}: {error}", stream.offset));
                    index += 1;
                    continue;
                }
            };
            chunks = joined;
            bytes
        } else if stream.kind == "PSIN" && options.kinds.psi {
            let (bytes, joined) = match joined(&mut reader, streams, index, |bytes| {
                !asset::psin(bytes).is_some_and(|psin| psin.is_complete(bytes.len()))
            }) {
                Ok(result) => result,
                Err(error) => {
                    warnings.push(format!("stream 0x{:X}: {error}", stream.offset));
                    index += 1;
                    continue;
                }
            };
            chunks = joined;
            bytes
        } else if stream.kind == "XML" && options.kinds.xml {
            // XML and text resources are stored as 64 KiB parts; a part that is not exactly
            // 64 KiB ends the document. A following document starts with its own declaration.
            let mut bytes = match inflate(&mut reader, stream) {
                Ok(Some(bytes)) => bytes,
                Ok(None) => Vec::new(),
                Err(error) => {
                    warnings.push(format!("stream 0x{:X}: {error}", stream.offset));
                    index += 1;
                    continue;
                }
            };
            while bytes.len() % (64 << 10) == 0 && carve::continues(streams, index + chunks - 1) {
                let next = index + chunks;
                let more = match inflate(&mut reader, &streams[next]) {
                    Ok(Some(more)) => more,
                    Ok(None) => break,
                    Err(error) => {
                        warnings.push(format!("stream 0x{:X}: {error}", streams[next].offset));
                        break;
                    }
                };
                if xml_start(&more) {
                    break;
                }
                bytes.extend_from_slice(&more);
                chunks += 1;
                if bytes.len() as u64 >= MAX_RESOURCE {
                    break;
                }
            }
            bytes
        } else {
            match inflate(&mut reader, stream) {
                Ok(Some(bytes)) => bytes,
                Ok(None) => Vec::new(),
                Err(error) => {
                    warnings.push(format!("stream 0x{:X}: {error}", stream.offset));
                    index += 1;
                    continue;
                }
            }
        };
        let (stored, inflated) = span(streams, index, chunks);
        index += chunks;
        if bytes.is_empty() || bytes.iter().all(|byte| *byte == 0) {
            output.blank += 1;
            continue;
        }

        let names = if asset::is_system_page(&bytes) {
            asset::names(&bytes)
        } else {
            Vec::new()
        };
        let name = pending.take();
        let mut handled = false;
        if stream.kind == "mesh blob" && options.kinds.mesh {
            let pages = decode::graphics_page(&bytes);
            if !pages.is_empty() {
                let text = asset::obj(&pages);
                let stem = output.stem(name.as_deref(), stream.offset);
                if !output.room(text.len() as u64) {
                    output.stopped = true;
                    break;
                }
                output
                    .write(
                        "meshes",
                        &stem,
                        "obj",
                        "mesh",
                        name.as_deref(),
                        stream.offset,
                        stored,
                        inflated,
                        chunks,
                        text.as_bytes(),
                    )
                    .map_err(|error| format!("{}: {error}", archive.display()))?;
                handled = true;
            }
        } else if stream.kind == "page directory" && options.kinds.meta {
            if let Some(meta) = asset::meta(&bytes) {
                let text = meta.text();
                if !output.room(text.len() as u64) {
                    output.stopped = true;
                    break;
                }
                let stem = format!("{:08x}", stream.offset);
                output
                    .write(
                        "meta",
                        &stem,
                        "meta.txt",
                        "meta",
                        None,
                        stream.offset,
                        stored,
                        inflated,
                        chunks,
                        text.as_bytes(),
                    )
                    .map_err(|error| format!("{}: {error}", archive.display()))?;
                handled = true;
            }
        } else if stream.kind == "PSIN" && options.kinds.psi {
            if let Some(psin) = asset::psin(&bytes).filter(|psin| psin.is_complete(bytes.len())) {
                let text = psin.text();
                if !output.room(text.len() as u64) {
                    output.stopped = true;
                    break;
                }
                let stem = format!("{:08x}", stream.offset);
                output
                    .write(
                        "psi",
                        &stem,
                        "psin.txt",
                        "psi",
                        None,
                        stream.offset,
                        stored,
                        inflated,
                        chunks,
                        text.as_bytes(),
                    )
                    .map_err(|error| format!("{}: {error}", archive.display()))?;
                handled = true;
            }
        } else if xml_start(&bytes) && options.kinds.xml {
            let stem = format!("{:08x}", stream.offset);
            if !output.room(bytes.len() as u64) {
                output.stopped = true;
                break;
            }
            output
                .write(
                    "xml",
                    &stem,
                    "xml",
                    "xml",
                    None,
                    stream.offset,
                    stored,
                    inflated,
                    chunks,
                    &bytes,
                )
                .map_err(|error| format!("{}: {error}", archive.display()))?;
            handled = true;
        } else if stream.kind == "RBF0" && options.kinds.rbf0 {
            if let Ok(tree) = decode::rbf0(&bytes) {
                let text = tree.xml();
                if !output.room(text.len() as u64) {
                    output.stopped = true;
                    break;
                }
                let stem = format!("{:08x}", stream.offset);
                output
                    .write(
                        "rbf0",
                        &stem,
                        "xml",
                        "rbf0",
                        None,
                        stream.offset,
                        stored,
                        inflated,
                        chunks,
                        text.as_bytes(),
                    )
                    .map_err(|error| format!("{}: {error}", archive.display()))?;
                handled = true;
            }
        }
        if !handled && options.kinds.raw && output.room(bytes.len() as u64) {
            let stem = output.stem(names.first().map(String::as_str), stream.offset);
            output
                .write(
                    "raw",
                    &stem,
                    "bin",
                    "raw",
                    None,
                    stream.offset,
                    stored,
                    inflated,
                    chunks,
                    &bytes,
                )
                .map_err(|error| format!("{}: {error}", archive.display()))?;
        }
        if let Some(first) = names.first() {
            pending = Some(first.clone());
        }
    }

    let manifest = out.join("manifest.tsv");
    if let Err(error) = std::fs::write(&manifest, &output.manifest) {
        return Err(format!("{}: {error}", manifest.display()));
    }
    Ok(ExtractReport {
        archive: archive.display().to_string(),
        output: out.display().to_string(),
        manifest: manifest.display().to_string(),
        streams: carved.stream_count(),
        stored: carved.stored,
        inflated: carved.inflated,
        unread: carved.unread,
        unread_ranges: carved.unread_ranges,
        files: output.files,
        bytes: output.bytes,
        blank: output.blank,
        named: output.named,
        stopped: output.stopped,
        by_kind: output
            .by_kind
            .iter()
            .map(|(kind, (files, bytes))| {
                (
                    kind.to_string(),
                    KindTotals {
                        files: *files,
                        bytes: *bytes,
                    },
                )
            })
            .collect(),
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_and_collides_like_the_existing_extractor() {
        assert_eq!(sanitize("Hello World.X"), "hello_world_x");
        let mut output = Output::new(PathBuf::new(), 0);
        assert_eq!(output.stem(Some("Hello World.X"), 0x10), "hello_world_x");
        assert_eq!(
            output.stem(Some("Hello World.X"), 0x20),
            "hello_world_x-00000020"
        );
        assert_eq!(output.stem(None, 0x30), "00000030");
    }

    #[test]
    fn parses_byte_suffixes() {
        assert_eq!(parse_bytes("0x10"), Some(16));
        assert_eq!(parse_bytes("2KiB"), Some(2048));
        assert_eq!(parse_bytes("1MiB"), Some(1 << 20));
        assert_eq!(parse_bytes("1GiB"), Some(1 << 30));
        assert_eq!(parse_bytes("wat"), None);
    }

    #[test]
    fn kind_selection_matches_the_existing_cli() {
        let mut kinds = Kinds::none();
        assert!(kinds.select("xml,psi"));
        assert!(kinds.xml && kinds.psi && !kinds.mesh);
        let mut raw = Kinds::none();
        assert!(raw.select("raw"));
        assert!(raw.raw);
        assert!(!Kinds::none().select("wat"));
        let mut all = Kinds::none();
        assert!(all.select("all"));
        assert_eq!(all, Kinds::all());
    }
}
