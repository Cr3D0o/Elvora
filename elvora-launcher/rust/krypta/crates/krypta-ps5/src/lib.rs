//! Read-only inspection of PS5 SELF containers.
//!
//! A PS5 `eboot.bin` is normally a SELF container around an ELF64 image. KRYPTA only reads the
//! file: it hashes the container, asks `elvora-self` to unwrap it, and reports the resulting
//! ELF's header facts. Plain ELF and encrypted/refused containers are reported as errors rather
//! than being mistaken for inspectable images.

use krypta_core::hash_bytes;
use serde::Serialize;
use std::fs;
use std::io::Read;
use std::path::Path;

/// The largest container this inspector will load into memory.
///
/// `elvora-self` needs the whole container and the unwrapped image in memory; PS5 `eboot.bin`
/// files are tens of megabytes, so this leaves ample headroom without allowing a stray path to
/// exhaust the machine.
pub const MAX_CONTAINER_BYTES: u64 = 512 * 1024 * 1024;

// `elvora-self` permits up to 64 MiB of alignment padding when it builds the ELF.
const MAX_ELF_BYTES: u64 = MAX_CONTAINER_BYTES + 64 * 1024 * 1024;

const SELF_MAGIC: u32 = 0x1D3D_154F;
const SELF_MAGIC_KERNEL: u32 = 0xEEF5_1454;
const ELF_HEADER_SIZE: usize = 0x40;
const PROGRAM_HEADER_SIZE: usize = 56;
const PT_LOAD: u32 = 1;

fn too_large(path: &Path, bytes: u64) -> String {
    format!(
        "{} is {bytes} bytes; PS5 SELF inspection is limited to {} bytes",
        path.display(),
        MAX_CONTAINER_BYTES
    )
}

/// What a SELF inspection found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Ps5Report {
    /// The inspected path as displayed; non-UTF-8 paths are represented lossily.
    pub path: String,
    /// The container's size in bytes.
    pub bytes: u64,
    /// SHA-256 of the container.
    pub sha256: String,
    /// `SELF` or `kernel SELF`; these are the two container magics `elvora-self` accepts.
    pub self_kind: String,
    /// The ELF image inside the container.
    pub elf: ElfReport,
}

/// Header facts and hashes for the ELF produced by unwrapping a PS5 SELF.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ElfReport {
    /// The unwrapped image's size in bytes.
    pub bytes: u64,
    /// SHA-256 of the unwrapped image.
    pub sha256: String,
    /// `ELF64` for every image this inspector accepts.
    pub class: String,
    /// `little` for every image this inspector accepts.
    pub endianness: String,
    /// The ELF `e_type` value, such as `0xfe10` for a PS5 executable.
    pub kind: String,
    /// The ELF `e_machine` value.
    pub machine_id: u16,
    /// A readable machine name when the value is one this crate knows.
    pub machine: String,
    /// The ELF entry point.
    pub entry: u64,
    /// The number of program headers.
    pub program_headers: u16,
    /// The number of `PT_LOAD` program headers.
    pub load_segments: u16,
}

/// Inspect a PS5 SELF container without writing anything.
///
/// Returns a refusal for a plain file, a file too large to inspect safely, or a container that
/// `elvora-self` refuses. The input is never modified.
pub fn inspect(path: &Path) -> Result<Ps5Report, String> {
    let metadata =
        fs::metadata(path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    if !metadata.is_file() {
        return Err(format!("{} is not a file", path.display()));
    }
    if metadata.len() > MAX_CONTAINER_BYTES {
        return Err(too_large(path, metadata.len()));
    }

    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    fs::File::open(path)
        .and_then(|file| file.take(MAX_CONTAINER_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    if bytes.len() as u64 > MAX_CONTAINER_BYTES {
        return Err(too_large(path, bytes.len() as u64));
    }
    if !elvora_self::is_container(&bytes) {
        let magic = bytes
            .get(..4)
            .map(|value| u32::from_le_bytes([value[0], value[1], value[2], value[3]]))
            .unwrap_or(0);
        return Err(format!(
            "{} is not a SELF container (leading value 0x{magic:08x})",
            path.display()
        ));
    }

    let self_kind = match u32_at(&bytes, 0) {
        SELF_MAGIC => "SELF",
        SELF_MAGIC_KERNEL => "kernel SELF",
        _ => return Err(format!("{} has an unrecognised SELF magic", path.display())),
    }
    .to_string();
    let container_sha256 = hash_bytes(&bytes);
    let unwrapped = elvora_self::unwrap(&bytes)
        .map_err(|error| format!("{} cannot be unwrapped: {error}", path.display()))?;
    if unwrapped.len() as u64 > MAX_ELF_BYTES {
        return Err(format!(
            "{} unwraps to {} bytes; PS5 SELF inspection is limited to {} ELF bytes",
            path.display(),
            unwrapped.len(),
            MAX_ELF_BYTES
        ));
    }
    let elf = summarize_elf(&unwrapped)
        .map_err(|error| format!("{} produced an invalid ELF: {error}", path.display()))?;

    Ok(Ps5Report {
        path: path.display().to_string(),
        bytes: bytes.len() as u64,
        sha256: container_sha256,
        self_kind,
        elf,
    })
}

fn u16_at(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([data[at], data[at + 1]])
}

fn u32_at(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
}

fn u64_at(data: &[u8], at: usize) -> u64 {
    u64::from_le_bytes([
        data[at],
        data[at + 1],
        data[at + 2],
        data[at + 3],
        data[at + 4],
        data[at + 5],
        data[at + 6],
        data[at + 7],
    ])
}

fn summarize_elf(data: &[u8]) -> Result<ElfReport, String> {
    if data.len() < ELF_HEADER_SIZE {
        return Err("file is shorter than an ELF64 header".to_string());
    }
    if &data[..4] != b"\x7fELF" {
        return Err("not an ELF file".to_string());
    }
    if data[4] != 2 {
        return Err("only ELF64 images are supported".to_string());
    }
    if data[5] != 1 {
        return Err("only little-endian images are supported".to_string());
    }

    let kind = u16_at(data, 16);
    let machine_id = u16_at(data, 18);
    let entry = u64_at(data, 24);
    let program_offset = u64_at(data, 32);
    let entry_size = u16_at(data, 54) as usize;
    let count = u16_at(data, 56);
    if count > 0 && entry_size < PROGRAM_HEADER_SIZE {
        return Err("program header is smaller than ELF64's".to_string());
    }
    let table_size = (count as usize)
        .checked_mul(entry_size)
        .ok_or_else(|| "program header table is too large".to_string())?;
    let table_start = usize::try_from(program_offset)
        .map_err(|_| "program header table is outside the file".to_string())?;
    let table_end = table_start
        .checked_add(table_size)
        .ok_or_else(|| "program header table is outside the file".to_string())?;
    if table_end > data.len() {
        return Err("program header table is outside the file".to_string());
    }

    let mut load_segments = 0;
    for index in 0..count as usize {
        let at = table_start + index * entry_size;
        if u32_at(data, at) == PT_LOAD {
            load_segments += 1;
        }
    }

    Ok(ElfReport {
        bytes: data.len() as u64,
        sha256: hash_bytes(data),
        class: "ELF64".to_string(),
        endianness: "little".to_string(),
        kind: format!("0x{kind:04x}"),
        machine_id,
        machine: match machine_id {
            0x3e => "x86-64",
            _ => "unknown",
        }
        .to_string(),
        entry,
        program_headers: count,
        load_segments,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    include!("../tests/support/mod.rs");

    fn scratch(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let directory =
            std::env::temp_dir().join(format!("krypta-ps5-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("eboot.bin");
        let mut file = fs::File::create(&path).unwrap();
        file.write_all(bytes).unwrap();
        drop(file);
        path
    }

    #[test]
    fn inspects_a_synthetic_self_without_writing_beside_it() {
        let path = scratch("valid", &synthetic_self());
        let before = fs::read(&path).unwrap();
        let report = inspect(&path).expect("inspect synthetic SELF");
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(report.self_kind, "SELF");
        assert_eq!(report.bytes, 0x480);
        assert_eq!(report.sha256, hash_bytes(&before));
        assert_eq!(report.elf.class, "ELF64");
        assert_eq!(report.elf.endianness, "little");
        assert_eq!(report.elf.kind, "0xfe10");
        assert_eq!(report.elf.machine_id, 0x3e);
        assert_eq!(report.elf.machine, "x86-64");
        assert_eq!(report.elf.entry, 0x1000);
        assert_eq!(report.elf.program_headers, 1);
        assert_eq!(report.elf.load_segments, 1);
        assert_eq!(report.elf.bytes, 0x450);
        assert_eq!(report.elf.sha256.len(), 64);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn accepts_the_kernel_self_magic() {
        let path = scratch("kernel", &synthetic_self_with_magic(SELF_MAGIC_KERNEL));
        let report = inspect(&path).expect("inspect kernel SELF");
        assert_eq!(report.self_kind, "kernel SELF");
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn refuses_a_plain_file_and_a_truncated_self() {
        let plain = scratch("plain", b"not a SELF container");
        let error = inspect(&plain).unwrap_err();
        assert!(error.contains("not a SELF container"), "{error}");
        fs::remove_dir_all(plain.parent().unwrap()).unwrap();

        let truncated = scratch("truncated", &synthetic_self()[..0x40]);
        let error = inspect(&truncated).unwrap_err();
        assert!(error.contains("cannot be unwrapped"), "{error}");
        fs::remove_dir_all(truncated.parent().unwrap()).unwrap();

        let mut zero_headers = synthetic_self();
        zero_headers[0x138..0x13a].copy_from_slice(&0u16.to_le_bytes());
        let zero_headers = scratch("zero-headers", &zero_headers);
        let error = inspect(&zero_headers).unwrap_err();
        assert!(error.contains("cannot be unwrapped"), "{error}");
        fs::remove_dir_all(zero_headers.parent().unwrap()).unwrap();
    }

    #[test]
    fn refuses_a_missing_file() {
        let error = inspect(Path::new("/nonexistent/krypta-ps5/eboot.bin")).unwrap_err();
        assert!(error.contains("cannot read"), "{error}");
    }

    #[test]
    fn refuses_a_container_over_the_size_limit() {
        let directory =
            std::env::temp_dir().join(format!("krypta-ps5-too-large-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("eboot.bin");
        let file = fs::File::create(&path).unwrap();
        file.set_len(MAX_CONTAINER_BYTES + 1).unwrap();
        drop(file);
        let error = inspect(&path).unwrap_err();
        assert!(error.contains("limited to"), "{error}");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn counts_program_headers_and_load_segments() {
        let mut elf = vec![0u8; 0x100];
        elf[..4].copy_from_slice(b"\x7fELF");
        elf[4] = 2;
        elf[5] = 1;
        elf[6] = 1;
        elf[16..18].copy_from_slice(&0xfe10u16.to_le_bytes());
        elf[18..20].copy_from_slice(&0x3eu16.to_le_bytes());
        elf[24..32].copy_from_slice(&0x1000u64.to_le_bytes());
        elf[32..40].copy_from_slice(&0x40u64.to_le_bytes());
        elf[52..54].copy_from_slice(&64u16.to_le_bytes());
        elf[54..56].copy_from_slice(&56u16.to_le_bytes());
        elf[56..58].copy_from_slice(&2u16.to_le_bytes());
        elf[0x40..0x44].copy_from_slice(&PT_LOAD.to_le_bytes());
        elf[0x40 + PROGRAM_HEADER_SIZE..0x40 + PROGRAM_HEADER_SIZE + 4]
            .copy_from_slice(&4u32.to_le_bytes());

        let summary = summarize_elf(&elf).expect("two program headers");
        assert_eq!(summary.program_headers, 2);
        assert_eq!(summary.load_segments, 1);
        assert_eq!(summary.machine_id, 0x3e);
    }
}
