use flate2::write::ZlibEncoder;
use flate2::Compression;
use serde_json::Value;
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;

#[path = "../../krypta-ps5/tests/support/mod.rs"]
mod fixtures;
use fixtures::synthetic_self;

fn scratch(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("krypta-cli-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn krypta() -> Command {
    Command::new(env!("CARGO_BIN_EXE_krypta"))
}

fn synthetic_xml_archive() -> Vec<u8> {
    let mut archive = vec![0u8; 0x80];
    archive[0..4].copy_from_slice(b"9FPR");
    archive[4..8].copy_from_slice(&0x80u32.to_le_bytes());
    archive[8..12].copy_from_slice(&0x60u32.to_le_bytes());
    archive[12..16].copy_from_slice(&0x10u32.to_le_bytes());
    archive[0x10..0x18].copy_from_slice(&0x0123_4567_89AB_CDEFu64.to_le_bytes());
    archive[0x18..0x1C].copy_from_slice(&0x0004_7A00u32.to_le_bytes());
    archive[0x1C..0x20].copy_from_slice(&0x150u32.to_le_bytes());
    archive[0x20..0x24].copy_from_slice(&0x0001_0006u32.to_le_bytes());
    archive[0x24..0x28].copy_from_slice(&3u32.to_le_bytes());
    archive[0x28..0x2C].copy_from_slice(&0xD980_04D5u32.to_le_bytes());
    archive[0x2C..0x30].copy_from_slice(&0x0009_0F01u32.to_le_bytes());
    archive[0x30..0x34].copy_from_slice(&0x10u32.to_le_bytes());
    archive[0x40..0x50].copy_from_slice(&[
        0x5f, 0x08, 0xda, 0xab, 0xec, 0xbd, 0xd4, 0x02, 0x58, 0xc3, 0x51, 0x68, 0x07, 0x02, 0x4c,
        0x24,
    ]);
    archive[0x50..0x60].copy_from_slice(&[0xAB; 16]);
    while archive.len() % 16 != 0 {
        archive.push(0);
    }
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(b"<?xml version=\"1.0\"?><synthetic/>")
        .unwrap();
    archive.extend_from_slice(&encoder.finish().unwrap());
    archive.extend_from_slice(&[0u8; 16]);
    archive
}

#[test]
fn version_and_usage_exit_codes() {
    let version = krypta().arg("version").output().unwrap();
    assert!(version.status.success());
    assert!(String::from_utf8_lossy(&version.stdout).starts_with("krypta "));
    let usage = krypta().output().unwrap();
    assert_eq!(usage.status.code(), Some(2));
}

#[test]
fn hash_prints_a_sha256() {
    let root = scratch("hash");
    let path = root.join("input.txt");
    std::fs::write(&path, b"abc").unwrap();
    let output = krypta().arg("hash").arg(&path).output().unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn shader_command_reports_a_synthetic_dxbc() {
    let root = scratch("shader");
    let path = root.join("shader.dxbc");
    let mut bytes = vec![0u8; 32];
    bytes[..4].copy_from_slice(b"DXBC");
    bytes[20..24].copy_from_slice(&1u32.to_le_bytes());
    bytes[24..28].copy_from_slice(&56u32.to_le_bytes());
    bytes[28..32].copy_from_slice(&1u32.to_le_bytes());
    bytes.extend_from_slice(&36u32.to_le_bytes());
    bytes.extend_from_slice(b"DXIL");
    bytes.extend_from_slice(&12u32.to_le_bytes());
    bytes.extend_from_slice(b"0123456789ab");
    std::fs::write(&path, bytes).unwrap();
    let output = krypta()
        .arg("shader")
        .arg(&path)
        .arg("--json")
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["format"], "DXBC");
    assert_eq!(value["dxbc"]["has_dxil"], true);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn scan_json_is_deterministic_and_counts_unknowns() {
    let root = scratch("scan");
    std::fs::write(root.join("a.xml"), b"<?xml version=\"1.0\"?><a/>").unwrap();
    std::fs::write(root.join("b.bin"), b"unknown bytes").unwrap();
    let output = krypta()
        .arg("scan")
        .arg(&root)
        .arg("--jobs")
        .arg("2")
        .arg("--json")
        .output()
        .unwrap();
    assert!(output.status.success());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["files"], 2);
    assert_eq!(value["known"], 1);
    assert_eq!(value["unknown"], 1);
    assert_eq!(value["entries"][0]["path"], "a.xml");
    assert_eq!(value["entries"][1]["path"], "b.bin");
    assert!(output.stdout.ends_with(b"\n"));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn inspect_json_returns_a_detection() {
    let root = scratch("inspect");
    let path = root.join("a.xml");
    std::fs::write(&path, b"<?xml version=\"1.0\"?><a/>").unwrap();
    let output = krypta()
        .arg("inspect")
        .arg(&path)
        .arg("--json")
        .output()
        .unwrap();
    assert!(output.status.success());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(value["detections"]
        .as_array()
        .unwrap()
        .iter()
        .any(|detection| detection["format"]
            .as_str()
            .is_some_and(|format| format.contains("XML"))));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn extract_synthetic_archive_raw_json() {
    let root = scratch("extract-synthetic");
    let archive = root.join("synthetic.rpf");
    std::fs::write(&archive, synthetic_xml_archive()).unwrap();
    let out = root.join("out");
    let output = krypta()
        .arg("extract")
        .arg(&archive)
        .arg("--out")
        .arg(&out)
        .arg("--only")
        .arg("raw")
        .arg("--json")
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["files"], 1);
    assert_eq!(value["by_kind"]["raw"]["files"], 1);
    assert_eq!(value["by_kind"]["raw"]["bytes"], 33);
    assert!(out.join("raw").is_dir());
    assert!(out.join(value["manifest"].as_str().unwrap()).is_file());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn extract_reports_a_file_write_error_at_finish_without_a_manifest() {
    let root = scratch("extract-write-failure");
    let archive = root.join("synthetic.rpf");
    std::fs::write(&archive, synthetic_xml_archive()).unwrap();
    let out = root.join("out");
    let blocked = out.join("xml").join("00000080.xml");
    std::fs::create_dir_all(&blocked).unwrap();
    let output = krypta()
        .arg("extract")
        .arg(&archive)
        .arg("--out")
        .arg(&out)
        .arg("--only")
        .arg("xml")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("00000080.xml"), "{stderr}");
    assert!(
        !out.join("manifest.tsv").exists(),
        "the manifest was written despite the async write failure"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn extract_rejects_a_non_rpf9_file() {
    let root = scratch("extract-not-rpf9");
    let path = root.join("not-an-archive.rpf");
    std::fs::write(&path, b"not an RPF9 archive").unwrap();
    let output = krypta()
        .arg("extract")
        .arg(&path)
        .arg("--out")
        .arg(root.join("out"))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("not an RPF9 archive"));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn extract_help_and_bad_kind_list_exit_codes() {
    let help = krypta().arg("extract").arg("--help").output().unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("extract <archive.rpf>"));

    let bad = krypta()
        .arg("extract")
        .arg("archive.rpf")
        .arg("--out")
        .arg("out")
        .arg("--only")
        .arg("not-a-kind")
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bad.stderr).contains("unknown kind list"));
}

#[test]
fn inspect_failure_exits_one() {
    let root = scratch("inspect-directory");
    let output = krypta().arg("inspect").arg(&root).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn ps5_inspects_a_synthetic_self_json() {
    let root = scratch("ps5");
    let path = root.join("eboot.bin");
    std::fs::write(&path, synthetic_self()).unwrap();
    let output = krypta()
        .arg("ps5")
        .arg(&path)
        .arg("--json")
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["self_kind"], "SELF");
    assert_eq!(value["bytes"], 0x480);
    assert_eq!(value["elf"]["class"], "ELF64");
    assert_eq!(value["elf"]["machine"], "x86-64");
    assert_eq!(value["elf"]["entry"], 0x1000);
    assert_eq!(value["elf"]["program_headers"], 1);
    assert_eq!(value["elf"]["load_segments"], 1);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn ps5_refuses_a_plain_file_and_prints_help() {
    let root = scratch("ps5-not-self");
    let path = root.join("eboot.bin");
    std::fs::write(&path, b"not a SELF container").unwrap();
    let output = krypta().arg("ps5").arg(&path).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("not a SELF container"));
    std::fs::remove_dir_all(root).unwrap();

    let help = krypta().arg("ps5").arg("--help").output().unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("ps5 <self>"));
}

#[test]
fn operation_failure_exits_one() {
    let output = krypta()
        .arg("hash")
        .arg("/no/such/krypta-input")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
}
