//! One RPF9 decoded-resource extraction shared by `xbox-extract` and KRYPTA.
//!
//! RPF9's tables of contents are enciphered, so this is not a reconstruction of the original
//! directory tree. It extracts the zlib-carved resources with stable naming, joining, manifest
//! and decoding rules. The archive is only ever opened read-only.
//!
//! [`extract`] is the implementation and [`parse_args`] is the one `--out`/`--limit`/
//! `--max-bytes`/`--only` parser used by both front ends. The `xbox-extract` binary and
//! `krypta-assets` expose this module rather than keeping their own copies.

use crate::asset;
use crate::carve::{self, Stream};
use crate::decode;
use binary_reader::BinaryReader;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

/// A single resource is never inflated past this; the largest real page is a few MiB.
pub const MAX_RESOURCE: u64 = 256 << 20;

/// One-pass extraction keeps only a small window of resources in flight. The previous 256-entry
/// producer queue could hold many large decoded buffers at once, especially on an 8 GiB machine.
/// These bounds are deliberately count-based; a single resource is still capped by
/// [`MAX_RESOURCE`].
const ONE_PASS_STREAM_QUEUE: usize = 16;
const ONE_PASS_WRITE_QUEUE: usize = 4;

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
#[derive(Debug, Clone, PartialEq, Eq)]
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

/// A parsed extraction command line, shared by `xbox-extract` and `krypta extract`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractArgs {
    pub archive: PathBuf,
    pub out: PathBuf,
    pub options: ExtractOptions,
    /// Whether the front end should print [`ExtractReport`] as JSON. Only KRYPTA accepts it.
    pub json: bool,
}

/// Why an extraction command line was refused. Front ends turn this into their own usage text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtractArgsError {
    /// The front end should print its own usage and succeed.
    Help,
    MissingValue(&'static str),
    InvalidValue(&'static str),
    UnknownKind(String),
    MissingArchive,
    MissingOut,
    UnknownOption(String),
    UnexpectedArgument(String),
}

/// Parse the one extraction option grammar: `--out DIR`, `--limit BYTES`,
/// `--max-bytes BYTES`, `--only KINDS`, and one positional archive. `--json` is accepted only
/// when `allow_json` is true. `--help` returns [`ExtractArgsError::Help`] so each front end can
/// print its own usage text.
pub fn parse_args<I, S>(args: I, allow_json: bool) -> Result<ExtractArgs, ExtractArgsError>
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    let mut archive = None;
    let mut out = None;
    let mut limit = 0;
    let mut max_bytes = 0;
    let mut only = None;
    let mut json = false;
    let mut arguments = args.into_iter().map(Into::into);
    while let Some(argument) = arguments.next() {
        if argument == "--out" {
            let value = arguments
                .next()
                .ok_or(ExtractArgsError::MissingValue("--out"))?;
            out = Some(PathBuf::from(value));
        } else if argument == "--limit" {
            let value = arguments
                .next()
                .ok_or(ExtractArgsError::MissingValue("--limit"))?;
            limit = parse_bytes(&value.to_string_lossy())
                .ok_or(ExtractArgsError::InvalidValue("--limit"))?;
        } else if argument == "--max-bytes" {
            let value = arguments
                .next()
                .ok_or(ExtractArgsError::MissingValue("--max-bytes"))?;
            max_bytes = parse_bytes(&value.to_string_lossy())
                .ok_or(ExtractArgsError::InvalidValue("--max-bytes"))?;
        } else if argument == "--only" {
            let value = arguments
                .next()
                .ok_or(ExtractArgsError::MissingValue("--only"))?;
            only = Some(value.to_string_lossy().into_owned());
        } else if argument == "--json" {
            if !allow_json {
                return Err(ExtractArgsError::UnknownOption("--json".to_string()));
            }
            json = true;
        } else if argument == "--help" || argument == "-h" {
            return Err(ExtractArgsError::Help);
        } else if argument.to_string_lossy().starts_with('-') {
            return Err(ExtractArgsError::UnknownOption(
                argument.to_string_lossy().into_owned(),
            ));
        } else if archive.is_some() {
            return Err(ExtractArgsError::UnexpectedArgument(
                argument.to_string_lossy().into_owned(),
            ));
        } else {
            archive = Some(PathBuf::from(argument));
        }
    }
    let archive = archive.ok_or(ExtractArgsError::MissingArchive)?;
    let out = out.ok_or(ExtractArgsError::MissingOut)?;
    let mut kinds = Kinds::all();
    if let Some(only) = only {
        kinds = Kinds::none();
        if !kinds.select(&only) {
            return Err(ExtractArgsError::UnknownKind(only));
        }
    }
    Ok(ExtractArgs {
        archive,
        out,
        options: ExtractOptions {
            limit,
            max_bytes,
            kinds,
        },
        json,
    })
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
    directories: HashSet<PathBuf>,
    write_mode: WriteMode,
    /// Async output starts one writer on the first file, not one per directory at construction.
    /// Sync output writes on the calling thread and never creates a thread.
    writer: Option<OutputWriter>,
    write_error: Arc<Mutex<Option<String>>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WriteMode {
    /// Write on the calling thread so a file error returns from [`Output::write`].
    Sync,
    /// Queue writes to one lazily started background thread and report its first error at
    /// [`Output::finish`].
    Async,
}

struct OutputWriter {
    queued: std::sync::mpsc::SyncSender<(PathBuf, Vec<u8>)>,
    handle: JoinHandle<()>,
}

impl Output {
    fn new(root: PathBuf, max_bytes: u64, write_mode: WriteMode) -> Self {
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
            directories: HashSet::new(),
            write_mode,
            writer: None,
            write_error: Arc::new(Mutex::new(None)),
        }
    }

    /// Waits for every queued file write and reports the first write failure, if any.
    fn finish(&mut self) -> std::io::Result<()> {
        let panicked = self.shutdown();
        if panicked {
            return Err(std::io::Error::other("output writer panicked"));
        }
        if let Some(error) = self.write_error.lock().expect("write error lock").take() {
            return Err(std::io::Error::other(error));
        }
        Ok(())
    }

    /// Closes the writer queue and joins its thread. Returns true when the writer panicked.
    /// Safe to call more than once.
    fn shutdown(&mut self) -> bool {
        let Some(writer) = self.writer.take() else {
            return false;
        };
        drop(writer.queued);
        writer.handle.join().is_err()
    }

    /// Starts the one async writer on first use. Sync output never calls this.
    fn ensure_writer(
        &mut self,
    ) -> std::io::Result<&std::sync::mpsc::SyncSender<(PathBuf, Vec<u8>)>> {
        if self.writer.is_none() {
            let (queued, received) =
                std::sync::mpsc::sync_channel::<(PathBuf, Vec<u8>)>(ONE_PASS_WRITE_QUEUE);
            let failure = Arc::clone(&self.write_error);
            let handle = std::thread::Builder::new()
                .name("xbox-output-writer".into())
                .spawn(move || {
                    while let Ok((path, bytes)) = received.recv() {
                        if let Err(error) = std::fs::write(&path, bytes) {
                            let mut slot = failure.lock().expect("write error lock");
                            if slot.is_none() {
                                *slot = Some(format!("{}: {error}", path.display()));
                            }
                        }
                    }
                })?;
            self.writer = Some(OutputWriter { queued, handle });
        }
        Ok(&self.writer.as_ref().expect("writer initialized").queued)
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
        bytes: Vec<u8>,
    ) -> std::io::Result<()> {
        let directory = self.root.join(directory);
        if self.directories.insert(directory.clone()) {
            std::fs::create_dir_all(&directory)?;
        }
        let path = directory.join(format!("{stem}.{extension}"));
        let length = bytes.len() as u64;
        match self.write_mode {
            WriteMode::Sync => std::fs::write(&path, bytes)
                .map_err(|error| std::io::Error::other(format!("{}: {error}", path.display())))?,
            WriteMode::Async => {
                self.ensure_writer()?
                    .send((path.clone(), bytes))
                    .map_err(|_| std::io::Error::other("output writer stopped"))?;
            }
        }
        let relative = path
            .strip_prefix(&self.root)
            .unwrap_or(&path)
            .display()
            .to_string();
        self.files += 1;
        self.bytes += length;
        if name.is_some() {
            self.named += 1;
        }
        let entry = self.by_kind.entry(kind).or_default();
        entry.0 += 1;
        entry.1 += length;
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

impl Drop for Output {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

fn inflate(
    reader: &mut BinaryReader<std::fs::File>,
    stream: &Stream,
) -> Result<Option<Vec<u8>>, String> {
    carve::inflate_stream(reader, stream, MAX_RESOURCE).map_err(|error| error.to_string())
}

/// Inflates `head`, then appends 16-byte-aligned continuation chunks while `stop` says so.
/// Continuation bytes are inflated directly into the joined buffer, with no temporary Vec.
fn joined(
    reader: &mut BinaryReader<std::fs::File>,
    streams: &[Stream],
    head: usize,
    mut merge: impl FnMut(&[u8]) -> bool,
) -> Result<(Vec<u8>, usize), String> {
    let mut bytes = Vec::new();
    let head_ok = carve::inflate_stream_into(reader, &streams[head], MAX_RESOURCE, &mut bytes)
        .map_err(|error| error.to_string())?;
    if head_ok.is_none() {
        return Ok((Vec::new(), 1));
    }
    let mut chunk = head;
    while (bytes.len() as u64) < MAX_RESOURCE && merge(&bytes) && carve::continues(streams, chunk) {
        let next = chunk + 1;
        let remaining = MAX_RESOURCE - bytes.len() as u64;
        let before = bytes.len();
        let appended = carve::inflate_stream_into(reader, &streams[next], remaining, &mut bytes)
            .map_err(|error| error.to_string())?;
        if appended.is_none() {
            bytes.truncate(before);
            break;
        }
        // An XML continuation that starts a new document belongs to the next resource.
        if xml_start(&bytes[before..]) {
            bytes.truncate(before);
            break;
        }
        chunk = next;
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

struct Writer<'a> {
    archive: &'a Path,
    options: &'a ExtractOptions,
    output: Output,
    pending: Option<String>,
}

impl<'a> Writer<'a> {
    fn new(
        archive: &'a Path,
        out: &Path,
        options: &'a ExtractOptions,
        write_mode: WriteMode,
    ) -> Self {
        Self {
            archive,
            options,
            output: Output::new(out.to_path_buf(), options.max_bytes, write_mode),
            pending: None,
        }
    }

    /// Writes one resource after any continuation chunks have been joined. Returns false when
    /// `--max-bytes` stopped the extraction; an output error is returned as an error.
    fn write_resource(
        &mut self,
        stream: &Stream,
        bytes: &[u8],
        stored: u64,
        inflated: u64,
        chunks: usize,
    ) -> Result<bool, String> {
        if bytes.is_empty() || bytes.iter().all(|byte| *byte == 0) {
            self.output.blank += 1;
            return Ok(true);
        }

        let names = if asset::is_system_page(bytes) {
            asset::names(bytes)
        } else {
            Vec::new()
        };
        let name = self.pending.take();
        let mut handled = false;
        if stream.kind == "mesh blob" && self.options.kinds.mesh {
            let pages = decode::graphics_page(bytes);
            if !pages.is_empty() {
                let text = asset::obj(&pages);
                let stem = self.output.stem(name.as_deref(), stream.offset);
                if !self.output.room(text.len() as u64) {
                    self.output.stopped = true;
                    return Ok(false);
                }
                self.output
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
                        text.into_bytes(),
                    )
                    .map_err(|error| format!("{}: {error}", self.archive.display()))?;
                handled = true;
            }
        } else if stream.kind == "page directory" && self.options.kinds.meta {
            if let Some(meta) = asset::meta(bytes) {
                let text = meta.text();
                if !self.output.room(text.len() as u64) {
                    self.output.stopped = true;
                    return Ok(false);
                }
                let stem = format!("{:08x}", stream.offset);
                self.output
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
                        text.into_bytes(),
                    )
                    .map_err(|error| format!("{}: {error}", self.archive.display()))?;
                handled = true;
            }
        } else if stream.kind == "PSIN" && self.options.kinds.psi {
            if let Some(psin) = asset::psin(bytes).filter(|psin| psin.is_complete(bytes.len())) {
                let text = psin.text();
                if !self.output.room(text.len() as u64) {
                    self.output.stopped = true;
                    return Ok(false);
                }
                let stem = format!("{:08x}", stream.offset);
                self.output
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
                        text.into_bytes(),
                    )
                    .map_err(|error| format!("{}: {error}", self.archive.display()))?;
                handled = true;
            }
        } else if xml_start(bytes) && self.options.kinds.xml {
            let stem = format!("{:08x}", stream.offset);
            if !self.output.room(bytes.len() as u64) {
                self.output.stopped = true;
                return Ok(false);
            }
            self.output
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
                    bytes.to_vec(),
                )
                .map_err(|error| format!("{}: {error}", self.archive.display()))?;
            handled = true;
        } else if stream.kind == "RBF0" && self.options.kinds.rbf0 {
            if let Ok(tree) = decode::rbf0(bytes) {
                let text = tree.xml();
                if !self.output.room(text.len() as u64) {
                    self.output.stopped = true;
                    return Ok(false);
                }
                let stem = format!("{:08x}", stream.offset);
                self.output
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
                        text.into_bytes(),
                    )
                    .map_err(|error| format!("{}: {error}", self.archive.display()))?;
                handled = true;
            }
        }
        if !handled && self.options.kinds.raw && self.output.room(bytes.len() as u64) {
            let stem = self
                .output
                .stem(names.first().map(String::as_str), stream.offset);
            self.output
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
                    bytes.to_vec(),
                )
                .map_err(|error| format!("{}: {error}", self.archive.display()))?;
        }
        if let Some(first) = names.first() {
            self.pending = Some(first.clone());
        }
        Ok(true)
    }
}

struct Input {
    stream: Stream,
    bytes: Option<Vec<u8>>,
}

struct Pending {
    stream: Stream,
    bytes: Vec<u8>,
    missing: bool,
    chunks: usize,
    stored: u64,
    inflated: u64,
    last: Stream,
}

impl Pending {
    fn new(input: Input) -> Self {
        let missing = input.bytes.is_none();
        Self {
            last: input.stream.clone(),
            bytes: input.bytes.unwrap_or_default(),
            stream: input.stream,
            missing,
            chunks: 1,
            stored: 0,
            inflated: 0,
        }
    }
}

/// Ordered consumer for [`carve::carve_with`]. It holds only the current resource while it waits
/// for continuation chunks, then passes each completed resource to the shared [`Writer`].
struct OnePass<'w, 'a> {
    writer: &'w mut Writer<'a>,
    queue: VecDeque<Input>,
    pending: Option<Pending>,
    finished: bool,
    error: Option<String>,
    /// Stream buffers go back to the carver once the resource has been written, so the producer
    /// reuses a small set of allocations instead of allocating one per stream.
    recycle: std::sync::mpsc::Sender<Vec<u8>>,
}

impl<'w, 'a> OnePass<'w, 'a> {
    fn new(writer: &'w mut Writer<'a>, recycle: std::sync::mpsc::Sender<Vec<u8>>) -> Self {
        Self {
            writer,
            queue: VecDeque::new(),
            pending: None,
            finished: false,
            error: None,
            recycle,
        }
    }

    fn push(&mut self, stream: Stream, bytes: Vec<u8>) {
        if self.writer.output.stopped || self.error.is_some() {
            let _ = self.recycle.send(bytes);
            return;
        }
        let bytes = if bytes.len() as u64 > MAX_RESOURCE {
            let _ = self.recycle.send(bytes);
            None
        } else {
            Some(bytes)
        };
        self.queue.push_back(Input { stream, bytes });
        self.drain();
    }

    fn finish(&mut self) {
        self.finished = true;
        self.drain();
    }

    fn discard_queued(&mut self) {
        if let Some(pending) = self.pending.take() {
            let _ = self.recycle.send(pending.bytes);
        }
        while let Some(input) = self.queue.pop_front() {
            if let Some(bytes) = input.bytes {
                let _ = self.recycle.send(bytes);
            }
        }
    }

    fn drain(&mut self) {
        loop {
            if self.writer.output.stopped || self.error.is_some() {
                self.discard_queued();
                break;
            }
            if self.pending.is_none() {
                let Some(input) = self.queue.pop_front() else {
                    break;
                };
                let mut pending = Pending::new(input);
                pending.stored = pending.stream.stored;
                pending.inflated = pending.stream.inflated;
                self.pending = Some(pending);
            }
            if self.try_extend() {
                continue;
            }
            if !self.can_finish() {
                break;
            }
            let Some(pending) = self.pending.take() else {
                break;
            };
            let outcome = self.writer.write_resource(
                &pending.stream,
                &pending.bytes,
                pending.stored,
                pending.inflated,
                pending.chunks,
            );
            let _ = self.recycle.send(pending.bytes);
            match outcome {
                Ok(true) => {}
                Ok(false) => {
                    self.discard_queued();
                    break;
                }
                Err(error) => {
                    self.error = Some(error);
                    self.discard_queued();
                    break;
                }
            }
        }
    }

    fn selected(&self, stream: &Stream) -> bool {
        match stream.kind {
            "mesh blob" => self.writer.options.kinds.mesh,
            "RBF0" => self.writer.options.kinds.rbf0,
            "PSIN" => self.writer.options.kinds.psi,
            "XML" => self.writer.options.kinds.xml,
            _ => false,
        }
    }

    /// Consumes the next queue entry when it is a continuation the current resource wants.
    fn try_extend(&mut self) -> bool {
        let Some(pending) = self.pending.as_ref() else {
            return false;
        };
        let (kind, length, missing, last) = (
            pending.stream.kind,
            pending.bytes.len() as u64,
            pending.missing,
            pending.last.clone(),
        );
        if length >= MAX_RESOURCE {
            return false;
        }
        let Some(next) = self.queue.front() else {
            return false;
        };
        if !carve::continues_after(&last, &next.stream) {
            return false;
        }
        let Some(next_bytes) = next.bytes.as_ref() else {
            return false;
        };
        let extend = if missing {
            kind == "XML" && self.writer.options.kinds.xml && !xml_start(next_bytes)
        } else if !self.selected(&pending.stream) {
            false
        } else {
            match kind {
                "mesh blob" => true,
                "RBF0" => decode::rbf0(&pending.bytes) == Err(decode::RbfError::Truncated),
                "PSIN" => !asset::psin(&pending.bytes)
                    .is_some_and(|psin| psin.is_complete(pending.bytes.len())),
                "XML" => pending.bytes.len() % (64 << 10) == 0 && !xml_start(next_bytes),
                _ => false,
            }
        };
        if !extend {
            return false;
        }
        let next = self.queue.pop_front().unwrap();
        let next_bytes = next.bytes.unwrap();
        let pending = self.pending.as_mut().unwrap();
        pending.bytes.extend_from_slice(&next_bytes);
        pending.chunks += 1;
        pending.stored += next.stream.stored;
        pending.inflated += next.stream.inflated;
        pending.last = next.stream;
        pending.missing = false;
        let _ = self.recycle.send(next_bytes);
        true
    }

    /// Whether the current resource can be written without waiting for another callback.
    fn can_finish(&self) -> bool {
        let Some(pending) = self.pending.as_ref() else {
            return true;
        };
        if pending.missing {
            if self.finished || pending.stream.kind != "XML" || !self.selected(&pending.stream) {
                return true;
            }
            let Some(next) = self.queue.front() else {
                return false;
            };
            // A blank head cannot be extended by a new document, by a stream that is not the
            // next continuation, or by a buffer the caller could not retain. Finalize it instead
            // of holding the rest of the archive behind a malformed resource.
            return !carve::continues_after(&pending.last, &next.stream)
                || next.bytes.is_none()
                || next.bytes.as_ref().is_some_and(|bytes| xml_start(bytes));
        }
        if pending.bytes.len() as u64 >= MAX_RESOURCE || self.finished {
            return true;
        }
        if self.queue.front().is_some() {
            return true;
        }
        if !self.selected(&pending.stream) {
            return true;
        }
        match pending.stream.kind {
            "mesh blob" => false,
            "RBF0" => decode::rbf0(&pending.bytes) != Err(decode::RbfError::Truncated),
            "PSIN" => asset::psin(&pending.bytes)
                .is_some_and(|psin| psin.is_complete(pending.bytes.len())),
            "XML" => pending.bytes.len() % (64 << 10) != 0,
            _ => true,
        }
    }
}

impl Drop for OnePass<'_, '_> {
    fn drop(&mut self) {
        self.discard_queued();
    }
}

/// Counts that are known as soon as the archive has been carved, before any output is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CarveSummary {
    pub streams: usize,
    pub inflated: u64,
    pub unread: u64,
}

/// Extract one RPF9 archive into `out`, preserving the existing extractor's output shape.
pub fn extract(
    archive: &Path,
    out: &Path,
    options: &ExtractOptions,
) -> Result<ExtractReport, String> {
    extract_one_pass(archive, out, options)
}

/// Like [`extract`], but calls `on_carved` after carving and before creating `out` or writing
/// any decoded file. Front ends use this to report the carve summary even if output setup fails.
pub fn extract_with_summary(
    archive: &Path,
    out: &Path,
    options: &ExtractOptions,
    mut on_carved: impl FnMut(CarveSummary),
) -> Result<ExtractReport, String> {
    let carved = match carve::carve_path(archive, options.limit) {
        Ok(Some(carved)) => carved,
        Ok(None) => return Err(format!("{}: not an RPF9 archive", archive.display())),
        Err(error) => return Err(format!("{}: {error}", archive.display())),
    };
    on_carved(CarveSummary {
        streams: carved.stream_count(),
        inflated: carved.inflated,
        unread: carved.unread,
    });
    if let Err(error) = std::fs::create_dir_all(out) {
        return Err(format!("{}: {error}", out.display()));
    }
    let mut reader = match BinaryReader::open(archive) {
        Ok(reader) => reader,
        Err(error) => return Err(format!("{}: {error}", archive.display())),
    };
    let mut writer = Writer::new(archive, out, options, WriteMode::Sync);
    let mut warnings = Vec::new();
    let streams = &carved.streams;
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
        if !writer.write_resource(stream, &bytes, stored, inflated, chunks)? {
            break;
        }
    }

    if let Err(error) = writer.output.finish() {
        return Err(format!("{}: {error}", archive.display()));
    }
    let manifest = out.join("manifest.tsv");
    if let Err(error) = std::fs::write(&manifest, &writer.output.manifest) {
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
        files: writer.output.files,
        bytes: writer.output.bytes,
        blank: writer.output.blank,
        named: writer.output.named,
        stopped: writer.output.stopped,
        by_kind: writer
            .output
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

/// Extract in one pass: consume the bytes the carving scanner already inflated instead of
/// reading and decompressing every stream a second time. The ordered [`OnePass`] consumer keeps
/// naming, joining, manifest order and `--max-bytes` behavior identical to the two-pass path.
fn extract_one_pass(
    archive: &Path,
    out: &Path,
    options: &ExtractOptions,
) -> Result<ExtractReport, String> {
    let mut writer = Writer::new(archive, out, options, WriteMode::Async);
    // The scanner and the ordered writer are independent; overlap them so carving the next
    // streams does not wait for the previous resource's decode and disk write. The bounded
    // channel keeps peak memory to a small window rather than the archive's inflated size.
    // Written buffers are returned to the carver so a small pool serves all 28k streams.
    let (sender, receiver) =
        std::sync::mpsc::sync_channel::<(Stream, Vec<u8>)>(ONE_PASS_STREAM_QUEUE);
    let (returned_sender, returned_receiver) = std::sync::mpsc::channel::<Vec<u8>>();
    let mut consumer = OnePass::new(&mut writer, returned_sender);
    let path = archive.to_path_buf();
    let limit = options.limit;
    let producer = std::thread::spawn(move || {
        carve::carve_path_with_recycle(
            &path,
            limit,
            |stream, bytes| {
                let _ = sender.send((stream, bytes));
            },
            || returned_receiver.try_recv().ok(),
        )
    });
    while let Ok((stream, bytes)) = receiver.recv() {
        consumer.push(stream, bytes);
    }
    let carved = match producer.join() {
        Ok(Ok(Some(carved))) => carved,
        Ok(Ok(None)) => return Err(format!("{}: not an RPF9 archive", archive.display())),
        Ok(Err(error)) => return Err(format!("{}: {error}", archive.display())),
        Err(_) => return Err(format!("{}: extraction worker panicked", archive.display())),
    };
    consumer.finish();
    if let Some(error) = consumer.error.take() {
        return Err(error);
    }
    drop(consumer);
    if let Err(error) = writer.output.finish() {
        return Err(format!("{}: {error}", archive.display()));
    }
    if let Err(error) = std::fs::create_dir_all(out) {
        return Err(format!("{}: {error}", out.display()));
    }
    let manifest = out.join("manifest.tsv");
    if let Err(error) = std::fs::write(&manifest, &writer.output.manifest) {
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
        files: writer.output.files,
        bytes: writer.output.bytes,
        blank: writer.output.blank,
        named: writer.output.named,
        stopped: writer.output.stopped,
        by_kind: writer
            .output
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
        warnings: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_writer_failure_is_reported_when_the_output_is_finished() {
        let root =
            std::env::temp_dir().join(format!("xbox-output-write-failure-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("meshes").join("blocked.obj")).unwrap();
        std::fs::write(root.join("meshes").join("blocked.obj").join("keep"), b"x").unwrap();
        let mut output = Output::new(root.clone(), 0, WriteMode::Async);
        output
            .write(
                "meshes",
                "blocked",
                "obj",
                "mesh",
                None,
                0,
                0,
                0,
                1,
                b"decoded".to_vec(),
            )
            .unwrap();
        assert!(output.finish().is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_writer_panic_is_reported_instead_of_looking_like_success() {
        let root =
            std::env::temp_dir().join(format!("xbox-output-write-panic-{}", std::process::id()));
        let mut output = Output::new(root.clone(), 0, WriteMode::Async);
        let (queued, _received) = std::sync::mpsc::sync_channel(1);
        output.writer = Some(OutputWriter {
            queued,
            handle: std::thread::spawn(|| panic!("forced writer panic")),
        });
        assert!(output.finish().is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn async_writer_is_created_on_the_first_file() {
        let root = std::env::temp_dir().join(format!("xbox-output-lazy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut output = Output::new(root.clone(), 0, WriteMode::Async);
        assert!(
            output.writer.is_none(),
            "constructing async output stays lazy"
        );
        output
            .write(
                "meshes",
                "lazy",
                "obj",
                "mesh",
                None,
                0,
                0,
                0,
                1,
                b"decoded".to_vec(),
            )
            .unwrap();
        assert!(output.writer.is_some(), "the first write starts the writer");
        output.finish().unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sync_writer_returns_a_file_error_without_starting_a_thread() {
        let root = std::env::temp_dir().join(format!("xbox-output-sync-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("meshes").join("blocked.obj")).unwrap();
        let mut output = Output::new(root.clone(), 0, WriteMode::Sync);
        assert!(output.writer.is_none());
        let error = output
            .write(
                "meshes",
                "blocked",
                "obj",
                "mesh",
                None,
                0,
                0,
                0,
                1,
                b"decoded".to_vec(),
            )
            .unwrap_err();
        assert!(error.to_string().contains("blocked.obj"), "{error}");
        assert!(output.writer.is_none(), "sync output never starts a writer");
        assert!(output.finish().is_ok());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sanitizes_and_collides_like_the_existing_extractor() {
        assert_eq!(sanitize("Hello World.X"), "hello_world_x");
        let mut output = Output::new(PathBuf::new(), 0, WriteMode::Sync);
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

    #[test]
    fn the_one_parser_reads_the_shared_option_grammar() {
        let parsed = parse_args(["archive.rpf", "--out", "out"], false).unwrap();
        assert_eq!(parsed.archive, PathBuf::from("archive.rpf"));
        assert_eq!(parsed.out, PathBuf::from("out"));
        assert_eq!(parsed.options.limit, 0);
        assert_eq!(parsed.options.max_bytes, 0);
        assert_eq!(parsed.options.kinds, Kinds::all());
        assert!(!parsed.json);

        let parsed = parse_args(
            [
                "archive.rpf",
                "--out",
                "out",
                "--limit",
                "2KiB",
                "--max-bytes",
                "0x10",
                "--only",
                "mesh,psin,raw",
            ],
            true,
        )
        .unwrap();
        assert_eq!(parsed.options.limit, 2048);
        assert_eq!(parsed.options.max_bytes, 16);
        assert!(parsed.options.kinds.mesh);
        assert!(parsed.options.kinds.psi);
        assert!(parsed.options.kinds.raw);
        assert!(!parsed.options.kinds.xml);

        let parsed = parse_args(["archive.rpf", "--out", "out", "--json"], true).unwrap();
        assert!(parsed.json);
    }

    #[test]
    fn the_parser_keeps_last_option_wins() {
        let parsed = parse_args(
            [
                "archive.rpf",
                "--out",
                "first",
                "--out",
                "second",
                "--limit",
                "1",
                "--limit",
                "2",
                "--only",
                "xml",
                "--only",
                "psi",
            ],
            false,
        )
        .unwrap();
        assert_eq!(parsed.out, PathBuf::from("second"));
        assert_eq!(parsed.options.limit, 2);
        assert!(parsed.options.kinds.psi);
        assert!(!parsed.options.kinds.xml);
    }

    #[test]
    fn the_parser_reports_help_in_argument_order() {
        assert_eq!(parse_args(["--help"], false), Err(ExtractArgsError::Help));
        assert_eq!(
            parse_args(["archive.rpf", "--out", "out", "--help"], false),
            Err(ExtractArgsError::Help)
        );
        assert_eq!(
            parse_args(["archive.rpf", "--out", "out", "-h"], false),
            Err(ExtractArgsError::Help)
        );
        // A help flag used as an option value is consumed, not treated as a request for help.
        assert_eq!(
            parse_args(["--out", "--help"], false),
            Err(ExtractArgsError::MissingArchive)
        );
    }

    #[test]
    fn the_parser_rejects_bad_options_and_kinds() {
        assert_eq!(
            parse_args(["archive.rpf", "--out", "out", "--only", "wat"], false),
            Err(ExtractArgsError::UnknownKind("wat".to_string()))
        );
        assert_eq!(
            parse_args(["archive.rpf", "--out", "out", "--limit"], false),
            Err(ExtractArgsError::MissingValue("--limit"))
        );
        assert_eq!(
            parse_args(["archive.rpf", "--out", "out", "--max-bytes"], false),
            Err(ExtractArgsError::MissingValue("--max-bytes"))
        );
        assert_eq!(
            parse_args(["archive.rpf", "--out", "out", "--only"], false),
            Err(ExtractArgsError::MissingValue("--only"))
        );
        assert_eq!(
            parse_args(["archive.rpf", "--out", "out", "--max-bytes", "wat"], false),
            Err(ExtractArgsError::InvalidValue("--max-bytes"))
        );
        assert_eq!(
            parse_args(["archive.rpf"], false),
            Err(ExtractArgsError::MissingOut)
        );
        assert_eq!(
            parse_args(["--out", "out"], false),
            Err(ExtractArgsError::MissingArchive)
        );
        assert_eq!(
            parse_args(["archive.rpf", "--out"], false),
            Err(ExtractArgsError::MissingValue("--out"))
        );
        assert_eq!(
            parse_args(["archive.rpf", "--out", "out", "--limit", "wat"], false),
            Err(ExtractArgsError::InvalidValue("--limit"))
        );
        assert_eq!(
            parse_args(["archive.rpf", "other.rpf", "--out", "out"], false),
            Err(ExtractArgsError::UnexpectedArgument(
                "other.rpf".to_string()
            ))
        );
        assert_eq!(
            parse_args(["archive.rpf", "--out", "out", "--nope"], false),
            Err(ExtractArgsError::UnknownOption("--nope".to_string()))
        );
        assert_eq!(
            parse_args(["archive.rpf", "--out", "out", "--json"], false),
            Err(ExtractArgsError::UnknownOption("--json".to_string()))
        );
    }
}
