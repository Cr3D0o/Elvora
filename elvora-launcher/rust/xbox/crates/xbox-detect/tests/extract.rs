//! Synthetic fixtures only: the archive is built here from the documented RPF9 layout, never from
//! game data. The real `xbox-extract` binary runs against it, so joining, output files and
//! `manifest.tsv` are checked end to end.

use flate2::write::ZlibEncoder;
use flate2::Compression;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use xbox_detect::rpf::SENTINEL;

const XML_HEAD: usize = 64 << 10;
const PSIN_SPLIT: usize = 0x1_0000;
const PSIN_TOTAL: usize = 0x2_0000;

fn zlib(data: &[u8]) -> Vec<u8> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

/// Appends one independent zlib stream, aligned the way the RPF9 carver expects. Keeping
/// every stream after the first on a 16-byte boundary avoids an accidental continuation.
fn append_stream(archive: &mut Vec<u8>, data: &[u8]) -> u64 {
    while archive.len() % 16 != 0 {
        archive.push(0);
    }
    let offset = archive.len() as u64;
    archive.extend_from_slice(&zlib(data));
    offset
}

/// A valid measured header: 0x40 bytes of table 1, 0x20 of table 2, payload from 0x80.
fn header() -> Vec<u8> {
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
    bytes[0x40..0x50].copy_from_slice(&SENTINEL);
    bytes[0x50..0x60].copy_from_slice(&[0xAB; 16]);
    bytes
}

/// A document whose first part is exactly 64 KiB, so the extractor must join the next part.
fn xml_parts() -> (Vec<u8>, Vec<u8>) {
    let mut head = Vec::with_capacity(XML_HEAD);
    head.extend_from_slice(b"<?xml version=\"1.0\" encoding=\"utf-8\"?><root>");
    head.resize(XML_HEAD, b' ');
    (head, b"<child id=\"1\"/></root>".to_vec())
}

/// A PSIN whose `DATA` section spans both parts and ends with a `CHKS` section, so the first
/// part alone is incomplete and only the joined bytes reach the end of the chain.
fn psin() -> Vec<u8> {
    let mut bytes = vec![0u8; PSIN_TOTAL];
    bytes[0..4].copy_from_slice(b"PSIN");
    bytes[4..8].copy_from_slice(&16u32.to_be_bytes());
    bytes[8..12].copy_from_slice(&22u32.to_le_bytes());
    let data = PSIN_TOTAL - 16 - 8;
    bytes[16..20].copy_from_slice(b"DATA");
    bytes[20..24].copy_from_slice(&(data as u32).to_be_bytes());
    let chks = PSIN_TOTAL - 8;
    bytes[chks..chks + 4].copy_from_slice(b"CHKS");
    bytes[chks + 4..chks + 8].copy_from_slice(&8u32.to_be_bytes());
    bytes
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("xbox-extract-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Every non-comment row of `manifest.tsv`, split on tabs:
/// file, kind, name, offset, stored, inflated, chunks.
fn manifest(directory: &Path) -> Vec<Vec<String>> {
    fs::read_to_string(directory.join("manifest.tsv"))
        .unwrap()
        .lines()
        .filter(|line| !line.starts_with('#') && !line.is_empty())
        .map(|line| line.split('\t').map(str::to_string).collect())
        .collect()
}

fn find<'a>(rows: &'a [Vec<String>], kind: &str) -> &'a Vec<String> {
    rows.iter()
        .find(|row| row[1] == kind)
        .unwrap_or_else(|| panic!("no {kind} row in {rows:?}"))
}

#[test]
fn chunked_xml_and_multi_chunk_psin_are_joined_and_measured() {
    let (xml_head, xml_tail) = xml_parts();
    let psin = psin();

    let mut archive = header();
    let mut streams = Vec::new();
    for data in [
        &xml_head[..],
        &xml_tail[..],
        &psin[..PSIN_SPLIT],
        &psin[PSIN_SPLIT..],
    ] {
        while archive.len() % 16 != 0 {
            archive.push(0);
        }
        let offset = archive.len() as u64;
        let compressed = zlib(data);
        archive.extend_from_slice(&compressed);
        streams.push((offset, compressed.len() as u64, data.len() as u64));
    }
    archive.extend_from_slice(&[0u8; 16]);

    let scratch = Scratch::new("chunked");
    let archive_path = scratch.0.join("synthetic.rpf");
    fs::write(&archive_path, &archive).unwrap();
    let out = scratch.0.join("out");
    let run = Command::new(env!("CARGO_BIN_EXE_xbox-extract"))
        .arg(&archive_path)
        .arg("--out")
        .arg(&out)
        .arg("--only")
        .arg("xml,psi")
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "extractor failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );

    let rows = manifest(&out);
    assert_eq!(rows.len(), 2, "{rows:?}");

    let xml = find(&rows, "xml");
    assert_eq!(xml[3], format!("0x{:X}", streams[0].0));
    assert_eq!(xml[4], (streams[0].1 + streams[1].1).to_string());
    assert_eq!(
        xml[5],
        (streams[0].2 + streams[1].2).to_string(),
        "the manifest must total both XML parts"
    );
    assert_eq!(xml[6], "2");
    let mut document = xml_head.clone();
    document.extend_from_slice(&xml_tail);
    assert_eq!(fs::read(out.join(&xml[0])).unwrap(), document);

    let psi = find(&rows, "psi");
    assert_eq!(psi[3], format!("0x{:X}", streams[2].0));
    assert_eq!(psi[4], (streams[2].1 + streams[3].1).to_string());
    assert_eq!(
        psi[5],
        (streams[2].2 + streams[3].2).to_string(),
        "the manifest must total both PSIN parts"
    );
    assert_eq!(psi[6], "2");
    let dump = fs::read_to_string(out.join(&psi[0])).unwrap();
    assert!(dump.contains("section DATA"), "{dump}");
    assert!(dump.contains("section CHKS"), "{dump}");
}

#[test]
fn the_carve_summary_is_printed_before_an_output_setup_failure() {
    let (xml_head, xml_tail) = xml_parts();
    let mut archive = header();
    for data in [&xml_head[..], &xml_tail[..]] {
        while archive.len() % 16 != 0 {
            archive.push(0);
        }
        let compressed = zlib(data);
        archive.extend_from_slice(&compressed);
    }
    archive.extend_from_slice(&[0u8; 16]);

    let scratch = Scratch::new("output-failure");
    let archive_path = scratch.0.join("synthetic.rpf");
    fs::write(&archive_path, &archive).unwrap();
    let blocked = scratch.0.join("blocked");
    fs::write(&blocked, b"not a directory").unwrap();
    let run = Command::new(env!("CARGO_BIN_EXE_xbox-extract"))
        .arg(&archive_path)
        .arg("--out")
        .arg(&blocked)
        .arg("--only")
        .arg("xml")
        .output()
        .unwrap();
    assert_eq!(run.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(stdout.contains("streams,"), "summary missing: {stdout}");
    assert!(
        stdout.contains(&archive_path.display().to_string()),
        "summary lacks the archive path: {stdout}"
    );
    assert!(!run.stderr.is_empty(), "output error was not reported");
}

#[test]
fn a_file_write_error_stops_before_later_files_and_the_manifest() {
    let mut archive = header();
    let first_offset = append_stream(&mut archive, b"<?xml version=\"1.0\"?><first/>");
    let second_offset = append_stream(&mut archive, b"<?xml version=\"1.0\"?><second/>");
    archive.extend_from_slice(&[0u8; 16]);

    let scratch = Scratch::new("write-failure");
    let archive_path = scratch.0.join("synthetic.rpf");
    fs::write(&archive_path, &archive).unwrap();
    let out = scratch.0.join("out");
    let blocked = out.join("xml").join(format!("{first_offset:08x}.xml"));
    fs::create_dir_all(&blocked).unwrap();
    let run = Command::new(env!("CARGO_BIN_EXE_xbox-extract"))
        .arg(&archive_path)
        .arg("--out")
        .arg(&out)
        .arg("--only")
        .arg("xml")
        .output()
        .unwrap();
    assert_eq!(run.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        stderr.contains(&format!("{first_offset:08x}.xml")),
        "the first file failure was not reported: {stderr}"
    );
    assert!(
        !out.join("xml")
            .join(format!("{second_offset:08x}.xml"))
            .exists(),
        "a later file was written after the first write failed"
    );
    assert!(
        !out.join("manifest.tsv").exists(),
        "the manifest was written despite the write failure"
    );
}
