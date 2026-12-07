use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;

fn scratch(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("krypta-cli-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn krypta() -> Command {
    Command::new(env!("CARGO_BIN_EXE_krypta"))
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
fn inspect_failure_exits_one() {
    let root = scratch("inspect-directory");
    let output = krypta().arg("inspect").arg(&root).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    std::fs::remove_dir_all(root).unwrap();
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
