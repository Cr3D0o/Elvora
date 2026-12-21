//! Process-level memory and throughput regression checks.
//!
//! These tests use a synthetic PE fixture, not game data. They run the built `arcane` binary
//! under macOS `/usr/bin/time -l` and catch a return of full-file copies or a large interpreter
//! slowdown without needing the retail package. The saved retail-package benchmark and its
//! stricter limits are in `benchmarks/xbox-runtime/`.

#![cfg(target_os = "macos")]

use std::fs;
use std::path::PathBuf;
use std::process::Command;

/// A large synthetic `.text` section makes a full-file copy add its 32 MiB to both measures.
const BIG_SECTION: usize = 32 * 1024 * 1024;
/// Improved synthetic loads are about 41-42 MiB RSS and 35 MiB footprint.
const MAX_RSS_BYTES: u64 = 64 * 1024 * 1024;
const MAX_FOOTPRINT_BYTES: u64 = 56 * 1024 * 1024;

/// The synthetic infinite loop executes about 9 million instructions/s in the debug binary.
/// Taking the median of three samples keeps the floor stable while catching a large slowdown.
const THROUGHPUT_INSTRUCTIONS: u64 = 5_000_000;
const THROUGHPUT_SAMPLES: usize = 3;
const MIN_INSTRUCTIONS_PER_SECOND: u64 = 6_000_000;
/// The synthetic startup currently uses about 16 MiB RSS and 5 MiB footprint. These bounds catch
/// a return of eager guest/GPU commits, which previously held roughly 18x more memory.
const MAX_STARTUP_RSS_BYTES: u64 = 64 * 1024 * 1024;
const MAX_STARTUP_FOOTPRINT_BYTES: u64 = 32 * 1024 * 1024;
/// Lazy GPU windows reserve 48 GiB of guest address space but must commit only touched pages.
/// A return of eager GPU commits would add tens of GiB to guest committed bytes.
const MAX_GUEST_COMMITTED_BYTES: u64 = 64 * 1024 * 1024;

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let folder = std::env::temp_dir().join(format!(
            "arcane-memory-regression-{name}-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir_all(&folder).expect("fixture directory");
        Self(folder)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn put(bytes: &mut [u8], offset: usize, value: &[u8]) {
    bytes[offset..offset + value.len()].copy_from_slice(value);
}

/// Minimal x64 PE32+ image with one read-execute `.text` section whose entry is `jmp $`.
fn pe(section_size: usize) -> Vec<u8> {
    assert!(
        section_size >= 0x200 && section_size.is_multiple_of(0x200),
        "section size must be a non-zero 0x200 multiple"
    );
    let mut bytes = vec![0_u8; 0x400 + section_size];
    put(&mut bytes, 0, b"MZ");
    put(&mut bytes, 0x3c, &0x80u32.to_le_bytes());
    let pe = 0x80;
    put(&mut bytes, pe, b"PE\0\0");
    put(&mut bytes, pe + 4, &0x8664u16.to_le_bytes());
    put(&mut bytes, pe + 6, &1u16.to_le_bytes());
    put(&mut bytes, pe + 20, &240u16.to_le_bytes());
    put(&mut bytes, pe + 22, &0x0022u16.to_le_bytes());
    let optional = pe + 24;
    put(&mut bytes, optional, &0x20bu16.to_le_bytes());
    put(&mut bytes, optional + 16, &0x1000u32.to_le_bytes());
    put(&mut bytes, optional + 24, &0x1_4000_0000u64.to_le_bytes());
    put(&mut bytes, optional + 32, &0x1000u32.to_le_bytes());
    put(&mut bytes, optional + 36, &0x200u32.to_le_bytes());
    let image_size = (0x1000 + section_size as u64 + 0xfff) & !0xfff;
    put(
        &mut bytes,
        optional + 56,
        &(image_size as u32).to_le_bytes(),
    );
    put(&mut bytes, optional + 60, &0x400u32.to_le_bytes());
    put(&mut bytes, optional + 68, &3u16.to_le_bytes());
    put(&mut bytes, optional + 70, &0x8140u16.to_le_bytes());
    put(&mut bytes, optional + 108, &16u32.to_le_bytes());
    let section = optional + 240;
    put(&mut bytes, section, b".text");
    put(
        &mut bytes,
        section + 8,
        &(section_size as u32).to_le_bytes(),
    );
    put(&mut bytes, section + 12, &0x1000u32.to_le_bytes());
    put(
        &mut bytes,
        section + 16,
        &(section_size as u32).to_le_bytes(),
    );
    put(&mut bytes, section + 20, &0x400u32.to_le_bytes());
    put(&mut bytes, section + 36, &0x6000_0020u32.to_le_bytes());
    // jmp $ at the entry point.
    put(&mut bytes, 0x400, &[0xeb, 0xfe]);
    bytes
}

struct Measured {
    success: bool,
    stdout: String,
    stderr: String,
    max_rss_bytes: u64,
    peak_footprint_bytes: u64,
}

fn metric(stderr: &str, suffix: &str) -> u64 {
    stderr
        .lines()
        .find_map(|line| {
            line.trim_end()
                .ends_with(suffix)
                .then(|| line.split_whitespace().next()?.parse::<u64>().ok())
                .flatten()
        })
        .unwrap_or_else(|| panic!("missing {suffix:?} in /usr/bin/time output:\n{stderr}"))
}

fn run_measured(args: &[&str]) -> Measured {
    let output = Command::new("/usr/bin/time")
        .arg("-l")
        .arg(env!("CARGO_BIN_EXE_arcane"))
        .args(args)
        .output()
        .expect("run /usr/bin/time");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    Measured {
        success: output.status.success(),
        max_rss_bytes: metric(&stderr, "maximum resident set size"),
        peak_footprint_bytes: metric(&stderr, "peak memory footprint"),
        stdout,
        stderr,
    }
}

fn astrix_field(stdout: &str, key: &str) -> String {
    let line = stdout
        .lines()
        .rev()
        .find(|line| line.starts_with("astrix:"))
        .unwrap_or_else(|| panic!("missing astrix line:\n{stdout}"));
    line["astrix:".len()..]
        .split_whitespace()
        .find_map(|pair| {
            let (name, value) = pair.split_once('=')?;
            (name == key).then(|| value.to_owned())
        })
        .unwrap_or_else(|| panic!("missing astrix field {key:?}:\n{line}"))
}

fn memory_field(stdout: &str, key: &str) -> u64 {
    let line = stdout
        .lines()
        .rev()
        .find(|line| line.starts_with("memory:"))
        .unwrap_or_else(|| panic!("missing guest memory line:\n{stdout}"));
    line["memory:".len()..]
        .split_whitespace()
        .find_map(|pair| {
            let (name, value) = pair.split_once('=')?;
            (name == key).then(|| value.parse::<u64>().ok()).flatten()
        })
        .unwrap_or_else(|| panic!("missing guest memory field {key:?}:\n{line}"))
}

fn assert_startup_contract(result: &Measured, instructions: u64) {
    assert_eq!(
        astrix_field(&result.stdout, "instructions"),
        instructions.to_string(),
        "the bounded run did not execute exactly {instructions} instructions"
    );
    let entry = format!("executed {instructions} instruction(s)");
    assert!(
        result.stdout.contains(&entry),
        "missing F ENTRY execution count {entry:?}:\n{}",
        result.stdout
    );
    let stop = format!(
        "K START: STOPPED — instruction budget {instructions} reached after {instructions} instruction(s)"
    );
    assert!(
        result.stdout.contains(&stop),
        "missing exact stop line {stop:?}:\n{}",
        result.stdout
    );
    let committed = memory_field(&result.stdout, "committed");
    assert!(
        committed > 0,
        "xbox-start reported zero guest committed memory"
    );
    assert!(
        committed <= MAX_GUEST_COMMITTED_BYTES,
        "xbox-start guest committed memory {committed} exceeds {MAX_GUEST_COMMITTED_BYTES} bytes; lazy GPU commitment may have regressed"
    );
    assert!(
        result.max_rss_bytes <= MAX_STARTUP_RSS_BYTES,
        "xbox-start max RSS {} exceeds {} bytes; lazy startup memory may have regressed",
        result.max_rss_bytes,
        MAX_STARTUP_RSS_BYTES
    );
    assert!(
        result.peak_footprint_bytes <= MAX_STARTUP_FOOTPRINT_BYTES,
        "xbox-start peak footprint {} exceeds {} bytes; lazy startup memory may have regressed",
        result.peak_footprint_bytes,
        MAX_STARTUP_FOOTPRINT_BYTES
    );
}

#[test]
fn title_load_and_host_mapper_stay_below_streaming_memory_limits() {
    let scratch = Scratch::new("streaming");
    let folder = scratch.0.to_str().expect("utf-8 temp path");
    fs::write(scratch.0.join("game_scarlett_master.exe"), pe(BIG_SECTION))
        .expect("write synthetic title");

    for command in ["xbox-load", "xbox-map"] {
        let result = run_measured(&[command, folder]);
        assert!(
            result.success,
            "{command} failed:\nstdout:\n{}\nstderr:\n{}",
            result.stdout, result.stderr
        );
        assert!(
            result.max_rss_bytes <= MAX_RSS_BYTES,
            "{command} max RSS {} exceeds {} bytes; section streaming may have regressed",
            result.max_rss_bytes,
            MAX_RSS_BYTES
        );
        assert!(
            result.peak_footprint_bytes <= MAX_FOOTPRINT_BYTES,
            "{command} peak footprint {} exceeds {} bytes; a full image copy may have returned",
            result.peak_footprint_bytes,
            MAX_FOOTPRINT_BYTES
        );
        if command == "xbox-load" {
            let committed = memory_field(&result.stdout, "committed");
            assert!(
                committed > 0 && committed <= MAX_GUEST_COMMITTED_BYTES,
                "xbox-load guest committed memory {committed} lies outside 1..={MAX_GUEST_COMMITTED_BYTES}; lazy host commits may have regressed"
            );
        }
    }
}

#[test]
fn startup_instruction_throughput_stays_above_floor() {
    let scratch = Scratch::new("throughput");
    let folder = scratch.0.to_str().expect("utf-8 temp path");
    fs::write(scratch.0.join("game_scarlett_master.exe"), pe(0x200))
        .expect("write synthetic title");
    let instructions = THROUGHPUT_INSTRUCTIONS.to_string();

    let mut throughputs = Vec::with_capacity(THROUGHPUT_SAMPLES);
    for _ in 0..THROUGHPUT_SAMPLES {
        let result = run_measured(&["xbox-start", folder, "--execute", &instructions]);
        assert!(
            result.success,
            "xbox-start failed:\nstdout:\n{}\nstderr:\n{}",
            result.stdout, result.stderr
        );
        assert_startup_contract(&result, THROUGHPUT_INSTRUCTIONS);
        let throughput: u64 = astrix_field(&result.stdout, "instructions_per_second")
            .parse()
            .expect("integer throughput");
        throughputs.push(throughput);
    }
    throughputs.sort_unstable();
    let median = throughputs[THROUGHPUT_SAMPLES / 2];
    assert!(
        median >= MIN_INSTRUCTIONS_PER_SECOND,
        "median throughput {median} instructions/s is below the {MIN_INSTRUCTIONS_PER_SECOND} floor"
    );
}

#[test]
fn startup_thousand_instructions_execute_exactly() {
    let scratch = Scratch::new("startup-1000");
    let folder = scratch.0.to_str().expect("utf-8 temp path");
    fs::write(scratch.0.join("game_scarlett_master.exe"), pe(0x200))
        .expect("write synthetic title");
    let result = run_measured(&["xbox-start", folder, "--execute", "1000"]);
    assert!(
        result.success,
        "xbox-start 1000 failed:\nstdout:\n{}\nstderr:\n{}",
        result.stdout, result.stderr
    );
    assert_startup_contract(&result, 1_000);
}
