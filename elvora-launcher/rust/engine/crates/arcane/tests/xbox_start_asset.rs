//! Process-level check for the native-start asset line.
//!
//! The fixture is synthetic: a minimal PE32+ title with a `ret` entry and a valid RPF9 archive
//! containing one decodable meta resource. No game file is read or written.

use flate2::write::ZlibEncoder;
use flate2::Compression;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;

fn zlib(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(bytes).expect("zlib");
    encoder.finish().expect("zlib")
}

fn pe() -> Vec<u8> {
    pe_with(&[0xc3])
}

fn pe_with(code: &[u8]) -> Vec<u8> {
    fn put(bytes: &mut [u8], offset: usize, value: &[u8]) {
        bytes[offset..offset + value.len()].copy_from_slice(value);
    }
    let mut bytes = vec![0u8; 0x400];
    put(&mut bytes, 0, b"MZ");
    put(&mut bytes, 0x3c, &0x80u32.to_le_bytes());
    let pe = 0x80;
    put(&mut bytes, pe, b"PE\0\0");
    put(&mut bytes, pe + 4, &0x8664u16.to_le_bytes());
    put(&mut bytes, pe + 6, &1u16.to_le_bytes());
    put(&mut bytes, pe + 20, &240u16.to_le_bytes());
    let optional = pe + 24;
    put(&mut bytes, optional, &0x20bu16.to_le_bytes());
    put(&mut bytes, optional + 16, &0x1000u32.to_le_bytes());
    put(&mut bytes, optional + 24, &0x1_4000_0000u64.to_le_bytes());
    put(&mut bytes, optional + 56, &0x2000u32.to_le_bytes());
    put(&mut bytes, optional + 60, &0x200u32.to_le_bytes());
    put(&mut bytes, optional + 68, &3u16.to_le_bytes());
    let section = optional + 240;
    put(&mut bytes, section, b".text");
    put(&mut bytes, section + 8, &0x100u32.to_le_bytes());
    put(&mut bytes, section + 12, &0x1000u32.to_le_bytes());
    put(&mut bytes, section + 16, &0x200u32.to_le_bytes());
    put(&mut bytes, section + 20, &0x200u32.to_le_bytes());
    put(&mut bytes, section + 36, &0x6000_0020u32.to_le_bytes());
    // The caller supplies the guest entry code; the default is one `ret`.
    put(&mut bytes, 0x200, code);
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
    bytes[0x40..0x50].copy_from_slice(&xbox_detect::rpf::SENTINEL);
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
            "arcane-xbox-start-asset-{name}-{}-{}",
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
fn native_start_decodes_one_asset_and_reports_ready() {
    let scratch = Scratch::new("ready");
    fs::write(scratch.0.join("game_scarlett_master.exe"), pe()).expect("title");
    fs::write(scratch.0.join("appdata0.rpf"), rpf(&meta_page())).expect("package");

    let output = Command::new(env!("CARGO_BIN_EXE_arcane"))
        .arg("xbox-start")
        .arg(&scratch.0)
        .arg("--execute")
        .arg("1")
        .output()
        .expect("run arcane");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "xbox-start failed: {}\nstdout:\n{stdout}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("I ASSET: READY — bounded read-only decode: meta"),
        "native start did not report the decoded asset:\n{stdout}"
    );
    assert!(
        stdout.contains("not a full extraction"),
        "asset line overclaimed the decode:\n{stdout}"
    );
    assert!(
        !stdout.contains("I ASSET: NOT TESTED"),
        "native start still reported an untested asset path:\n{stdout}"
    );
}

#[test]
fn native_start_prints_the_asset_result_when_title_load_fails() {
    let scratch = Scratch::new("load-failure");
    fs::write(scratch.0.join("game_scarlett_master.exe"), b"not a PE").expect("title");
    fs::write(scratch.0.join("appdata0.rpf"), rpf(&meta_page())).expect("package");

    let output = Command::new(env!("CARGO_BIN_EXE_arcane"))
        .arg("xbox-start")
        .arg(&scratch.0)
        .arg("--execute")
        .arg("1")
        .output()
        .expect("run arcane");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!output.status.success(), "a bad title must fail: {stdout}");
    assert!(
        stdout.contains("F ENTRY: BLOCKED — load failed"),
        "load failure was not reported:\n{stdout}"
    );
    assert!(
        stdout.contains("I ASSET: READY — bounded read-only decode: meta"),
        "the asset probe disappeared after the load failure:\n{stdout}"
    );
}

#[test]
fn native_start_reports_a_missing_package_as_blocked() {
    let scratch = Scratch::new("blocked");
    fs::write(scratch.0.join("game_scarlett_master.exe"), pe()).expect("title");

    let output = Command::new(env!("CARGO_BIN_EXE_arcane"))
        .arg("xbox-start")
        .arg(&scratch.0)
        .arg("--execute")
        .arg("1")
        .output()
        .expect("run arcane");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "xbox-start failed: {}\nstdout:\n{stdout}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("I ASSET: BLOCKED — no .rpf package"),
        "native start did not report the missing package:\n{stdout}"
    );
}

#[test]
fn native_session_resumes_slices_and_stops_on_request() {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;

    let scratch = Scratch::new("session");
    // jmp $: each bounded slice stops on the instruction limit with a resumable guest state.
    fs::write(
        scratch.0.join("game_scarlett_master.exe"),
        pe_with(&[0xeb, 0xfe]),
    )
    .expect("title");

    let mut child = Command::new(env!("CARGO_BIN_EXE_arcane"))
        .arg("xbox-start")
        .arg(&scratch.0)
        .arg("--session")
        .arg("--execute")
        .arg("2000")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn arcane");
    let mut stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let mut reader = BufReader::new(stdout);
    let mut text = String::new();
    let mut ready = false;
    let mut slice = false;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).expect("read") == 0 {
            break;
        }
        if line.starts_with("session: ready") {
            ready = true;
        }
        if line.starts_with("session: slice") {
            slice = true;
            stdin.write_all(b"stop\n").expect("stop");
            stdin.flush().expect("flush");
        }
        text.push_str(&line);
    }
    let status = child.wait().expect("wait");
    assert!(status.success(), "session failed: {text}");
    assert!(ready, "session never reported ready: {text}");
    assert!(slice, "session never completed a slice: {text}");
    assert!(
        text.contains("K START: STOPPED — native session stopped by request"),
        "session stop was not reported: {text}"
    );
    assert!(
        text.contains("session: ended — slices=") && text.contains("stopped_by_request=true"),
        "session end was not reported: {text}"
    );
    assert!(
        text.contains("0 frame(s)"),
        "session invented a frame: {text}"
    );
}

#[test]
fn native_session_stops_when_standard_input_closes() {
    use std::process::Stdio;

    let scratch = Scratch::new("session-eof");
    fs::write(
        scratch.0.join("game_scarlett_master.exe"),
        pe_with(&[0xeb, 0xfe]),
    )
    .expect("title");

    let mut child = Command::new(env!("CARGO_BIN_EXE_arcane"))
        .arg("xbox-start")
        .arg(&scratch.0)
        .arg("--session")
        .arg("--execute")
        .arg("2000")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn arcane");
    drop(child.stdin.take());
    let output = child.wait_with_output().expect("wait");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "session failed: {text}");
    assert!(
        text.contains("K START: STOPPED — native session stopped by request"),
        "EOF did not stop the session: {text}"
    );
    assert!(
        text.contains("session: ended — slices=") && text.contains("stopped_by_request=true"),
        "EOF stop was not reported: {text}"
    );
}
