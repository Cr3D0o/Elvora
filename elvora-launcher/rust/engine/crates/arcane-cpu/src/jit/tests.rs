//! JIT regression tests.
//!
//! Every execution test uses a real anonymous guest arena, the production Part 2 decoder and the
//! production Part 3 translator. Expected values are written independently as x86-64 semantics,
//! not read back from the JIT.

#![cfg(target_arch = "aarch64")]

use super::cache::{CacheLimits, TranslationCache};
use super::memory::ExecutablePage;
use super::{
    cache_identity, AdaptiveConfig, CompilationLevel, JitConfig, JitEngine, JitError, JitRun,
    JitStop, JitTimings, MaintenanceBudget, TranslationPool, CACHE_FORMAT_VERSION,
};
use crate::arm64::{GuestContext, OptimizationLevel, OptimizationOptions};
use crate::x86::{decode_one, Instruction};
use crate::{CpuError, GuestState, Memory};
use arcane_mem::{GuestArena, Protection};
use std::cell::{Cell, RefCell};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const CODE: u64 = 0x1000;
const STACK_TOP: u64 = 0x6000;
const DATA: u64 = 0x5000;

static CACHE_TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct CacheTemp(PathBuf);

impl CacheTemp {
    fn new(name: &str) -> Self {
        let unique = format!(
            "elvora-jit-cache-integration-{name}-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
            CACHE_TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(unique);
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create cache test directory");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for CacheTemp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn cache_limits() -> CacheLimits {
    CacheLimits {
        max_entries: 16,
        max_bytes: 1024 * 1024,
    }
}

struct RacingMemory {
    inner: RefCell<Fixture>,
    armed: Cell<bool>,
    mutated: Cell<bool>,
    replacement_code: Vec<u8>,
}

impl RacingMemory {
    fn new(code: &[u8], replacement_code: Vec<u8>) -> Self {
        Self {
            inner: RefCell::new(Fixture::new(code)),
            armed: Cell::new(false),
            mutated: Cell::new(false),
            replacement_code,
        }
    }

    fn base(&self) -> u64 {
        self.inner.borrow().base()
    }
}

impl Memory for RacingMemory {
    fn read(&self, address: u64, out: &mut [u8]) -> Result<(), CpuError> {
        self.inner.borrow().memory_read(address, out)
    }

    fn write(&mut self, address: u64, bytes: &[u8]) -> Result<(), CpuError> {
        self.inner.borrow_mut().write(address, bytes)
    }

    fn fetch(&self, address: u64, out: &mut [u8]) -> Result<(), CpuError> {
        // The cache store reads a complete validation window after compilation. Mutate the source
        // immediately before that read to prove that the old page is not paired with new bytes.
        let validation_lookahead = address == CODE + 1 && out.len() == 15;
        if self.armed.get()
            && !self.mutated.get()
            && ((address == CODE && out.len() >= 16) || validation_lookahead)
        {
            self.mutated.set(true);
            self.inner.borrow_mut().write_code(&self.replacement_code);
        }
        self.inner.borrow().memory_read(address, out)
    }
}

fn cache_files(path: &Path) -> Vec<PathBuf> {
    let mut files: Vec<_> = fs::read_dir(path)
        .expect("read cache directory")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("arcjit"))
        .collect();
    files.sort();
    files
}

struct Fixture {
    arena: GuestArena,
}

impl Fixture {
    fn new(code: &[u8]) -> Self {
        let mut arena = GuestArena::reserve(0x10000).expect("reserve guest arena");
        arena
            .commit(0, arena.len(), true)
            .expect("commit guest arena");
        let mut fixture = Self { arena };
        fixture.write_code(code);
        fixture
            .write(STACK_TOP, &0_u64.to_le_bytes())
            .expect("stack sentinel");
        fixture
    }

    fn base(&self) -> u64 {
        self.arena.base() as u64
    }

    fn write_code(&mut self, code: &[u8]) {
        self.write(CODE, code).expect("write guest code");
    }

    fn read_u64(&self, address: u64) -> u64 {
        let mut bytes = [0_u8; 8];
        self.memory_read(address, &mut bytes).expect("read u64");
        u64::from_le_bytes(bytes)
    }

    fn memory_read(&self, address: u64, out: &mut [u8]) -> Result<(), CpuError> {
        let offset = usize::try_from(address).map_err(|_| CpuError::Memory {
            rip: address,
            length: out.len(),
        })?;
        let bytes = self
            .arena
            .read(offset, out.len())
            .map_err(|_| CpuError::Memory {
                rip: address,
                length: out.len(),
            })?;
        out.copy_from_slice(bytes);
        Ok(())
    }

    fn write(&mut self, address: u64, bytes: &[u8]) -> Result<(), CpuError> {
        let offset = usize::try_from(address).map_err(|_| CpuError::Memory {
            rip: address,
            length: bytes.len(),
        })?;
        self.arena
            .write(offset, bytes.len())
            .map_err(|_| CpuError::Memory {
                rip: address,
                length: bytes.len(),
            })?
            .copy_from_slice(bytes);
        Ok(())
    }
}

impl Memory for Fixture {
    fn read(&self, address: u64, out: &mut [u8]) -> Result<(), CpuError> {
        self.memory_read(address, out)
    }

    fn write(&mut self, address: u64, bytes: &[u8]) -> Result<(), CpuError> {
        self.write(address, bytes)
    }
}

fn state(entry: u64) -> GuestState {
    let mut state = GuestState::at(entry);
    state.registers[GuestState::RSP] = STACK_TOP;
    state
}

fn run(
    engine: &mut JitEngine,
    fixture: &mut Fixture,
    state: GuestState,
) -> Result<JitRun, JitError> {
    let base = fixture.base();
    engine.run(fixture, state, base)
}

fn hot_engine() -> JitEngine {
    JitEngine::new(JitConfig {
        hot_threshold: 1,
        ..JitConfig::default()
    })
}

fn mov_rax(value: u64) -> Vec<u8> {
    let mut bytes = vec![0x48, 0xb8];
    bytes.extend_from_slice(&value.to_le_bytes());
    bytes
}

fn mov_rbx(value: u64) -> Vec<u8> {
    let mut bytes = vec![0x48, 0xbb];
    bytes.extend_from_slice(&value.to_le_bytes());
    bytes
}

fn ret_code() -> Vec<u8> {
    vec![0xc3]
}

#[test]
fn jit_timing_is_off_by_default_and_records_only_when_enabled() {
    let mut code = mov_rax(5);
    code.extend_from_slice(&[0x48, 0x83, 0xc0, 0x03]);
    code.push(0xc3);

    let mut untimed_fixture = Fixture::new(&code);
    let mut untimed = hot_engine();
    let untimed_cold = run(&mut untimed, &mut untimed_fixture, state(CODE)).expect("untimed cold");
    let untimed_hot = run(&mut untimed, &mut untimed_fixture, state(CODE)).expect("untimed hot");
    assert!(!untimed.timing_enabled());
    assert_eq!(untimed.timings(), JitTimings::default());

    let mut timed_fixture = Fixture::new(&code);
    let mut timed = hot_engine().with_timing();
    let timed_cold = run(&mut timed, &mut timed_fixture, state(CODE)).expect("timed cold");
    let timed_hot = run(&mut timed, &mut timed_fixture, state(CODE)).expect("timed hot");
    assert!(timed.timing_enabled());
    assert_eq!(untimed_cold.state, timed_cold.state);
    assert_eq!(untimed_hot.state, timed_hot.state);
    assert_eq!(untimed_cold.instructions, timed_cold.instructions);
    assert_eq!(untimed_hot.instructions, timed_hot.instructions);
    assert_eq!(untimed_cold.stop, timed_cold.stop);
    assert_eq!(untimed_hot.stop, timed_hot.stop);
    assert_eq!(untimed.stats(), timed.stats());

    let timings = timed.timings();
    assert!(timings.decode_ns > 0, "decode timing was not recorded");
    assert!(
        timings.translation_ns > 0,
        "translation timing was not recorded"
    );
    assert!(timings.publish_ns > 0, "publish timing was not recorded");
    assert!(
        timings.execution_ns > 0,
        "execution timing was not recorded"
    );
    assert!(timings.timed_blocks >= 2);
    assert!(timings.timed_runs >= 2);
}

#[test]
fn jit_timing_records_cache_lookup_and_load_on_a_hit() {
    let temp = CacheTemp::new("timing-hit");
    let cache_path = temp.path().join("translations");
    let config = hot_engine().config();
    let code = ret_code();

    let mut populate_fixture = Fixture::new(&code);
    {
        let mut populate =
            JitEngine::open_cache(config, &cache_path, cache_limits()).expect("open populate");
        run(&mut populate, &mut populate_fixture, state(CODE)).expect("populate cold");
        run(&mut populate, &mut populate_fixture, state(CODE)).expect("populate compile");
    }

    let mut fixture = Fixture::new(&code);
    let mut restored =
        JitEngine::open_cache(config, &cache_path, cache_limits()).expect("open restored");
    restored.enable_timing();
    let hit = run(&mut restored, &mut fixture, state(CODE)).expect("restored hit");
    assert_eq!(hit.compilations, 0);
    assert!(restored.stats().cache_hits >= 1);

    let timings = restored.timings();
    assert!(timings.cache_lookup_ns > 0);
    assert!(timings.cache_load_ns > 0);
    assert!(timings.execution_ns > 0);
    assert!(timings.timed_blocks >= 1);
    assert!(timings.timed_runs >= 1);
    assert_eq!(timings.translation_ns, 0);
    assert_eq!(timings.publish_ns, 0);
}

#[test]
fn jit_timing_reset_clears_values_but_keeps_collection_enabled() {
    let mut code = mov_rax(5);
    code.extend_from_slice(&[0x48, 0x83, 0xc0, 0x03]);
    code.push(0xc3);
    let mut fixture = Fixture::new(&code);
    let mut engine = hot_engine().with_timing();
    run(&mut engine, &mut fixture, state(CODE)).expect("cold");
    run(&mut engine, &mut fixture, state(CODE)).expect("hot");
    assert!(engine.timings() != JitTimings::default());

    engine.reset_timings();
    assert_eq!(engine.timings(), JitTimings::default());
    assert!(engine.timing_enabled());

    run(&mut engine, &mut fixture, state(CODE)).expect("hit after reset");
    let timings = engine.timings();
    assert!(timings.execution_ns > 0);
    assert!(timings.timed_runs >= 1);
    assert!(timings.timed_blocks >= 1);
    assert_eq!(timings.translation_ns, 0);
}

fn batch_code(adds: usize) -> Vec<u8> {
    let mut code = vec![0xb8, 0x00, 0x00, 0x00, 0x00]; // mov eax, 0
    for _ in 0..adds {
        code.extend_from_slice(&[0x83, 0xc0, 0x01]); // add eax, 1
    }
    code.push(0xc3);
    code
}

fn decode_block(bytes: &[u8]) -> Vec<Instruction> {
    let mut instructions = Vec::new();
    let mut offset = 0_usize;
    while offset < bytes.len() {
        let instruction =
            decode_one(&bytes[offset..], CODE + offset as u64).expect("decode batch instruction");
        offset += usize::from(instruction.length);
        let ends = instruction.control.ends_block();
        instructions.push(instruction);
        if ends {
            break;
        }
    }
    instructions
}

#[test]
fn executes_simple_arithmetic_on_a_hot_block() {
    let mut code = mov_rax(5);
    code.extend_from_slice(&[0x48, 0x83, 0xc0, 0x03]); // add rax, 3
    code.push(0xc3);
    assert_eq!(code.len(), 15);

    let mut fixture = Fixture::new(&code);
    let mut engine = hot_engine();

    let first = run(&mut engine, &mut fixture, state(CODE)).expect("cold run");
    assert_eq!(first.stop, JitStop::Return);
    assert_eq!(first.state.rax(), 8);
    assert_eq!(first.instructions, 3);
    assert_eq!(first.cold_blocks, 1);
    assert_eq!(first.hot_blocks, 0);
    assert_eq!(first.compilations, 0);
    assert_eq!(engine.compiled_blocks(), 0);
    assert_eq!(engine.executable_bytes(), 0);
    assert_eq!(engine.stats().translations, 0);

    let second = run(&mut engine, &mut fixture, state(CODE)).expect("hot run");
    assert_eq!(second.stop, JitStop::Return);
    assert_eq!(second.state.rax(), 8);
    assert_eq!(second.instructions, 3);
    assert_eq!(second.cold_blocks, 0);
    assert_eq!(second.hot_blocks, 1);
    assert_eq!(second.compilations, 1);
    assert_eq!(engine.compiled_blocks(), 1);
    assert!(engine.executable_bytes() > 0);
    assert_eq!(engine.stats().translations, 1);

    let info = engine.block_infos();
    assert_eq!(info.len(), 1);
    assert_eq!(info[0].source_start, CODE);
    assert_eq!(info[0].source_bytes, 15);
    assert_eq!(info[0].guest_instructions, 3);
    assert!(info[0].generated_start > 0);
    assert_eq!(info[0].generated_bytes, info[0].generated_words * 4);
    assert!(info[0].reserved_bytes >= info[0].generated_bytes);
    assert!(info[0].compiled);
}

#[test]
fn preserves_register_and_vector_state() {
    let mut fixture = Fixture::new(&ret_code());
    let mut engine = hot_engine();
    let mut original = state(CODE);
    for (index, value) in original.registers.iter_mut().enumerate() {
        *value = 0x1000 + index as u64;
    }
    original.registers[GuestState::RSP] = STACK_TOP;
    original.rflags = 0x202 | (1 << 6) | (1 << 7);
    original.xmm[0] = 0x1122_3344_5566_7788_99aa_bbcc_ddee_ff00;
    original.xmm[15] = 0xfeed_face_dead_beef_0123_4567_89ab_cdef;
    original.ymm_high[2] = 0xaaaa_bbbb_cccc_dddd_eeee_ffff_0000_1111;
    original.gs_base = 0x7000;
    original.fs_base = 0x8000;
    original.mxcsr = 0x1f80;

    let first = run(&mut engine, &mut fixture, original.clone()).expect("cold ret");
    let second = run(&mut engine, &mut fixture, original.clone()).expect("hot ret");
    assert_eq!(first.stop, JitStop::Return);
    assert_eq!(second.stop, JitStop::Return);

    for result in [first.state, second.state] {
        assert_eq!(
            result.registers[..GuestState::RSP],
            original.registers[..GuestState::RSP]
        );
        assert_eq!(
            result.registers[GuestState::RSP + 1..],
            original.registers[GuestState::RSP + 1..]
        );
        assert_eq!(result.rflags, original.rflags);
        assert_eq!(result.xmm, original.xmm);
        assert_eq!(result.ymm_high, original.ymm_high);
        assert_eq!(result.gs_base, original.gs_base);
        assert_eq!(result.fs_base, original.fs_base);
        assert_eq!(result.mxcsr, original.mxcsr);
        assert_eq!(result.rip, 0);
        // The top-level RET consumed the one sentinel return address.
        assert_eq!(result.rsp(), STACK_TOP + 8);
    }
}

#[test]
fn executes_simd_and_preserves_vector_state_across_jit_blocks() {
    let code = [0x66, 0x0f, 0xef, 0xc1, 0xc3]; // pxor xmm0, xmm1; ret
    let mut fixture = Fixture::new(&code);
    let mut engine = hot_engine();
    let mut original = state(CODE);
    original.xmm[0] = 0x1122_3344_5566_7788_99aa_bbcc_ddee_ff00;
    original.xmm[1] = 0x00ff_00ff_00ff_00ff_00ff_00ff_00ff_00ff;
    original.xmm[15] = 0xdead_beef_feed_face_0123_4567_89ab_cdef;
    original.ymm_high[0] = 0xaaaa_bbbb_cccc_dddd_eeee_ffff_0000_1111;
    original.ymm_high[1] = 0x1111_2222_3333_4444_5555_6666_7777_8888;
    let first = run(&mut engine, &mut fixture, original.clone()).expect("cold SIMD");
    let second = run(&mut engine, &mut fixture, original.clone()).expect("hot SIMD");
    for result in [first, second] {
        assert_eq!(result.stop, JitStop::Return);
        assert_eq!(
            result.state.xmm[0],
            0x11dd_33bb_5599_7777_9955_bb33_dd11_ffff
        );
        assert_eq!(result.state.xmm[1], original.xmm[1]);
        assert_eq!(result.state.xmm[15], original.xmm[15]);
        assert_eq!(result.state.ymm_high, original.ymm_high);
    }
}

#[test]
fn executes_memory_load_and_store() {
    let mut code = mov_rax(0x1122_3344_5566_7788);
    code.extend_from_slice(&mov_rbx(DATA));
    code.extend_from_slice(&[0x48, 0x89, 0x03]); // mov [rbx], rax
    code.extend_from_slice(&[0x48, 0x8b, 0x0b]); // mov rcx, [rbx]
    code.push(0xc3);

    let mut fixture = Fixture::new(&code);
    let mut engine = hot_engine();
    for iteration in 0..2 {
        let result = run(&mut engine, &mut fixture, state(CODE)).expect("memory run");
        assert_eq!(result.stop, JitStop::Return, "iteration {iteration}");
        assert_eq!(result.state.rax(), 0x1122_3344_5566_7788);
        assert_eq!(
            result.state.registers[GuestState::RCX],
            0x1122_3344_5566_7788
        );
        assert_eq!(fixture.read_u64(DATA), 0x1122_3344_5566_7788);
    }
    assert_eq!(engine.compiled_blocks(), 1);
}

#[test]
fn dispatches_conditional_branch_taken_and_not_taken() {
    let mut code = vec![0_u8; 0x18];
    code[0..3].copy_from_slice(&[0x83, 0xf8, 0x00]); // cmp eax, 0
    code[3..5].copy_from_slice(&[0x75, 0x0b]); // jne +0x0b -> 0x1010
    code[5..12].copy_from_slice(&[0x48, 0xc7, 0xc3, 1, 0, 0, 0]); // mov rbx, 1
    code[12] = 0xc3;
    code[16..23].copy_from_slice(&[0x48, 0xc7, 0xc3, 2, 0, 0, 0]); // mov rbx, 2
    code[23] = 0xc3;

    for (eax, expected_rbx) in [(0_u64, 1_u64), (1_u64, 2_u64)] {
        let mut fixture = Fixture::new(&code);
        let mut engine = hot_engine();
        let mut entry = state(CODE);
        entry.registers[GuestState::RAX] = eax;

        let first = run(&mut engine, &mut fixture, entry.clone()).expect("cold branch");
        let second = run(&mut engine, &mut fixture, entry).expect("hot branch");
        for result in [first, second] {
            assert_eq!(result.stop, JitStop::Return);
            assert_eq!(result.state.registers[GuestState::RBX], expected_rbx);
        }
        assert!(engine.compiled_blocks() >= 1);
    }
}

#[test]
fn dispatches_unconditional_branch() {
    let mut code = vec![0_u8; 0x0f];
    code[0..2].copy_from_slice(&[0xeb, 0x05]); // jmp 0x1007
    code[2..7].fill(0x90); // unreachable NOP padding
    code[7..14].copy_from_slice(&[0x48, 0xc7, 0xc0, 42, 0, 0, 0]); // mov rax, 42
    code[14] = 0xc3;

    let mut fixture = Fixture::new(&code);
    let mut engine = hot_engine();
    for _ in 0..2 {
        let result = run(&mut engine, &mut fixture, state(CODE)).expect("jump run");
        assert_eq!(result.stop, JitStop::Return);
        assert_eq!(result.state.rax(), 42);
    }
}

#[test]
fn handles_calls_returns_and_function_boundaries() {
    let mut code = vec![0_u8; 0x1108];
    code[0..5].copy_from_slice(&[0xe8, 0xfb, 0x00, 0x00, 0x00]); // call 0x1100
    code[5] = 0xc3; // return to the top-level sentinel
    code[0x100..0x107].copy_from_slice(&[0x48, 0xc7, 0xc0, 9, 0, 0, 0]); // mov rax, 9
    code[0x107] = 0xc3;

    let mut fixture = Fixture::new(&code);
    let mut engine = hot_engine();
    for _ in 0..2 {
        let result = run(&mut engine, &mut fixture, state(CODE)).expect("call run");
        assert_eq!(result.stop, JitStop::Return);
        assert_eq!(result.state.rax(), 9);
        // The call pushes one return address and the two RETs pop it and the sentinel.
        assert_eq!(result.state.rsp(), STACK_TOP + 8);
        assert_eq!(result.state.rip, 0);
    }
    assert_eq!(engine.compiled_blocks(), 3);
}

#[test]
fn runs_a_loop_across_multiple_blocks() {
    let mut code = vec![0_u8; 0x0d];
    code[0..7].copy_from_slice(&[0x48, 0xc7, 0xc0, 3, 0, 0, 0]); // mov rax, 3
    code[7..10].copy_from_slice(&[0x48, 0xff, 0xc8]); // dec rax
    code[10..12].copy_from_slice(&[0x75, 0xfb]); // jne 0x1007
    code[12] = 0xc3;

    let mut fixture = Fixture::new(&code);
    let mut engine = hot_engine();
    for _ in 0..2 {
        let result = run(&mut engine, &mut fixture, state(CODE)).expect("loop run");
        assert_eq!(result.stop, JitStop::Return);
        assert_eq!(result.state.rax(), 0);
    }
    assert!(engine.compiled_blocks() >= 2);
}

#[test]
fn adaptive_profile_counts_dispatches_and_branch_outcomes() {
    // mov rax, 2; dec rax; jne 0x1007; ret -- one conditional block executes three times.
    let mut code = vec![0_u8; 0x0d];
    code[0..7].copy_from_slice(&[0x48, 0xc7, 0xc0, 2, 0, 0, 0]);
    code[7..10].copy_from_slice(&[0x48, 0xff, 0xc8]);
    code[10..12].copy_from_slice(&[0x75, 0xfb]);
    code[12] = 0xc3;
    let config = JitConfig {
        hot_threshold: 1,
        adaptive: AdaptiveConfig {
            enabled: true,
            auto_maintain: false,
            ..AdaptiveConfig::default()
        },
        ..JitConfig::default()
    };
    let mut fixture = Fixture::new(&code);
    let mut engine = JitEngine::new(config);
    let first = run(&mut engine, &mut fixture, state(CODE)).expect("first adaptive run");
    let second = run(&mut engine, &mut fixture, state(CODE)).expect("second adaptive run");
    assert_eq!(first.state.rax(), 0);
    assert_eq!(second.state.rax(), 0);
    let profiles = engine.profile_snapshot();
    let profile = profiles
        .iter()
        .find(|profile| profile.address == CODE)
        .expect("loop profile");
    assert!(profile.executions >= 2);
    assert!(profile.taken_branches >= 1);
    assert_eq!(profile.level, CompilationLevel::Optimized);
    assert!(engine.adaptive_stats().executions > 0);
}

#[test]
fn adaptive_levels_recompile_to_a_superblock_and_keep_the_old_lease_alive() {
    let mut code = Vec::new();
    for _ in 0..6 {
        code.extend_from_slice(&[0x48, 0x83, 0xc0, 1]); // add rax, 1
    }
    code.push(0xc3);
    let adaptive = AdaptiveConfig {
        enabled: true,
        initial_level: CompilationLevel::Direct,
        level2_after: 1,
        level3_after: 2,
        min_level3_instructions: 6,
        max_level3_instructions: 8,
        max_level3_bytes: 64,
        max_level3_blocks: 4,
        max_profile_blocks: 16,
        cooldown_runs: 1,
        max_recompiles_per_pass: 2,
        auto_maintain: false,
    };
    let config = JitConfig {
        hot_threshold: 1,
        max_block_instructions: 4,
        max_block_bytes: 64,
        adaptive,
        ..JitConfig::default()
    };
    let mut fixture = Fixture::new(&code);
    let mut engine = JitEngine::new(config);
    run(&mut engine, &mut fixture, state(CODE)).expect("cold run");
    run(&mut engine, &mut fixture, state(CODE)).expect("direct run");
    let old_lease = engine.lease(CODE).expect("direct lease");
    let first_pass = engine.maintain(&fixture, MaintenanceBudget::default());
    assert!(first_pass.recompiled >= 1, "expected Level 2 promotion");
    assert!(
        first_pass.skipped_budget >= 1,
        "the default pass budget must bound extra candidates"
    );

    run(&mut engine, &mut fixture, state(CODE)).expect("optimized run");
    let second_pass = engine.maintain(&fixture, MaintenanceBudget::default());
    assert!(
        second_pass.recompiled >= 1,
        "expected Level 3 promotion: {second_pass:?}"
    );
    let profile = engine
        .profile_snapshot()
        .into_iter()
        .find(|profile| profile.address == CODE)
        .expect("profile");
    assert_eq!(profile.level, CompilationLevel::ProfileGuided);
    assert_eq!(engine.adaptive_stats().level3_blocks, 1);

    let final_run = run(&mut engine, &mut fixture, state(CODE)).expect("profile-guided run");
    assert_eq!(final_run.state.rax(), 6);
    let info = engine
        .block_infos()
        .into_iter()
        .find(|info| info.source_start == CODE)
        .expect("block info");
    assert_eq!(info.compilation_level, CompilationLevel::ProfileGuided);
    assert!(info.executions >= 3);

    let mut context = GuestContext::new();
    context.memory_base = fixture.base();
    unsafe {
        old_lease.call(&mut context);
    }
    assert_eq!(context.registers[0], 4, "old page must stay valid");
    assert!(engine.invalidate(CODE));
    assert!(engine.lease(CODE).is_none());
}

#[test]
fn adaptive_levels_preserve_observable_state() {
    let mut code = Vec::new();
    for _ in 0..6 {
        code.extend_from_slice(&[0x48, 0x83, 0xc0, 1]);
    }
    code.push(0xc3);

    let mut direct_fixture = Fixture::new(&code);
    let mut direct = JitEngine::new(JitConfig {
        hot_threshold: 1,
        max_block_instructions: 4,
        max_block_bytes: 64,
        optimization: OptimizationLevel::None,
        ..JitConfig::default()
    });
    run(&mut direct, &mut direct_fixture, state(CODE)).expect("direct cold");
    let direct_run = run(&mut direct, &mut direct_fixture, state(CODE)).expect("direct hot");

    let mut optimized_fixture = Fixture::new(&code);
    let mut optimized = JitEngine::new(JitConfig {
        hot_threshold: 1,
        max_block_instructions: 4,
        max_block_bytes: 64,
        optimization: OptimizationLevel::Basic,
        ..JitConfig::default()
    });
    run(&mut optimized, &mut optimized_fixture, state(CODE)).expect("optimized cold");
    let optimized_run =
        run(&mut optimized, &mut optimized_fixture, state(CODE)).expect("optimized hot");

    let mut guided_fixture = Fixture::new(&code);
    let mut guided = JitEngine::new(JitConfig {
        hot_threshold: 1,
        max_block_instructions: 4,
        max_block_bytes: 64,
        adaptive: AdaptiveConfig {
            enabled: true,
            initial_level: CompilationLevel::Direct,
            level2_after: 1,
            level3_after: 2,
            min_level3_instructions: 6,
            max_level3_instructions: 8,
            max_level3_bytes: 64,
            max_recompiles_per_pass: 2,
            ..AdaptiveConfig::default()
        },
        ..JitConfig::default()
    });
    run(&mut guided, &mut guided_fixture, state(CODE)).expect("guided cold");
    run(&mut guided, &mut guided_fixture, state(CODE)).expect("guided direct");
    guided.maintain(&guided_fixture, MaintenanceBudget::default());
    run(&mut guided, &mut guided_fixture, state(CODE)).expect("guided optimized");
    guided.maintain(&guided_fixture, MaintenanceBudget::default());
    let guided_run = run(&mut guided, &mut guided_fixture, state(CODE)).expect("guided hot");

    assert_eq!(direct_run.state, optimized_run.state);
    assert_eq!(optimized_run.state, guided_run.state);
    assert_eq!(guided_run.state.rax(), 6);
}

#[test]
fn adaptive_failed_promotion_keeps_the_previous_page_live() {
    let mut code = mov_rax(9);
    code.push(0xc3);
    let mut fixture = Fixture::new(&code);
    let mut engine = JitEngine::new(JitConfig {
        hot_threshold: 1,
        adaptive: AdaptiveConfig {
            enabled: true,
            initial_level: CompilationLevel::Optimized,
            auto_maintain: false,
            ..AdaptiveConfig::default()
        },
        ..JitConfig::default()
    });
    run(&mut engine, &mut fixture, state(CODE)).expect("cold");
    run(&mut engine, &mut fixture, state(CODE)).expect("hot");
    let lease = engine.lease(CODE).expect("old page");
    let error = engine
        .recompile_block(&fixture, CODE, CompilationLevel::ProfileGuided)
        .expect_err("a return block has no fallthrough superblock");
    assert!(matches!(error, JitError::InvalidConfig { .. }));
    assert_eq!(engine.compiled_blocks(), 1);
    assert_eq!(engine.stats().adaptive_failures, 1);
    assert_eq!(engine.adaptive_stats().failures, 1);
    let mut context = GuestContext::new();
    context.memory_base = fixture.base();
    unsafe {
        lease.call(&mut context);
    }
    assert_eq!(context.registers[0], 9);
}

#[test]
fn adaptive_failed_superblock_plan_keeps_the_optimized_page() {
    let mut code = Vec::new();
    for _ in 0..4 {
        code.extend_from_slice(&[0x48, 0x83, 0xc0, 1]); // add rax, 1
    }
    code.push(0xc3);
    let mut fixture = Fixture::new(&code);
    let mut engine = JitEngine::new(JitConfig {
        hot_threshold: 1,
        max_block_instructions: 4,
        max_block_bytes: 64,
        adaptive: AdaptiveConfig {
            enabled: true,
            initial_level: CompilationLevel::Optimized,
            level3_after: 1,
            min_level3_instructions: 64,
            max_level3_instructions: 64,
            max_level3_bytes: 64,
            ..AdaptiveConfig::default()
        },
        ..JitConfig::default()
    });
    run(&mut engine, &mut fixture, state(CODE)).expect("cold");
    run(&mut engine, &mut fixture, state(CODE)).expect("optimized hot");
    let lease = engine.lease(CODE).expect("optimized page");
    let error = engine
        .recompile_block(&fixture, CODE, CompilationLevel::ProfileGuided)
        .expect_err("the configured superblock minimum is too large");
    assert!(matches!(error, JitError::InvalidConfig { .. }));
    assert!(engine.compiled_blocks() >= 1);
    assert_eq!(
        engine
            .block_infos()
            .into_iter()
            .find(|info| info.source_start == CODE)
            .expect("source block")
            .compilation_level,
        CompilationLevel::Optimized
    );
    let cooldown = engine.maintain(&fixture, MaintenanceBudget::default());
    assert_eq!(cooldown.recompiled, 0);
    assert!(cooldown.skipped_cooldown >= 1);
    let mut context = GuestContext::new();
    context.memory_base = fixture.base();
    unsafe {
        lease.call(&mut context);
    }
    assert_eq!(context.registers[0], 4);
}

#[test]
fn adaptive_source_change_clears_the_old_profile() {
    let code = mov_rax(5);
    let mut fixture = Fixture::new(&[code, vec![0xc3]].concat());
    let mut engine = JitEngine::new(JitConfig {
        hot_threshold: 1,
        adaptive: AdaptiveConfig {
            enabled: true,
            initial_level: CompilationLevel::Optimized,
            ..AdaptiveConfig::default()
        },
        ..JitConfig::default()
    });
    run(&mut engine, &mut fixture, state(CODE)).expect("cold");
    run(&mut engine, &mut fixture, state(CODE)).expect("hot");
    let before = engine
        .profile_snapshot()
        .into_iter()
        .find(|profile| profile.address == CODE)
        .expect("old profile");
    assert_eq!(before.executions, 2);
    assert_eq!(before.level, CompilationLevel::Optimized);

    fixture.write_code(&[mov_rax(9), vec![0xc3]].concat());
    let changed = run(&mut engine, &mut fixture, state(CODE)).expect("changed source");
    assert_eq!(changed.state.rax(), 9);
    assert_eq!(changed.cold_blocks, 1);
    let after = engine
        .profile_snapshot()
        .into_iter()
        .find(|profile| profile.address == CODE)
        .expect("fresh profile");
    assert_eq!(after.executions, 1);
    assert_eq!(after.level, CompilationLevel::Interpreter);
    assert_eq!(engine.compiled_blocks(), 0);
}

#[test]
fn adaptive_recompile_does_not_replace_the_persistent_cache_entry() {
    let temp = CacheTemp::new("adaptive-cache");
    let cache_path = temp.path().join("translations");
    let mut code = Vec::new();
    for _ in 0..6 {
        code.extend_from_slice(&[0x48, 0x83, 0xc0, 1]);
    }
    code.push(0xc3);
    let config = JitConfig {
        hot_threshold: 1,
        max_block_instructions: 4,
        max_block_bytes: 64,
        adaptive: AdaptiveConfig {
            enabled: true,
            initial_level: CompilationLevel::Direct,
            level2_after: 1,
            level3_after: 2,
            min_level3_instructions: 6,
            max_level3_instructions: 8,
            max_level3_bytes: 64,
            cooldown_runs: 1,
            auto_maintain: false,
            ..AdaptiveConfig::default()
        },
        ..JitConfig::default()
    };
    let mut fixture = Fixture::new(&code);
    let mut engine = JitEngine::open_cache(config, &cache_path, cache_limits()).expect("cache");
    run(&mut engine, &mut fixture, state(CODE)).expect("cold");
    run(&mut engine, &mut fixture, state(CODE)).expect("direct");
    let entries_before = engine.cache_stats().expect("cache stats").entries;
    assert!(entries_before > 0);
    engine.maintain(&fixture, MaintenanceBudget::default());
    run(&mut engine, &mut fixture, state(CODE)).expect("optimized");
    engine.maintain(&fixture, MaintenanceBudget::default());
    assert_eq!(
        engine.cache_stats().expect("cache stats").entries,
        entries_before,
        "a runtime recompile must not overwrite the persistent entry"
    );
    assert_eq!(
        engine
            .block_infos()
            .into_iter()
            .find(|info| info.source_start == CODE)
            .expect("block")
            .compilation_level,
        CompilationLevel::ProfileGuided
    );
}

#[test]
fn adaptive_level3_page_limit_bounds_a_pass() {
    let mut code = Vec::new();
    for _ in 0..8 {
        code.extend_from_slice(&[0x48, 0x83, 0xc0, 1]); // add rax, 1
    }
    code.push(0xc3);
    let mut fixture = Fixture::new(&code);
    let mut engine = JitEngine::new(JitConfig {
        hot_threshold: 1,
        max_block_instructions: 4,
        max_block_bytes: 64,
        adaptive: AdaptiveConfig {
            enabled: true,
            initial_level: CompilationLevel::Optimized,
            level3_after: 1,
            min_level3_instructions: 6,
            max_level3_instructions: 8,
            max_level3_bytes: 64,
            max_level3_blocks: 1,
            cooldown_runs: 1,
            max_recompiles_per_pass: 4,
            auto_maintain: false,
            ..AdaptiveConfig::default()
        },
        ..JitConfig::default()
    });
    run(&mut engine, &mut fixture, state(CODE)).expect("cold");
    run(&mut engine, &mut fixture, state(CODE)).expect("optimized");
    let report = engine.maintain(
        &fixture,
        MaintenanceBudget {
            max_candidates: 4,
            max_recompiles: 4,
        },
    );
    assert_eq!(report.recompiled, 1);
    assert!(report.skipped_budget >= 1);
    assert_eq!(engine.adaptive_stats().level3_blocks, 1);
}

#[test]
fn adaptive_auto_maintenance_runs_at_a_safe_run_boundary() {
    let mut code = Vec::new();
    for _ in 0..6 {
        code.extend_from_slice(&[0x48, 0x83, 0xc0, 1]);
    }
    code.push(0xc3);
    let mut fixture = Fixture::new(&code);
    let mut engine = JitEngine::new(JitConfig {
        hot_threshold: 1,
        max_block_instructions: 4,
        max_block_bytes: 64,
        adaptive: AdaptiveConfig {
            enabled: true,
            initial_level: CompilationLevel::Direct,
            level2_after: 1,
            level3_after: 2,
            min_level3_instructions: 6,
            max_level3_instructions: 8,
            max_level3_bytes: 64,
            max_recompiles_per_pass: 1,
            auto_maintain: true,
            ..AdaptiveConfig::default()
        },
        ..JitConfig::default()
    });
    run(&mut engine, &mut fixture, state(CODE)).expect("cold");
    let hot = run(&mut engine, &mut fixture, state(CODE)).expect("direct hot");
    let maintenance = hot.maintenance.expect("automatic maintenance result");
    assert!(maintenance.recompiled >= 1);
    assert_eq!(hot.state.rax(), 6);
}

#[test]
fn adaptive_profile_map_is_bounded() {
    let mut code = vec![0_u8; 0x0d];
    code[0..7].copy_from_slice(&[0x48, 0xc7, 0xc0, 2, 0, 0, 0]);
    code[7..10].copy_from_slice(&[0x48, 0xff, 0xc8]);
    code[10..12].copy_from_slice(&[0x75, 0xfb]);
    code[12] = 0xc3;
    let mut fixture = Fixture::new(&code);
    let mut engine = JitEngine::new(JitConfig {
        hot_threshold: 1,
        adaptive: AdaptiveConfig {
            enabled: true,
            max_profile_blocks: 1,
            ..AdaptiveConfig::default()
        },
        ..JitConfig::default()
    });
    for _ in 0..3 {
        run(&mut engine, &mut fixture, state(CODE)).expect("bounded profile run");
    }
    assert!(engine.profile_snapshot().len() <= 1);
}

#[test]
fn adaptive_identity_is_separate_from_the_standard_cache() {
    let standard = JitConfig::default();
    let adaptive = JitConfig {
        adaptive: AdaptiveConfig {
            enabled: true,
            ..AdaptiveConfig::default()
        },
        ..standard
    };
    assert_ne!(
        cache_identity(&standard, [0; 32]).config_hash,
        cache_identity(&adaptive, [0; 32]).config_hash
    );
}

#[test]
fn hotness_threshold_defers_executable_memory() {
    let mut fixture = Fixture::new(&ret_code());
    let mut engine = JitEngine::new(JitConfig {
        hot_threshold: 3,
        ..JitConfig::default()
    });

    for _ in 0..3 {
        let result = run(&mut engine, &mut fixture, state(CODE)).expect("cold run");
        assert_eq!(result.stop, JitStop::Return);
        assert_eq!(result.cold_blocks, 1);
        assert_eq!(result.hot_blocks, 0);
        assert_eq!(engine.compiled_blocks(), 0);
        assert_eq!(engine.executable_bytes(), 0);
        assert_eq!(engine.stats().translations, 0);
        assert_eq!(
            engine.block_infos()[0].compilation_level,
            CompilationLevel::Interpreter
        );
    }

    let result = run(&mut engine, &mut fixture, state(CODE)).expect("threshold run");
    assert_eq!(result.stop, JitStop::Return);
    assert_eq!(result.hot_blocks, 1);
    assert_eq!(result.compilations, 1);
    assert_eq!(engine.compiled_blocks(), 1);
    assert!(engine.executable_bytes() > 0);
    assert_eq!(
        engine.block_infos()[0].compilation_level,
        CompilationLevel::Optimized
    );
}

#[test]
fn translation_failure_uses_interpreter_fallback_without_a_page() {
    let mut fixture = Fixture::new(&[0x48, 0x11, 0xd8, 0xc3]); // adc rax, rbx; ret
    let mut engine = hot_engine();
    let mut initial = state(CODE);
    initial.registers[GuestState::RAX] = 1;
    initial.registers[GuestState::RBX] = 2;
    initial.rflags |= crate::flags::CF;

    // The interpreter already executes ADC. A hot block that the backend rejects must keep
    // running through the interpreter instead of stopping.
    let cold = run(&mut engine, &mut fixture, initial.clone()).expect("cold ADC");
    assert_eq!(cold.cold_blocks, 1);
    assert_eq!(engine.compiled_blocks(), 0);
    let hot = run(&mut engine, &mut fixture, initial).expect("fallback ADC");
    assert_eq!(hot.state.rax(), 4);
    assert!(!hot.state.flag(crate::flags::CF));
    assert_eq!(hot.stop, JitStop::Return);
    assert_eq!(hot.fallback_blocks, 1);
    assert_eq!(hot.fallback_instructions, 2);
    assert_eq!(hot.hot_blocks, 0);
    assert_eq!(engine.stats().fallback_blocks, 1);
    assert_eq!(engine.compiled_blocks(), 0);
    assert_eq!(engine.executable_bytes(), 0);
    let info = engine.block_infos();
    assert_eq!(info.len(), 1);
    assert!(info[0].fallback);
    assert!(info[0]
        .fallback_reason
        .as_deref()
        .is_some_and(|reason| !reason.is_empty()));
    assert!(!info[0].compiled);
}

#[test]
fn interpreter_fallback_preserves_locked_atomic_state() {
    // lock add qword ptr [rax], rbx; ret
    let mut fixture = Fixture::new(&[0xf0, 0x48, 0x01, 0x18, 0xc3]);
    fixture
        .write(DATA, &0_u64.to_le_bytes())
        .expect("atomic cell");
    let mut initial = state(CODE);
    initial.registers[GuestState::RAX] = DATA;
    initial.registers[GuestState::RBX] = 5;
    let mut engine = hot_engine();
    run(&mut engine, &mut fixture, initial.clone()).expect("cold atomic");
    assert_eq!(fixture.read_u64(DATA), 5);
    let hot = run(&mut engine, &mut fixture, initial).expect("fallback atomic");
    assert_eq!(hot.fallback_blocks, 1);
    assert_eq!(fixture.read_u64(DATA), 10);
    assert_eq!(engine.compiled_blocks(), 0);
}

#[test]
fn interpreter_fallback_preserves_guest_segment_base() {
    // mov rax, gs:[0x30]; ret
    let mut fixture = Fixture::new(&[0x65, 0x48, 0x8b, 0x04, 0x25, 0x30, 0, 0, 0, 0xc3]);
    fixture
        .write(DATA + 0x30, &0x1122_3344_5566_7788_u64.to_le_bytes())
        .expect("TLS cell");
    let mut initial = state(CODE);
    initial.gs_base = DATA;
    let mut engine = hot_engine();
    run(&mut engine, &mut fixture, initial.clone()).expect("cold segment read");
    let hot = run(&mut engine, &mut fixture, initial).expect("fallback segment read");
    assert_eq!(hot.fallback_blocks, 1);
    assert_eq!(hot.state.rax(), 0x1122_3344_5566_7788);
    assert_eq!(engine.compiled_blocks(), 0);
}

#[test]
fn interpreter_fallback_can_be_disabled() {
    let mut fixture = Fixture::new(&[0x48, 0x11, 0xd8, 0xc3]); // adc rax, rbx; ret
    let mut engine = JitEngine::new(JitConfig {
        hot_threshold: 1,
        interpreter_fallback: false,
        ..JitConfig::default()
    });
    run(&mut engine, &mut fixture, state(CODE)).expect("cold ADC");
    let error = run(&mut engine, &mut fixture, state(CODE)).expect_err("fallback is disabled");
    assert!(matches!(error, JitError::Translation { .. }));
    assert_eq!(engine.compiled_blocks(), 0);
    assert_eq!(engine.executable_bytes(), 0);
}

#[test]
fn unsupported_control_is_rejected_before_execution() {
    let mut fixture = Fixture::new(&[0xff, 0xe0]); // jmp rax, outside the Part 3 control subset
    let mut engine = hot_engine();
    let error = run(&mut engine, &mut fixture, state(CODE)).expect_err("indirect jump");
    assert!(matches!(error, JitError::UnsupportedControl { .. }));
    assert_eq!(engine.compiled_blocks(), 0);
    assert_eq!(engine.executable_bytes(), 0);
}

#[test]
fn invalid_instruction_is_rejected_before_execution() {
    let mut fixture = Fixture::new(&[0x0f, 0x34]); // unsupported/invalid decoder family
    let mut engine = hot_engine();
    let error = run(&mut engine, &mut fixture, state(CODE)).expect_err("decode must fail");
    assert!(matches!(error, JitError::Decode { .. }));
    assert_eq!(engine.compiled_blocks(), 0);
    assert_eq!(engine.executable_bytes(), 0);
}

#[test]
fn revalidates_modified_source_and_discards_the_old_page() {
    let mut fixture = Fixture::new(&[0x48, 0xb8, 5, 0, 0, 0, 0, 0, 0, 0, 0xc3]);
    let mut engine = hot_engine();
    for _ in 0..2 {
        let result = run(&mut engine, &mut fixture, state(CODE)).expect("old source");
        assert_eq!(result.state.rax(), 5);
    }
    assert_eq!(engine.compiled_blocks(), 1);

    fixture.write_code(&[0x48, 0xb8, 9, 0, 0, 0, 0, 0, 0, 0, 0xc3]);
    let cold = run(&mut engine, &mut fixture, state(CODE)).expect("new source cold");
    assert_eq!(cold.state.rax(), 9);
    assert_eq!(cold.cold_blocks, 1);
    assert_eq!(engine.compiled_blocks(), 0);
    let hot = run(&mut engine, &mut fixture, state(CODE)).expect("new source hot");
    assert_eq!(hot.state.rax(), 9);
    assert_eq!(hot.hot_blocks, 1);
    assert_eq!(engine.compiled_blocks(), 1);
}

#[test]
fn invalidation_releases_generated_pages() {
    let mut fixture = Fixture::new(&ret_code());
    let mut engine = hot_engine();
    run(&mut engine, &mut fixture, state(CODE)).expect("cold");
    run(&mut engine, &mut fixture, state(CODE)).expect("hot");
    assert_eq!(engine.compiled_blocks(), 1);
    assert!(engine.executable_bytes() > 0);

    assert!(engine.invalidate(CODE));
    assert_eq!(engine.compiled_blocks(), 0);
    assert_eq!(engine.executable_bytes(), 0);
    assert!(engine.block_infos().is_empty());
    assert!(!engine.invalidate(CODE));

    engine.invalidate_all();
    assert_eq!(engine.stats().cached_blocks, 0);
}

#[test]
fn parallel_translation_pool_matches_sequential_and_reuses_workers() {
    let code = batch_code(24);
    let instructions = decode_block(&code);
    let baseline = crate::arm64::translate_with_options(
        &instructions,
        OptimizationOptions {
            level: OptimizationLevel::Basic,
        },
    )
    .expect("sequential translation");
    let pool = TranslationPool::new(3).expect("pool");
    assert!(pool.worker_count() >= 1);
    assert!(pool.worker_count() <= thread::available_parallelism().map_or(1, |n| n.get()));

    for _ in 0..8 {
        let results = pool
            .translate_batch(vec![instructions.clone(); 64], OptimizationLevel::Basic)
            .expect("parallel batch");
        assert_eq!(results.len(), 64);
        for result in results {
            assert_eq!(result.code, baseline.code);
            assert_eq!(result.instruction_count, baseline.instruction_count);
        }
    }
    assert_eq!(pool.queue_depth(), 0);
    let stats = pool.stats();
    assert_eq!(stats.workers, pool.worker_count());
    assert_eq!(stats.batches, 8);
    assert_eq!(stats.blocks_submitted, 8 * 64);
    assert_eq!(stats.blocks_completed, 8 * 64);
    assert_eq!(stats.blocks_failed, 0);
    assert_eq!(stats.blocks_cancelled, 0);
}

#[test]
fn parallel_pool_reports_translation_errors_without_deadlock() {
    let pool = TranslationPool::new(2).expect("pool");
    let bad = decode_block(&[0x48, 0x11, 0xd8, 0xc3]); // adc rax, rbx; ret
    let error = pool
        .translate_batch(vec![bad], OptimizationLevel::Basic)
        .expect_err("ADC must fail");
    assert!(matches!(error, JitError::Translation { .. }));
    assert_eq!(pool.queue_depth(), 0);
}

#[test]
fn parallel_pool_accepts_concurrent_batches() {
    let pool = Arc::new(TranslationPool::new(2).expect("pool"));
    let instructions = decode_block(&batch_code(8));
    let mut handles = Vec::new();
    for _ in 0..4 {
        let pool = Arc::clone(&pool);
        let instructions = instructions.clone();
        handles.push(thread::spawn(move || {
            let results = pool
                .translate_batch(vec![instructions; 16], OptimizationLevel::Basic)
                .expect("concurrent batch");
            results.len()
        }));
    }
    for handle in handles {
        assert_eq!(handle.join().expect("batch thread"), 16);
    }
    assert_eq!(pool.stats().batches, 4);
    assert_eq!(pool.queue_depth(), 0);
}

#[test]
fn engine_parallel_batch_publishes_sorted_pages_and_drops_metadata() {
    let mut fixture = Fixture::new(&ret_code());
    fixture.write(DATA, &ret_code()).expect("second block");
    let pool = TranslationPool::new(2).expect("pool");
    let mut engine = hot_engine();

    let count = engine
        .compile_blocks(&fixture, &[CODE, DATA, CODE], &pool)
        .expect("parallel compile");
    assert_eq!(count, 2);
    assert_eq!(engine.compiled_blocks(), 2);
    assert_eq!(engine.metadata_bytes(), 0);
    let infos = engine.block_infos();
    assert_eq!(infos.len(), 2);
    assert_eq!(infos[0].source_start, CODE);
    assert_eq!(infos[1].source_start, DATA);
    assert!(infos.iter().all(|info| info.compiled));

    let result = run(&mut engine, &mut fixture, state(CODE)).expect("batch hot run");
    assert_eq!(result.stop, JitStop::Return);
    assert_eq!(result.hot_blocks, 1);
    assert_eq!(result.cold_blocks, 0);

    assert_eq!(
        engine
            .compile_blocks(&fixture, &[CODE, DATA], &pool)
            .expect("already compiled"),
        0
    );
}

#[test]
fn parallel_batch_is_all_or_nothing_on_a_translation_error() {
    let mut fixture = Fixture::new(&ret_code());
    fixture
        .write(DATA, &[0x48, 0x11, 0xd8, 0xc3])
        .expect("bad second block");
    let pool = TranslationPool::new(2).expect("pool");
    let mut engine = hot_engine();
    let error = engine
        .compile_blocks(&fixture, &[CODE, DATA], &pool)
        .expect_err("ADC must fail the batch");
    assert!(matches!(error, JitError::Translation { .. }));
    assert_eq!(engine.compiled_blocks(), 0);
    assert_eq!(engine.executable_bytes(), 0);
    assert!(engine.block_infos().is_empty());
}

#[test]
fn parallel_batch_rejects_a_cache_bound_without_publishing_pages() {
    let mut fixture = Fixture::new(&ret_code());
    fixture.write(DATA, &ret_code()).expect("second block");
    let config = JitConfig {
        max_cached_blocks: 1,
        ..hot_engine().config()
    };
    let mut engine = JitEngine::new(config);
    let pool = TranslationPool::new(2).expect("pool");

    let error = engine
        .compile_blocks(&fixture, &[CODE, DATA], &pool)
        .expect_err("cache bound");
    assert!(matches!(error, JitError::CacheFull { limit: 1 }));
    assert_eq!(engine.compiled_blocks(), 0);
    assert_eq!(engine.executable_bytes(), 0);
    assert_eq!(engine.metadata_bytes(), 0);
}

#[test]
fn parallel_batch_rejects_source_changed_after_planning() {
    let temp = CacheTemp::new("parallel-source-race");
    let cache_path = temp.path().join("translations");
    let config = hot_engine().config();
    let cache = Arc::new(
        TranslationCache::open(
            &cache_path,
            cache_identity(&config, [0; 32]),
            cache_limits(),
        )
        .expect("cache"),
    );
    let mut new_code = mov_rax(9);
    new_code.push(0xc3);
    let memory = RacingMemory::new(&ret_code(), new_code);
    let mut engine = JitEngine::with_cache(config, cache).expect("engine");
    let pool = TranslationPool::new(2).expect("pool");

    memory.armed.set(true);
    let error = engine
        .compile_blocks(&memory, &[CODE], &pool)
        .expect_err("source change must reject publication");
    assert!(matches!(error, JitError::SourceChanged { address: CODE }));
    assert_eq!(engine.compiled_blocks(), 0);
    assert_eq!(engine.executable_bytes(), 0);
    assert_eq!(engine.metadata_bytes(), 0);
}

#[test]
fn page_lease_survives_invalidation_and_concurrent_execution() {
    let mut code = mov_rax(9);
    code.push(0xc3);
    let mut fixture = Fixture::new(&code);
    let mut engine = hot_engine();
    run(&mut engine, &mut fixture, state(CODE)).expect("cold");
    run(&mut engine, &mut fixture, state(CODE)).expect("hot");
    let lease = engine.lease(CODE).expect("compiled lease");
    let base = fixture.base();

    let barrier = Arc::new(Barrier::new(5));
    let mut handles = Vec::new();
    for _ in 0..4 {
        let lease_for_thread = lease.clone();
        let thread_barrier = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            thread_barrier.wait();
            let mut context = GuestContext::new();
            context.memory_base = base;
            unsafe {
                lease_for_thread.call(&mut context);
            }
            context.registers[0]
        }));
    }
    barrier.wait();
    assert!(engine.invalidate(CODE));
    assert!(engine.lease(CODE).is_none());
    assert_eq!(engine.compiled_blocks(), 0);
    for handle in handles {
        assert_eq!(handle.join().expect("lease execution"), 9);
    }

    let mut context = GuestContext::new();
    context.memory_base = base;
    unsafe {
        lease.call(&mut context);
    }
    assert_eq!(context.registers[0], 9);
    assert_eq!(context.exit_kind, 3); // BlockExitKind::Return
    assert!(lease.code_len() >= 12);
}

#[test]
fn repeated_parallel_batches_reclaim_pages_without_leaving_metadata() {
    let mut fixture = Fixture::new(&ret_code());
    fixture.write(DATA, &ret_code()).expect("second block");
    let pool = TranslationPool::new(2).expect("pool");
    let mut engine = hot_engine();
    for _ in 0..20 {
        assert_eq!(
            engine
                .compile_blocks(&fixture, &[CODE, DATA], &pool)
                .expect("batch compile"),
            2
        );
        engine.invalidate_all();
        assert_eq!(engine.compiled_blocks(), 0);
        assert_eq!(engine.metadata_bytes(), 0);
    }
}

#[test]
fn translation_pools_can_be_created_and_dropped_repeatedly() {
    let instructions = decode_block(&batch_code(8));
    for _ in 0..12 {
        let pool = TranslationPool::new(2).expect("pool");
        assert_eq!(
            pool.translate_batch(vec![instructions.clone(); 8], OptimizationLevel::Basic)
                .expect("batch")
                .len(),
            8
        );
        drop(pool);
    }
}

#[test]
fn parallel_batch_handles_many_distinct_blocks() {
    let mut fixture = Fixture::new(&ret_code());
    let mut addresses = Vec::new();
    for index in 0..64_u64 {
        let address = CODE + index * 16;
        fixture.write(address, &ret_code()).expect("block code");
        addresses.push(address);
    }
    let pool = TranslationPool::new(4).expect("pool");
    let mut engine = hot_engine();
    assert_eq!(
        engine
            .compile_blocks(&fixture, &addresses, &pool)
            .expect("many blocks"),
        64
    );
    assert_eq!(engine.compiled_blocks(), 64);
    assert_eq!(engine.metadata_bytes(), 0);
    assert_eq!(engine.reserved_bytes(), 64 * fixture.arena.page_size());
    engine.invalidate_all();
    assert_eq!(engine.compiled_blocks(), 0);
    assert_eq!(engine.executable_bytes(), 0);
    assert_eq!(engine.metadata_bytes(), 0);
}

#[test]
fn persistent_cache_receives_parallel_batch_entries() {
    let temp = CacheTemp::new("parallel-batch");
    let cache_path = temp.path().join("translations");
    let config = hot_engine().config();
    let cache = Arc::new(
        TranslationCache::open(
            &cache_path,
            cache_identity(&config, [0; 32]),
            cache_limits(),
        )
        .expect("cache"),
    );
    let mut fixture = Fixture::new(&ret_code());
    fixture.write(DATA, &ret_code()).expect("second block");
    let pool = TranslationPool::new(2).expect("pool");
    {
        let mut engine = JitEngine::with_cache(config, Arc::clone(&cache)).expect("engine");
        assert_eq!(
            engine
                .compile_blocks(&fixture, &[CODE, DATA], &pool)
                .expect("batch"),
            2
        );
        assert_eq!(engine.stats().translations, 2);
        assert_eq!(cache.stats().entries, 2);
    }

    let mut restored = JitEngine::with_cache(config, cache).expect("restored engine");
    let result = run(&mut restored, &mut fixture, state(CODE)).expect("cache hit");
    assert_eq!(result.stop, JitStop::Return);
    assert_eq!(result.cold_blocks, 0);
    assert!(result.hot_blocks >= 1);
    assert!(restored.stats().cache_hits >= 1);
}

#[test]
fn persistent_cache_hit_matches_fresh_execution_after_restart() {
    let temp = CacheTemp::new("restart");
    let cache_path = temp.path().join("translations");
    let config = hot_engine().config();
    let code = ret_code();

    let mut fresh_fixture = Fixture::new(&code);
    let mut fresh_engine = hot_engine();
    run(&mut fresh_engine, &mut fresh_fixture, state(CODE)).expect("fresh cold");
    run(&mut fresh_engine, &mut fresh_fixture, state(CODE)).expect("fresh compile");
    let baseline = run(&mut fresh_engine, &mut fresh_fixture, state(CODE)).expect("fresh hot");

    let mut fixture = Fixture::new(&code);
    {
        let mut engine =
            JitEngine::open_cache(config, &cache_path, cache_limits()).expect("open cache engine");
        let cold = run(&mut engine, &mut fixture, state(CODE)).expect("cache cold");
        assert_eq!(cold.cold_blocks, 1);
        let compiled = run(&mut engine, &mut fixture, state(CODE)).expect("cache compile");
        assert_eq!(compiled.compilations, 1);
        let stats = engine.cache_stats().expect("cache stats");
        assert_eq!(stats.entries, 1);
        assert_eq!(stats.stores, 1);
    }
    assert_eq!(cache_files(&cache_path).len(), 1);

    let mut restored =
        JitEngine::open_cache(config, &cache_path, cache_limits()).expect("reopen cache engine");
    assert_eq!(restored.cache_stats().expect("stats").entries, 1);
    let cached = run(&mut restored, &mut fixture, state(CODE)).expect("restored hit");
    assert_eq!(cached.stop, JitStop::Return);
    assert_eq!(cached.hot_blocks, 1);
    assert_eq!(cached.compilations, 0);
    assert_eq!(cached.state, baseline.state);
    assert_eq!(restored.stats().translations, 0);
    assert_eq!(restored.stats().cache_hits, 1);
    assert_eq!(restored.cache_stats().expect("stats").hits, 1);
    let info = restored.block_infos();
    assert_eq!(info.len(), 1);
    assert!(info[0].cached);
    assert!(info[0].compiled);
}

#[test]
fn source_race_between_compile_and_store_does_not_create_a_stale_entry() {
    let temp = CacheTemp::new("store-race");
    let cache_path = temp.path().join("translations");
    let config = hot_engine().config();
    let mut old_code = mov_rax(5);
    old_code.push(0xc3);
    let mut new_code = mov_rax(9);
    new_code.push(0xc3);
    let mut memory = RacingMemory::new(&old_code, new_code);
    let mut engine =
        JitEngine::open_cache(config, &cache_path, cache_limits()).expect("open race engine");

    let base = memory.base();
    let cold = engine
        .run(&mut memory, state(CODE), base)
        .expect("race cold");
    assert_eq!(cold.state.rax(), 5);
    memory.armed.set(true);
    let compiled = engine
        .run(&mut memory, state(CODE), base)
        .expect("race compile");
    assert_eq!(compiled.state.rax(), 5);
    assert_eq!(engine.stats().cache_store_errors, 1);
    assert_eq!(engine.cache_stats().expect("stats").entries, 0);
    assert!(cache_files(&cache_path).is_empty());
    drop(engine);

    let mut restored = JitEngine::open_cache(config, &cache_path, cache_limits())
        .expect("open restored race engine");
    let restored_run = restored
        .run(&mut memory, state(CODE), base)
        .expect("restored race cold");
    assert_eq!(restored_run.state.rax(), 9);
    assert_eq!(restored.stats().cache_hits, 0);
}

#[test]
fn persistent_cache_rejects_changed_source_and_recompiles_fresh_code() {
    let temp = CacheTemp::new("source-change");
    let cache_path = temp.path().join("translations");
    let config = hot_engine().config();

    let mut old_code = mov_rax(5);
    old_code.push(0xc3);
    let mut fixture = Fixture::new(&old_code);
    {
        let mut engine =
            JitEngine::open_cache(config, &cache_path, cache_limits()).expect("open old source");
        run(&mut engine, &mut fixture, state(CODE)).expect("old cold");
        let old = run(&mut engine, &mut fixture, state(CODE)).expect("old compile");
        assert_eq!(old.state.rax(), 5);
        assert_eq!(engine.cache_stats().expect("stats").entries, 1);
    }

    let mut new_code = mov_rax(9);
    new_code.push(0xc3);
    assert_eq!(new_code.len(), old_code.len());
    fixture.write_code(&new_code);

    let mut engine =
        JitEngine::open_cache(config, &cache_path, cache_limits()).expect("open changed source");
    let cold = run(&mut engine, &mut fixture, state(CODE)).expect("changed cold");
    assert_eq!(cold.state.rax(), 9);
    assert_eq!(cold.cold_blocks, 1);
    assert_eq!(engine.stats().cache_invalidations, 1);
    assert_eq!(engine.cache_stats().expect("stats").entries, 0);

    let hot = run(&mut engine, &mut fixture, state(CODE)).expect("changed compile");
    assert_eq!(hot.state.rax(), 9);
    assert_eq!(hot.compilations, 1);
    assert_eq!(engine.cache_stats().expect("stats").entries, 1);

    let mut fresh_fixture = Fixture::new(&new_code);
    let mut fresh_engine = hot_engine();
    run(&mut fresh_engine, &mut fresh_fixture, state(CODE)).expect("fresh changed cold");
    let fresh_hot =
        run(&mut fresh_engine, &mut fresh_fixture, state(CODE)).expect("fresh changed hot");
    assert_eq!(hot.state, fresh_hot.state);
}

#[test]
fn failed_translation_does_not_create_a_persistent_entry() {
    let temp = CacheTemp::new("failed-translation");
    let cache_path = temp.path().join("translations");
    let config = hot_engine().config();
    let mut fixture = Fixture::new(&[0x48, 0x11, 0xd8, 0xc3]); // adc rax, rbx; ret
    let mut engine =
        JitEngine::open_cache(config, &cache_path, cache_limits()).expect("open cache engine");
    run(&mut engine, &mut fixture, state(CODE)).expect("cold ADC");
    let hot = run(&mut engine, &mut fixture, state(CODE)).expect("fallback ADC");
    assert_eq!(hot.fallback_blocks, 1);
    assert_eq!(engine.cache_stats().expect("stats").entries, 0);
    assert!(cache_files(&cache_path).is_empty());
}

#[test]
fn invalid_code_shape_from_cache_is_never_published() {
    let temp = CacheTemp::new("invalid-shape");
    let cache_path = temp.path().join("translations");
    let config = hot_engine().config();
    let identity = cache_identity(&config, [0; 32]);
    let source = {
        let mut source = vec![0xc3];
        source.resize(16, 0);
        source
    };
    let bad_code = [0_u8, 0, 0, 0, 0xc0, 0x03, 0x5f, 0xd6];
    let cache = TranslationCache::open(&cache_path, identity, cache_limits()).expect("open cache");
    cache
        .insert(super::cache::CacheEntry {
            source_start: CODE,
            source_bytes: 1,
            validation_bytes: source.len() as u32,
            guest_bytes: 1,
            instruction_count: 1,
            end: crate::arm64::BlockEnd::Return,
            boundaries: vec![super::cache::InstructionBoundary {
                offset: 0,
                length: 1,
            }],
            code: bad_code.to_vec(),
            source_sha256: super::cache::source_sha256(&source),
            code_sha256: super::cache::source_sha256(&bad_code),
            created_unix_ms: 1,
            last_used_unix_ms: 1,
            access_count: 0,
        })
        .expect("insert shape-invalid entry");
    drop(cache);

    let mut fixture = Fixture::new(&ret_code());
    let mut engine =
        JitEngine::open_cache(config, &cache_path, cache_limits()).expect("open shape test");
    let cold = run(&mut engine, &mut fixture, state(CODE)).expect("shape fallback cold");
    assert_eq!(cold.cold_blocks, 1);
    let hot = run(&mut engine, &mut fixture, state(CODE)).expect("shape fallback compile");
    assert_eq!(hot.hot_blocks, 1);
    assert_eq!(hot.compilations, 1);
    assert_eq!(engine.stats().cache_hits, 0);
    assert_eq!(engine.stats().cache_invalidations, 1);
}

#[test]
fn explicit_invalidation_removes_the_persistent_entry() {
    let temp = CacheTemp::new("explicit-invalidate");
    let cache_path = temp.path().join("translations");
    let config = hot_engine().config();
    let mut fixture = Fixture::new(&ret_code());
    let mut engine =
        JitEngine::open_cache(config, &cache_path, cache_limits()).expect("open cache");
    run(&mut engine, &mut fixture, state(CODE)).expect("cold");
    run(&mut engine, &mut fixture, state(CODE)).expect("compile");
    assert_eq!(engine.cache_stats().expect("stats").entries, 1);
    assert!(engine.invalidate(CODE));
    assert_eq!(engine.cache_stats().expect("stats").entries, 0);
    assert!(cache_files(&cache_path).is_empty());
    assert_eq!(engine.stats().cache_invalidations, 1);
}

#[test]
fn corrupt_persistent_entry_is_discarded_before_execution() {
    let temp = CacheTemp::new("corrupt");
    let cache_path = temp.path().join("translations");
    let config = hot_engine().config();
    let mut fixture = Fixture::new(&ret_code());
    {
        let mut engine =
            JitEngine::open_cache(config, &cache_path, cache_limits()).expect("open cache");
        run(&mut engine, &mut fixture, state(CODE)).expect("cold");
        run(&mut engine, &mut fixture, state(CODE)).expect("compile");
    }
    let file = cache_files(&cache_path).remove(0);
    let mut bytes = fs::read(&file).expect("read cache file");
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;
    fs::write(&file, bytes).expect("corrupt cache file");

    let mut engine =
        JitEngine::open_cache(config, &cache_path, cache_limits()).expect("open corrupt cache");
    let stats = engine.cache_stats().expect("stats");
    assert_eq!(stats.entries, 0);
    assert!(stats.invalid_files >= 1);
    let cold = run(&mut engine, &mut fixture, state(CODE)).expect("fresh after corruption");
    assert_eq!(cold.cold_blocks, 1);
    let hot = run(&mut engine, &mut fixture, state(CODE)).expect("compile after corruption");
    assert_eq!(hot.hot_blocks, 1);
    assert_eq!(hot.compilations, 1);
    assert_eq!(engine.cache_stats().expect("stats").entries, 1);
}

#[test]
fn changed_translation_configuration_does_not_reuse_old_code() {
    let temp = CacheTemp::new("config-change");
    let cache_path = temp.path().join("translations");
    let old_config = hot_engine().config();
    let mut fixture = Fixture::new(&ret_code());
    {
        let mut engine = JitEngine::open_cache(old_config, &cache_path, cache_limits())
            .expect("open old config");
        run(&mut engine, &mut fixture, state(CODE)).expect("old cold");
        run(&mut engine, &mut fixture, state(CODE)).expect("old compile");
    }
    let output = fs::read_dir(&cache_path)
        .expect("read cache")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("arcjit"));
    assert!(output.is_some());

    let new_config = JitConfig {
        max_block_instructions: old_config.max_block_instructions / 2,
        ..old_config
    };
    let mut engine =
        JitEngine::open_cache(new_config, &cache_path, cache_limits()).expect("open new config");
    assert_eq!(engine.cache_stats().expect("stats").entries, 0);
    let cold = run(&mut engine, &mut fixture, state(CODE)).expect("new config cold");
    assert_eq!(cold.cold_blocks, 1);
    let hot = run(&mut engine, &mut fixture, state(CODE)).expect("new config compile");
    assert_eq!(hot.compilations, 1);
}

#[test]
fn optimization_level_changes_the_cache_identity() {
    let basic = JitConfig::default();
    let none = JitConfig {
        optimization: OptimizationLevel::None,
        ..basic
    };
    assert_ne!(
        cache_identity(&basic, [0; 32]),
        cache_identity(&none, [0; 32])
    );
}

#[test]
fn translation_version_mismatch_cannot_be_attached() {
    let temp = CacheTemp::new("translation-version");
    let config = hot_engine().config();
    let mut identity = cache_identity(&config, [0; 32]);
    assert_eq!(identity.format_version, CACHE_FORMAT_VERSION);
    identity.translation_version = identity.translation_version.wrapping_add(1);
    let cache = TranslationCache::open(temp.path(), identity, cache_limits()).expect("open cache");
    let error = match JitEngine::with_cache(config, Arc::new(cache)) {
        Ok(_) => panic!("mismatch must fail"),
        Err(error) => error,
    };
    assert!(matches!(error, JitError::Cache { .. }));
}

#[test]
fn persistent_cache_evicts_old_blocks_but_live_pages_stay_valid() {
    let temp = CacheTemp::new("jit-eviction");
    let cache_path = temp.path().join("translations");
    let config = hot_engine().config();
    let mut fixture = Fixture::new(&ret_code());
    fixture.write(DATA, &[0xc3]).expect("second block");
    let mut engine = JitEngine::open_cache(
        config,
        &cache_path,
        CacheLimits {
            max_entries: 1,
            max_bytes: 1024 * 1024,
        },
    )
    .expect("open cache");

    run(&mut engine, &mut fixture, state(CODE)).expect("code cold");
    run(&mut engine, &mut fixture, state(CODE)).expect("code compile");
    assert_eq!(engine.cache_stats().expect("stats").entries, 1);
    run(&mut engine, &mut fixture, state(DATA)).expect("data cold");
    let data_hot = run(&mut engine, &mut fixture, state(DATA)).expect("data compile");
    assert_eq!(data_hot.hot_blocks, 1);
    let code_after_eviction =
        run(&mut engine, &mut fixture, state(CODE)).expect("live code after eviction");
    assert_eq!(code_after_eviction.hot_blocks, 1);
    assert_eq!(code_after_eviction.compilations, 0);
    let stats = engine.cache_stats().expect("stats");
    assert_eq!(stats.entries, 1);
    assert!(stats.evictions >= 1);
    assert_eq!(cache_files(&cache_path).len(), 1);

    let mut restored =
        JitEngine::open_cache(config, &cache_path, cache_limits()).expect("reopen cache");
    let result = run(&mut restored, &mut fixture, state(CODE)).expect("evicted block cold");
    assert_eq!(result.cold_blocks, 1);
    assert_eq!(restored.stats().cache_misses, 1);
}

#[test]
fn persistent_hit_respects_the_live_block_bound() {
    let temp = CacheTemp::new("hit-bound");
    let cache_path = temp.path().join("translations");
    let config = hot_engine().config();
    let mut fixture = Fixture::new(&ret_code());
    fixture.write(DATA, &[0xc3]).expect("second block");
    {
        let mut engine =
            JitEngine::open_cache(config, &cache_path, cache_limits()).expect("populate cache");
        run(&mut engine, &mut fixture, state(CODE)).expect("code cold");
        run(&mut engine, &mut fixture, state(CODE)).expect("code compile");
        run(&mut engine, &mut fixture, state(DATA)).expect("data cold");
        run(&mut engine, &mut fixture, state(DATA)).expect("data compile");
        assert_eq!(engine.cache_stats().expect("stats").entries, 2);
    }

    let narrow = JitConfig {
        max_cached_blocks: 1,
        ..config
    };
    let mut engine =
        JitEngine::open_cache(narrow, &cache_path, cache_limits()).expect("open narrow engine");
    run(&mut engine, &mut fixture, state(CODE)).expect("first cache hit");
    let error = run(&mut engine, &mut fixture, state(DATA)).expect_err("live bound");
    assert!(matches!(error, JitError::CacheFull { limit: 1 }));
    assert_eq!(engine.cache_stats().expect("stats").entries, 2);
}

#[test]
fn block_and_instruction_budgets_stop_dispatch_safely() {
    let mut fixture = Fixture::new(&[0xeb, 0xfe]); // jmp 0x1000
    let mut block_engine = JitEngine::new(JitConfig {
        hot_threshold: 10,
        max_blocks_per_run: 2,
        ..JitConfig::default()
    });
    let result = run(&mut block_engine, &mut fixture, state(CODE)).expect("block budget");
    assert_eq!(result.stop, JitStop::BlockLimit);
    assert_eq!(result.blocks, 2);
    assert_eq!(result.state.rip, CODE);

    let mut instruction_engine = JitEngine::new(JitConfig {
        hot_threshold: 10,
        max_blocks_per_run: 100,
        max_instructions_per_run: 1,
        ..JitConfig::default()
    });
    let result =
        run(&mut instruction_engine, &mut fixture, state(CODE)).expect("instruction budget");
    assert_eq!(result.stop, JitStop::InstructionLimit);
    assert_eq!(result.blocks, 1);
    assert_eq!(result.instructions, 1);
}

#[test]
fn cache_bound_is_reported_without_partial_work() {
    let mut code = ret_code();
    code.resize(0x11, 0x90);
    code[0x10] = 0xc3;
    let mut fixture = Fixture::new(&code);
    let mut engine = JitEngine::new(JitConfig {
        hot_threshold: 10,
        max_cached_blocks: 1,
        ..JitConfig::default()
    });
    run(&mut engine, &mut fixture, state(CODE)).expect("first block");
    let error = run(&mut engine, &mut fixture, state(CODE + 0x10)).expect_err("cache bound");
    assert!(matches!(error, JitError::CacheFull { limit: 1 }));
}

#[test]
fn executable_pages_are_rx_and_validate_block_shape() {
    let page =
        ExecutablePage::new(&[0xD103_83FF, 0xF900_03F3, 0xD65F_03C0], CODE).expect("publish");
    assert_eq!(page.protection(), Some(Protection::ReadExecute));
    assert_eq!(page.code_len(), 12);
    assert!(page.page_len() >= page.code_len());
    assert!(!page.code_ptr().is_null());

    assert!(ExecutablePage::new(&[], CODE).is_err());
    assert!(ExecutablePage::new(&[0, 0xD65F_03C0], CODE).is_err());
    assert!(ExecutablePage::new(&[0xAA00_03FB, 0], CODE).is_err());
}

#[test]
fn rejects_a_null_memory_base() {
    let mut fixture = Fixture::new(&ret_code());
    let mut engine = hot_engine();
    let error = engine
        .run(&mut fixture, state(CODE), 0)
        .expect_err("null base");
    assert!(matches!(error, JitError::MemoryBaseNull));
    assert_eq!(engine.stats().translations, 0);
}

#[test]
#[ignore = "release benchmark; run cargo test -p arcane-cpu --release --lib jit::tests::benchmark -- --ignored --nocapture"]
fn benchmark_jit_latency_and_size() {
    let config = JitConfig {
        hot_threshold: 1,
        ..JitConfig::default()
    };
    let mut code = mov_rax(5);
    code.extend_from_slice(&[0x48, 0x83, 0xc0, 0x03]);
    code.push(0xc3);
    let mut fixture = Fixture::new(&code);
    let mut engine = JitEngine::new(config);

    let translation_start = Instant::now();
    let (translated_words, translated_bytes, translated_instructions) =
        super::measure_translation(&fixture, CODE, config).expect("measure translation");
    let translation_elapsed = translation_start.elapsed();

    let cold_start = Instant::now();
    let cold = run(&mut engine, &mut fixture, state(CODE)).expect("cold");
    let cold_elapsed = cold_start.elapsed();

    let compile_start = Instant::now();
    let hot = run(&mut engine, &mut fixture, state(CODE)).expect("compile");
    let compile_elapsed = compile_start.elapsed();

    let iterations = 10_000_u64;
    let mut samples = Vec::new();
    for _ in 0..5 {
        let hot_start = Instant::now();
        let mut total_blocks = 0_u64;
        for _ in 0..iterations {
            let result = run(&mut engine, &mut fixture, state(CODE)).expect("hot loop");
            total_blocks += result.blocks;
        }
        let elapsed = hot_start.elapsed();
        assert_eq!(total_blocks, iterations);
        samples.push(elapsed);
    }
    samples.sort();
    let hot_median = samples[samples.len() / 2];
    let hot_min = samples[0];

    let info = engine.block_infos();
    let generated_bytes = info.first().map_or(0, |block| block.generated_bytes);
    let generated_words = info.first().map_or(0, |block| block.generated_words);
    println!(
        "JIT benchmark: translation={translation_elapsed:?} words={translated_words} \
         translated_bytes={translated_bytes} translated_instructions={translated_instructions} \
         cold_interpreter={cold_elapsed:?} compile_and_first_hot={compile_elapsed:?} \
         hot_median_total={hot_median:?} hot_median_per_execution={:?} hot_min_per_execution={:?} \
         hot_batches={} blocks_per_batch={} generated_bytes={} generated_words={} \
         executable_bytes={} executable_pages={} reserved_bytes={} stop={:?} instructions={}",
        hot_median / iterations as u32,
        hot_min / iterations as u32,
        samples.len(),
        iterations,
        generated_bytes,
        generated_words,
        engine.executable_bytes(),
        engine.stats().executable_pages,
        engine.stats().reserved_bytes,
        hot.stop,
        hot.instructions
    );
    assert_eq!(cold.state.rax(), 8);
    assert_eq!(hot.state.rax(), 8);
    assert_eq!(engine.compiled_blocks(), 1);
}

#[test]
#[ignore = "release benchmark; run cargo test -p arcane-cpu --release --lib jit::tests::benchmark_adaptive_levels_and_profiling -- --ignored --nocapture"]
fn benchmark_adaptive_levels_and_profiling() {
    fn adaptive_config(initial: CompilationLevel) -> AdaptiveConfig {
        AdaptiveConfig {
            enabled: true,
            initial_level: initial,
            level2_after: 1,
            level3_after: 2,
            min_level3_instructions: 6,
            max_level3_instructions: 8,
            max_level3_bytes: 64,
            max_level3_blocks: 4,
            max_profile_blocks: 16,
            cooldown_runs: 1,
            max_recompiles_per_pass: 2,
            auto_maintain: false,
        }
    }

    fn measure(engine: &mut JitEngine, fixture: &mut Fixture, expected: u64) -> u128 {
        const ITERATIONS: u64 = 20_000;
        const SAMPLES: usize = 5;
        let mut samples = Vec::with_capacity(SAMPLES);
        for _ in 0..SAMPLES {
            let started = Instant::now();
            for _ in 0..ITERATIONS {
                let result = run(engine, fixture, state(CODE)).expect("adaptive benchmark run");
                assert_eq!(result.state.rax(), expected);
            }
            samples.push(started.elapsed().as_nanos() / u128::from(ITERATIONS));
        }
        samples.sort_unstable();
        samples[SAMPLES / 2]
    }

    let mut code = Vec::new();
    for _ in 0..6 {
        code.extend_from_slice(&[0x48, 0x83, 0xc0, 1]);
    }
    code.push(0xc3);
    let mut direct_fixture = Fixture::new(&code);
    let mut direct = JitEngine::new(JitConfig {
        hot_threshold: 1,
        max_block_instructions: 4,
        max_block_bytes: 64,
        adaptive: adaptive_config(CompilationLevel::Direct),
        ..JitConfig::default()
    });
    run(&mut direct, &mut direct_fixture, state(CODE)).expect("direct warm");
    run(&mut direct, &mut direct_fixture, state(CODE)).expect("direct compile");
    let direct_ns = measure(&mut direct, &mut direct_fixture, 6);

    let mut optimized_fixture = Fixture::new(&code);
    let mut optimized = JitEngine::new(JitConfig {
        hot_threshold: 1,
        max_block_instructions: 4,
        max_block_bytes: 64,
        adaptive: adaptive_config(CompilationLevel::Optimized),
        ..JitConfig::default()
    });
    run(&mut optimized, &mut optimized_fixture, state(CODE)).expect("optimized warm");
    run(&mut optimized, &mut optimized_fixture, state(CODE)).expect("optimized compile");
    let optimized_ns = measure(&mut optimized, &mut optimized_fixture, 6);

    let mut guided_fixture = Fixture::new(&code);
    let mut guided = JitEngine::new(JitConfig {
        hot_threshold: 1,
        max_block_instructions: 4,
        max_block_bytes: 64,
        adaptive: adaptive_config(CompilationLevel::Direct),
        ..JitConfig::default()
    });
    run(&mut guided, &mut guided_fixture, state(CODE)).expect("guided warm");
    run(&mut guided, &mut guided_fixture, state(CODE)).expect("guided compile");
    let level2_started = Instant::now();
    let level2_report = guided.maintain(&guided_fixture, MaintenanceBudget::default());
    let level2_maintain_ns = level2_started.elapsed().as_nanos();
    run(&mut guided, &mut guided_fixture, state(CODE)).expect("guided level two");
    let level3_started = Instant::now();
    let level3_report = guided.maintain(&guided_fixture, MaintenanceBudget::default());
    let level3_maintain_ns = level3_started.elapsed().as_nanos();
    assert!(guided.adaptive_stats().level3_blocks >= 1);
    let guided_ns = measure(&mut guided, &mut guided_fixture, 6);
    let guided_memory = (
        guided.metadata_bytes(),
        guided.executable_bytes(),
        guided.reserved_bytes(),
    );

    let profile_code = {
        let mut code = mov_rax(1);
        code.push(0xc3);
        code
    };
    let mut plain_fixture = Fixture::new(&profile_code);
    let mut plain = JitEngine::new(JitConfig {
        hot_threshold: 1,
        ..JitConfig::default()
    });
    run(&mut plain, &mut plain_fixture, state(CODE)).expect("plain cold");
    run(&mut plain, &mut plain_fixture, state(CODE)).expect("plain hot");
    let plain_ns = measure(&mut plain, &mut plain_fixture, 1);
    let mut profile_fixture = Fixture::new(&profile_code);
    let mut profiled = JitEngine::new(JitConfig {
        hot_threshold: 1,
        adaptive: AdaptiveConfig {
            enabled: true,
            auto_maintain: false,
            ..AdaptiveConfig::default()
        },
        ..JitConfig::default()
    });
    run(&mut profiled, &mut profile_fixture, state(CODE)).expect("profile cold");
    run(&mut profiled, &mut profile_fixture, state(CODE)).expect("profile hot");
    let profile_ns = measure(&mut profiled, &mut profile_fixture, 1);

    println!(
        "adaptive benchmark: direct={direct_ns} ns/run optimized={optimized_ns} ns/run \
         profile_guided={guided_ns} ns/run profile_off={plain_ns} ns/run \
         profile_on={profile_ns} ns/run level2_maintain={level2_maintain_ns} ns \
         level3_maintain={level3_maintain_ns} ns promotions={} level2_report={level2_report:?} \
         level3_report={level3_report:?} metadata_bytes={} executable_bytes={} reserved_bytes={} \
         (median of five 20,000-run samples; whole JIT run dispatch)",
        guided.adaptive_stats().promotions,
        guided_memory.0,
        guided_memory.1,
        guided_memory.2,
    );
}

#[test]
#[ignore = "release benchmark; run cargo test -p arcane-cpu --release --lib jit::tests::benchmark_bswap_fallback_execution -- --ignored --nocapture"]
fn benchmark_bswap_fallback_execution() {
    const ITERATIONS: u64 = 20_000;
    const SAMPLES: usize = 5;

    fn measure(code: &[u8], fallback: bool) -> u128 {
        let mut fixture = Fixture::new(code);
        let mut engine = hot_engine();
        let initial = state(CODE);
        run(&mut engine, &mut fixture, initial.clone()).expect("cold");
        let hot = run(&mut engine, &mut fixture, initial.clone()).expect("hot");
        assert_eq!(hot.fallback_blocks, u64::from(fallback));
        let mut samples = Vec::with_capacity(SAMPLES);
        for _ in 0..SAMPLES {
            let started = Instant::now();
            for _ in 0..ITERATIONS {
                let result = run(&mut engine, &mut fixture, initial.clone()).expect("sample");
                assert_eq!(result.fallback_blocks, u64::from(fallback));
            }
            samples.push(started.elapsed().as_nanos() / u128::from(ITERATIONS));
        }
        samples.sort_unstable();
        samples[SAMPLES / 2]
    }

    // bswap rax; ret
    let native_bswap = measure(&[0x48, 0x0f, 0xc8, 0xc3], false);
    // adc rax, rbx; ret -- the translator rejects ADC, so the hot block uses the interpreter.
    let fallback_adc = measure(&[0x48, 0x11, 0xd8, 0xc3], true);
    println!(
        "compatibility benchmark: bswap_native={native_bswap} ns/block \
         adc_interpreter_fallback={fallback_adc} ns/block (includes JIT run dispatch)"
    );
    assert!(native_bswap > 0);
    assert!(fallback_adc > 0);
}

#[test]
#[ignore = "release benchmark; run cargo test -p arcane-cpu --release --lib jit::tests::benchmark_optimization -- --ignored --nocapture"]
fn benchmark_optimization_before_after() {
    let mut code = mov_rax(5);
    code.extend_from_slice(&[0x48, 0x83, 0xc0, 0x03]);
    code.push(0xc3);
    for level in [OptimizationLevel::None, OptimizationLevel::Basic] {
        let config = JitConfig {
            hot_threshold: 1,
            optimization: level,
            ..JitConfig::default()
        };
        let mut fixture = Fixture::new(&code);
        let translation_start = Instant::now();
        let (words, bytes, instructions) =
            super::measure_translation(&fixture, CODE, config).expect("measure translation");
        let translation_elapsed = translation_start.elapsed();

        let mut engine = JitEngine::new(config);
        let cold_start = Instant::now();
        let cold = run(&mut engine, &mut fixture, state(CODE)).expect("cold");
        let cold_elapsed = cold_start.elapsed();
        let compile_start = Instant::now();
        let hot = run(&mut engine, &mut fixture, state(CODE)).expect("compile");
        let compile_elapsed = compile_start.elapsed();
        assert_eq!(cold.state.rax(), 8);
        assert_eq!(hot.state.rax(), 8);

        let iterations = 20_000_u64;
        let mut samples = Vec::new();
        for _ in 0..3 {
            let start = Instant::now();
            for _ in 0..iterations {
                run(&mut engine, &mut fixture, state(CODE)).expect("hot loop");
            }
            samples.push(start.elapsed());
        }
        samples.sort();
        let hot_median = samples[samples.len() / 2];
        let per_execution = hot_median.as_nanos() as f64 / iterations as f64;
        let guest_per_second = (iterations as f64 * instructions as f64) / hot_median.as_secs_f64();
        let info = engine.block_infos();
        println!(
            "optimization {level:?}: translation={translation_elapsed:?} words={words} \
             bytes={bytes} instructions={instructions} cold_interpreter={cold_elapsed:?} \
             compile_and_first_hot={compile_elapsed:?} hot_per_execution={per_execution:.1}ns \
             guest_instructions_per_second={guest_per_second:.0} generated_bytes={} \
             executable_bytes={} reserved_bytes={}",
            info.first().map_or(0, |block| block.generated_bytes),
            engine.executable_bytes(),
            engine.stats().reserved_bytes,
        );
    }
}

#[test]
#[ignore = "release benchmark; run cargo test -p arcane-cpu --release --lib jit::tests::benchmark_parallel_translation -- --ignored --nocapture"]
fn benchmark_parallel_translation() {
    let code = batch_code(64);
    let instructions = decode_block(&code);
    let jobs = 1024_usize;

    let mut sequential_samples = Vec::new();
    let mut sequential_words = 0_usize;
    for _ in 0..3 {
        let start = Instant::now();
        for _ in 0..jobs {
            let translated = crate::arm64::translate_with_options(
                &instructions,
                OptimizationOptions {
                    level: OptimizationLevel::Basic,
                },
            )
            .expect("sequential block");
            sequential_words += translated.instruction_words();
        }
        sequential_samples.push(start.elapsed());
    }
    sequential_samples.sort_unstable();
    let sequential_elapsed = sequential_samples[sequential_samples.len() / 2];
    let sequential_rate = jobs as f64 / sequential_elapsed.as_secs_f64();
    let average_words = sequential_words / 3 / jobs;

    println!(
        "parallel translation: jobs={jobs} sequential_blocks_per_second={sequential_rate:.1} \
         sequential_words={average_words} generated_bytes_per_block={} \
         samples={sequential_samples:?}",
        average_words * 4,
    );

    for requested in [1_usize, 2, 4] {
        let pool = TranslationPool::new(requested).expect("translation pool");
        let mut samples = Vec::new();
        let mut words = 0_usize;
        for _ in 0..3 {
            let input = vec![instructions.clone(); jobs];
            let start = Instant::now();
            let translated = pool
                .translate_batch(input, OptimizationLevel::Basic)
                .expect("parallel batch");
            samples.push(start.elapsed());
            words += translated
                .iter()
                .map(|block| block.instruction_words())
                .sum::<usize>();
            assert_eq!(translated.len(), jobs);
        }
        samples.sort_unstable();
        let elapsed = samples[samples.len() / 2];
        let rate = jobs as f64 / elapsed.as_secs_f64();
        println!(
            "parallel translation: requested={requested} workers={} jobs={jobs} \
             blocks_per_second={rate:.1} speedup_vs_sequential={:.2} words={} \
             queue_depth={} samples={samples:?} stats={:?}",
            pool.worker_count(),
            rate / sequential_rate,
            words / 3,
            pool.queue_depth(),
            pool.stats()
        );
        assert!(pool.queue_depth() == 0);
    }
}

#[test]
#[ignore = "release benchmark; run cargo test -p arcane-cpu --release --lib jit::tests::benchmark_persistent -- --ignored --nocapture"]
fn benchmark_persistent_cache_latency_and_size() {
    let temp = CacheTemp::new("benchmark");
    let cache_path = temp.path().join("translations");
    let config = JitConfig {
        hot_threshold: 1,
        ..JitConfig::default()
    };
    let limits = CacheLimits {
        max_entries: 64,
        max_bytes: 1024 * 1024,
    };
    let identity = cache_identity(&config, [0; 32]);
    let mut code = mov_rax(5);
    code.extend_from_slice(&[0x48, 0x83, 0xc0, 0x03]);
    code.push(0xc3);
    let mut fixture = Fixture::new(&code);

    let mut fresh = JitEngine::new(config);
    let fresh_cold_start = Instant::now();
    let fresh_cold = run(&mut fresh, &mut fixture, state(CODE)).expect("fresh cold");
    let fresh_cold_elapsed = fresh_cold_start.elapsed();
    let fresh_compile_start = Instant::now();
    let fresh_hot = run(&mut fresh, &mut fixture, state(CODE)).expect("fresh compile");
    let fresh_compile_elapsed = fresh_compile_start.elapsed();
    assert_eq!(fresh_cold.state.rax(), 8);
    assert_eq!(fresh_hot.state.rax(), 8);

    let fresh_rounds = 10_000_u64;
    let fresh_hot_start = Instant::now();
    for _ in 0..fresh_rounds {
        run(&mut fresh, &mut fixture, state(CODE)).expect("fresh hot loop");
    }
    let fresh_hot_elapsed = fresh_hot_start.elapsed();

    let mut populate = JitEngine::open_cache(config, &cache_path, limits).expect("open populate");
    let populate_cold_start = Instant::now();
    run(&mut populate, &mut fixture, state(CODE)).expect("populate cold");
    let populate_cold_elapsed = populate_cold_start.elapsed();
    let populate_compile_start = Instant::now();
    run(&mut populate, &mut fixture, state(CODE)).expect("populate compile");
    let populate_compile_elapsed = populate_compile_start.elapsed();
    let populated_stats = populate.cache_stats().expect("populate stats");
    assert_eq!(populated_stats.entries, 1);
    assert_eq!(populated_stats.stores, 1);
    drop(populate);

    let mut startup_samples = Vec::new();
    for _ in 0..20 {
        let start = Instant::now();
        let engine = JitEngine::open_cache(config, &cache_path, limits).expect("startup");
        assert_eq!(engine.cache_stats().expect("startup stats").entries, 1);
        startup_samples.push(start.elapsed());
    }
    startup_samples.sort();
    let startup_median = startup_samples[startup_samples.len() / 2];

    let cache = TranslationCache::open(&cache_path, identity, limits).expect("direct cache");
    let lookup_iterations = 100_000_u64;
    let lookup_start = Instant::now();
    for _ in 0..lookup_iterations {
        assert!(std::hint::black_box(cache.lookup(CODE)).is_some());
    }
    let lookup_elapsed = lookup_start.elapsed();
    let miss_start = Instant::now();
    for _ in 0..lookup_iterations {
        assert!(std::hint::black_box(cache.lookup(u64::MAX)).is_none());
    }
    let miss_elapsed = miss_start.elapsed();
    let lookup_stats = cache.stats();
    let total_lookups = lookup_stats.hits + lookup_stats.misses;
    let hit_rate = lookup_stats.hits as f64 / total_lookups.max(1) as f64;

    let mut restored = JitEngine::open_cache(config, &cache_path, limits).expect("open restored");
    let restored_first_start = Instant::now();
    let restored_first = run(&mut restored, &mut fixture, state(CODE)).expect("restored first");
    let restored_first_elapsed = restored_first_start.elapsed();
    assert_eq!(restored_first.state, fresh_hot.state);
    assert_eq!(restored_first.compilations, 0);
    assert_eq!(restored_first.hot_blocks, 1);
    let restored_stats = restored.cache_stats().expect("restored stats");
    let restored_cache_engine_stats = restored.stats();

    let cached_rounds = 10_000_u64;
    let cached_hot_start = Instant::now();
    for _ in 0..cached_rounds {
        run(&mut restored, &mut fixture, state(CODE)).expect("cached hot loop");
    }
    let cached_hot_elapsed = cached_hot_start.elapsed();

    println!(
        "persistent cache benchmark: fresh_cold={fresh_cold_elapsed:?} \
         fresh_compile={fresh_compile_elapsed:?} fresh_hot_per_execution={:?} \
         populate_cold={populate_cold_elapsed:?} populate_compile_with_store={populate_compile_elapsed:?} \
         startup_median={startup_median:?} restored_first_run={restored_first_elapsed:?} \
         restored_hot_per_execution={:?} lookup_per_op={:?} miss_per_op={:?} \
         lookup_hit_rate={hit_rate:.3} entries={} code_bytes={} disk_bytes={} \
         restored_hits={} restored_misses={} restored_invalidations={} \
         restored_translations={} restored_compilations={} fresh_hot_rounds={fresh_rounds} \
         cached_hot_rounds={cached_rounds} reserved_bytes={} executable_bytes={}",
        fresh_hot_elapsed / fresh_rounds as u32,
        cached_hot_elapsed / cached_rounds as u32,
        lookup_elapsed / lookup_iterations as u32,
        miss_elapsed / lookup_iterations as u32,
        lookup_stats.entries,
        lookup_stats.code_bytes,
        lookup_stats.disk_bytes,
        restored_stats.hits,
        restored_cache_engine_stats.cache_misses,
        restored_cache_engine_stats.cache_invalidations,
        restored_cache_engine_stats.translations,
        restored_cache_engine_stats.compilations,
        restored.stats().reserved_bytes,
        restored.stats().executable_bytes,
    );
}

fn cache_workload(instruction_count: usize) -> Vec<u8> {
    let mut code = Vec::with_capacity(instruction_count * 4 + 1);
    for _ in 0..instruction_count {
        code.extend_from_slice(&[0x48, 0x83, 0xc0, 0x01]); // add rax, 1
    }
    code.push(0xc3);
    code
}

#[test]
#[ignore = "release benchmark; run cargo test -p arcane-cpu --release --lib jit::tests::benchmark_persistent_cache_larger -- --ignored --nocapture"]
fn benchmark_persistent_cache_larger_block() {
    let temp = CacheTemp::new("benchmark-larger");
    let cache_path = temp.path().join("translations");
    let config = JitConfig {
        hot_threshold: 1,
        ..JitConfig::default()
    };
    let limits = CacheLimits {
        max_entries: 64,
        max_bytes: 1024 * 1024,
    };
    let code = cache_workload(64);
    let mut fixture = Fixture::new(&code);

    let mut fresh = JitEngine::new(config);
    let cold_start = Instant::now();
    let cold = run(&mut fresh, &mut fixture, state(CODE)).expect("larger cold");
    let cold_elapsed = cold_start.elapsed();
    let compile_start = Instant::now();
    let hot = run(&mut fresh, &mut fixture, state(CODE)).expect("larger compile");
    let compile_elapsed = compile_start.elapsed();
    assert_eq!(cold.state.rax(), 64);
    assert_eq!(hot.state.rax(), 64);

    let mut populate = JitEngine::open_cache(config, &cache_path, limits).expect("open populate");
    run(&mut populate, &mut fixture, state(CODE)).expect("larger populate cold");
    let store_start = Instant::now();
    run(&mut populate, &mut fixture, state(CODE)).expect("larger populate compile");
    let store_elapsed = store_start.elapsed();
    let cache_stats = populate.cache_stats().expect("stats");
    assert_eq!(cache_stats.entries, 1);
    drop(populate);

    let mut restored = JitEngine::open_cache(config, &cache_path, limits).expect("open restored");
    let hit_start = Instant::now();
    let cached = run(&mut restored, &mut fixture, state(CODE)).expect("larger cache hit");
    let hit_elapsed = hit_start.elapsed();
    assert_eq!(cached.state.rax(), 64);
    assert_eq!(restored.stats().compilations, 0);
    assert_eq!(restored.stats().hot_blocks, 1);
    assert_eq!(
        restored.cache_stats().expect("restored cache stats").hits,
        1
    );
    let info = restored.block_infos();
    println!(
        "larger persistent block: instructions=64 source_bytes={} fresh_cold={cold_elapsed:?} \
         fresh_compile={compile_elapsed:?} populate_compile_with_store={store_elapsed:?} \
         restored_first_run={hit_elapsed:?} source_bytes_cache={} code_bytes={} disk_bytes={} \
         generated_bytes={} reserved_bytes={} translations={} compilations={} cache_hits={}",
        code.len(),
        info.first().map_or(0, |block| block.source_bytes),
        cache_stats.code_bytes,
        cache_stats.disk_bytes,
        info.first().map_or(0, |block| block.generated_bytes),
        info.first().map_or(0, |block| block.reserved_bytes),
        restored.stats().translations,
        restored.stats().compilations,
        restored.stats().cache_hits,
    );
}
