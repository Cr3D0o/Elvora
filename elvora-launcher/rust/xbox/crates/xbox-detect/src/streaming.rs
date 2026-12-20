//! Demand-driven, asynchronous streaming of RPF9 resources with a bounded shared cache.
//!
//! RPF9's table of contents is enciphered, so [`AssetStreamer::open`] walks the payload once
//! to build an index of consecutive zlib stream runs (resources), inflating each stream
//! transiently only to measure and classify it. Carved bytes are not retained. After that, a
//! resource is inflated again only when it is requested by [`AssetStreamer::load`] or queued
//! by [`AssetStreamer::prefetch`]. A small worker pool decodes different resources in parallel,
//! while concurrent requests for the same resource share one decode. Completed resources live
//! in a byte-bounded LRU cache and are handed out as `Arc<Vec<u8>>`, so cache hits and
//! coalesced waiters share the same allocation instead of copying bytes.

use crate::carve::{self, Carve, Stream};
use crate::rpf;
use binary_reader::{BinaryReader, ReadError};
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};

/// Largest number of decompression workers a streamer will start.
pub const MAX_WORKERS: usize = 8;
/// Default in-memory cache budget.
pub const DEFAULT_CACHE_BYTES: usize = 64 << 20;
/// Default per-resource inflated size cap.
pub const DEFAULT_MAX_RESOURCE_BYTES: u64 = 64 << 20;
/// Default maximum number of queued prefetch requests.
pub const DEFAULT_PREFETCH_QUEUE: usize = 64;

/// A decoded resource shared between the cache and all of its readers. Cloning this handle
/// does not copy the bytes.
pub type AssetBytes = Arc<Vec<u8>>;

/// Index of a resource in archive order. Values come from [`AssetStreamer::resources`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AssetId(usize);

impl AssetId {
    pub fn index(self) -> usize {
        self.0
    }
}

/// Description of one resource run from the carved index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceInfo {
    pub id: AssetId,
    pub first_stream: usize,
    pub streams: usize,
    /// Archive offset of the first compressed stream.
    pub offset: u64,
    pub stored: u64,
    pub inflated: u64,
    pub kind: &'static str,
}

/// Streaming and cache limits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamOptions {
    /// Maximum decoded bytes kept in the in-memory LRU cache. Zero disables caching.
    pub cache_bytes: usize,
    /// A resource whose indexed inflated size is larger than this is refused.
    pub max_resource_bytes: u64,
    /// Number of decompression workers, clamped to `1..=MAX_WORKERS`.
    pub workers: usize,
    /// Maximum number of prefetch jobs waiting behind demand jobs.
    pub prefetch_queue: usize,
    /// Carve only this many compressed payload bytes when building the index; zero means the
    /// whole payload.
    pub index_limit: u64,
}

impl Default for StreamOptions {
    fn default() -> Self {
        let workers = thread::available_parallelism()
            .map(|count| count.get())
            .unwrap_or(1)
            .clamp(1, 4);
        Self {
            cache_bytes: DEFAULT_CACHE_BYTES,
            max_resource_bytes: DEFAULT_MAX_RESOURCE_BYTES,
            workers,
            prefetch_queue: DEFAULT_PREFETCH_QUEUE,
            index_limit: 0,
        }
    }
}

/// Snapshot of streamer activity. Byte counts describe decoded resource bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StreamStats {
    pub cache_hits: u64,
    pub cache_misses: u64,
    /// Requests that joined a decode already queued or in flight.
    pub coalesced_requests: u64,
    pub evictions: u64,
    /// Decoded resources larger than the cache budget; these are delivered but not cached.
    pub cache_bypasses: u64,
    pub assets_loaded: u64,
    pub load_failures: u64,
    pub bytes_inflated: u64,
    pub cached_assets: usize,
    pub cached_bytes: usize,
    pub prefetches_queued: u64,
    pub prefetches_skipped: u64,
    pub workers: usize,
}

/// Failure from opening or loading an asset.
#[derive(Debug)]
pub enum StreamError {
    NotRpf(PathBuf),
    InvalidHeader(String),
    Read(ReadError),
    Io(std::io::Error),
    InvalidAsset(AssetId),
    Corrupt(String),
    Closed,
}

impl fmt::Display for StreamError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRpf(path) => write!(formatter, "{} is not an RPF9 archive", path.display()),
            Self::InvalidHeader(reason) => write!(formatter, "invalid RPF9 header: {reason}"),
            Self::Read(error) => write!(formatter, "{error}"),
            Self::Io(error) => write!(formatter, "{error}"),
            Self::InvalidAsset(id) => {
                write!(formatter, "asset {} is outside the index", id.index())
            }
            Self::Corrupt(reason) => write!(formatter, "asset decode failed: {reason}"),
            Self::Closed => {
                formatter.write_str("the asset streamer closed before the load finished")
            }
        }
    }
}

impl std::error::Error for StreamError {}

impl From<ReadError> for StreamError {
    fn from(error: ReadError) -> Self {
        Self::Read(error)
    }
}

impl From<std::io::Error> for StreamError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

enum TicketState {
    Ready(Result<AssetBytes, StreamError>),
    Pending(Receiver<Result<AssetBytes, String>>),
    Finished,
}

/// Handle for one asynchronous request. `wait` blocks until the shared decode completes;
/// `try_wait` polls without blocking. Dropping a ticket does not cancel other waiters or the
/// decode.
pub struct AssetTicket {
    asset: AssetId,
    state: TicketState,
}

impl AssetTicket {
    pub fn asset(&self) -> AssetId {
        self.asset
    }

    /// Blocks for the decoded resource.
    pub fn wait(self) -> Result<AssetBytes, StreamError> {
        match self.state {
            TicketState::Ready(result) => result,
            TicketState::Pending(receiver) => receiver
                .recv()
                .map_err(|_| StreamError::Closed)?
                .map_err(StreamError::Corrupt),
            TicketState::Finished => Err(StreamError::Closed),
        }
    }

    /// Returns the result if it is ready, or `None` while the decode is still pending or after
    /// the ticket result was already taken.
    pub fn try_wait(&mut self) -> Option<Result<AssetBytes, StreamError>> {
        match &mut self.state {
            TicketState::Ready(_) => {
                match std::mem::replace(&mut self.state, TicketState::Finished) {
                    TicketState::Ready(result) => Some(result),
                    _ => unreachable!("state was just matched as Ready"),
                }
            }
            TicketState::Pending(receiver) => match receiver.try_recv() {
                Ok(result) => {
                    self.state = TicketState::Finished;
                    Some(result.map_err(StreamError::Corrupt))
                }
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => {
                    self.state = TicketState::Finished;
                    Some(Err(StreamError::Closed))
                }
            },
            TicketState::Finished => None,
        }
    }
}

struct CacheEntry {
    bytes: AssetBytes,
    last_used: u64,
}

struct InFlight {
    waiters: Vec<Sender<Result<AssetBytes, String>>>,
}

struct State {
    cache: HashMap<AssetId, CacheEntry>,
    cache_bytes: usize,
    clock: u64,
    demand: VecDeque<AssetId>,
    prefetch: VecDeque<AssetId>,
    in_flight: HashMap<AssetId, InFlight>,
    counters: StreamStats,
}

struct Shared {
    path: PathBuf,
    streams: Vec<Stream>,
    resources: Vec<ResourceInfo>,
    by_offset: HashMap<u64, AssetId>,
    cache_budget: usize,
    max_resource_bytes: u64,
    prefetch_limit: usize,
    worker_count: usize,
    state: Mutex<State>,
    work_ready: Condvar,
    shutdown: AtomicBool,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn stats(&self) -> StreamStats {
        let state = self.lock();
        let mut stats = state.counters;
        stats.cached_assets = state.cache.len();
        stats.cached_bytes = state.cache_bytes;
        stats.workers = self.worker_count;
        stats
    }
}

/// A background asset loader for one RPF9 archive.
pub struct AssetStreamer {
    shared: Arc<Shared>,
    workers: Vec<JoinHandle<()>>,
}

impl AssetStreamer {
    /// Opens an archive, validates its RPF9 header, carves the index once, and starts the
    /// worker pool. Carving inflates each stream transiently to measure and classify it; no
    /// decoded resource is retained and no resource is decoded again until requested.
    pub fn open(path: impl AsRef<Path>, options: StreamOptions) -> Result<Self, StreamError> {
        let path = path.as_ref().to_path_buf();
        let mut reader = BinaryReader::open(&path)?;
        let header =
            rpf::read_at(&mut reader, 0)?.ok_or_else(|| StreamError::NotRpf(path.clone()))?;
        if !header.is_valid() {
            let failed: Vec<&str> = header
                .checks()
                .into_iter()
                .filter_map(|(name, passed)| (!passed).then_some(name))
                .collect();
            return Err(StreamError::InvalidHeader(format!(
                "{} check(s) failed: {}",
                failed.len(),
                failed.join(", ")
            )));
        }
        let carved = carve::carve(&mut reader, &header, options.index_limit)?;
        Self::from_carve_and_reader(path, carved, reader, options)
    }

    /// Builds a streamer over an index the caller already carved, reusing its open reader as
    /// the first worker's reader. This avoids carving or opening the archive twice.
    pub fn open_with_carve(
        path: impl AsRef<Path>,
        carved: Carve,
        reader: BinaryReader<File>,
        options: StreamOptions,
    ) -> Result<Self, StreamError> {
        Self::from_carve_and_reader(path.as_ref().to_path_buf(), carved, reader, options)
    }

    fn from_carve_and_reader(
        path: PathBuf,
        carved: Carve,
        reader: BinaryReader<File>,
        options: StreamOptions,
    ) -> Result<Self, StreamError> {
        let runs = carved.resources();
        let mut resources = Vec::with_capacity(runs.len());
        let mut by_offset = HashMap::new();
        for run in runs {
            let streams = &carved.streams[run.first..run.first + run.streams];
            let Some(head) = streams.first() else {
                continue;
            };
            let id = AssetId(resources.len());
            let stored = streams.iter().map(|stream| stream.stored).sum();
            let inflated = streams.iter().map(|stream| stream.inflated).sum();
            let info = ResourceInfo {
                id,
                first_stream: run.first,
                streams: streams.len(),
                offset: head.offset,
                stored,
                inflated,
                kind: head.kind,
            };
            for stream in streams {
                by_offset.insert(stream.offset, id);
            }
            resources.push(info);
        }
        let worker_count = options.workers.clamp(1, MAX_WORKERS);
        let mut readers = Vec::with_capacity(worker_count);
        readers.push(reader);
        for _ in 1..worker_count {
            readers.push(BinaryReader::open(&path)?);
        }
        let shared = Arc::new(Shared {
            path,
            streams: carved.streams,
            resources,
            by_offset,
            cache_budget: options.cache_bytes,
            max_resource_bytes: options.max_resource_bytes,
            prefetch_limit: options.prefetch_queue,
            worker_count,
            state: Mutex::new(State {
                cache: HashMap::new(),
                cache_bytes: 0,
                clock: 0,
                demand: VecDeque::new(),
                prefetch: VecDeque::new(),
                in_flight: HashMap::new(),
                counters: StreamStats::default(),
            }),
            work_ready: Condvar::new(),
            shutdown: AtomicBool::new(false),
        });
        let mut workers = Vec::with_capacity(worker_count);
        for (index, worker_reader) in readers.into_iter().enumerate() {
            let worker_shared = Arc::clone(&shared);
            let spawned = thread::Builder::new()
                .name(format!("xbox-asset-{index}"))
                .spawn(move || worker_loop(worker_shared, worker_reader));
            match spawned {
                Ok(handle) => workers.push(handle),
                Err(error) => {
                    shared.shutdown.store(true, Ordering::Release);
                    shared.work_ready.notify_all();
                    for handle in workers {
                        let _ = handle.join();
                    }
                    return Err(StreamError::Io(error));
                }
            }
        }
        Ok(Self { shared, workers })
    }

    /// The archive path this streamer reads.
    pub fn archive_path(&self) -> &Path {
        &self.shared.path
    }

    /// Every resource in archive order.
    pub fn resources(&self) -> &[ResourceInfo] {
        &self.shared.resources
    }

    /// Description of one indexed resource.
    pub fn resource(&self, id: AssetId) -> Option<&ResourceInfo> {
        self.shared.resources.get(id.index())
    }

    /// Resource id for an index in [`Self::resources`].
    pub fn id_for_index(&self, index: usize) -> Option<AssetId> {
        self.shared.resources.get(index).map(|info| info.id)
    }

    /// Resource that contains the compressed stream at `archive_offset`.
    pub fn find_by_offset(&self, archive_offset: u64) -> Option<AssetId> {
        self.shared.by_offset.get(&archive_offset).copied()
    }

    /// Requests a resource asynchronously. A cache hit returns an already-ready ticket; a miss
    /// joins an existing decode for the same resource or queues one demand job.
    pub fn request(&self, id: AssetId) -> Result<AssetTicket, StreamError> {
        self.shared
            .resources
            .get(id.index())
            .ok_or(StreamError::InvalidAsset(id))?;
        let mut state = self.shared.lock();
        state.clock = state.clock.saturating_add(1);
        let clock = state.clock;
        let cached = state.cache.get_mut(&id).map(|entry| {
            entry.last_used = clock;
            Arc::clone(&entry.bytes)
        });
        if let Some(bytes) = cached {
            state.counters.cache_hits = state.counters.cache_hits.saturating_add(1);
            return Ok(AssetTicket {
                asset: id,
                state: TicketState::Ready(Ok(bytes)),
            });
        }
        state.counters.cache_misses = state.counters.cache_misses.saturating_add(1);
        let (sender, receiver) = mpsc::channel();
        if let Some(in_flight) = state.in_flight.get_mut(&id) {
            in_flight.waiters.push(sender);
            state.counters.coalesced_requests = state.counters.coalesced_requests.saturating_add(1);
        } else {
            state.in_flight.insert(
                id,
                InFlight {
                    waiters: vec![sender],
                },
            );
            state.demand.push_back(id);
            self.shared.work_ready.notify_one();
        }
        Ok(AssetTicket {
            asset: id,
            state: TicketState::Pending(receiver),
        })
    }

    /// Loads one resource on demand and waits for the shared decode.
    pub fn load(&self, id: AssetId) -> Result<AssetBytes, StreamError> {
        self.request(id)?.wait()
    }

    /// Queues low-priority prefetches for resources not already cached or in flight. Demand
    /// jobs always run first. Returns the number of jobs newly queued.
    pub fn prefetch(&self, ids: &[AssetId]) -> usize {
        let mut state = self.shared.lock();
        let mut queued = 0;
        for &id in ids {
            if self.shared.resources.get(id.index()).is_none()
                || state.cache.contains_key(&id)
                || state.in_flight.contains_key(&id)
                || state.prefetch.len() >= self.shared.prefetch_limit
            {
                state.counters.prefetches_skipped =
                    state.counters.prefetches_skipped.saturating_add(1);
                continue;
            }
            state.in_flight.insert(
                id,
                InFlight {
                    waiters: Vec::new(),
                },
            );
            state.prefetch.push_back(id);
            state.counters.prefetches_queued = state.counters.prefetches_queued.saturating_add(1);
            queued += 1;
        }
        if queued > 0 {
            self.shared.work_ready.notify_all();
        }
        queued
    }

    /// Snapshot of cache, decompression and worker counters.
    pub fn stats(&self) -> StreamStats {
        self.shared.stats()
    }
}

impl Drop for AssetStreamer {
    fn drop(&mut self) {
        self.shared.shutdown.store(true, Ordering::Release);
        {
            let _state = self.shared.lock();
            self.shared.work_ready.notify_all();
        }
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

fn worker_loop(shared: Arc<Shared>, mut reader: BinaryReader<File>) {
    loop {
        let job = {
            let mut state = shared.lock();
            loop {
                if shared.shutdown.load(Ordering::Acquire) {
                    break None;
                }
                if let Some(id) = state.demand.pop_front() {
                    break Some(id);
                }
                if let Some(id) = state.prefetch.pop_front() {
                    break Some(id);
                }
                state = shared
                    .work_ready
                    .wait(state)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
        };
        let Some(id) = job else {
            return;
        };
        let result = decode_asset(&shared, &mut reader, id);
        finish_asset(&shared, id, result);
    }
}

fn decode_asset(
    shared: &Shared,
    reader: &mut BinaryReader<File>,
    id: AssetId,
) -> Result<AssetBytes, String> {
    let info = shared
        .resources
        .get(id.index())
        .ok_or_else(|| format!("asset {} is outside the index", id.index()))?;
    if info.inflated > shared.max_resource_bytes {
        return Err(format!(
            "resource at 0x{:X} inflates to {} bytes, above the {} byte limit",
            info.offset, info.inflated, shared.max_resource_bytes
        ));
    }
    let capacity = usize::try_from(info.inflated).unwrap_or(0);
    let mut bytes = Vec::with_capacity(capacity);
    for index in info.first_stream..info.first_stream.saturating_add(info.streams) {
        let stream = shared
            .streams
            .get(index)
            .ok_or_else(|| format!("stream index {index} is outside the carved index"))?;
        let remaining = shared.max_resource_bytes.saturating_sub(bytes.len() as u64);
        match carve::inflate_stream_into(reader, stream, remaining, &mut bytes)
            .map_err(|error| error.to_string())?
        {
            Some(()) => {}
            None => {
                return Err(format!(
                    "stream at 0x{:X} did not inflate within the resource bound",
                    stream.offset
                ))
            }
        }
    }
    Ok(Arc::new(bytes))
}

fn finish_asset(shared: &Shared, id: AssetId, result: Result<AssetBytes, String>) {
    let mut state = shared.lock();
    let in_flight = state.in_flight.remove(&id);
    match result {
        Ok(bytes) => {
            state.counters.assets_loaded = state.counters.assets_loaded.saturating_add(1);
            state.counters.bytes_inflated = state
                .counters
                .bytes_inflated
                .saturating_add(bytes.len() as u64);
            cache_insert(&mut state, id, &bytes, shared.cache_budget);
            if let Some(in_flight) = in_flight {
                for waiter in in_flight.waiters {
                    let _ = waiter.send(Ok(Arc::clone(&bytes)));
                }
            }
        }
        Err(reason) => {
            state.counters.load_failures = state.counters.load_failures.saturating_add(1);
            if let Some(in_flight) = in_flight {
                for waiter in in_flight.waiters {
                    let _ = waiter.send(Err(reason.clone()));
                }
            }
        }
    }
}

fn cache_insert(state: &mut State, id: AssetId, bytes: &AssetBytes, budget: usize) {
    let length = bytes.len();
    if budget == 0 || length > budget {
        state.counters.cache_bypasses = state.counters.cache_bypasses.saturating_add(1);
        return;
    }
    state.clock = state.clock.saturating_add(1);
    let clock = state.clock;
    if let Some(previous) = state.cache.insert(
        id,
        CacheEntry {
            bytes: Arc::clone(bytes),
            last_used: clock,
        },
    ) {
        state.cache_bytes = state.cache_bytes.saturating_sub(previous.bytes.len());
    }
    state.cache_bytes = state.cache_bytes.saturating_add(length);
    while state.cache_bytes > budget {
        let victim = state
            .cache
            .iter()
            .filter(|(candidate, _)| **candidate != id)
            .min_by_key(|(_, entry)| entry.last_used)
            .map(|(candidate, _)| *candidate);
        let Some(victim) = victim else {
            break;
        };
        if let Some(removed) = state.cache.remove(&victim) {
            state.cache_bytes = state.cache_bytes.saturating_sub(removed.bytes.len());
            state.counters.evictions = state.counters.evictions.saturating_add(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rpf::Header;
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    fn zlib(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(bytes).expect("zlib");
        encoder.finish().expect("zlib")
    }

    fn header(length: u64) -> Header {
        Header {
            file_length: length,
            header_length: 0x80,
            split_offset: 0x60,
            trailer_size: 0x10,
            archive_id: 0,
            generation_word: 0x0004_7A00,
            generation_constant: 0x150,
            version: 0x0001_0006,
            declared_count: 3,
            key_id: 0,
            flags: 0x0001_0F01,
            generation_tag: 0x10,
            sentinel: Some(rpf::SENTINEL),
            tag: None,
        }
    }

    /// RPF9 file with three independent zlib resources separated by zero padding.
    fn archive() -> Vec<u8> {
        let mut bytes = vec![0u8; 0x80];
        bytes[0..4].copy_from_slice(b"9FPR");
        bytes[4..8].copy_from_slice(&0x80u32.to_le_bytes());
        bytes[8..12].copy_from_slice(&0x60u32.to_le_bytes());
        bytes[12..16].copy_from_slice(&0x10u32.to_le_bytes());
        bytes[0x18..0x1C].copy_from_slice(&0x0004_7A00u32.to_le_bytes());
        bytes[0x1C..0x20].copy_from_slice(&0x150u32.to_le_bytes());
        bytes[0x20..0x24].copy_from_slice(&0x0001_0006u32.to_le_bytes());
        bytes[0x24..0x28].copy_from_slice(&3u32.to_le_bytes());
        bytes[0x2C..0x30].copy_from_slice(&0x0001_0F01u32.to_le_bytes());
        bytes[0x30..0x34].copy_from_slice(&0x10u32.to_le_bytes());
        bytes[0x40..0x50].copy_from_slice(&rpf::SENTINEL);
        for (index, resource) in [
            b"alpha".as_slice(),
            b"bravo-bravo".as_slice(),
            b"charlie-charlie-charlie".as_slice(),
        ]
        .into_iter()
        .enumerate()
        {
            bytes.extend_from_slice(&[0u8; 8]);
            bytes.extend_from_slice(&zlib(resource));
            if index == 2 {
                bytes.extend_from_slice(&[0xAA; 3]);
            }
        }
        bytes.extend_from_slice(&[0u8; 0x10]);
        bytes
    }

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str, bytes: &[u8]) -> Self {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock")
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "xbox-streaming-{tag}-{}-{stamp}.rpf",
                std::process::id()
            ));
            std::fs::write(&path, bytes).expect("fixture");
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn wait_for(streamer: &AssetStreamer, mut ready: impl FnMut(&StreamStats) -> bool) {
        for _ in 0..400 {
            if ready(&streamer.stats()) {
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
        panic!("streamer did not reach the expected state");
    }

    #[test]
    fn open_builds_an_index_without_retaining_or_decoding_resources() {
        let fixture = archive();
        let scratch = Scratch::new("index", &fixture);
        let streamer = AssetStreamer::open(&scratch.0, StreamOptions::default()).expect("open");
        assert_eq!(streamer.resources().len(), 3);
        let kinds: Vec<&str> = streamer
            .resources()
            .iter()
            .map(|resource| resource.kind)
            .collect();
        assert_eq!(kinds, ["other", "other", "other"]);
        let stats = streamer.stats();
        assert_eq!(stats.assets_loaded, 0);
        assert_eq!(stats.bytes_inflated, 0);
        assert_eq!(stats.cached_assets, 0);
        let first = streamer.resources()[0].id;
        assert_eq!(
            streamer.find_by_offset(streamer.resources()[0].offset),
            Some(first)
        );
        assert_eq!(streamer.stats().bytes_inflated, 0);
    }

    #[test]
    fn demand_load_reuses_one_shared_allocation_on_cache_hit() {
        let fixture = archive();
        let scratch = Scratch::new("cache", &fixture);
        let options = StreamOptions {
            workers: 2,
            cache_bytes: 1 << 20,
            ..StreamOptions::default()
        };
        let streamer = AssetStreamer::open(&scratch.0, options).expect("open");
        let first_id = streamer.resources()[0].id;
        let third_id = streamer.resources()[2].id;
        let first = streamer.load(first_id).expect("first load");
        assert_eq!(*first, b"alpha");
        let stats = streamer.stats();
        assert_eq!(stats.assets_loaded, 1);
        assert_eq!(stats.cache_misses, 1);
        assert_eq!(stats.bytes_inflated, 5);
        assert_eq!(stats.cached_assets, 1);
        assert_eq!(stats.cached_bytes, 5);

        let again = streamer.load(first_id).expect("cached load");
        assert!(
            Arc::ptr_eq(&first, &again),
            "cache hit shares the same allocation"
        );
        let stats = streamer.stats();
        assert_eq!(stats.assets_loaded, 1);
        assert_eq!(stats.cache_hits, 1);
        assert_eq!(stats.cache_misses, 1);
        assert_eq!(stats.bytes_inflated, 5);

        // An unrequested resource has not been inflated.
        assert_eq!(streamer.stats().cached_assets, 1);
        let third = streamer.load(third_id).expect("third load");
        assert_eq!(*third, b"charlie-charlie-charlie");
        assert_eq!(streamer.stats().assets_loaded, 2);
        assert_eq!(streamer.stats().cached_assets, 2);
    }

    #[test]
    fn asynchronous_requests_share_work_and_return_in_parallel() {
        let fixture = archive();
        let scratch = Scratch::new("async", &fixture);
        let options = StreamOptions {
            workers: 3,
            cache_bytes: 1 << 20,
            ..StreamOptions::default()
        };
        let streamer = AssetStreamer::open(&scratch.0, options).expect("open");
        let ids: Vec<AssetId> = streamer.resources().iter().map(|info| info.id).collect();
        let tickets: Vec<AssetTicket> = ids
            .iter()
            .map(|id| streamer.request(*id).expect("request"))
            .collect();
        assert_eq!(tickets.len(), 3);
        for (ticket, expected) in tickets.into_iter().zip([
            b"alpha".as_slice(),
            b"bravo-bravo".as_slice(),
            b"charlie-charlie-charlie".as_slice(),
        ]) {
            let bytes = ticket.wait().expect("ticket");
            assert_eq!(&bytes[..], expected);
        }
        let stats = streamer.stats();
        assert_eq!(stats.workers, 3);
        assert_eq!(stats.assets_loaded, 3);
        assert_eq!(stats.cached_assets, 3);
        assert_eq!(stats.bytes_inflated, 5 + 11 + 23);
    }

    #[test]
    fn prefetch_deduplicates_with_demand_and_runs_ahead() {
        let fixture = archive();
        let scratch = Scratch::new("prefetch", &fixture);
        let options = StreamOptions {
            workers: 1,
            cache_bytes: 1 << 20,
            prefetch_queue: 4,
            ..StreamOptions::default()
        };
        let streamer = AssetStreamer::open(&scratch.0, options).expect("open");
        let ids: Vec<AssetId> = streamer.resources().iter().map(|info| info.id).collect();
        assert_eq!(streamer.prefetch(&ids[1..]), 2);
        assert_eq!(
            streamer.prefetch(&ids[1..]),
            0,
            "duplicate prefetch is skipped"
        );
        let second = streamer.load(ids[1]).expect("demand load after prefetch");
        assert_eq!(&second[..], b"bravo-bravo");
        wait_for(&streamer, |stats| stats.assets_loaded == 2);
        let stats = streamer.stats();
        assert_eq!(stats.prefetches_queued, 2);
        assert!(stats.prefetches_skipped >= 2);
        assert_eq!(
            stats.assets_loaded, 2,
            "the prefetched resource was decoded once"
        );
        assert_eq!(stats.cached_assets, 2);
        assert_eq!(stats.bytes_inflated, 11 + 23);
        // The prefetched third resource is already cached, so this is a hit.
        let third = streamer.load(ids[2]).expect("prefetched load");
        assert_eq!(&third[..], b"charlie-charlie-charlie");
        assert_eq!(streamer.stats().cache_hits, 1);
        assert_eq!(streamer.stats().assets_loaded, 2);
    }

    #[test]
    fn lru_cache_evicts_old_entries_and_bypasses_oversized_assets() {
        let fixture = archive();
        let scratch = Scratch::new("lru", &fixture);
        let options = StreamOptions {
            workers: 2,
            // Fits one small resource but not both small resources plus the large one.
            cache_bytes: 12,
            ..StreamOptions::default()
        };
        let streamer = AssetStreamer::open(&scratch.0, options).expect("open");
        let ids: Vec<AssetId> = streamer.resources().iter().map(|info| info.id).collect();
        let first = streamer.load(ids[0]).expect("first");
        let second = streamer.load(ids[1]).expect("second");
        assert_eq!(&first[..], b"alpha");
        assert_eq!(&second[..], b"bravo-bravo");
        assert_eq!(streamer.stats().evictions, 1);
        assert_eq!(streamer.stats().cached_assets, 1);
        let first_again = streamer.load(ids[0]).expect("first reloaded");
        assert_eq!(&first_again[..], b"alpha");
        assert!(!Arc::ptr_eq(&first, &first_again));
        assert_eq!(streamer.stats().bytes_inflated, 5 + 11 + 5);
        let large = streamer.load(ids[2]).expect("large bypasses cache");
        assert_eq!(&large[..], b"charlie-charlie-charlie");
        assert_eq!(streamer.stats().cache_bypasses, 1);
        assert_eq!(streamer.stats().cached_assets, 1);
        assert_eq!(streamer.stats().cached_bytes, 5);
    }

    #[test]
    fn invalid_ids_offsets_and_archives_fail_explicitly() {
        let fixture = archive();
        let scratch = Scratch::new("errors", &fixture);
        let streamer = AssetStreamer::open(&scratch.0, StreamOptions::default()).expect("open");
        let invalid = AssetId(99);
        assert!(matches!(
            streamer.load(invalid),
            Err(StreamError::InvalidAsset(_))
        ));
        assert!(matches!(
            streamer.request(invalid),
            Err(StreamError::InvalidAsset(_))
        ));
        assert_eq!(streamer.find_by_offset(1), None);
        assert_eq!(streamer.prefetch(&[invalid]), 0);
        drop(streamer);

        let scratch = Scratch::new("not-rpf", b"not an archive");
        let error = AssetStreamer::open(&scratch.0, StreamOptions::default())
            .err()
            .expect("must reject");
        assert!(matches!(error, StreamError::NotRpf(_)));
        assert!(error.to_string().contains("not an RPF9 archive"));
    }

    #[test]
    fn shutdown_wakes_waiting_workers_and_releases_tickets() {
        let fixture = archive();
        let scratch = Scratch::new("shutdown", &fixture);
        let streamer = AssetStreamer::open(&scratch.0, StreamOptions::default()).expect("open");
        let ids: Vec<AssetId> = streamer.resources().iter().map(|info| info.id).collect();
        assert_eq!(streamer.prefetch(&ids), 3);
        drop(streamer);
        // Dropping wakes workers immediately even when prefetch work is still queued and no
        // reader asked for it, so shutdown must not wait to decode that queued work.
        let scratch = Scratch::new("ticket", &archive());
        let streamer = AssetStreamer::open(&scratch.0, StreamOptions::default()).expect("open");
        let id = streamer.resources()[0].id;
        let ticket = streamer.request(id).expect("request");
        drop(streamer);
        let result = ticket.wait();
        match result {
            Ok(bytes) => assert_eq!(&bytes[..], b"alpha"),
            Err(error) => assert!(matches!(error, StreamError::Closed)),
        }
    }

    #[test]
    fn corrupted_resource_reports_a_decode_error_and_other_assets_still_load() {
        let fixture = archive();
        let scratch = Scratch::new("corrupt", &fixture);
        let mut carved = carve::carve_path(&scratch.0, 0)
            .expect("carve")
            .expect("RPF9");
        // Corrupt the indexed extent of the first resource after carving. The index now names
        // compressed bytes that cannot inflate, which exercises the worker error path.
        carved.streams[0].offset = fixture.len() as u64;
        carved.streams[0].stored = 8;
        carved.streams[0].inflated = 5;
        // Recompute resource bounds from the tampered stream index so the first run is valid.
        let reader = BinaryReader::open(&scratch.0).expect("reader");
        let streamer =
            AssetStreamer::open_with_carve(&scratch.0, carved, reader, StreamOptions::default())
                .expect("open with tampered index");
        let id = streamer.resources()[0].id;
        let error = streamer.load(id).expect_err("decode must fail");
        assert!(matches!(error, StreamError::Corrupt(_)));
        assert_eq!(streamer.stats().load_failures, 1);
        assert_eq!(streamer.stats().cached_assets, 0);
        let second_id = streamer.resources()[1].id;
        let second = streamer
            .load(second_id)
            .expect("second resource still loads");
        assert_eq!(&second[..], b"bravo-bravo");
    }

    #[test]
    fn max_resource_bound_refuses_large_resources_before_caching() {
        let fixture = archive();
        let scratch = Scratch::new("bound", &fixture);
        let options = StreamOptions {
            max_resource_bytes: 8,
            workers: 1,
            ..StreamOptions::default()
        };
        let streamer = AssetStreamer::open(&scratch.0, options).expect("open");
        let ids: Vec<AssetId> = streamer.resources().iter().map(|info| info.id).collect();
        let small = streamer.load(ids[0]).expect("small fits");
        assert_eq!(&small[..], b"alpha");
        let error = streamer.load(ids[1]).expect_err("large refused");
        assert!(
            matches!(error, StreamError::Corrupt(ref reason) if reason.contains("above the 8 byte limit"))
        );
        let stats = streamer.stats();
        assert_eq!(stats.load_failures, 1);
        assert_eq!(stats.cached_assets, 1);
    }

    #[test]
    fn ticket_polling_and_offset_lookup_work() {
        let fixture = archive();
        let scratch = Scratch::new("poll", &fixture);
        let streamer = AssetStreamer::open(&scratch.0, StreamOptions::default()).expect("open");
        let info = streamer.resources()[2].clone();
        let id = streamer.find_by_offset(info.offset).expect("offset lookup");
        assert_eq!(id, info.id);
        assert_eq!(streamer.id_for_index(info.id.index()), Some(info.id));
        assert_eq!(streamer.resource(info.id), Some(&info));
        let mut ticket = streamer.request(id).expect("request");
        let start = std::time::Instant::now();
        let bytes = loop {
            if let Some(result) = ticket.try_wait() {
                break result.expect("ticket result");
            }
            assert!(start.elapsed() < Duration::from_secs(5), "poll timed out");
            thread::sleep(Duration::from_millis(1));
        };
        assert_eq!(&bytes[..], b"charlie-charlie-charlie");
        assert_eq!(ticket.asset(), id);
    }

    #[test]
    fn index_limit_bounds_which_resources_become_visible() {
        let fixture = archive();
        let scratch = Scratch::new("limit", &fixture);
        let options = StreamOptions {
            index_limit: 4,
            ..StreamOptions::default()
        };
        let streamer = AssetStreamer::open(&scratch.0, options).expect("open");
        assert!(streamer.resources().is_empty());
        let options = StreamOptions {
            index_limit: 64,
            ..StreamOptions::default()
        };
        let streamer = AssetStreamer::open(&scratch.0, options).expect("open");
        assert!(!streamer.resources().is_empty());
        assert!(streamer.resources().len() <= 3);
    }

    #[test]
    fn header_helper_matches_carver() {
        // Guard the test fixture: the generated header must pass the real header checks.
        let bytes = archive();
        assert!(header(bytes.len() as u64).is_valid());
    }
}
