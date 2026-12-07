//! Synthetic fixtures only: the archive is built here from the documented RPF9 layout, never from
//! game data. Joining, output files and `manifest.tsv` are checked end to end.

use flate2::write::ZlibEncoder;
use flate2::Compression;
use krypta_assets::{extract, ExtractOptions, Kinds};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use xbox_detect::rpf::SENTINEL;

const XML_HEAD: usize = 64 << 10;
const PSIN_SPLIT: usize = 0x1_0000;
const PSIN_TOTAL: usize = 0x2_0000;

fn zlib(data: &[u8]) -> Vec<u8> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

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

fn xml_parts() -> (Vec<u8>, Vec<u8>) {
    let mut head = Vec::with_capacity(XML_HEAD);
    head.extend_from_slice(b"<?xml version=\"1.0\" encoding=\"utf-8\"?><root>");
    head.resize(XML_HEAD, b' ');
    (head, b"<child id=\"1\"/></root>".to_vec())
}

fn system_page(name: &str) -> Vec<u8> {
    let mut bytes = vec![0u8; 0x60];
    bytes[0x08..0x10].copy_from_slice(&0x5000_0010u64.to_le_bytes());
    let at = 0x20;
    bytes[at..at + name.len()].copy_from_slice(name.as_bytes());
    bytes[at + name.len()..at + name.len() + 4].copy_from_slice(b".#dr");
    bytes
}

/// A complete one-blob graphics page: three positions and one triangle.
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
    while bytes.len() % 16 != 0 {
        bytes.push(0);
    }
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&0x8000u16.to_le_bytes());
    bytes.extend_from_slice(&1u32.to_le_bytes());
    bytes.extend_from_slice(&3u32.to_le_bytes());
    bytes.extend_from_slice(&[0u8; 16]);
    let word = (1u32 << 7) | (2u32 << 14);
    bytes.extend_from_slice(&word.to_le_bytes());
    for vertex in 0..3u16 {
        bytes.extend_from_slice(&vertex.to_le_bytes());
    }
    bytes
}

fn archive_with(streams: &[&[u8]]) -> (Vec<u8>, Vec<u64>) {
    let mut archive = header();
    let mut offsets = Vec::new();
    for data in streams {
        // Keep these resources independent: a 16-byte gap means the next stream is not an
        // exact 16-byte continuation of the previous one.
        if !offsets.is_empty() {
            archive.extend_from_slice(&[0u8; 16]);
        }
        while archive.len() % 16 != 0 {
            archive.push(0);
        }
        offsets.push(archive.len() as u64);
        archive.extend_from_slice(&zlib(data));
    }
    archive.extend_from_slice(&[0u8; 16]);
    (archive, offsets)
}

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
        let dir =
            std::env::temp_dir().join(format!("krypta-extract-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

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
fn blank_streams_are_skipped_and_max_bytes_stops_before_writing() {
    let mut archive = header();
    while archive.len() % 16 != 0 {
        archive.push(0);
    }
    let compressed = zlib(&[0u8; 32]);
    archive.extend_from_slice(&compressed);
    while archive.len() % 16 != 0 {
        archive.push(0);
    }
    let xml = zlib(b"<?xml version=\"1.0\"?><root/>");
    archive.extend_from_slice(&xml);
    archive.extend_from_slice(&[0u8; 16]);

    let scratch = Scratch::new("limits");
    let archive_path = scratch.0.join("synthetic.rpf");
    fs::write(&archive_path, &archive).unwrap();
    let out = scratch.0.join("blank");
    let report = extract(&archive_path, &out, &ExtractOptions::default()).expect("blank stream");
    assert_eq!(report.blank, 1);
    assert_eq!(report.files, 1);
    assert!(out.join("xml").is_dir());

    let limited = scratch.0.join("limited");
    let report = extract(
        &archive_path,
        &limited,
        &ExtractOptions {
            max_bytes: 4,
            ..ExtractOptions::default()
        },
    )
    .expect("max-bytes extraction");
    assert!(report.stopped);
    assert_eq!(report.files, 0);
    assert_eq!(
        fs::read_to_string(limited.join("manifest.tsv")).unwrap(),
        "# file\tkind\tname\toffset\tstored\tinflated\tchunks\n"
    );
}

#[test]
fn recovered_names_follow_the_next_mesh_and_collide_by_offset() {
    let page = system_page("collision");
    let mesh = mesh_page();
    let (archive, offsets) = archive_with(&[&page, &mesh, &page, &mesh]);
    let scratch = Scratch::new("names");
    let archive_path = scratch.0.join("synthetic.rpf");
    fs::write(&archive_path, archive).unwrap();
    let out = scratch.0.join("out");
    let mut kinds = Kinds::none();
    kinds.mesh = true;
    let report = extract(
        &archive_path,
        &out,
        &ExtractOptions {
            kinds,
            ..ExtractOptions::default()
        },
    )
    .expect("named meshes");

    assert_eq!(report.files, 2, "{:?}", report.warnings);
    assert_eq!(report.named, 2);
    let rows = manifest(&out);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0][2], "collision");
    assert_eq!(rows[1][2], "collision");
    assert_eq!(rows[0][0], "meshes/collision.obj");
    assert_eq!(
        rows[1][0],
        format!("meshes/collision-{:08x}.obj", offsets[3])
    );
    assert!(out.join(&rows[0][0]).is_file());
    assert!(out.join(&rows[1][0]).is_file());
}

#[test]
fn max_bytes_stops_after_a_completed_file() {
    let first = b"<?xml version=\"1.0\"?><first/>".to_vec();
    let second = b"<?xml version=\"1.0\"?><second/>".to_vec();
    let (archive, _) = archive_with(&[&first, &second]);
    let scratch = Scratch::new("max-after-write");
    let archive_path = scratch.0.join("synthetic.rpf");
    fs::write(&archive_path, archive).unwrap();
    let out = scratch.0.join("out");
    let mut kinds = Kinds::none();
    kinds.xml = true;
    let report = extract(
        &archive_path,
        &out,
        &ExtractOptions {
            max_bytes: first.len() as u64,
            kinds,
            ..ExtractOptions::default()
        },
    )
    .expect("limited extraction");
    assert_eq!(report.files, 1);
    assert!(report.stopped);
    assert_eq!(manifest(&out).len(), 1);
}

#[test]
fn limit_excludes_a_stream_past_the_cutoff() {
    let first = b"<?xml version=\"1.0\"?><first/>".to_vec();
    let second = b"<?xml version=\"1.0\"?><second/>".to_vec();
    let (archive, offsets) = archive_with(&[&first, &second]);
    let scratch = Scratch::new("limit");
    let archive_path = scratch.0.join("synthetic.rpf");
    fs::write(&archive_path, archive).unwrap();
    let out = scratch.0.join("out");
    let mut kinds = Kinds::none();
    kinds.xml = true;
    let limit = offsets[1] - offsets[0];
    let report = extract(
        &archive_path,
        &out,
        &ExtractOptions {
            limit,
            kinds,
            ..ExtractOptions::default()
        },
    )
    .expect("limited carve");
    assert_eq!(report.files, 1);
    assert_eq!(report.streams, 1);
    assert_eq!(manifest(&out).len(), 1);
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
    let mut kinds = Kinds::none();
    assert!(kinds.select("xml,psi"));
    let report = extract(
        &archive_path,
        &out,
        &ExtractOptions {
            kinds,
            ..ExtractOptions::default()
        },
    )
    .expect("extraction");

    assert_eq!(report.files, 2, "{:?}", report.warnings);
    let rows = manifest(&out);
    assert_eq!(rows.len(), 2, "{rows:?}");

    let xml = find(&rows, "xml");
    assert_eq!(xml[3], format!("0x{:X}", streams[0].0));
    assert_eq!(xml[4], (streams[0].1 + streams[1].1).to_string());
    assert_eq!(xml[5], (streams[0].2 + streams[1].2).to_string());
    assert_eq!(xml[6], "2");
    let mut document = xml_head.clone();
    document.extend_from_slice(&xml_tail);
    assert_eq!(fs::read(out.join(&xml[0])).unwrap(), document);

    let psi = find(&rows, "psi");
    assert_eq!(psi[3], format!("0x{:X}", streams[2].0));
    assert_eq!(psi[4], (streams[2].1 + streams[3].1).to_string());
    assert_eq!(psi[5], (streams[2].2 + streams[3].2).to_string());
    assert_eq!(psi[6], "2");
    let dump = fs::read_to_string(out.join(&psi[0])).unwrap();
    assert!(dump.contains("section DATA"), "{dump}");
    assert!(dump.contains("section CHKS"), "{dump}");
}
