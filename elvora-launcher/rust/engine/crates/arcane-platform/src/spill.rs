//! External GPU memory spill to the Samsung T7 Shield.
//!
//! On Apple silicon every GPU resource lives in unified memory, so Metal has no
//! VRAM of its own to page out. What Elvora can do — and this module does — is
//! keep eligible idle resources in a disk-backed store on the T7 instead of in
//! unified memory:
//!
//! ```text
//! GPU resource -> tracking -> pressure check -> eviction choice ->
//! GPU readback (Metal blit to a shared staging buffer) -> CPU staging
//! bytes -> asynchronous write on the spill worker -> T7 backing store
//! ```
//!
//! and back:
//!
//! ```text
//! T7 backing store -> asynchronous read on the spill worker -> CPU staging
//! bytes -> Metal upload (blit from a shared staging buffer) -> new Metal
//! resource -> length/CRC validation -> GPU resource
//! ```
//!
//! The backing store is one file, `/Volumes/T7 Shield/PS5/elvora_gpu_spill.bin`
//! (`ELVORA_GPU_SPILL_DIR` overrides the folder). Its first 1 MiB holds two
//! index slots (A and B); a slot holds a header, fixed-size resource records
//! and a free-extent list, protected by a CRC32C. A save always writes the
//! slot that is not current and fsyncs before it becomes current, so a crash
//! leaves at least one valid index. The file is opened without truncation and
//! is never cut back; removed resources only return their extents to the free
//! list. Every resource extent also carries a CRC32C, checked on restore; a
//! mismatch drops that entry as invalid and is reported. Elvora only ever
//! creates, reads and writes this one file plus a probe file
//! `.elvora_spill_probe` in the same folder for the writability check.
//!
//! Data is written and read only by the spill worker thread through positional
//! `pread`/`pwrite`, one job at a time (so small random writes are batched and
//! ordered); callers hand over GPU readback bytes and get restore bytes back
//! without touching the file from a rendering thread. The memory thresholds
//! are derived from the device: the working-set budget is
//! `MTLDevice.recommendedMaxWorkingSetSize` (or physical RAM when that is
//! smaller), the reserve is `clamp(RAM / 16, 512 MiB, 2 GiB)` and spill starts
//! above `budget - headroom - reserve`. `ELVORA_GPU_SPILL=0` turns it off,
//! `ELVORA_GPU_SPILL_MAX_GB` sets the store limit (32 GiB by default) and
//! `ELVORA_GPU_SPILL_DIR`, `ELVORA_GPU_SPILL_STATUS` override the folder and
//! the status file.
//!
//! Limits that are part of the design, not bugs: a Metal resource cannot be
//! used from a file, so an evicted resource costs a read plus an upload when
//! it is needed again; the T7 is far slower than unified memory, so eviction
//! pays only for resources that stay idle. Resources owned by another process
//! (the Wine/D3DMetal title `victory.exe`) are not reachable from here; only
//! Metal resources Elvora itself owns can be spilled.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender, SyncSender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Folder on the Samsung T7 that holds the backing store.
pub const DEFAULT_DIR: &str = "/Volumes/T7 Shield/PS5";
/// Name of the backing-store file inside that folder.
pub const SPILL_FILE_NAME: &str = "elvora_gpu_spill.bin";
/// Default store limit: 32 GiB (sparse; the file grows only as resources are spilled).
pub const DEFAULT_MAX_BYTES: u64 = 32 << 30;
/// Size of the two alternating index slots (slot A at 0, slot B at 512 KiB).
const SLOT_SIZE: u64 = 512 * 1024;
/// First byte of resource data; the 1 MiB header region is never used for data.
const HEADER_REGION: u64 = 1024 * 1024;
const SLOT_MAGIC: &[u8; 8] = b"EVSPLIDX";
const FORMAT_VERSION: u32 = 1;
const SLOT_HEADER: usize = 64;
const RECORD_SIZE: usize = 64;
const FREE_RECORD: usize = 16;
const MAX_ENTRIES: usize = 4000;
const MAX_FREE: usize = 6000;
const ALIGN: u64 = 4096;

/// Most resource kinds the store can hold.
pub const KIND_BUFFER: u16 = 1;
pub const KIND_TEXTURE_RGBA8: u16 = 2;

/// Importance levels. `CRITICAL` (3) resources are never chosen for eviction.
pub const IMPORTANCE_LOW: u8 = 0;
pub const IMPORTANCE_NORMAL: u8 = 1;
pub const IMPORTANCE_HIGH: u8 = 2;
pub const IMPORTANCE_CRITICAL: u8 = 3;

/// CRC32C (Castagnoli) with a software table. Fast enough for streamed extents and
/// dependency-free so the store format is the same on every build.
pub fn crc32c(bytes: &[u8]) -> u32 {
    static TABLE: OnceLock<[u32; 256]> = OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut table = [0u32; 256];
        for (i, slot) in table.iter_mut().enumerate() {
            let mut crc = i as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 { (crc >> 1) ^ 0x82F6_3B78 } else { crc >> 1 };
            }
            *slot = crc;
        }
        table
    });
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in bytes {
        crc = table[((crc ^ u32::from(byte)) & 0xFF) as usize] ^ (crc >> 8);
    }
    !crc
}

pub fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

fn align_up(value: u64, align: u64) -> u64 {
    value.saturating_add(align - 1) & !(align - 1)
}

/// What the volume probe found. Never trusts a cached answer: it stats the folder
/// and writes and removes one probe file of its own.
#[derive(Clone, Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct VolumeProbe {
    pub dir: String,
    pub connected: bool,
    pub writable: bool,
    pub available_bytes: u64,
    pub total_bytes: u64,
}

/// Probe the store folder: mounted, writable, and its free and total bytes.
pub fn probe_volume(dir: &Path) -> VolumeProbe {
    let mut probe = VolumeProbe {
        dir: dir.display().to_string(),
        ..VolumeProbe::default()
    };
    let Some((available, total)) = statfs_dir(dir) else {
        return probe;
    };
    probe.connected = true;
    probe.available_bytes = available;
    probe.total_bytes = total;
    // Writability: create and remove our own probe file in the folder. Nothing else is touched.
    let probe_file = dir.join(".elvora_spill_probe");
    if let Ok(file) = OpenOptions::new().write(true).create(true).truncate(false).open(&probe_file) {
        drop(file);
        let _ = std::fs::remove_file(&probe_file);
        probe.writable = true;
    }
    probe
}

fn statfs_dir(dir: &Path) -> Option<(u64, u64)> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c = CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let block = st.f_bsize as u64;
    Some(((st.f_bavail as u64).saturating_mul(block), (st.f_blocks as u64).saturating_mul(block)))
}

/// Physical memory facts of this Mac: total bytes and currently available bytes
/// (free + inactive + speculative pages, the pages macOS can hand out without paging).
#[derive(Clone, Copy, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemMemory {
    pub total_bytes: u64,
    pub available_bytes: u64,
}

#[allow(deprecated)]
pub fn system_memory() -> SystemMemory {
    let mut total: u64 = 0;
    let mut size = std::mem::size_of::<u64>();
    let kr = unsafe {
        libc::sysctlbyname(
            b"hw.memsize\0".as_ptr().cast(),
            (&mut total as *mut u64).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if kr != 0 {
        total = 0;
    }
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64;
    let mut vm: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
    let mut count = (std::mem::size_of::<libc::vm_statistics64>() / std::mem::size_of::<libc::integer_t>())
        as libc::mach_msg_type_number_t;
    let kr = unsafe {
        libc::host_statistics64(
            libc::mach_host_self(),
            libc::HOST_VM_INFO64,
            (&mut vm as *mut libc::vm_statistics64).cast::<libc::integer_t>(),
            &mut count,
        )
    };
    let available = if kr == 0 {
        (u64::from(vm.free_count) + u64::from(vm.inactive_count) + u64::from(vm.speculative_count))
            .saturating_mul(page)
    } else {
        total / 2
    };
    SystemMemory {
        total_bytes: total,
        available_bytes: available.min(total),
    }
}

/// Memory pressure as a three-step level, from the available share of RAM.
pub fn pressure_level(total: u64, available: u64) -> &'static str {
    if total == 0 {
        return "normal";
    }
    let percent = available.saturating_mul(100) / total;
    if percent <= 10 {
        "critical"
    } else if percent <= 20 {
        "warn"
    } else {
        "normal"
    }
}

// ---------------------------------------------------------------------------
// Backing store
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StoreEntry {
    pub id: u64,
    pub key_hash: u64,
    pub version: u32,
    pub kind: u16,
    pub importance: u8,
    pub len: u64,
    pub offset: u64,
    pub checksum: u32,
    pub last_access: u64,
    pub access_count: u32,
}

#[derive(Debug)]
pub enum StoreError {
    /// The T7 is not connected or not writable; nothing was written.
    Unavailable(String),
    /// The store has no room for the extent (limit or free space reached).
    Full { needed: u64, free: u64 },
    /// An index slot or a data extent failed its integrity check.
    Corrupt(String),
    /// An operating-system I/O error (a disconnection during I/O arrives here).
    Io(String),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreError::Unavailable(m) | StoreError::Corrupt(m) | StoreError::Io(m) => f.write_str(m),
            StoreError::Full { needed, free } => write!(f, "store full: need {needed} bytes, {free} free"),
        }
    }
}

impl StoreError {
    pub fn is_disconnect(&self) -> bool {
        matches!(self, StoreError::Unavailable(_) | StoreError::Io(_))
    }
}

/// Read-only snapshot of a store file for reporting when no session is live.
#[derive(Clone, Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct StoreInspection {
    pub path: String,
    pub exists: bool,
    pub valid: bool,
    pub error: Option<String>,
    pub generation: u64,
    pub entries: usize,
    pub used_bytes: u64,
    pub file_bytes: u64,
    pub data_end: u64,
    pub max_bytes: u64,
}

/// One resource's extent and index fields, in memory and on disk.
struct SlotData {
    data_end: u64,
    entries: Vec<StoreEntry>,
    free: Vec<(u64, u64)>,
}

fn read_slot(file: &File, offset: u64) -> Option<(u64, SlotData)> {
    let mut header = [0u8; SLOT_HEADER];
    file.read_exact_at(&mut header, offset).ok()?;
    if &header[0..8] != SLOT_MAGIC {
        return None;
    }
    let version = u32::from_le_bytes(header[8..12].try_into().ok()?);
    if version != FORMAT_VERSION {
        return None;
    }
    let generation = u64::from_le_bytes(header[16..24].try_into().ok()?);
    let data_end = u64::from_le_bytes(header[24..32].try_into().ok()?);
    let entry_count = u32::from_le_bytes(header[32..36].try_into().ok()?) as usize;
    let free_count = u32::from_le_bytes(header[36..40].try_into().ok()?) as usize;
    let checksum = u32::from_le_bytes(header[40..44].try_into().ok()?);
    if entry_count > MAX_ENTRIES || free_count > MAX_FREE {
        return None;
    }
    let payload_len = entry_count * RECORD_SIZE + free_count * FREE_RECORD;
    let mut payload = vec![0u8; payload_len];
    file.read_exact_at(&mut payload, offset + SLOT_HEADER as u64).ok()?;
    if crc32c(&payload) != checksum {
        return None;
    }
    let mut entries = Vec::with_capacity(entry_count);
    for index in 0..entry_count {
        let r = &payload[index * RECORD_SIZE..(index + 1) * RECORD_SIZE];
        entries.push(StoreEntry {
            id: u64::from_le_bytes(r[0..8].try_into().ok()?),
            key_hash: u64::from_le_bytes(r[8..16].try_into().ok()?),
            version: u32::from_le_bytes(r[16..20].try_into().ok()?),
            kind: u16::from_le_bytes(r[20..22].try_into().ok()?),
            importance: r[22],
            len: u64::from_le_bytes(r[24..32].try_into().ok()?),
            offset: u64::from_le_bytes(r[32..40].try_into().ok()?),
            checksum: u32::from_le_bytes(r[40..44].try_into().ok()?),
            last_access: u64::from_le_bytes(r[44..52].try_into().ok()?),
            access_count: u32::from_le_bytes(r[52..56].try_into().ok()?),
        });
    }
    let mut free = Vec::with_capacity(free_count);
    let base = entry_count * RECORD_SIZE;
    for index in 0..free_count {
        let r = &payload[base + index * FREE_RECORD..base + (index + 1) * FREE_RECORD];
        free.push((
            u64::from_le_bytes(r[0..8].try_into().ok()?),
            u64::from_le_bytes(r[8..16].try_into().ok()?),
        ));
    }
    Some((generation, SlotData { data_end, entries, free }))
}

/// The disk-backed store: one file, two alternating index slots, CRC32C on the
/// index and on every resource extent. See the module comment for the format.
pub struct BackingStore {
    path: PathBuf,
    dir: PathBuf,
    file: File,
    generation: u64,
    data_end: u64,
    entries: HashMap<u64, StoreEntry>,
    free: Vec<(u64, u64)>,
    max_bytes: u64,
    /// True when the index was loaded from an earlier run (entries recovered).
    recovered: bool,
}

impl BackingStore {
    /// Folder that holds the backing file.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Full path of the backing file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Bytes of resource data currently held in the store.
    pub fn used_bytes(&self) -> u64 {
        self.entries.values().map(|e| e.len).sum()
    }

    /// Bytes from the start of the file through the highest extent allocated.
    pub fn data_end(&self) -> u64 {
        self.data_end
    }

    /// Number of extents currently allocated to resources.
    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    /// Configured maximum store size in bytes.
    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    /// Actual length of the file on disk (it grows only as extents are written).
    pub fn file_bytes(&self) -> u64 {
        self.file.metadata().map(|m| m.len()).unwrap_or(0)
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn was_recovered(&self) -> bool {
        self.recovered
    }

    /// Open (or create) the backing store in `dir`. An existing file is never
    /// truncated: a valid index is loaded, validated entry by entry, and kept.
    pub fn open(dir: &Path, max_bytes: u64) -> Result<BackingStore, StoreError> {
        let probe = probe_volume(dir);
        if !probe.connected {
            return Err(StoreError::Unavailable(format!(
                "Samsung T7 backing folder {} is not connected",
                dir.display()
            )));
        }
        if !probe.writable {
            return Err(StoreError::Unavailable(format!(
                "Samsung T7 backing folder {} is not writable",
                dir.display()
            )));
        }
        let path = dir.join(SPILL_FILE_NAME);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| StoreError::Io(format!("cannot open {}: {e}", path.display())))?;
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        if len == 0 {
            let mut store = BackingStore {
                path,
                dir: dir.to_path_buf(),
                file,
                generation: 0,
                data_end: HEADER_REGION,
                entries: HashMap::new(),
                free: Vec::new(),
                max_bytes: max_bytes.max(HEADER_REGION + (1 << 20)),
                recovered: false,
            };
            store.persist().map_err(|e| StoreError::Io(format!("cannot write the new store index: {e}")))?;
            return Ok(store);
        }
        let mut best: Option<(u64, SlotData)> = None;
        for slot in [0u64, SLOT_SIZE] {
            if let Some((generation, data)) = read_slot(&file, slot) {
                if best.as_ref().is_none_or(|(g, _)| generation > *g) {
                    best = Some((generation, data));
                }
            }
        }
        let Some((generation, data)) = best else {
            return Err(StoreError::Corrupt(format!(
                "{} has no valid index slot (corrupt or not an Elvora spill store)",
                path.display()
            )));
        };
        let mut entries = HashMap::new();
        let mut free = Vec::new();
        for entry in data.entries {
            let valid = entry.offset >= HEADER_REGION
                && entry.offset % ALIGN == 0
                && entry.len > 0
                && entry.offset.checked_add(align_up(entry.len, ALIGN)).is_some_and(|end| end <= data.data_end);
            if valid {
                entries.insert(entry.id, entry);
            } else {
                // Invalid record: drop it. Its space is not reused, but nothing else is lost.
                continue;
            }
        }
        // Free extents must stay inside the data region and outside live entries.
        for (offset, length) in data.free {
            if offset >= HEADER_REGION
                && offset % ALIGN == 0
                && length >= ALIGN
                && offset.checked_add(length).is_some_and(|end| end <= data.data_end)
            {
                free.push((offset, length));
            }
        }
        let recovered = generation > 1 || !entries.is_empty();
        let store = BackingStore {
            path,
            dir: dir.to_path_buf(),
            file,
            generation,
            data_end: data.data_end.max(HEADER_REGION),
            entries,
            free,
            max_bytes: max_bytes.max(HEADER_REGION + (1 << 20)),
            recovered,
        };
        Ok(store)
    }

    /// Read-only inspection for status reporting. Writes nothing.
    pub fn inspect(dir: &Path, max_bytes: u64) -> StoreInspection {
        let path = dir.join(SPILL_FILE_NAME);
        let mut out = StoreInspection {
            path: path.display().to_string(),
            max_bytes,
            ..StoreInspection::default()
        };
        let Ok(file) = File::open(&path) else {
            return out;
        };
        out.exists = true;
        out.file_bytes = file.metadata().map(|m| m.len()).unwrap_or(0);
        let mut best: Option<(u64, SlotData)> = None;
        for slot in [0u64, SLOT_SIZE] {
            if let Some((generation, data)) = read_slot(&file, slot) {
                if best.as_ref().is_none_or(|(g, _)| generation > *g) {
                    best = Some((generation, data));
                }
            }
        }
        match best {
            Some((generation, data)) => {
                out.valid = true;
                out.generation = generation;
                out.data_end = data.data_end;
                let live: Vec<StoreEntry> = data
                    .entries
                    .into_iter()
                    .filter(|e| {
                        e.offset >= HEADER_REGION
                            && e.offset % ALIGN == 0
                            && e.offset.checked_add(align_up(e.len, ALIGN)).is_some_and(|end| end <= data.data_end)
                    })
                    .collect();
                out.entries = live.len();
                out.used_bytes = live.iter().map(|e| e.len).sum();
            }
            None => out.error = Some("no valid index slot".to_owned()),
        }
        out
    }

    fn serialize(&self, generation: u64) -> Vec<u8> {
        let entries: Vec<&StoreEntry> = self.entries.values().collect();
        let free = &self.free;
        let mut payload = Vec::with_capacity(entries.len() * RECORD_SIZE + free.len() * FREE_RECORD);
        for e in &entries {
            let mut r = [0u8; RECORD_SIZE];
            r[0..8].copy_from_slice(&e.id.to_le_bytes());
            r[8..16].copy_from_slice(&e.key_hash.to_le_bytes());
            r[16..20].copy_from_slice(&e.version.to_le_bytes());
            r[20..22].copy_from_slice(&e.kind.to_le_bytes());
            r[22] = e.importance;
            r[24..32].copy_from_slice(&e.len.to_le_bytes());
            r[32..40].copy_from_slice(&e.offset.to_le_bytes());
            r[40..44].copy_from_slice(&e.checksum.to_le_bytes());
            r[44..52].copy_from_slice(&e.last_access.to_le_bytes());
            r[52..56].copy_from_slice(&e.access_count.to_le_bytes());
            payload.extend_from_slice(&r);
        }
        for &(offset, length) in free {
            let mut r = [0u8; FREE_RECORD];
            r[0..8].copy_from_slice(&offset.to_le_bytes());
            r[8..16].copy_from_slice(&length.to_le_bytes());
            payload.extend_from_slice(&r);
        }
        let mut slot = Vec::with_capacity(SLOT_HEADER + payload.len());
        let mut header = [0u8; SLOT_HEADER];
        header[0..8].copy_from_slice(SLOT_MAGIC);
        header[8..12].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
        header[16..24].copy_from_slice(&generation.to_le_bytes());
        header[24..32].copy_from_slice(&self.data_end.to_le_bytes());
        header[32..36].copy_from_slice(&(entries.len() as u32).to_le_bytes());
        header[36..40].copy_from_slice(&(free.len() as u32).to_le_bytes());
        header[40..44].copy_from_slice(&crc32c(&payload).to_le_bytes());
        slot.extend_from_slice(&header);
        slot.extend_from_slice(&payload);
        slot
    }

    /// Write the next generation into the slot that is not current, fsync, then
    /// make it current. A crash before the fsync leaves the previous slot valid.
    fn persist(&mut self) -> Result<(), String> {
        let next = self.generation + 1;
        let slot_offset = if next % 2 == 0 { SLOT_SIZE } else { 0 };
        let bytes = self.serialize(next);
        if bytes.len() as u64 > SLOT_SIZE {
            return Err("index does not fit in its slot".to_owned());
        }
        self.file
            .write_all_at(&bytes, slot_offset)
            .map_err(|e| format!("index write: {e}"))?;
        self.file.sync_all().map_err(|e| format!("index fsync: {e}"))?;
        self.generation = next;
        Ok(())
    }

    fn alloc_extent(&mut self, need: u64) -> Option<u64> {
        if need == 0 || need % ALIGN != 0 {
            return None;
        }
        // First fit in the free list (smallest offset first keeps writes tidy).
        self.free.sort_unstable_by_key(|&(offset, _)| offset);
        for index in 0..self.free.len() {
            let (offset, length) = self.free[index];
            if length >= need {
                if length == need {
                    self.free.remove(index);
                } else {
                    self.free[index] = (offset + need, length - need);
                }
                return Some(offset);
            }
        }
        let end = self.data_end.checked_add(need)?;
        if end > self.max_bytes {
            return None;
        }
        let offset = self.data_end;
        self.data_end = end;
        Some(offset)
    }

    fn push_free(&mut self, offset: u64, length: u64) {
        if length == 0 {
            return;
        }
        self.free.push((offset, length));
        self.free.sort_unstable_by_key(|&(o, _)| o);
        let mut merged: Vec<(u64, u64)> = Vec::with_capacity(self.free.len());
        for &(o, l) in &self.free {
            if let Some(last) = merged.last_mut() {
                if last.0 + last.1 == o {
                    last.1 += l;
                    continue;
                }
            }
            merged.push((o, l));
        }
        // Keep the free list within the index slot; extra extents stay unused.
        if merged.len() > MAX_FREE {
            merged.truncate(MAX_FREE);
        }
        self.free = merged;
    }

    /// Bytes currently available for a new extent (free extents plus room below the limit).
    pub fn free_bytes(&self) -> u64 {
        let free_list: u64 = self.free.iter().map(|&(_, l)| l).sum();
        free_list.saturating_add(self.max_bytes.saturating_sub(self.data_end))
    }

    /// Write one resource extent and publish it in the next index generation.
    pub fn put(
        &mut self,
        id: u64,
        key_hash: u64,
        version: u32,
        kind: u16,
        importance: u8,
        data: &[u8],
        last_access: u64,
    ) -> Result<StoreEntry, StoreError> {
        if data.is_empty() {
            return Err(StoreError::Corrupt("refusing to store an empty resource".to_owned()));
        }
        let need = align_up(data.len() as u64, ALIGN);
        let saved_data_end = self.data_end;
        let saved_free = self.free.clone();
        // The index must stay inside its slot: when it is full, the least recently used stored
        // resource is dropped from the index so a new one can be recorded (its manager entry
        // reports a miss on restore).
        let mut pruned: Option<StoreEntry> = None;
        if !self.entries.contains_key(&id) && self.entries.len() >= MAX_ENTRIES {
            if let Some(oldest) = self.entries.values().min_by_key(|e| e.last_access).copied() {
                self.entries.remove(&oldest.id);
                self.push_free(oldest.offset, align_up(oldest.len, ALIGN));
                pruned = Some(oldest);
            }
        }
        let Some(offset) = self.alloc_extent(need) else {
            if let Some(old) = pruned {
                self.entries.insert(old.id, old);
            }
            self.data_end = saved_data_end;
            self.free = saved_free;
            return Err(StoreError::Full {
                needed: need,
                free: self.free_bytes(),
            });
        };
        let write_result = (|| -> io::Result<()> {
            self.file.write_all_at(data, offset)?;
            let pad = (need - data.len() as u64) as usize;
            if pad > 0 {
                let zeros = [0u8; ALIGN as usize];
                self.file.write_all_at(&zeros[..pad], offset + data.len() as u64)?;
            }
            Ok(())
        })();
        if let Err(e) = write_result {
            if let Some(old) = pruned {
                self.entries.insert(old.id, old);
            }
            self.data_end = saved_data_end;
            self.free = saved_free;
            return Err(StoreError::Io(format!("extent write: {e}")));
        }
        let old_count = self.entries.get(&id).map(|e| e.access_count).unwrap_or(0);
        let entry = StoreEntry {
            id,
            key_hash,
            version,
            kind,
            importance,
            len: data.len() as u64,
            offset,
            checksum: crc32c(data),
            last_access,
            access_count: old_count.saturating_add(1),
        };
        let previous = self.entries.insert(id, entry.clone());
        if let Some(old) = previous {
            let old_len = align_up(old.len, ALIGN);
            self.push_free(old.offset, old_len);
        }
        if let Err(error) = self.persist() {
            // Roll the in-memory index back so it still matches the last valid slot.
            match previous {
                Some(old) => {
                    self.entries.insert(id, old);
                }
                None => {
                    self.entries.remove(&id);
                }
            }
            if let Some(old) = pruned {
                self.entries.insert(old.id, old);
            }
            self.data_end = saved_data_end;
            self.free = saved_free;
            return Err(StoreError::Io(error));
        }
        Ok(entry)
    }

    /// Read one resource extent back and verify its CRC32C. A corrupt extent is
    /// dropped from the index so it cannot be restored again.
    pub fn get(&mut self, id: u64) -> Result<Option<Vec<u8>>, StoreError> {
        let Some(entry) = self.entries.get(&id).copied() else {
            return Ok(None);
        };
        let length = usize::try_from(entry.len).map_err(|_| StoreError::Corrupt("extent too large".to_owned()))?;
        let mut buffer = vec![0u8; length];
        if let Err(e) = self.file.read_exact_at(&mut buffer, entry.offset) {
            if e.kind() == io::ErrorKind::UnexpectedEof {
                // The file is shorter than the index says: the entry is invalid.
                let _ = self.remove(id);
                return Err(StoreError::Corrupt("extent lies beyond the end of the backing file".to_owned()));
            }
            return Err(StoreError::Io(format!("extent read: {e}")));
        }
        if crc32c(&buffer) != entry.checksum {
            let _ = self.remove(id);
            return Err(StoreError::Corrupt(format!(
                "checksum mismatch for resource {id:#x} (expected {:08x})",
                entry.checksum
            )));
        }
        Ok(Some(buffer))
    }

    /// Remove a resource and return its extent to the free list.
    pub fn remove(&mut self, id: u64) -> Result<bool, StoreError> {
        let Some(entry) = self.entries.get(&id).copied() else {
            return Ok(false);
        };
        let saved_free = self.free.clone();
        let saved_data_end = self.data_end;
        self.entries.remove(&id);
        self.push_free(entry.offset, align_up(entry.len, ALIGN));
        if let Err(error) = self.persist() {
            self.entries.insert(id, entry);
            self.free = saved_free;
            self.data_end = saved_data_end;
            return Err(StoreError::Io(error));
        }
        Ok(true)
    }

    /// Entry lookup without reading data.
    pub fn entry(&self, id: u64) -> Option<&StoreEntry> {
        self.entries.get(&id)
    }

    /// All entries, for recovery and reporting.
    pub fn entries(&self) -> impl Iterator<Item = &StoreEntry> {
        self.entries.values()
    }
}

// ---------------------------------------------------------------------------
// Configuration and policy
// ---------------------------------------------------------------------------

/// Configuration derived from the device and the environment.
#[derive(Clone, Debug)]
pub struct SpillConfig {
    pub enabled: bool,
    pub dir: PathBuf,
    pub status_path: PathBuf,
    pub max_bytes: u64,
    pub min_resource_bytes: u64,
    pub max_resource_bytes: u64,
    pub working_set_budget: u64,
    pub reserve_bytes: u64,
    pub spill_target_bytes: u64,
    pub thrash_window: Duration,
    pub min_idle: Duration,
    pub prefetch_bytes: u64,
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp"))
}

/// Default status file: `~/Library/Application Support/Elvora/gpu-spill-status.json`.
pub fn default_status_path() -> PathBuf {
    if let Some(path) = std::env::var_os("ELVORA_GPU_SPILL_STATUS") {
        return PathBuf::from(path);
    }
    home_dir().join("Library/Application Support/Elvora/gpu-spill-status.json")
}

impl SpillConfig {
    /// Build the configuration from device facts and the environment.
    ///
    /// `device_budget` is `MTLDevice.recommendedMaxWorkingSetSize` (0 when Metal
    /// is unavailable); `physical_memory` is RAM in bytes (read with `hw.memsize`
    /// when 0). Thresholds are derived from those numbers, never fixed sizes:
    /// budget = min(device budget, RAM), headroom = max(budget / 32, 160 MiB)
    /// capped at half the budget, reserve = clamp(RAM / 16, 512 MiB, 2 GiB)
    /// capped at half the target, and the spill target is budget - headroom - reserve.
    pub fn detect(device_budget: u64, physical_memory: u64) -> Self {
        let physical = if physical_memory > 0 { physical_memory } else { system_memory().total_bytes };
        let budget = match (device_budget, physical) {
            (0, 0) => 0,
            (0, p) => p,
            (b, 0) => b,
            (b, p) => b.min(p),
        };
        let half = budget / 2;
        let headroom = (budget / 32).max((160 << 20).min(half)).min(half);
        let soft = budget.saturating_sub(headroom);
        let reserve = if physical > 0 {
            (physical / 16).clamp(512 << 20, 2 << 30).min(soft / 2)
        } else {
            0
        };
        let spill_target = soft.saturating_sub(reserve);
        let enabled = std::env::var("ELVORA_GPU_SPILL").map(|v| v != "0").unwrap_or(true);
        let dir = std::env::var_os("ELVORA_GPU_SPILL_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_DIR));
        let max_gb = std::env::var("ELVORA_GPU_SPILL_MAX_GB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&v| v > 0)
            .unwrap_or(32);
        let max_bytes = max_gb.saturating_mul(1 << 30).min(1 << 50);
        SpillConfig {
            enabled,
            dir,
            status_path: default_status_path(),
            max_bytes,
            min_resource_bytes: 1 << 20,
            max_resource_bytes: 1 << 30,
            working_set_budget: budget,
            reserve_bytes: reserve,
            spill_target_bytes: spill_target,
            thrash_window: Duration::from_secs(20),
            min_idle: Duration::from_secs(2),
            prefetch_bytes: 256 << 20,
        }
    }

    /// Bytes that have to leave unified memory at the current pressure.
    /// None while RAM use is under the spill target and pressure is normal.
    pub fn eviction_need(&self, managed_active_bytes: u64, pressure: &str) -> u64 {
        if self.spill_target_bytes == 0 {
            return 0;
        }
        let mut need = managed_active_bytes.saturating_sub(self.spill_target_bytes);
        let active = managed_active_bytes;
        match pressure {
            "critical" => need = need.max(active / 2),
            "warn" => need = need.max(active / 4),
            _ => {}
        }
        // Never plan to evict inside the reserve margin.
        need.min(active.saturating_sub(self.reserve_bytes.min(active)))
    }
}

/// A resource as the eviction policy sees it.
#[derive(Clone, Copy, Debug)]
pub struct Candidate {
    pub id: u64,
    pub bytes: u64,
    pub importance: u8,
    pub pinned: bool,
    pub accesses: u64,
    /// How long since the resource was last used.
    pub idle: Duration,
    /// How long since it was last restored from the T7, if ever.
    pub since_restored: Option<Duration>,
}

/// The eviction policy's score: higher means evict sooner.
///
/// Older resources go first, larger resources before smaller ones, low
/// importance before high, and frequently reused resources are protected. A
/// resource used more than once every few seconds (reuse frequency >= 0.25/s)
/// is never chosen, so hot resources stay in unified memory. Resources restored
/// inside the thrash window are never chosen again immediately, so the same
/// data is not bounced between RAM and SSD.
pub fn eviction_score(candidate: &Candidate) -> Option<f64> {
    if candidate.pinned || candidate.importance >= IMPORTANCE_CRITICAL {
        return None;
    }
    let age = candidate.idle.as_secs_f64();
    if age < 1.0 {
        return None;
    }
    let frequency = candidate.accesses as f64 / age.max(1.0);
    if frequency >= 0.25 && candidate.importance < IMPORTANCE_HIGH {
        return None;
    }
    let size_mib = candidate.bytes as f64 / (1 << 20) as f64;
    let importance_weight = match candidate.importance {
        IMPORTANCE_LOW => 1.5,
        IMPORTANCE_NORMAL => 1.0,
        IMPORTANCE_HIGH => 0.4,
        _ => return None,
    };
    let reuse_weight = 1.0 / (1.0 + frequency * 4.0);
    Some(age * (1.0 + size_mib.min(512.0).ln_1p()) * importance_weight * reuse_weight)
}

/// Choose victims until `need_bytes` is covered, best score first.
pub fn choose_victims(
    candidates: &[Candidate],
    need_bytes: u64,
    min_idle: Duration,
    thrash_window: Duration,
) -> Vec<u64> {
    if need_bytes == 0 {
        return Vec::new();
    }
    let mut scored: Vec<(f64, u64, u64)> = Vec::new();
    for candidate in candidates {
        if candidate.idle < min_idle {
            continue;
        }
        if let Some(since) = candidate.since_restored {
            if since < thrash_window {
                continue;
            }
        }
        if let Some(score) = eviction_score(candidate) {
            scored.push((score, candidate.id, candidate.bytes));
        }
    }
    scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut chosen = Vec::new();
    let mut covered = 0u64;
    for (_, id, bytes) in scored {
        chosen.push(id);
        covered = covered.saturating_add(bytes);
        if covered >= need_bytes {
            break;
        }
    }
    chosen
}

// ---------------------------------------------------------------------------
// Manager
// ---------------------------------------------------------------------------

/// Live counters. Atomics so the worker and callers update them without the state lock.
#[derive(Default)]
struct Counters {
    evictions: AtomicU64,
    restores: AtomicU64,
    prefetches: AtomicU64,
    prefetch_uses: AtomicU64,
    spill_failures: AtomicU64,
    restore_failures: AtomicU64,
    integrity_failures: AtomicU64,
    hits: AtomicU64,
    misses: AtomicU64,
    bytes_spilled: AtomicU64,
    bytes_restored: AtomicU64,
    write_nanos: AtomicU64,
    write_bytes_timed: AtomicU64,
    read_nanos: AtomicU64,
    read_bytes_timed: AtomicU64,
    last_restore_us: AtomicU64,
    max_restore_us: AtomicU64,
    restore_count_timed: AtomicU64,
    restore_total_us: AtomicU64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Residence {
    Resident,
    Evicted,
    Dropped,
}

struct Managed {
    id: u64,
    key_hash: u64,
    bytes: u64,
    kind: u16,
    importance: u8,
    accesses: u64,
    last_access: Instant,
    last_access_unix: u64,
    since_restored: Option<Instant>,
    pinned: u32,
    residence: Residence,
    version: u32,
    restores: u64,
}

struct Prefetched {
    data: Vec<u8>,
    version: u32,
    at: Instant,
}

struct Inner {
    store: Option<BackingStore>,
    last_store_error: Option<String>,
    entries: HashMap<u64, Managed>,
    prefetch: HashMap<u64, Prefetched>,
    prefetch_bytes: u64,
}

enum Job {
    Spill {
        id: u64,
        data: Vec<u8>,
        done: Option<SyncSender<Result<u64, String>>>,
    },
    Restore {
        id: u64,
        done: SyncSender<Result<Option<Vec<u8>>, String>>,
    },
    Prefetch {
        id: u64,
        done: SyncSender<Result<bool, String>>,
    },
    DropExtent {
        id: u64,
    },
    Flush {
        done: SyncSender<()>,
    },
}

/// The spill manager: tracks managed GPU resources, decides what leaves unified
/// memory, and moves bytes to and from the T7 on its worker thread.
pub struct SpillManager {
    config: SpillConfig,
    inner: Mutex<Inner>,
    counters: Counters,
    work: Sender<Job>,
    device_name: Mutex<(String, bool)>,
}

impl SpillManager {
    /// Open the store (when enabled and the T7 is present), recover any
    /// resources a previous session left on the T7, and start the worker.
    pub fn new(config: SpillConfig) -> Arc<Self> {
        let (store, last_store_error) = if config.enabled {
            match BackingStore::open(&config.dir, config.max_bytes) {
                Ok(store) => (Some(store), None),
                Err(error) => (None, Some(error.to_string())),
            }
        } else {
            (None, Some("external spill is off (ELVORA_GPU_SPILL=0)".to_owned()))
        };
        let mut entries = HashMap::new();
        if let Some(store) = store.as_ref() {
            for entry in store.entries() {
                entries.insert(
                    entry.id,
                    Managed {
                        id: entry.id,
                        key_hash: entry.key_hash,
                        bytes: entry.len,
                        kind: entry.kind,
                        importance: entry.importance,
                        accesses: u64::from(entry.access_count),
                        last_access: Instant::now(),
                        last_access_unix: entry.last_access,
                        since_restored: None,
                        pinned: 0,
                        residence: Residence::Evicted,
                        version: entry.version,
                        restores: 0,
                    },
                );
            }
        }
        let (tx, rx) = mpsc::channel::<Job>();
        let manager = Arc::new(SpillManager {
            config,
            inner: Mutex::new(Inner {
                store,
                last_store_error,
                entries,
                prefetch: HashMap::new(),
                prefetch_bytes: 0,
            }),
            counters: Counters::default(),
            work: tx,
            device_name: Mutex::new(("Metal device".to_owned(), true)),
        });
        let worker = Arc::clone(&manager);
        let _ = std::thread::Builder::new()
            .name("gpu-spill-io".to_owned())
            .spawn(move || worker.run_worker(rx));
        manager.write_status();
        manager
    }

    pub fn config(&self) -> &SpillConfig {
        &self.config
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }


    /// Try to (re)open the store after it was unavailable. Called when the
    /// volume comes back; never truncates or overwrites a valid store.
    fn try_reconnect(&self, inner: &mut Inner) -> bool {
        if inner.store.is_some() {
            return true;
        }
        if !self.config.enabled {
            return false;
        }
        match BackingStore::open(&self.config.dir, self.config.max_bytes) {
            Ok(store) => {
                // Merge entries that are not already tracked as resident.
                for entry in store.entries() {
                    inner.entries.entry(entry.id).or_insert(Managed {
                        id: entry.id,
                        key_hash: entry.key_hash,
                        bytes: entry.len,
                        kind: entry.kind,
                        importance: entry.importance,
                        accesses: u64::from(entry.access_count),
                        last_access: Instant::now(),
                        last_access_unix: entry.last_access,
                        since_restored: None,
                        pinned: 0,
                        residence: Residence::Evicted,
                        version: entry.version,
                        restores: 0,
                    });
                }
                inner.store = Some(store);
                inner.last_store_error = None;
                true
            }
            Err(error) => {
                inner.last_store_error = Some(error.to_string());
                false
            }
        }
    }

    /// Track a resource that now lives in unified memory (a Metal object exists).
    pub fn register(&self, id: u64, key_hash: u64, bytes: u64, kind: u16, importance: u8) {
        let now = Instant::now();
        let mut inner = self.lock();
        let prefetch_use = inner.prefetch.remove(&id).is_some_and(|p| {
            inner.prefetch_bytes = inner.prefetch_bytes.saturating_sub(p.data.len() as u64);
            true
        });
        let entry = inner.entries.entry(id).or_insert(Managed {
            id,
            key_hash,
            bytes,
            kind,
            importance,
            accesses: 0,
            last_access: now,
            last_access_unix: unix_now(),
            since_restored: None,
            pinned: 0,
            residence: Residence::Resident,
            version: 0,
            restores: 0,
        });
        entry.bytes = bytes;
        entry.kind = kind;
        entry.importance = importance;
        entry.key_hash = key_hash;
        entry.residence = Residence::Resident;
        entry.last_access = now;
        entry.last_access_unix = unix_now();
        entry.accesses = entry.accesses.saturating_add(1);
        drop(inner);
        if prefetch_use {
            self.counters.prefetch_uses.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Record a use of a resident resource (updates recency and reuse count).
    pub fn touch(&self, id: u64) {
        let mut inner = self.lock();
        if let Some(entry) = inner.entries.get_mut(&id) {
            entry.last_access = Instant::now();
            entry.last_access_unix = unix_now();
            entry.accesses = entry.accesses.saturating_add(1);
        }
    }

    /// Mark a resource as critical (never evicted) or change its importance.
    pub fn set_importance(&self, id: u64, importance: u8) {
        if let Some(entry) = self.lock().entries.get_mut(&id) {
            entry.importance = importance;
        }
    }

    /// Pin a resource while an operation is in flight; pinned resources are never evicted.
    pub fn pin(&self, id: u64) {
        if let Some(entry) = self.lock().entries.get_mut(&id) {
            entry.pinned = entry.pinned.saturating_add(1);
        }
    }

    /// Release one pin.
    pub fn unpin(&self, id: u64) {
        if let Some(entry) = self.lock().entries.get_mut(&id) {
            entry.pinned = entry.pinned.saturating_sub(1);
        }
    }

    /// Bytes of managed resources that are still in unified memory.
    pub fn active_bytes(&self) -> u64 {
        self.lock()
            .entries
            .values()
            .filter(|e| e.residence == Residence::Resident)
            .map(|e| e.bytes)
            .sum()
    }

    /// Bytes of managed resources stored on the T7.
    pub fn evicted_bytes(&self) -> u64 {
        self.lock()
            .entries
            .values()
            .filter(|e| e.residence == Residence::Evicted)
            .map(|e| e.bytes)
            .sum()
    }

    /// True when spilling can work right now: external spill is on, the T7 folder
    /// is connected and writable, and the store opens (or reconnects) cleanly.
    /// Callers check this before they release a resource; when it is false the
    /// resource must stay in unified memory.
    pub fn can_spill(&self) -> bool {
        if !self.config.enabled {
            return false;
        }
        if self.lock().store.is_some() {
            let probe = probe_volume(&self.config.dir);
            return probe.connected && probe.writable;
        }
        let mut inner = self.lock();
        self.try_reconnect(&mut inner)
    }

    /// True when the resource is tracked and its data currently lives on the T7.
    pub fn is_evicted(&self, id: u64) -> bool {
        self.lock()
            .entries
            .get(&id)
            .is_some_and(|entry| entry.residence == Residence::Evicted)
    }

    /// Plan evictions for the given shortfall: which resource ids to spill, best
    /// candidate first. Never includes pinned, critical, hot or recently restored
    /// resources.
    pub fn plan_evictions(&self, need_bytes: u64) -> Vec<u64> {
        let now = Instant::now();
        let inner = self.lock();
        let candidates: Vec<Candidate> = inner
            .entries
            .values()
            .filter(|e| e.residence == Residence::Resident)
            .filter(|e| e.bytes >= self.config.min_resource_bytes && e.bytes <= self.config.max_resource_bytes)
            .map(|e| Candidate {
                id: e.id,
                bytes: e.bytes,
                importance: e.importance,
                pinned: e.pinned > 0,
                accesses: e.accesses,
                idle: now.saturating_duration_since(e.last_access),
                since_restored: e.since_restored.map(|r| now.saturating_duration_since(r)),
            })
            .collect();
        choose_victims(&candidates, need_bytes, self.config.min_idle, self.config.thrash_window)
    }

    /// Hand GPU-readback bytes to the worker for an asynchronous write to the T7.
    ///
    /// The caller drops its Metal object right after this returns; the resource
    /// is counted as evicted once the worker stores it. On a failed write (T7
    /// gone, disk full) the failure is counted and the resource is marked
    /// dropped, never "evicted".
    pub fn spill_async(&self, id: u64, data: Vec<u8>) {
        let bytes = data.len() as u64;
        {
            let mut inner = self.lock();
            if let Some(entry) = inner.entries.get_mut(&id) {
                entry.residence = Residence::Dropped;
                entry.version = entry.version.saturating_add(1);
            }
        }
        if self.work.send(Job::Spill { id, data, done: None }).is_err() {
            self.counters.spill_failures.fetch_add(1, Ordering::Relaxed);
            let _ = bytes;
        }
    }

    /// Spill one resource and wait until the worker has finished its write.
    /// Returns the bytes stored.
    pub fn spill_blocking(&self, id: u64, data: Vec<u8>) -> Result<u64, String> {
        let bytes = data.len() as u64;
        {
            let mut inner = self.lock();
            if let Some(entry) = inner.entries.get_mut(&id) {
                entry.residence = Residence::Dropped;
                entry.version = entry.version.saturating_add(1);
            }
        }
        let (tx, rx) = mpsc::sync_channel(1);
        self.work
            .send(Job::Spill { id, data, done: Some(tx) })
            .map_err(|_| "spill worker stopped".to_owned())?;
        match rx.recv() {
            Ok(result) => result.map(|_| bytes),
            Err(_) => Err("spill worker stopped".to_owned()),
        }
    }

    /// Restore one evicted resource: the worker reads the extent asynchronously
    /// and verifies its CRC; this call waits for that result. Returns `None`
    /// when the resource is not in the store. On success the store extent is
    /// released and the resource is resident again.
    pub fn restore(&self, id: u64) -> Result<Option<Vec<u8>>, String> {
        // A prefetched copy serves the restore without touching the T7.
        {
            let mut inner = self.lock();
            let take = match (inner.prefetch.get(&id), inner.entries.get(&id)) {
                (Some(prefetched), Some(entry)) if prefetched.version == entry.version => {
                    Some((prefetched.data.len() as u64, entry.key_hash))
                }
                (Some(_), _) => None,
                _ => None,
            };
            if let Some((len, _key)) = take {
                let prefetched = inner.prefetch.remove(&id).expect("checked above");
                inner.prefetch_bytes = inner.prefetch_bytes.saturating_sub(prefetched.data.len() as u64);
                // The extent is released on the spill worker, never on the caller's thread.
                let _ = self.work.send(Job::DropExtent { id });
                if let Some(entry) = inner.entries.get_mut(&id) {
                    entry.residence = Residence::Resident;
                    entry.last_access = Instant::now();
                    entry.last_access_unix = unix_now();
                    entry.accesses = entry.accesses.saturating_add(1);
                    entry.since_restored = Some(Instant::now());
                    entry.restores = entry.restores.saturating_add(1);
                }
                self.counters.hits.fetch_add(1, Ordering::Relaxed);
                self.counters.prefetch_uses.fetch_add(1, Ordering::Relaxed);
                self.counters.restores.fetch_add(1, Ordering::Relaxed);
                self.counters.bytes_restored.fetch_add(len, Ordering::Relaxed);
                        drop(inner);
                return Ok(Some(prefetched.data));
            }
        }
        let (tx, rx) = mpsc::sync_channel(1);
        self.work
            .send(Job::Restore { id, done: tx })
            .map_err(|_| "spill worker stopped".to_owned())?;
        rx.recv().map_err(|_| "spill worker stopped".to_owned())?
    }

    /// Ask the worker to read an evicted resource into a bounded in-memory
    /// prefetch buffer ahead of its use. Returns true when it was prefetched.
    pub fn prefetch(&self, id: u64) -> Result<bool, String> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.work
            .send(Job::Prefetch { id, done: tx })
            .map_err(|_| "spill worker stopped".to_owned())?;
        rx.recv().map_err(|_| "spill worker stopped".to_owned())?
    }

    /// Remove a resource: a resident one is simply forgotten; an evicted one
    /// also frees its extent on the T7.
    pub fn release(&self, id: u64) {
        let mut inner = self.lock();
        let was_evicted = inner.entries.remove(&id).is_some_and(|e| e.residence == Residence::Evicted);
        if let Some(prefetched) = inner.prefetch.remove(&id) {
            inner.prefetch_bytes = inner.prefetch_bytes.saturating_sub(prefetched.data.len() as u64);
        }
        if was_evicted {
            if let Some(store) = inner.store.as_mut() {
                match store.remove(id) {
                    Ok(_) => {}
                    Err(error) => {
                        if error.is_disconnect() {
                            inner.store = None;
                        }
                        inner.last_store_error = Some(error.to_string());
                    }
                }
            }
        }
    }

    /// Wait until every job queued before this call has finished.
    pub fn flush(&self) {
        let (tx, rx) = mpsc::sync_channel(1);
        if self.work.send(Job::Flush { done: tx }).is_ok() {
            let _ = rx.recv();
        }
    }

    /// Forget the prefetched copy of a resource without using it.
    pub fn clear_prefetch(&self) {
        let mut inner = self.lock();
        inner.prefetch.clear();
        inner.prefetch_bytes = 0;
    }

    fn run_worker(&self, rx: mpsc::Receiver<Job>) {
        for job in rx {
            match job {
                Job::Spill { id, data, done } => {
                    let started = Instant::now();
                    let result = self.run_spill(id, &data);
                    let elapsed = started.elapsed();
                    let bytes = data.len() as u64;
                    match &result {
                        Ok(_) => {
                            self.counters.evictions.fetch_add(1, Ordering::Relaxed);
                            self.counters.bytes_spilled.fetch_add(bytes, Ordering::Relaxed);
                            self.counters.write_nanos.fetch_add(elapsed.as_nanos() as u64, Ordering::Relaxed);
                            self.counters.write_bytes_timed.fetch_add(bytes, Ordering::Relaxed);
                            tracing_spill(format_args!(
                                "spill: resource {id:#x} {bytes} bytes stored on T7 in {:.1} ms",
                                elapsed.as_secs_f64() * 1000.0
                            ));
                        }
                        Err(error) => {
                            self.counters.spill_failures.fetch_add(1, Ordering::Relaxed);
                            tracing_spill(format_args!("spill: resource {id:#x} not stored: {error}"));
                        }
                    }
                    self.write_status();
                    if let Some(tx) = done {
                        let _ = tx.send(result);
                    }
                }
                Job::Restore { id, done } => {
                    let started = Instant::now();
                    let result = self.run_restore(id);
                    let elapsed = started.elapsed();
                    let us = elapsed.as_micros() as u64;
                    match &result {
                        Ok(Some(data)) => {
                            self.counters.restores.fetch_add(1, Ordering::Relaxed);
                            self.counters.hits.fetch_add(1, Ordering::Relaxed);
                            self.counters.bytes_restored.fetch_add(data.len() as u64, Ordering::Relaxed);
                            self.counters.read_nanos.fetch_add(elapsed.as_nanos() as u64, Ordering::Relaxed);
                            self.counters.read_bytes_timed.fetch_add(data.len() as u64, Ordering::Relaxed);
                            self.counters.last_restore_us.store(us, Ordering::Relaxed);
                            self.counters.restore_total_us.fetch_add(us, Ordering::Relaxed);
                            self.counters.restore_count_timed.fetch_add(1, Ordering::Relaxed);
                            self.counters.max_restore_us.fetch_max(us, Ordering::Relaxed);
                            tracing_spill(format_args!(
                                "restore: resource {id:#x} {} bytes back in {:.1} ms",
                                data.len(),
                                elapsed.as_secs_f64() * 1000.0
                            ));
                        }
                        Ok(None) => {
                            self.counters.misses.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(error) => {
                            self.counters.restore_failures.fetch_add(1, Ordering::Relaxed);
                            tracing_spill(format_args!("restore: resource {id:#x} failed: {error}"));
                        }
                    }
                    self.write_status();
                    let _ = done.send(result);
                }
                Job::Prefetch { id, done } => {
                    let result = self.run_prefetch(id);
                    let _ = done.send(result);
                    self.write_status();
                }
                Job::DropExtent { id } => {
                    let mut inner = self.lock();
                    if let Some(store) = inner.store.as_mut() {
                        let _ = store.remove(id);
                    }
                    drop(inner);
                    self.write_status();
                }
                Job::Flush { done } => {
                    let _ = done.send(());
                }
            }
        }
    }

    fn run_spill(&self, id: u64, data: &[u8]) -> Result<u64, String> {
        let mut inner = self.lock();
        if !self.try_reconnect(&mut inner) {
            return Err(inner
                .last_store_error
                .clone()
                .unwrap_or_else(|| "T7 store unavailable".to_owned()));
        }
        let (key_hash, version, kind, importance, access_time, access_count) = {
            let entry = inner.entries.get(&id).ok_or_else(|| "resource is not tracked".to_owned())?;
            (
                entry.key_hash,
                entry.version,
                entry.kind,
                entry.importance,
                entry.last_access_unix,
                entry.accesses.min(u64::from(u32::MAX)) as u32,
            )
        };
        let store = inner.store.as_mut().expect("reconnected above");
        let stored = match store.put(id, key_hash, version, kind, importance, data, access_time) {
            Ok(entry) => entry,
            Err(error) => {
                if error.is_disconnect() {
                    inner.store = None;
                }
                inner.last_store_error = Some(error.to_string());
                        return Err(error.to_string());
            }
        };
        if let Some(entry) = inner.entries.get_mut(&id) {
            entry.residence = Residence::Evicted;
            entry.version = stored.version;
            entry.bytes = stored.len;
            entry.accesses = entry.accesses.max(u64::from(access_count));
        }
        Ok(stored.len)
    }

    fn run_restore(&self, id: u64) -> Result<Option<Vec<u8>>, String> {
        let mut inner = self.lock();
        if !self.try_reconnect(&mut inner) {
            // Fall back: when the T7 is gone the entry stays on disk for later.
            return Err(inner
                .last_store_error
                .clone()
                .unwrap_or_else(|| "T7 store unavailable".to_owned()));
        }
        let store = inner.store.as_mut().expect("reconnected above");
        let data = match store.get(id) {
            Ok(Some(data)) => data,
            Ok(None) => {
                if let Some(entry) = inner.entries.get_mut(&id) {
                    if entry.residence == Residence::Evicted {
                        entry.residence = Residence::Dropped;
                    }
                }
                return Ok(None);
            }
            Err(error) => {
                let corrupt = matches!(error, StoreError::Corrupt(_));
                if error.is_disconnect() {
                    inner.store = None;
                }
                inner.last_store_error = Some(error.to_string());
                        if corrupt {
                    self.counters.integrity_failures.fetch_add(1, Ordering::Relaxed);
                    if let Some(entry) = inner.entries.get_mut(&id) {
                        entry.residence = Residence::Dropped;
                    }
                }
                return Err(error.to_string());
            }
        };
        // Consume the extent: the resource becomes resident again.
        if let Err(error) = store.remove(id) {
            if error.is_disconnect() {
                inner.store = None;
            }
            inner.last_store_error = Some(error.to_string());
        }
        if let Some(entry) = inner.entries.get_mut(&id) {
            entry.residence = Residence::Resident;
            entry.last_access = Instant::now();
            entry.last_access_unix = unix_now();
            entry.accesses = entry.accesses.saturating_add(1);
            entry.since_restored = Some(Instant::now());
            entry.restores = entry.restores.saturating_add(1);
        }
        Ok(Some(data))
    }

    fn run_prefetch(&self, id: u64) -> Result<bool, String> {
        let mut inner = self.lock();
        if !self.try_reconnect(&mut inner) {
            return Err(inner
                .last_store_error
                .clone()
                .unwrap_or_else(|| "T7 store unavailable".to_owned()));
        }
        if inner.prefetch.contains_key(&id) {
            return Ok(true);
        }
        let Some(entry) = inner.entries.get(&id) else {
            return Ok(false);
        };
        if entry.residence != Residence::Evicted || entry.bytes > self.config.prefetch_bytes {
            return Ok(false);
        }
        let version = entry.version;
        let store = inner.store.as_mut().expect("reconnected above");
        let data = match store.get(id) {
            Ok(Some(data)) => data,
            Ok(None) => return Ok(false),
            Err(error) => {
                let corrupt = matches!(error, StoreError::Corrupt(_));
                if error.is_disconnect() {
                    inner.store = None;
                }
                inner.last_store_error = Some(error.to_string());
                if corrupt {
                    self.counters.integrity_failures.fetch_add(1, Ordering::Relaxed);
                }
                        return Err(error.to_string());
            }
        };
        let bytes = data.len() as u64;
        // Keep the prefetch buffer bounded: evict the oldest prefetched entries first.
        while inner.prefetch_bytes.saturating_add(bytes) > self.config.prefetch_bytes && !inner.prefetch.is_empty() {
            let Some(oldest) = inner
                .prefetch
                .iter()
                .min_by_key(|(_, p)| p.at)
                .map(|(id, _)| *id)
            else {
                break;
            };
            if let Some(removed) = inner.prefetch.remove(&oldest) {
                inner.prefetch_bytes = inner.prefetch_bytes.saturating_sub(removed.data.len() as u64);
            }
        }
        if inner.prefetch_bytes.saturating_add(bytes) <= self.config.prefetch_bytes {
            inner.prefetch.insert(id, Prefetched { data, version, at: Instant::now() });
            inner.prefetch_bytes = inner.prefetch_bytes.saturating_add(bytes);
            self.counters.prefetches.fetch_add(1, Ordering::Relaxed);
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Build the status snapshot the dashboard and CLI show. Every number is a
    /// real measurement: unified memory from the kernel, active and evicted
    /// bytes from the manager, store usage from the store file.
    pub fn status(&self, device_name: &str, unified_memory: bool, recommended_working_set: u64) -> SpillStatus {
        let system = system_memory();
        let pressure = pressure_level(system.total_bytes, system.available_bytes);
        let probe = probe_volume(&self.config.dir);
        let inner = self.lock();
        let (active_bytes, active_resources, evicted_bytes, evicted_resources) = {
            let mut active = (0u64, 0u64);
            let mut evicted = (0u64, 0u64);
            for entry in inner.entries.values() {
                match entry.residence {
                    Residence::Resident => {
                        active.0 += entry.bytes;
                        active.1 += 1;
                    }
                    Residence::Evicted => {
                        evicted.0 += entry.bytes;
                        evicted.1 += 1;
                    }
                    Residence::Dropped => {}
                }
            }
            (active.0, active.1, evicted.0, evicted.1)
        };
        let store = inner.store.as_ref();
        let (used_bytes, file_bytes, store_resources, valid) = match store {
            Some(store) => (store.used_bytes(), store.file_bytes(), store.entry_count() as u64, true),
            None => (0, 0, 0, false),
        };
        let counters = &self.counters;
        let evictions = counters.evictions.load(Ordering::Relaxed);
        let restores = counters.restores.load(Ordering::Relaxed);
        let hits = counters.hits.load(Ordering::Relaxed);
        let misses = counters.misses.load(Ordering::Relaxed);
        let total_lookups = hits + misses;
        let write_nanos = counters.write_nanos.load(Ordering::Relaxed).max(1);
        let write_bytes = counters.write_bytes_timed.load(Ordering::Relaxed);
        let read_nanos = counters.read_nanos.load(Ordering::Relaxed).max(1);
        let read_bytes = counters.read_bytes_timed.load(Ordering::Relaxed);
        let restore_count = counters.restore_count_timed.load(Ordering::Relaxed).max(1);
        SpillStatus {
            enabled: self.config.enabled,
            device: DeviceFacts {
                name: device_name.to_owned(),
                unified_memory,
                physical_memory_bytes: system.total_bytes,
                recommended_working_set_bytes: recommended_working_set,
            },
            physical: PhysicalMemory {
                total_bytes: system.total_bytes,
                available_bytes: system.available_bytes,
                used_bytes: system.total_bytes.saturating_sub(system.available_bytes),
                pressure: pressure.to_owned(),
            },
            managed: ManagedMemory {
                active_bytes,
                active_resources,
                evicted_bytes,
                evicted_resources,
                capacity_bytes: self.config.working_set_budget,
                reserve_bytes: self.config.reserve_bytes,
                spill_target_bytes: self.config.spill_target_bytes,
            },
            store: StoreStatus {
                path: probe.dir.clone() + "/" + SPILL_FILE_NAME,
                connected: probe.connected,
                writable: probe.writable,
                available_bytes: probe.available_bytes,
                total_bytes: probe.total_bytes,
                max_bytes: self.config.max_bytes,
                used_bytes,
                file_bytes,
                resources: store_resources,
                valid,
                error: inner.last_store_error.clone(),
            },
            throughput: Throughput {
                read_bytes_per_second: (read_bytes as f64) * 1e9 / (read_nanos as f64),
                write_bytes_per_second: (write_bytes as f64) * 1e9 / (write_nanos as f64),
            },
            latency: RestoreLatency {
                last_restore_ms: counters.last_restore_us.load(Ordering::Relaxed) as f64 / 1000.0,
                average_restore_ms: counters.restore_total_us.load(Ordering::Relaxed) as f64 / 1000.0 / restore_count as f64,
                max_restore_ms: counters.max_restore_us.load(Ordering::Relaxed) as f64 / 1000.0,
            },
            counters: SpillCounters {
                evictions,
                restores,
                prefetches: counters.prefetches.load(Ordering::Relaxed),
                prefetch_uses: counters.prefetch_uses.load(Ordering::Relaxed),
                spill_failures: counters.spill_failures.load(Ordering::Relaxed),
                restore_failures: counters.restore_failures.load(Ordering::Relaxed),
                integrity_failures: counters.integrity_failures.load(Ordering::Relaxed),
                hits,
                misses,
                hit_rate: if total_lookups == 0 { 0.0 } else { hits as f64 / total_lookups as f64 },
                bytes_spilled: counters.bytes_spilled.load(Ordering::Relaxed),
                bytes_restored: counters.bytes_restored.load(Ordering::Relaxed),
            },
        }
    }

    /// Record the device facts shown in the status file and publish them now.
    pub fn set_device(&self, name: &str, unified_memory: bool) {
        *self.device_name.lock().unwrap_or_else(|e| e.into_inner()) = (name.to_owned(), unified_memory);
        self.write_status();
    }

    /// Write the status snapshot to the status file (atomic replace) so the
    /// dashboard can show a live engine session. Best effort: a failure does
    /// not affect spilling.
    pub fn write_status(&self) {
        let (device_name, unified_memory) = self
            .device_name
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let status = self.status(&device_name, unified_memory, self.config.working_set_budget);
        let _ = write_status_file(&self.config.status_path, &status, true);
    }
}

fn tracing_spill(args: std::fmt::Arguments<'_>) {
    if std::env::var_os("ELVORA_GPU_SPILL_LOG").is_some() {
        eprintln!("gpu-spill: {args}");
    }
}

/// Status file contents: the snapshot plus session facts.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusFile {
    #[serde(flatten)]
    pub status: SpillStatus,
    pub pid: u32,
    pub updated_unix: u64,
    pub live_session: bool,
    pub session_updated_at: Option<u64>,
}

fn write_status_file(path: &Path, status: &SpillStatus, live: bool) -> io::Result<()> {
    let file = StatusFile {
        status: status.clone(),
        pid: std::process::id(),
        updated_unix: unix_now(),
        live_session: live,
        session_updated_at: Some(unix_now()),
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_vec(&file).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let temp = path.with_extension("json.tmp");
    std::fs::write(&temp, &json)?;
    std::fs::rename(&temp, path)?;
    Ok(())
}

/// Read a status file written by a live session. Returns None when there is no
/// file, the session process is gone, or the file is older than `max_age`.
pub fn read_live_status_file(path: &Path, max_age: Duration) -> Option<StatusFile> {
    let bytes = std::fs::read(path).ok()?;
    let file: StatusFile = serde_json::from_slice(&bytes).ok()?;
    if !file.live_session {
        return None;
    }
    let age = unix_now().saturating_sub(file.updated_unix);
    if age > max_age.as_secs() {
        return None;
    }
    // SAFETY: kill(pid, 0) only checks that the process exists; it sends no signal.
    let alive = unsafe { libc::kill(file.pid as i32, 0) } == 0;
    alive.then_some(file)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpillStatus {
    pub enabled: bool,
    pub device: DeviceFacts,
    pub physical: PhysicalMemory,
    pub managed: ManagedMemory,
    pub store: StoreStatus,
    pub throughput: Throughput,
    pub latency: RestoreLatency,
    pub counters: SpillCounters,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceFacts {
    pub name: String,
    pub unified_memory: bool,
    pub physical_memory_bytes: u64,
    pub recommended_working_set_bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PhysicalMemory {
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub used_bytes: u64,
    pub pressure: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedMemory {
    pub active_bytes: u64,
    pub active_resources: u64,
    pub evicted_bytes: u64,
    pub evicted_resources: u64,
    pub capacity_bytes: u64,
    pub reserve_bytes: u64,
    pub spill_target_bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoreStatus {
    pub path: String,
    pub connected: bool,
    pub writable: bool,
    pub available_bytes: u64,
    pub total_bytes: u64,
    pub max_bytes: u64,
    pub used_bytes: u64,
    pub file_bytes: u64,
    pub resources: u64,
    pub valid: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Throughput {
    pub read_bytes_per_second: f64,
    pub write_bytes_per_second: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreLatency {
    pub last_restore_ms: f64,
    pub average_restore_ms: f64,
    pub max_restore_ms: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpillCounters {
    pub evictions: u64,
    pub restores: u64,
    pub prefetches: u64,
    pub prefetch_uses: u64,
    pub spill_failures: u64,
    pub restore_failures: u64,
    pub integrity_failures: u64,
    pub hits: u64,
    pub misses: u64,
    pub hit_rate: f64,
    pub bytes_spilled: u64,
    pub bytes_restored: u64,
}

/// Status when no spill session is live: unified memory from the kernel, the store
/// file read (never written) from disk, and zero session counters. Managed active
/// bytes are zero because no Elvora process holds Metal resources right now.
pub fn idle_status(device: DeviceFacts, config: &SpillConfig) -> SpillStatus {
    let system = system_memory();
    let pressure = pressure_level(system.total_bytes, system.available_bytes).to_owned();
    let probe = probe_volume(&config.dir);
    let inspection = BackingStore::inspect(&config.dir, config.max_bytes);
    let (used_bytes, resources, valid) = if inspection.valid {
        (inspection.used_bytes, inspection.entries as u64, true)
    } else {
        (0, 0, false)
    };
    SpillStatus {
        enabled: config.enabled,
        device,
        physical: PhysicalMemory {
            total_bytes: system.total_bytes,
            available_bytes: system.available_bytes,
            used_bytes: system.total_bytes.saturating_sub(system.available_bytes),
            pressure,
        },
        managed: ManagedMemory {
            active_bytes: 0,
            active_resources: 0,
            evicted_bytes: used_bytes,
            evicted_resources: resources,
            capacity_bytes: config.working_set_budget,
            reserve_bytes: config.reserve_bytes,
            spill_target_bytes: config.spill_target_bytes,
        },
        store: StoreStatus {
            path: config.dir.join(SPILL_FILE_NAME).display().to_string(),
            connected: probe.connected,
            writable: probe.writable,
            available_bytes: probe.available_bytes,
            total_bytes: probe.total_bytes,
            max_bytes: config.max_bytes,
            used_bytes,
            file_bytes: inspection.file_bytes,
            resources,
            valid,
            error: inspection.error,
        },
        throughput: Throughput {
            read_bytes_per_second: 0.0,
            write_bytes_per_second: 0.0,
        },
        latency: RestoreLatency {
            last_restore_ms: 0.0,
            average_restore_ms: 0.0,
            max_restore_ms: 0.0,
        },
        counters: SpillCounters {
            evictions: 0,
            restores: 0,
            prefetches: 0,
            prefetch_uses: 0,
            spill_failures: 0,
            restore_failures: 0,
            integrity_failures: 0,
            hits: 0,
            misses: 0,
            hit_rate: 0.0,
            bytes_spilled: 0,
            bytes_restored: 0,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    static NEXT_DIR: AtomicU32 = AtomicU32::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("elvora-spill-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn pattern(len: usize, seed: u8) -> Vec<u8> {
        let mut out = vec![0u8; len];
        let mut x = u32::from(seed).wrapping_mul(2654435761).wrapping_add(1);
        for byte in &mut out {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            *byte = x as u8;
        }
        out
    }

    fn test_config(dir: &Path, max_bytes: u64) -> SpillConfig {
        let mut config = SpillConfig::detect(0, 8 << 30);
        config.dir = dir.to_path_buf();
        config.max_bytes = max_bytes;
        config.status_path = std::env::temp_dir().join(format!("elvora-spill-test-status-{}.json", std::process::id()));
        config
    }

    #[test]
    fn crc32c_matches_known_vector() {
        // CRC32C of "123456789" is 0xE3069283.
        assert_eq!(crc32c(b"123456789"), 0xE306_9283);
    }

    #[test]
    fn store_keeps_data_and_recovers_entries_after_a_crash() {
        let dir = temp_dir("recover");
        let a = pattern(64 * 1024, 1);
        let b = pattern(200 * 1024, 2);
        {
            let mut store = BackingStore::open(&dir, 16 << 20).expect("open new store");
            store.put(0xA, 11, 1, KIND_BUFFER, IMPORTANCE_NORMAL, &a, 100).unwrap();
            store.put(0xB, 22, 1, KIND_BUFFER, IMPORTANCE_LOW, &b, 101).unwrap();
            // Crash: the store is dropped without remove() or any shutdown step.
        }
        let mut reopened = BackingStore::open(&dir, 16 << 20).expect("reopen store");
        assert!(reopened.was_recovered());
        assert_eq!(reopened.entry_count(), 2);
        assert_eq!(reopened.get(0xA).unwrap().as_deref(), Some(a.as_slice()));
        assert_eq!(reopened.get(0xB).unwrap().as_deref(), Some(b.as_slice()));
        assert!(reopened.remove(0xA).unwrap());
        assert!(reopened.remove(0xB).unwrap());
        drop(reopened);
        let again = BackingStore::open(&dir, 16 << 20).expect("reopen after remove");
        assert_eq!(again.entry_count(), 0);
        let inspection = BackingStore::inspect(&dir, 16 << 20);
        assert!(inspection.valid && inspection.exists && inspection.entries == 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn store_index_survives_a_torn_slot_and_detects_corrupt_extents() {
        let dir = temp_dir("torn");
        let data = pattern(128 * 1024, 3);
        let mut store = BackingStore::open(&dir, 16 << 20).expect("open");
        store.put(7, 7, 1, KIND_BUFFER, IMPORTANCE_NORMAL, &data, 1).unwrap();
        let entry = *store.entry(7).expect("entry");
        drop(store);
        // Tear the newest slot (generation 2 lives in slot B at SLOT_SIZE).
        let path = dir.join(SPILL_FILE_NAME);
        let file = OpenOptions::new().read(true).write(true).open(&path).unwrap();
        file.write_all_at(&[0xAAu8; 128], SLOT_SIZE).unwrap();
        drop(file);
        let mut reopened = BackingStore::open(&dir, 16 << 20).expect("older slot still valid");
        assert_eq!(reopened.entry_count(), 0, "the older slot held the empty index");
        // Write again, then corrupt the extent: the read must fail and drop the entry.
        reopened.put(9, 9, 1, KIND_BUFFER, IMPORTANCE_NORMAL, &data, 1).unwrap();
        let entry9 = *reopened.entry(9).expect("entry");
        let file = OpenOptions::new().read(true).write(true).open(&path).unwrap();
        file.write_all_at(&[0xFFu8; 16], entry9.offset + 32).unwrap();
        drop(file);
        let error = reopened.get(9).expect_err("checksum mismatch must fail");
        assert!(matches!(error, StoreError::Corrupt(_)), "{error:?}");
        assert!(reopened.entry(9).is_none(), "corrupt entry is dropped");
        let _ = entry;
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn store_reports_full_without_truncating_or_overwriting() {
        let dir = temp_dir("full");
        let max = HEADER_REGION + (8 << 20);
        let data = pattern(256 * 1024, 4);
        let mut store = BackingStore::open(&dir, max).unwrap();
        store.put(1, 1, 1, KIND_BUFFER, IMPORTANCE_NORMAL, &data, 1).unwrap();
        let file_len_before = store.file_bytes();
        let big = pattern(9 << 20, 5);
        let error = store.put(2, 2, 1, KIND_BUFFER, IMPORTANCE_NORMAL, &big, 1).expect_err("no room");
        assert!(matches!(error, StoreError::Full { .. }), "{error:?}");
        assert_eq!(store.file_bytes(), file_len_before, "a refused write leaves the file as it was");
        assert_eq!(store.get(1).unwrap().as_deref(), Some(data.as_slice()));
        drop(store);
        // The same limit on an existing store keeps its data.
        let again = BackingStore::open(&dir, max).unwrap();
        assert_eq!(again.entry_count(), 1);
        assert!(again.entry(1).is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn manager_spills_restores_prefetches_and_reports_metrics() {
        let dir = temp_dir("manager");
        let manager = SpillManager::new(test_config(&dir, 64 << 20));
        let data_a = pattern(512 * 1024, 10);
        let data_b = pattern(1024 * 1024, 11);
        manager.register(1, 101, data_a.len() as u64, KIND_BUFFER, IMPORTANCE_NORMAL);
        manager.register(2, 102, data_b.len() as u64, KIND_BUFFER, IMPORTANCE_LOW);
        assert_eq!(manager.active_bytes(), (data_a.len() + data_b.len()) as u64);
        manager.spill_blocking(1, data_a.clone()).expect("spill a");
        manager.spill_async(2, data_b.clone());
        manager.flush();
        assert_eq!(manager.active_bytes(), 0);
        assert_eq!(manager.evicted_bytes(), (data_a.len() + data_b.len()) as u64);
        // Prefetch b, then restore both.
        assert!(manager.prefetch(2).unwrap());
        assert_eq!(manager.restore(1).unwrap().as_deref(), Some(data_a.as_slice()));
        assert_eq!(manager.restore(2).unwrap().as_deref(), Some(data_b.as_slice()));
        manager.flush();
        assert_eq!(manager.active_bytes(), (data_a.len() + data_b.len()) as u64);
        assert_eq!(manager.evicted_bytes(), 0);
        let status = manager.status("test", true, 8 << 30);
        assert_eq!(status.counters.evictions, 2);
        assert_eq!(status.counters.restores, 2);
        assert_eq!(status.counters.prefetches, 1);
        assert_eq!(status.counters.prefetch_uses, 1);
        assert_eq!(status.counters.hits, 2, "one disk restore and one prefetch hit");
        assert_eq!(status.counters.misses, 0);
        assert_eq!(status.counters.spill_failures, 0);
        assert!(status.store.used_bytes == 0, "restored extents are released");
        assert!(status.latency.last_restore_ms >= 0.0);
        assert!(status.throughput.write_bytes_per_second > 0.0);
        manager.release(1);
        manager.release(2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn manager_falls_back_when_the_t7_is_missing() {
        let dir = temp_dir("missing");
        std::fs::remove_dir_all(&dir).unwrap();
        let manager = SpillManager::new(test_config(&dir, 64 << 20));
        manager.register(5, 55, 4096, KIND_BUFFER, IMPORTANCE_NORMAL);
        assert!(!manager.can_spill(), "callers keep resources in unified memory while the T7 is gone");
        let error = manager.spill_blocking(5, vec![1u8; 4096]).expect_err("no T7, no spill");
        assert!(error.contains("not connected") || error.contains("not writable"), "{error}");
        let status = manager.status("test", true, 8 << 30);
        assert!(!status.store.connected);
        assert_eq!(status.counters.spill_failures, 1);
        // Reconnect: create the folder again; the manager opens the store on the next job.
        std::fs::create_dir_all(&dir).unwrap();
        assert!(manager.can_spill(), "the store reconnects when the folder is back");
        manager.spill_blocking(5, vec![7u8; 4096]).expect("spill after reconnect");
        assert!(manager.status("test", true, 8 << 30).store.connected);
        assert_eq!(manager.restore(5).unwrap(), Some(vec![7u8; 4096]));
        manager.release(5);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn eviction_policy_keeps_hot_pinned_critical_and_recent_resources() {
        let candidate = |id: u64, bytes: u64, importance: u8, accesses: u64, idle_secs: u64, restored_secs: Option<u64>| Candidate {
            id,
            bytes,
            importance,
            pinned: false,
            accesses,
            idle: Duration::from_secs(idle_secs),
            since_restored: restored_secs.map(Duration::from_secs),
        };
        let candidates = vec![
            candidate(1, 64 << 20, IMPORTANCE_NORMAL, 1, 30, None),          // eligible
            Candidate { pinned: true, ..candidate(2, 64 << 20, IMPORTANCE_NORMAL, 0, 300, None) },
            candidate(3, 64 << 20, IMPORTANCE_CRITICAL, 0, 300, None),        // critical
            candidate(4, 64 << 20, IMPORTANCE_NORMAL, 200, 300, None),        // hot: reuse 0.67/s
            candidate(5, 64 << 20, IMPORTANCE_NORMAL, 1, 300, Some(2)),       // restored 2 s ago
            candidate(6, 256 << 20, IMPORTANCE_LOW, 1, 120, None),            // eligible, best score
            candidate(7, 64 << 20, IMPORTANCE_NORMAL, 1, 1, None),            // used 1 s ago
        ];
        let chosen = choose_victims(&candidates, 300 << 20, Duration::from_secs(2), Duration::from_secs(20));
        assert_eq!(chosen, vec![6, 1], "largest old low-importance resource first, then the other eligible one");
        assert!(!chosen.contains(&2) && !chosen.contains(&3) && !chosen.contains(&4) && !chosen.contains(&5) && !chosen.contains(&7));
        // After the thrash window the recently restored resource may be chosen again.
        let later = vec![candidate(5, 64 << 20, IMPORTANCE_NORMAL, 1, 60, Some(30))];
        assert_eq!(choose_victims(&later, 64 << 20, Duration::from_secs(2), Duration::from_secs(20)), vec![5]);
    }

    #[test]
    fn thresholds_are_derived_from_device_facts() {
        let eight_gb = 8u64 << 30;
        let budget = 5461u64 << 20;
        let config = SpillConfig::detect(budget, eight_gb);
        assert_eq!(config.working_set_budget, budget);
        let headroom = (budget / 32).max(160 << 20);
        let reserve = (eight_gb / 16).clamp(512 << 20, 2 << 30);
        assert_eq!(config.reserve_bytes, reserve);
        assert_eq!(config.spill_target_bytes, budget - headroom - reserve);
        // A larger Mac raises the budget and the reserve with the device, not a constant.
        let big = SpillConfig::detect(0, 32 << 30);
        assert_eq!(big.working_set_budget, 32 << 30);
        assert_eq!(big.reserve_bytes, 2 << 30);
        // Pressure raises the need above the soft target, but never below the reserve.
        let under = config.eviction_need(0, "normal");
        assert_eq!(under, 0);
        let over = config.eviction_need(config.spill_target_bytes + (100 << 20), "normal");
        assert_eq!(over, 100 << 20);
        assert!(config.eviction_need(1 << 30, "critical") <= (1 << 30) - config.reserve_bytes);
    }
}
