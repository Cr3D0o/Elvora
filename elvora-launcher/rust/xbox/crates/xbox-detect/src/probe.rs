//! Bounded, read-only asset probing for the native-start diagnostic.
//!
//! The RPF9 table of contents is enciphered, so this probe follows the existing carver: it
//! validates one RPF9 header, scans a small compressed prefix, and tries only recognized resource
//! kinds. It accepts a result only after a real decoder returns a structure. It never writes,
//! never guesses a key, and never claims that every package asset was decoded.
//!
//! One successful decode is evidence that the read-only asset path works on this package. It is
//! not a full extraction and it is not proof that the title requested the same asset.

use crate::{asset, carve, decode, rpf};
use binary_reader::BinaryReader;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

/// A bounded probe uses these limits. A larger package can contain a decodable asset outside the
/// prefix; that is reported as a bounded miss, never as a pass.
pub const MAX_ARCHIVES: usize = 8;
pub const MAX_SCAN_BYTES: u64 = 8 << 20;
pub const MAX_STREAM_BYTES: u64 = 4 << 20;
pub const MAX_RESOURCE_BYTES: u64 = 8 << 20;
pub const MAX_CHUNKS: usize = 8;
const MAX_DEPTH: usize = 4;
const MAX_ENTRIES: usize = 4096;

/// The first real asset decoded by a bounded probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetProbe {
    pub archive: PathBuf,
    /// Archive offset of the first zlib stream in the decoded resource.
    pub stream: u64,
    /// Decoder family, not a file name.
    pub kind: &'static str,
    /// What the decoder actually returned.
    pub description: String,
    pub inflated: u64,
    pub chunks: usize,
    /// Compressed payload bytes examined in this archive.
    pub scanned: u64,
    /// Total streams indexed in the examined prefix.
    pub streams: usize,
    /// True when the archive has more payload after `scanned`.
    pub limit_reached: bool,
}

impl AssetProbe {
    /// A stable label for the native-start I ASSET line.
    pub fn label(&self) -> &'static str {
        "READY"
    }
}

/// A failed probe with a reason suitable for a diagnostic line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetProbeError {
    pub message: String,
}

impl fmt::Display for AssetProbeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for AssetProbeError {}

/// Probes one package file, or the .rpf files below a package directory.
///
/// The directory walk is entry- and depth-bounded. At most [`MAX_ARCHIVES`] archives are tried,
/// and each archive is scanned for at most [`MAX_SCAN_BYTES`] compressed payload bytes. A
/// decodable asset outside those bounds returns an explicit bounded miss.
pub fn probe_package(root: &Path) -> Result<AssetProbe, AssetProbeError> {
    let metadata = fs::symlink_metadata(root).map_err(|error| AssetProbeError {
        message: format!("cannot inspect {}: {error}", root.display()),
    })?;
    if metadata.file_type().is_symlink() {
        return Err(AssetProbeError {
            message: format!(
                "{} is a symbolic link; refusing to follow it",
                root.display()
            ),
        });
    }

    let (archives, walk_truncated) = if metadata.is_file() {
        if extension_is_rpf(root) {
            (vec![root.to_path_buf()], false)
        } else {
            (Vec::new(), false)
        }
    } else {
        find_archives(root)
    };

    if archives.is_empty() {
        let bound = if walk_truncated {
            " within the directory scan bound"
        } else {
            ""
        };
        return Err(AssetProbeError {
            message: format!("no .rpf package under {}{bound}", root.display()),
        });
    }

    let tried = archives.len().min(MAX_ARCHIVES);
    let mut failures = Vec::new();
    for archive in archives.iter().take(tried) {
        match probe_archive(archive) {
            Ok(probe) => return Ok(probe),
            Err(reason) => failures.push(format!("{}: {reason}", archive.display())),
        }
    }

    let archive_word = if tried == 1 { "archive" } else { "archives" };
    let mut message = format!(
        "no decodable asset in {tried} RPF {archive_word}; each was scanned for at most {MAX_SCAN_BYTES} compressed bytes"
    );
    if archives.len() > tried {
        message.push_str(&format!(
            "; {} more archive(s) were not tried",
            archives.len() - tried
        ));
    }
    if !failures.is_empty() {
        message.push_str(": ");
        message.push_str(&failures.join("; "));
    }
    Err(AssetProbeError { message })
}

/// Probes one RPF9 archive with the default scan bound.
pub fn probe_archive(path: &Path) -> Result<AssetProbe, String> {
    probe_archive_with_budget(path, MAX_SCAN_BYTES)
}

/// Probes one RPF9 archive. `scan_budget` is the maximum compressed payload prefix examined.
pub fn probe_archive_with_budget(path: &Path, scan_budget: u64) -> Result<AssetProbe, String> {
    if scan_budget == 0 {
        return Err("scan budget is zero".to_owned());
    }
    let mut reader =
        BinaryReader::open(path).map_err(|error| format!("cannot open archive: {error}"))?;
    let header = rpf::read_at(&mut reader, 0)
        .map_err(|error| format!("cannot read RPF9 header: {error}"))?
        .ok_or_else(|| "not an RPF9 archive".to_owned())?;
    if !header.is_valid() {
        let failed: Vec<&str> = header
            .checks()
            .iter()
            .filter_map(|(name, passed)| (!passed).then_some(*name))
            .collect();
        return Err(format!(
            "RPF9 header failed {} check(s): {}",
            failed.len(),
            failed.join(", ")
        ));
    }

    let carved = carve::carve_bounded(
        &mut reader,
        &header,
        scan_budget.min(header.payload_length()),
        MAX_STREAM_BYTES,
    )
    .map_err(|error| format!("RPF9 carve failed: {error}"))?;

    for (index, stream) in carved.streams.iter().enumerate() {
        let kind = match stream.kind {
            "mesh blob" => "graphics page",
            "page directory" => "meta",
            "PSIN" => "PSIN",
            "RBF0" => "RBF0",
            _ => continue,
        };
        if stream.inflated > MAX_RESOURCE_BYTES {
            continue;
        }
        if let Some(decoded) = decode_resource(&mut reader, &carved.streams, index, kind) {
            return Ok(AssetProbe {
                archive: path.to_path_buf(),
                stream: stream.offset,
                kind,
                description: decoded.description,
                inflated: decoded.inflated,
                chunks: decoded.chunks,
                scanned: carved.scanned,
                streams: carved.streams.len(),
                limit_reached: carved.limit_reached,
            });
        }
    }

    Err(format!(
        "no recognized asset decoded from {} stream(s) in {} compressed byte(s){}",
        carved.streams.len(),
        carved.scanned,
        if carved.limit_reached {
            " (scan bound reached)"
        } else {
            ""
        }
    ))
}

struct Decoded {
    description: String,
    inflated: u64,
    chunks: usize,
}

fn decode_resource(
    reader: &mut BinaryReader<fs::File>,
    streams: &[carve::Stream],
    head: usize,
    kind: &'static str,
) -> Option<Decoded> {
    let mut joined = Vec::new();
    let mut chunk = head;
    loop {
        let remaining = MAX_RESOURCE_BYTES.saturating_sub(joined.len() as u64);
        if remaining == 0 {
            return None;
        }
        let bytes = carve::inflate_stream(reader, streams.get(chunk)?, remaining).ok()??;
        if bytes.is_empty() {
            return None;
        }
        joined.extend_from_slice(&bytes);
        if let Some(description) = describe(kind, &joined) {
            return Some(Decoded {
                description,
                inflated: joined.len() as u64,
                chunks: chunk - head + 1,
            });
        }
        if chunk + 1 >= streams.len()
            || !carve::continues(streams, chunk)
            || chunk - head + 1 >= MAX_CHUNKS
        {
            return None;
        }
        chunk += 1;
    }
}

/// Runs the existing decoder family and returns a concise fact only when it decodes.
fn describe(kind: &str, bytes: &[u8]) -> Option<String> {
    match kind {
        "graphics page" => {
            let pages = decode::graphics_page(bytes);
            if pages.is_empty() {
                return None;
            }
            let vertices: usize = pages.iter().map(|page| page.mesh.positions.len()).sum();
            let triangles: usize = pages.iter().map(|page| page.triangles.len()).sum();
            Some(format!(
                "{} graphics page(s), {vertices} vertices, {triangles} triangles",
                pages.len()
            ))
        }
        "meta" => asset::meta(bytes).map(|meta| {
            format!(
                "meta: {} struct(s), {} enum(s), {} block(s)",
                meta.struct_count, meta.enum_count, meta.block_count
            )
        }),
        "PSIN" => asset::psin(bytes)
            .filter(|psin| psin.is_complete(bytes.len()))
            .map(|psin| {
                format!(
                    "PSIN: {} section(s), {} struct(s), {} enum(s)",
                    psin.sections.len(),
                    psin.structs.len(),
                    psin.enums.len()
                )
            }),
        "RBF0" => decode::rbf0(bytes).ok().map(|tree| {
            format!(
                "RBF0: {} element(s), {} attribute(s), root \"{}\"",
                tree.elements, tree.attributes, tree.root.name
            )
        }),
        _ => None,
    }
}

fn extension_is_rpf(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("rpf"))
}

fn archive_preference(path: &Path) -> u8 {
    match path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "data.rpf" => 0,
        "common.rpf" => 1,
        "script.rpf" => 2,
        "appdata0.rpf" => 3,
        _ => 4,
    }
}

/// Finds regular .rpf files without following symbolic links. Returns the files in a stable
/// preferred order and whether the entry or depth bound stopped the walk.
fn find_archives(root: &Path) -> (Vec<PathBuf>, bool) {
    let mut archives = Vec::new();
    let mut truncated = false;
    let mut seen = 0usize;
    let mut pending = vec![(root.to_path_buf(), 0usize)];
    'walk: while let Some((folder, depth)) = pending.pop() {
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        let mut children: Vec<_> = entries.flatten().collect();
        children.sort_by_key(|entry| entry.file_name());
        for entry in children {
            seen = seen.saturating_add(1);
            if seen > MAX_ENTRIES {
                truncated = true;
                break 'walk;
            }
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if name.starts_with("._") {
                continue;
            }
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                if depth < MAX_DEPTH {
                    pending.push((path, depth + 1));
                } else {
                    truncated = true;
                }
            } else if file_type.is_file() && extension_is_rpf(&path) {
                archives.push(path);
            }
        }
    }
    archives.sort_by(|left, right| {
        archive_preference(left)
            .cmp(&archive_preference(right))
            .then_with(|| left.cmp(right))
    });
    (archives, truncated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;

    fn zlib(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(bytes).expect("zlib");
        encoder.finish().expect("zlib")
    }

    fn mesh_page() -> Vec<u8> {
        let mut bytes = vec![0u8; 0x80];
        bytes[0..4].copy_from_slice(&0x4042u32.to_le_bytes());
        bytes[4..8].copy_from_slice(&0x4C26u32.to_le_bytes());
        bytes[0x6C..0x70].copy_from_slice(&2u32.to_le_bytes());
        for offset in [0x70, 0x74, 0x78] {
            bytes[offset..offset + 4].copy_from_slice(&1.0f32.to_le_bytes());
        }
        for vertex in 0..3u64 {
            bytes.extend_from_slice(&vertex.to_le_bytes());
        }
        bytes.extend_from_slice(&[0u8; 12]);
        while bytes.len() & 15 != 0 {
            bytes.push(0);
        }
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&0x8000u16.to_le_bytes());
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.extend_from_slice(&3u32.to_le_bytes());
        bytes.extend_from_slice(&[0u8; 16]);
        bytes.extend_from_slice(&((1u32 << 7) | (2u32 << 14)).to_le_bytes());
        for vertex in 0..3u16 {
            bytes.extend_from_slice(&vertex.to_le_bytes());
        }
        bytes
    }

    fn put16(bytes: &mut Vec<u8>, value: u16) {
        bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn put32(bytes: &mut Vec<u8>, value: u32) {
        bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn record(bytes: &mut Vec<u8>, index: u8, kind: u8) {
        bytes.push(index);
        bytes.push(kind);
    }

    fn name(bytes: &mut Vec<u8>, text: &str) {
        put16(bytes, text.len() as u16);
        bytes.extend_from_slice(text.as_bytes());
    }

    fn rbf0_file() -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RBF0");
        bytes.extend_from_slice(&[0xFB, 0xFF, 0x01, 0x00]);
        record(&mut bytes, 0, 0x00);
        name(&mut bytes, "Root");
        put16(&mut bytes, 0);
        put16(&mut bytes, 0);
        put16(&mut bytes, 0);
        record(&mut bytes, 1, 0x00);
        name(&mut bytes, "Item");
        put16(&mut bytes, 0);
        put16(&mut bytes, 0);
        put16(&mut bytes, 1);
        record(&mut bytes, 2, 0x60);
        name(&mut bytes, "id");
        name(&mut bytes, "hi");
        record(&mut bytes, 0xFD, 0xFF);
        put32(&mut bytes, 6);
        bytes.extend_from_slice(b"hello\0");
        record(&mut bytes, 0xFF, 0xFF);
        record(&mut bytes, 0xFF, 0xFF);
        bytes
    }

    fn psin_file() -> Vec<u8> {
        let mut bytes = vec![0u8; 16];
        bytes[0..4].copy_from_slice(b"PSIN");
        bytes[8..12].copy_from_slice(&22u32.to_le_bytes());
        let mut schema = vec![0u8; 32 + 16];
        schema[0x18..0x1C].copy_from_slice(&0x40u32.to_le_bytes());
        schema[0x1E..0x20].copy_from_slice(&1u16.to_le_bytes());
        let push = |bytes: &mut Vec<u8>, tag: &[u8; 4], payload: &[u8]| {
            bytes.extend_from_slice(tag);
            bytes.extend_from_slice(&((payload.len() + 8) as u32).to_be_bytes());
            bytes.extend_from_slice(payload);
        };
        push(&mut bytes, b"LSCH", &schema);
        push(&mut bytes, b"LENM", &[]);
        push(&mut bytes, b"LSNS", &[]);
        push(&mut bytes, b"LGID", &[]);
        let mut stub = vec![0u8; 0x58];
        stub[0..4].copy_from_slice(b"0DRP");
        stub[4..8].copy_from_slice(&0x7Au32.to_le_bytes());
        stub[0x38..0x3A].copy_from_slice(&1u16.to_le_bytes());
        stub[0x3A..0x3C].copy_from_slice(&1u16.to_le_bytes());
        stub[0x3C..0x3E].copy_from_slice(&2u16.to_le_bytes());
        push(&mut bytes, b"LRSC", &stub);
        push(&mut bytes, b"CHKS", &[0u8; 12]);
        bytes[4..8].copy_from_slice(&16u32.to_be_bytes());
        bytes
    }

    fn meta_page() -> Vec<u8> {
        let mut bytes = vec![0u8; 0x200];
        bytes[0x08..0x10].copy_from_slice(&0x5000_01C0u64.to_le_bytes());
        bytes[0x10..0x14].copy_from_slice(b"0DRP");
        bytes[0x14..0x18].copy_from_slice(&0x7Au32.to_le_bytes());
        bytes[0x20..0x24].copy_from_slice(&1u32.to_le_bytes());
        bytes[0x28..0x30].copy_from_slice(&0x5000_0080u64.to_le_bytes());
        bytes[0x30..0x38].copy_from_slice(&0x5000_00A0u64.to_le_bytes());
        bytes[0x38..0x40].copy_from_slice(&0x5000_00B8u64.to_le_bytes());
        bytes[0x48..0x4A].copy_from_slice(&1u16.to_le_bytes());
        bytes[0x4A..0x4C].copy_from_slice(&1u16.to_le_bytes());
        bytes[0x4C..0x4E].copy_from_slice(&1u16.to_le_bytes());
        bytes[0x80..0x84].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        bytes[0x84..0x88].copy_from_slice(&0xABCD_EF01u32.to_le_bytes());
        bytes[0x88..0x8C].copy_from_slice(&0x300u32.to_le_bytes());
        bytes[0x90..0x98].copy_from_slice(&0x5000_0100u64.to_le_bytes());
        bytes[0x98..0x9C].copy_from_slice(&0x20u32.to_le_bytes());
        bytes[0x9E..0xA0].copy_from_slice(&1u16.to_le_bytes());
        bytes[0xA0..0xA4].copy_from_slice(&0x0BAD_F00Du32.to_le_bytes());
        bytes[0xA4..0xA8].copy_from_slice(&0x1111_2222u32.to_le_bytes());
        bytes[0xB8..0xBC].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        bytes[0xBC..0xC0].copy_from_slice(&0x40u32.to_le_bytes());
        bytes[0xC0..0xC8].copy_from_slice(&0x5000_0120u64.to_le_bytes());
        bytes[0x100..0x104].copy_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
        bytes[0x104..0x108].copy_from_slice(&8u32.to_le_bytes());
        bytes[0x108] = 0x05;
        bytes[0x109] = 0x02;
        bytes[0x10C..0x110].copy_from_slice(&0x0000_0042u32.to_le_bytes());
        bytes
    }

    fn rpf(asset: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0u8; 0x80];
        bytes[0..4].copy_from_slice(b"9FPR");
        bytes[4..8].copy_from_slice(&0x80u32.to_le_bytes());
        bytes[8..12].copy_from_slice(&0x60u32.to_le_bytes());
        bytes[12..16].copy_from_slice(&0x10u32.to_le_bytes());
        bytes[0x10..0x18].copy_from_slice(&0x0123_4567_89AB_CDEFu64.to_le_bytes());
        bytes[0x18..0x1C].copy_from_slice(&0x0004_7A00u32.to_le_bytes());
        bytes[0x1C..0x20].copy_from_slice(&0x150u32.to_le_bytes());
        bytes[0x20..0x24].copy_from_slice(&0x0001_0006u32.to_le_bytes());
        bytes[0x24..0x28].copy_from_slice(&3u32.to_le_bytes());
        bytes[0x28..0x2C].copy_from_slice(&0xD980_04D5u32.to_le_bytes());
        bytes[0x2C..0x30].copy_from_slice(&0x0009_0F01u32.to_le_bytes());
        bytes[0x30..0x34].copy_from_slice(&0x10u32.to_le_bytes());
        bytes[0x40..0x50].copy_from_slice(&rpf::SENTINEL);
        bytes[0x50..0x60].copy_from_slice(&[0xAB; 16]);
        while bytes.len() & 15 != 0 {
            bytes.push(0);
        }
        bytes.extend_from_slice(&zlib(asset));
        while bytes.len() & 15 != 0 {
            bytes.push(0);
        }
        bytes.extend_from_slice(&[0u8; 16]);
        bytes
    }

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let folder = std::env::temp_dir().join(format!(
                "xbox-asset-probe-{name}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("clock")
                    .as_nanos()
            ));
            fs::create_dir_all(&folder).expect("fixture");
            Self(folder)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn every_advertised_decoder_branch_decodes() {
        for (kind, asset) in [
            ("graphics page", mesh_page()),
            ("meta", meta_page()),
            ("PSIN", psin_file()),
            ("RBF0", rbf0_file()),
        ] {
            let scratch = Scratch::new(&format!("kind-{kind}"));
            fs::write(scratch.0.join("data.rpf"), rpf(&asset)).expect("fixture");
            let probe = probe_package(&scratch.0).expect("decoded asset");
            assert_eq!(probe.kind, kind);
            assert!(!probe.description.is_empty(), "{kind}");
        }
    }

    #[test]
    fn decodes_a_real_meta_asset_read_only() {
        let scratch = Scratch::new("ready");
        let path = scratch.0.join("data.rpf");
        let archive = rpf(&meta_page());
        fs::write(&path, &archive).expect("fixture");
        let before = fs::read(&path).expect("before");
        let probe = probe_package(&scratch.0).expect("a decoded asset");
        assert_eq!(probe.kind, "meta");
        assert_eq!(probe.archive, path);
        assert!(probe.description.contains("meta: 1 struct"));
        assert!(probe.chunks >= 1);
        assert_eq!(fs::read(&path).expect("after"), before);
    }

    #[test]
    fn a_stream_that_is_not_an_asset_is_a_bounded_miss() {
        let scratch = Scratch::new("blocked");
        fs::write(scratch.0.join("data.rpf"), rpf(b"not an asset")).expect("fixture");
        let error = probe_package(&scratch.0).expect_err("must fail");
        assert!(error.message.contains("no decodable asset"), "{error}");
        assert!(error.message.contains("data.rpf"), "{error}");
    }

    #[test]
    fn an_archive_with_no_asset_inside_the_scan_budget_fails_cleanly() {
        let scratch = Scratch::new("bounded");
        let path = scratch.0.join("data.rpf");
        fs::write(&path, rpf(&meta_page())).expect("fixture");
        let error = probe_archive_with_budget(&path, 1).expect_err("must fail");
        assert!(error.contains("no recognized asset"), "{error}");
    }

    #[test]
    fn a_corrupt_archive_does_not_hide_a_decodable_one() {
        let scratch = Scratch::new("mixed");
        fs::write(scratch.0.join("a-bad.rpf"), b"not an archive").expect("bad fixture");
        fs::write(scratch.0.join("data.rpf"), rpf(&meta_page())).expect("good fixture");
        let probe = probe_package(&scratch.0).expect("a decoded asset");
        assert_eq!(probe.kind, "meta");
        assert!(probe.archive.ends_with("data.rpf"));
    }

    #[test]
    fn a_missing_package_and_bad_header_fail_closed() {
        let scratch = Scratch::new("missing");
        let error = probe_package(&scratch.0).expect_err("must fail");
        assert!(error.message.contains("no .rpf package"), "{error}");

        let path = scratch.0.join("bad.rpf");
        fs::write(&path, b"not an archive").expect("fixture");
        let error = probe_archive(&path).expect_err("must fail");
        assert!(error.contains("not an RPF9 archive"), "{error}");
    }
}
