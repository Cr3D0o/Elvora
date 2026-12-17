use super::*;
use crate::x86::{decode_one, Gpr, Operation};

const ARITHMETIC_FLAGS: u64 = (1 << 0) | (1 << 2) | (1 << 4) | (1 << 6) | (1 << 7) | (1 << 11);

fn block(bytes: &[u8]) -> TranslatedBlock {
    translate_block(bytes, 0x1000).expect("translate")
}

#[test]
fn translates_a_mov_add_block() {
    let translated = block(&[
        0x48, 0xc7, 0xc0, 0x05, 0x00, 0x00, 0x00, 0x48, 0x83, 0xc0, 0x03,
    ]);
    assert_eq!(translated.instruction_count, 2);
    assert_eq!(translated.guest_bytes, 11);
    assert_eq!(translated.end, BlockEnd::Fallthrough { next: 0x100b });
    assert!(translated.instruction_words() > 10);
}

#[test]
fn dead_flag_writes_are_omitted() {
    let nop = block(&[0x90]).instruction_words();
    let one = block(&[0x48, 0x01, 0xd8]).instruction_words();
    let two = block(&[0x48, 0x01, 0xd8, 0x48, 0x01, 0xd8]).instruction_words();
    assert!(
        two < one * 2 - nop,
        "expected one dead flag materialization to be removed: nop={nop}, one={one}, two={two}"
    );
}

#[test]
fn optimiser_does_not_hide_a_segment_override_error() {
    let error = translate_block_with_options(
        &[0x64, 0x48, 0x89, 0xc0],
        0x1000,
        OptimizationOptions {
            level: OptimizationLevel::Basic,
        },
    )
    .expect_err("segment override must be rejected");
    let BlockTranslationError::Translation(error) = error else {
        panic!("expected a translation error");
    };
    assert!(matches!(
        error.kind,
        TranslationErrorKind::UnsupportedAddressing { .. }
    ));
}

#[test]
fn rejects_an_unsupported_operation() {
    let instruction = decode_one(&[0x48, 0x11, 0xd8], 0x2000).expect("decode");
    assert_eq!(instruction.operation, Operation::Adc);
    let error = translate(&[instruction]).expect_err("ADC is outside the subset");
    assert_eq!(error.address, 0x2000);
    assert!(matches!(
        error.kind,
        TranslationErrorKind::UnsupportedOperation(Operation::Adc)
    ));
}

#[cfg(target_arch = "aarch64")]
mod execution {
    use super::*;
    use crate::x86::{Condition, Width};
    use arcane_mem::{GuestArena, Protection};
    use std::ffi::c_void;

    extern "C" {
        fn sys_icache_invalidate(start: *mut c_void, len: usize);
    }

    const RSP_INDEX: usize = 4;

    pub(crate) struct Run {
        pub(crate) context: GuestContext,
        pub(crate) arena: GuestArena,
        pub(crate) translated: TranslatedBlock,
    }

    pub(crate) fn execute(bytes: &[u8], address: u64, context: GuestContext) -> Run {
        execute_with_data(bytes, address, context, &[], 0)
    }

    pub(crate) fn execute_with_data(
        bytes: &[u8],
        address: u64,
        context: GuestContext,
        data: &[u8],
        data_offset: usize,
    ) -> Run {
        execute_with_data_at_level(
            bytes,
            address,
            context,
            data,
            data_offset,
            OptimizationLevel::None,
        )
    }

    pub(crate) fn execute_with_data_at_level(
        bytes: &[u8],
        address: u64,
        mut context: GuestContext,
        data: &[u8],
        data_offset: usize,
        level: OptimizationLevel,
    ) -> Run {
        let translated =
            translate_block_with_options(bytes, address, OptimizationOptions { level })
                .expect("translate block");
        let mut arena = GuestArena::reserve(0x10000).expect("reserve arena");
        let page = arena.page_size();
        assert!(translated.code_len_bytes() <= page);
        arena
            .commit(0, arena.len(), true)
            .expect("commit arena writable");
        arena
            .write(0, translated.code_len_bytes())
            .expect("write code")
            .copy_from_slice(&translated.to_bytes());
        if !data.is_empty() {
            arena
                .write(data_offset, data.len())
                .expect("write test data")
                .copy_from_slice(data);
        }
        arena
            .commit_protected(0, page, Protection::ReadExecute)
            .expect("commit executable code page");
        context.memory_base = arena.base() as u64;
        if context.registers[RSP_INDEX] == 0 {
            context.registers[RSP_INDEX] = (page * 2 - 0x40) as u64;
        }
        // SAFETY: the page contains the generated words, is committed RX, and the function has
        // the signature the prologue/epilogue implement.
        unsafe {
            sys_icache_invalidate(arena.base().cast(), translated.code_len_bytes());
            let function: unsafe extern "C" fn(*mut GuestContext) =
                std::mem::transmute(arena.base());
            function(&mut context);
        }
        Run {
            context,
            arena,
            translated,
        }
    }

    fn arithmetic(flags: u64) -> u64 {
        flags & ARITHMETIC_FLAGS
    }

    fn execute_optimised(bytes: &[u8], address: u64, context: GuestContext) -> Run {
        execute_with_data_at_level(bytes, address, context, &[], 0, OptimizationLevel::Basic)
    }

    fn assert_same_architectural_state(left: &Run, right: &Run) {
        assert_eq!(left.context.registers, right.context.registers);
        assert_eq!(left.context.flags, right.context.flags);
        assert_eq!(left.context.exit_kind, right.context.exit_kind);
        assert_eq!(left.context.exit_target, right.context.exit_target);
        assert_eq!(left.translated.end, right.translated.end);
        assert_eq!(
            left.translated.instruction_count,
            right.translated.instruction_count
        );
        assert_eq!(left.translated.guest_bytes, right.translated.guest_bytes);
    }

    #[test]
    fn optimised_execution_matches_legacy_for_mixed_operations() {
        let cases: &[&[u8]] = &[
            &[
                0x48, 0xc7, 0xc0, 0x05, 0x00, 0x00, 0x00, 0x48, 0x83, 0xc0, 0x03,
            ],
            &[
                0x48, 0xb8, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f, 0x48, 0x83, 0xc0, 0x01,
            ],
            &[
                0x48, 0xb8, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80, 0x48, 0x83, 0xe8, 0x01,
            ],
            &[
                0x48, 0xc7, 0xc3, 0xff, 0xff, 0xff, 0xff, 0x48, 0x01, 0xd8, 0x48, 0x29, 0xd8,
            ],
            &[
                0x48, 0xc7, 0xc0, 0x0f, 0x00, 0x00, 0x00, 0x48, 0x21, 0xd8, 0x48, 0x09, 0xd8, 0x48,
                0x31, 0xd8,
            ],
            &[
                0x48, 0xc7, 0xc0, 0x00, 0x00, 0x00, 0x00, 0x48, 0x39, 0xd8, 0x75, 0x00,
            ],
            &[
                0x48, 0xc7, 0xc0, 0xff, 0xff, 0xff, 0xff, 0x48, 0x85, 0xc0, 0x48, 0xff, 0xc0,
            ],
            &[
                0x48, 0xc7, 0xc0, 0x01, 0x00, 0x00, 0x00, 0x48, 0xf7, 0xd8, 0x48, 0xf7, 0xd0,
            ],
            &[
                0x48, 0xc7, 0xc3, 0x41, 0x00, 0x00, 0x00, 0x0f, 0xb6, 0xc3, 0x48, 0x0f, 0xbe, 0xcb,
            ],
            &[
                0x48, 0xc7, 0xc3, 0x40, 0x00, 0x00, 0x00, 0x48, 0x8d, 0x4b, 0x10, 0x48, 0x89, 0xd9,
            ],
            &[
                0x48, 0xc7, 0xc0, 0x01, 0x00, 0x00, 0x00, 0x48, 0xc7, 0xc3, 0x02, 0x00, 0x00, 0x00,
                0x48, 0x39, 0xd8, 0x48, 0x0f, 0x45, 0xc3,
            ],
            &[
                0x48, 0xc7, 0xc0, 0x01, 0x00, 0x00, 0x00, 0x48, 0xc7, 0xc3, 0x02, 0x00, 0x00, 0x00,
                0x48, 0x39, 0xd8, 0x0f, 0x95, 0xc0,
            ],
            &[
                0xb0, 0x7f, 0x04, 0x01, 0x66, 0xb8, 0x34, 0x12, 0x48, 0xff, 0xc0,
            ],
            &[
                0x48, 0xc7, 0xc0, 0x00, 0x00, 0x00, 0x00, 0x48, 0x83, 0xc0, 0x01, 0x48, 0x83, 0xc0,
                0x01, 0x75, 0x00,
            ],
            &[0x48, 0x39, 0xd8, 0x48, 0x01, 0xd8],
            &[0x48, 0x89, 0xd8, 0x48, 0x89, 0xd8],
            &[0x48, 0x21, 0xc0, 0x48, 0x09, 0xd8],
            &[0x48, 0x8d, 0x40, 0x01, 0x48, 0x8d, 0x40, 0x01],
            &[
                0x48, 0x8d, 0x05, 0x00, 0x00, 0x00, 0x00, 0x48, 0x8d, 0x05, 0x00, 0x00, 0x00, 0x00,
            ],
            &[0x0f, 0xb6, 0xc4, 0x0f, 0xb6, 0xc4],
        ];
        for (case, bytes) in cases.iter().enumerate() {
            let mut context = GuestContext::new();
            context.registers[Gpr::Rax.index() as usize] = 0x1122_3344_5566_7788;
            context.registers[Gpr::Rbx.index() as usize] = 0x8877_6655_4433_2211;
            context.flags = 0x2 | 0x4 | 0x80 | 0x400;
            let legacy = execute_with_data(bytes, 0x1000, context, &[], 0);
            let optimised = execute_optimised(bytes, 0x1000, context);
            assert_same_architectural_state(&legacy, &optimised);
            assert!(
                optimised.translated.instruction_words() <= legacy.translated.instruction_words(),
                "case {case}: optimised code is larger than legacy"
            );
        }
    }

    #[test]
    fn optimised_complex_memory_flags_match_legacy() {
        let bytes = &[
            0x48, 0x01, 0x84, 0x8b, 0x00, 0x80, 0x00, 0x00, // add [rbx+rcx*4+0x8000], rax
            0x75, 0x00, // jne +0
        ];
        let data = 5_u64.to_le_bytes();
        let mut context = GuestContext::new();
        context.registers[Gpr::Rax.index() as usize] = 1;
        context.registers[Gpr::Rbx.index() as usize] = 0x4000;
        context.registers[Gpr::Rcx.index() as usize] = 0;
        let legacy = execute_with_data(bytes, 0x1000, context, &data, 0xC000);
        let optimised = execute_with_data_at_level(
            bytes,
            0x1000,
            context,
            &data,
            0xC000,
            OptimizationLevel::Basic,
        );
        assert_same_architectural_state(&legacy, &optimised);
        assert_eq!(
            legacy.arena.read(0xC000, 8).expect("legacy data"),
            optimised.arena.read(0xC000, 8).expect("optimised data")
        );
    }

    #[test]
    fn optimised_complex_memory_immediate_matches_legacy() {
        let bytes = &[
            0x48, 0x81, 0x84, 0x8b, 0x00, 0x80, 0x00, 0x00, // add qword [rbx+rcx*4+0x8000], 1
            0x01, 0x00, 0x00, 0x00, 0x75, 0x00, // imm32 1; jne +0
        ];
        let data = 5_u64.to_le_bytes();
        let mut context = GuestContext::new();
        context.registers[Gpr::Rbx.index() as usize] = 0x4000;
        context.registers[Gpr::Rcx.index() as usize] = 0;
        let legacy = execute_with_data(bytes, 0x1000, context, &data, 0xC000);
        let optimised = execute_with_data_at_level(
            bytes,
            0x1000,
            context,
            &data,
            0xC000,
            OptimizationLevel::Basic,
        );
        assert_same_architectural_state(&legacy, &optimised);
        assert_eq!(
            legacy.arena.read(0xC000, 8).expect("legacy data"),
            optimised.arena.read(0xC000, 8).expect("optimised data")
        );
    }

    #[test]
    fn optimised_dword_compare_immediate_condition_matches_legacy() {
        for value in [0_u64, 1, 0xffff_ffff] {
            let bytes = &[0x83, 0xf8, 0x00, 0x75, 0x00];
            let mut context = GuestContext::new();
            context.registers[Gpr::Rax.index() as usize] = value;
            let legacy = execute_with_data(bytes, 0x1000, context, &[], 0);
            let optimised = execute_optimised(bytes, 0x1000, context);
            assert_same_architectural_state(&legacy, &optimised);
            assert_eq!(
                optimised.context.exit(),
                if value == 0 {
                    Some(BlockExitKind::Next)
                } else {
                    Some(BlockExitKind::Jump)
                }
            );
        }
    }

    #[test]
    fn optimised_memory_operations_match_legacy() {
        let bytes = &[
            0x48, 0x8b, 0x03, // mov rax, [rbx]
            0x48, 0x83, 0xc0, 0x01, // add rax, 1
            0x48, 0x89, 0x43, 0x08, // mov [rbx+8], rax
            0x48, 0x8b, 0x4b, 0x08, // mov rcx, [rbx+8]
            0x48, 0x39, 0xc8, // cmp rax, rcx
            0x75, 0x00, // jne +0
        ];
        let data = [0x55_u8; 32];
        let mut context = GuestContext::new();
        context.registers[Gpr::Rbx.index() as usize] = 0x4000;
        let legacy = execute_with_data(bytes, 0x1000, context, &data, 0x4000);
        let optimised = execute_with_data_at_level(
            bytes,
            0x1000,
            context,
            &data,
            0x4000,
            OptimizationLevel::Basic,
        );
        assert_same_architectural_state(&legacy, &optimised);
        assert_eq!(
            legacy.arena.read(0x4000, 16).expect("legacy memory"),
            optimised.arena.read(0x4000, 16).expect("optimised memory")
        );
        assert!(optimised.translated.instruction_words() < legacy.translated.instruction_words());
    }

    #[test]
    fn optimised_random_instruction_sequences_match_legacy() {
        fn next(state: &mut u64) -> u64 {
            *state ^= *state << 13;
            *state ^= *state >> 7;
            *state ^= *state << 17;
            *state
        }

        let pool: &[&[u8]] = &[
            &[0x48, 0x01, 0xd8],       // add rax, rbx
            &[0x48, 0x29, 0xd8],       // sub rax, rbx
            &[0x48, 0x21, 0xd8],       // and rax, rbx
            &[0x48, 0x09, 0xd8],       // or rax, rbx
            &[0x48, 0x31, 0xd8],       // xor rax, rbx
            &[0x48, 0x39, 0xd8],       // cmp rax, rbx
            &[0x48, 0x85, 0xd8],       // test rax, rbx
            &[0x48, 0xff, 0xc0],       // inc rax
            &[0x48, 0xff, 0xc8],       // dec rax
            &[0x48, 0xf7, 0xd8],       // neg rax
            &[0x48, 0xf7, 0xd0],       // not rax
            &[0x48, 0x8d, 0x4b, 0x10], // lea rcx, [rbx+16]
            &[0x0f, 0xb6, 0xc3],       // movzx eax, bl
            &[0x48, 0x0f, 0xbe, 0xcb], // movsx rcx, bl
            &[0x48, 0x0f, 0x45, 0xc3], // cmovne rax, rbx
            &[0x0f, 0x95, 0xc0],       // setne al
            &[0x48, 0x83, 0xc0, 0x01], // add rax, 1
            &[0x48, 0x83, 0xe8, 0x01], // sub rax, 1
        ];
        for seed in 1..=40_u64 {
            let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
            let mut bytes = Vec::new();
            bytes.extend_from_slice(&[0x48, 0xb8]);
            bytes.extend_from_slice(&next(&mut state).to_le_bytes());
            bytes.extend_from_slice(&[0x48, 0xc7, 0xc3]);
            bytes.extend_from_slice(&(next(&mut state) as u32).to_le_bytes());
            let count = 6 + (next(&mut state) % 10) as usize;
            for _ in 0..count {
                let instruction = pool[(next(&mut state) as usize) % pool.len()];
                bytes.extend_from_slice(instruction);
            }
            bytes.extend_from_slice(&[0x48, 0x39, 0xd8, 0x75, 0x00]);

            let mut context = GuestContext::new();
            context.registers[Gpr::Rax.index() as usize] = next(&mut state);
            context.registers[Gpr::Rbx.index() as usize] = next(&mut state);
            context.registers[Gpr::Rcx.index() as usize] = next(&mut state);
            context.flags = next(&mut state);
            let legacy = execute_with_data(&bytes, 0x1000, context, &[], 0);
            let optimised = execute_optimised(&bytes, 0x1000, context);
            assert_same_architectural_state(&legacy, &optimised);
        }
    }

    #[test]
    #[ignore]
    fn benchmark_hot_generated_code_before_after() {
        use std::hint::black_box;
        use std::time::Instant;

        // No RET: each call must not consume the guest return stack. The block falls through to
        // its next address, which is enough to measure the generated prologue/body/epilogue.
        let bytes = &[
            0x48, 0xc7, 0xc0, 0x05, 0x00, 0x00, 0x00, // mov rax, 5
            0x48, 0x83, 0xc0, 0x03, // add rax, 3
        ];
        for level in [OptimizationLevel::None, OptimizationLevel::Basic] {
            let translated =
                translate_block_with_options(bytes, 0x1000, OptimizationOptions { level })
                    .expect("translate benchmark block");
            let mut arena = GuestArena::reserve(0x10000).expect("reserve arena");
            let page = arena.page_size();
            arena
                .commit(0, arena.len(), true)
                .expect("commit arena writable");
            arena
                .write(0, translated.code_len_bytes())
                .expect("write code")
                .copy_from_slice(&translated.to_bytes());
            arena
                .commit_protected(0, page, Protection::ReadExecute)
                .expect("commit executable code page");
            let mut context = GuestContext::new();
            context.memory_base = arena.base() as u64;
            context.registers[RSP_INDEX] = (page * 2 - 0x40) as u64;
            // SAFETY: the page contains the generated words, is committed RX, and the function has
            // the signature the prologue/epilogue implement.
            let function: unsafe extern "C" fn(*mut GuestContext) =
                unsafe { std::mem::transmute(arena.base()) };
            unsafe { sys_icache_invalidate(arena.base().cast(), translated.code_len_bytes()) };
            for _ in 0..10_000 {
                unsafe { black_box(function)(&mut context) };
            }
            let iterations = 5_000_000_u64;
            let start = Instant::now();
            for _ in 0..iterations {
                unsafe { black_box(function)(&mut context) };
            }
            let elapsed = start.elapsed();
            assert_eq!(context.register(Gpr::Rax), 8);
            let ns_per_call = elapsed.as_nanos() as f64 / iterations as f64;
            let guest_per_second = (iterations as f64 * 2.0) / elapsed.as_secs_f64();
            println!(
                "hot code {level:?}: {} words ({} bytes), {ns_per_call:.2} ns/call, {guest_per_second:.0} guest instructions/s",
                translated.instruction_words(),
                translated.code_len_bytes()
            );
        }
    }

    #[test]
    fn executes_mov_and_add() {
        let run = execute(
            &[
                0x48, 0xc7, 0xc0, 0x05, 0x00, 0x00, 0x00, // mov rax, 5
                0x48, 0x83, 0xc0, 0x03, // add rax, 3
            ],
            0x1000,
            GuestContext::new(),
        );
        assert_eq!(run.context.register(Gpr::Rax), 8);
        assert_eq!(arithmetic(run.context.flags), 0);
        assert_eq!(run.context.exit(), Some(BlockExitKind::Next));
        assert_eq!(run.context.exit_target, 0x100b);
    }

    #[test]
    fn dead_flags_do_not_replace_the_flags_of_a_live_write() {
        let run = execute(
            &[
                0x48, 0xc7, 0xc0, 0xff, 0xff, 0xff, 0xff, // mov rax, -1
                0x48, 0x83, 0xc0, 0x01, // add rax, 1 -> zero, flags are dead
                0x48, 0x83, 0xc0, 0x01, // add rax, 1 -> one, flags are live
                0x75, 0x00, // jne next
            ],
            0x1000,
            GuestContext::new(),
        );
        assert_eq!(run.context.register(Gpr::Rax), 1);
        assert_eq!(arithmetic(run.context.flags), 0);
        assert_eq!(run.context.exit(), Some(BlockExitKind::Jump));
    }

    #[test]
    fn executes_32_bit_wraparound_and_flags() {
        let run = execute(
            &[
                0xb8, 0xff, 0xff, 0xff, 0xff, // mov eax, 0xffffffff
                0x83, 0xc0, 0x01, // add eax, 1
            ],
            0x1000,
            GuestContext::new(),
        );
        assert_eq!(run.context.register(Gpr::Rax), 0);
        assert_eq!(
            arithmetic(run.context.flags),
            (1 << 0) | (1 << 2) | (1 << 4) | (1 << 6)
        );
    }

    #[test]
    fn preserves_upper_bits_for_a_byte_add() {
        let run = execute(
            &[
                0x48, 0xb8, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, // movabs rax, ...
                0x04, 0x01, // add al, 1
            ],
            0x1000,
            GuestContext::new(),
        );
        assert_eq!(run.context.register(Gpr::Rax), 0x1122_3344_5566_7789);
        assert_eq!(arithmetic(run.context.flags), 1 << 7);
    }

    #[test]
    fn executes_subtract_with_borrow() {
        let run = execute(
            &[
                0xb8, 0x00, 0x00, 0x00, 0x00, // mov eax, 0
                0x83, 0xe8, 0x01, // sub eax, 1
            ],
            0x1000,
            GuestContext::new(),
        );
        assert_eq!(run.context.register(Gpr::Rax), 0xffff_ffff);
        assert_eq!(
            arithmetic(run.context.flags),
            (1 << 0) | (1 << 2) | (1 << 4) | (1 << 7)
        );
    }

    #[test]
    fn reads_and_writes_memory_through_the_register_map() {
        let mut context = GuestContext::new();
        context.registers[Gpr::Rbx.index() as usize] = 0x4000;
        let run = execute_with_data(
            &[
                0x48, 0x8b, 0x03, // mov rax, [rbx]
                0x48, 0x89, 0x43, 0x08, // mov [rbx+8], rax
                0x48, 0x8d, 0x4b, 0x10, // lea rcx, [rbx+0x10]
            ],
            0x1000,
            context,
            &0x1122_3344_5566_7788_u64.to_le_bytes(),
            0x4000,
        );
        assert_eq!(run.context.register(Gpr::Rax), 0x1122_3344_5566_7788);
        assert_eq!(run.context.register(Gpr::Rcx), 0x4010);
        assert_eq!(
            u64::from_le_bytes(
                run.arena
                    .read(0x4008, 8)
                    .expect("readback")
                    .try_into()
                    .unwrap()
            ),
            0x1122_3344_5566_7788
        );
    }

    #[test]
    fn executes_a_taken_and_not_taken_conditional_jump() {
        let bytes = &[
            0x83, 0xf8, 0x00, // cmp eax, 0
            0x75, 0x00, // jne next
        ];
        let mut not_taken = GuestContext::new();
        not_taken.registers[Gpr::Rax.index() as usize] = 0;
        let run = execute(bytes, 0x1000, not_taken);
        assert_eq!(run.context.exit(), Some(BlockExitKind::Next));
        assert_eq!(run.context.exit_target, 0x1005);

        let mut taken = GuestContext::new();
        taken.registers[Gpr::Rax.index() as usize] = 1;
        let run = execute(bytes, 0x1000, taken);
        assert_eq!(run.context.exit(), Some(BlockExitKind::Jump));
        assert_eq!(run.context.exit_target, 0x1005);
    }

    fn condition_expected(condition: Condition) -> bool {
        match condition {
            Condition::Overflow => false,
            Condition::NotOverflow => true,
            Condition::Below => false,
            Condition::AboveOrEqual => true,
            Condition::Equal => false,
            Condition::NotEqual => true,
            Condition::BelowOrEqual => false,
            Condition::Above => true,
            Condition::Sign => false,
            Condition::NotSign => true,
            Condition::Parity => false,
            Condition::NotParity => true,
            Condition::Less => false,
            Condition::GreaterOrEqual => true,
            Condition::LessOrEqual => false,
            Condition::Greater => true,
        }
    }

    #[test]
    fn executes_setcc_for_all_condition_codes() {
        for low in 0..16_u8 {
            let bytes = [0x39, 0xd8, 0x0f, 0x90 | low, 0xc0]; // cmp eax, ebx; setcc al
            let mut context = GuestContext::new();
            context.registers[Gpr::Rax.index() as usize] = 5;
            context.registers[Gpr::Rbx.index() as usize] = 3;
            let run = execute(&bytes, 0x1000, context);
            let condition = Condition::from_low_nibble(low);
            assert_eq!(
                run.context.register(Gpr::Rax) & 0xff,
                u64::from(condition_expected(condition)),
                "condition {condition:?}"
            );
        }
    }

    #[test]
    fn jcc_and_cmov_use_all_condition_codes() {
        for low in 0..16_u8 {
            let condition = Condition::from_low_nibble(low);
            let expected = condition_expected(condition);

            let mut context = GuestContext::new();
            context.registers[Gpr::Rax.index() as usize] = 5;
            context.registers[Gpr::Rbx.index() as usize] = 3;
            let run = execute(&[0x39, 0xd8, 0x70 | low, 0x00], 0x1000, context);
            let expected_exit = if expected {
                BlockExitKind::Jump
            } else {
                BlockExitKind::Next
            };
            assert_eq!(run.context.exit(), Some(expected_exit), "jcc {condition:?}");
            assert_eq!(run.context.exit_target, 0x1004);

            let mut context = GuestContext::new();
            context.registers[Gpr::Rax.index() as usize] = 5;
            context.registers[Gpr::Rbx.index() as usize] = 3;
            context.registers[Gpr::Rcx.index() as usize] = 42;
            let run = execute(&[0x39, 0xd8, 0x48, 0x0f, 0x40 | low, 0xc1], 0x1000, context);
            assert_eq!(
                run.context.register(Gpr::Rax),
                if expected { 42 } else { 5 },
                "cmov {condition:?}"
            );
        }
    }

    #[test]
    fn executes_push_and_pop() {
        let mut context = GuestContext::new();
        context.registers[Gpr::Rax.index() as usize] = 0x1122_3344_5566_7788;
        context.registers[RSP_INDEX] = 0x6000;
        let run = execute(&[0x50, 0x5b], 0x1000, context); // push rax; pop rbx
        assert_eq!(run.context.register(Gpr::Rbx), 0x1122_3344_5566_7788);
        assert_eq!(run.context.register(Gpr::Rsp), 0x6000);
    }

    #[test]
    fn executes_bswap_for_dword_and_qword() {
        let mut context = GuestContext::new();
        context.registers[Gpr::Rax.index() as usize] = 0x1122_3344_5566_7788;
        context.flags = 0x8d7;
        let run = execute(&[0x48, 0x0f, 0xc8], 0x1000, context); // bswap rax
        assert_eq!(run.context.register(Gpr::Rax), 0x8877_6655_4433_2211);
        assert_eq!(run.context.flags, 0x8d7, "BSWAP must not change flags");

        let mut context = GuestContext::new();
        context.registers[Gpr::Rax.index() as usize] = 0x1122_3344_5566_7788;
        let run = execute(&[0x0f, 0xc8], 0x1000, context); // bswap eax
        assert_eq!(
            run.context.register(Gpr::Rax),
            0x8877_6655,
            "the 32-bit form must zero-extend"
        );
    }

    #[test]
    fn push_and_pop_rsp_use_the_pre_and_post_increment_value() {
        let mut context = GuestContext::new();
        context.registers[RSP_INDEX] = 0x6000;
        let run = execute(&[0x54], 0x1000, context); // push rsp
        assert_eq!(run.context.register(Gpr::Rsp), 0x5ff8);
        assert_eq!(
            u64::from_le_bytes(
                run.arena
                    .read(0x5ff8, 8)
                    .expect("pushed rsp")
                    .try_into()
                    .unwrap()
            ),
            0x6000
        );

        let mut context = GuestContext::new();
        context.registers[RSP_INDEX] = 0x6000;
        let run = execute_with_data(
            &[0x5c], // pop rsp
            0x1000,
            context,
            &0x7000_u64.to_le_bytes(),
            0x6000,
        );
        assert_eq!(run.context.register(Gpr::Rsp), 0x7000);
    }

    #[test]
    fn executes_call_and_return_exits() {
        let mut context = GuestContext::new();
        context.registers[Gpr::Rsp.index() as usize] = 0x6000;
        let run = execute(
            &[0xe8, 0xfb, 0x0f, 0x00, 0x00], // call 0x2000 from 0x1000
            0x1000,
            context,
        );
        assert_eq!(run.context.exit(), Some(BlockExitKind::Call));
        assert_eq!(run.context.exit_target, 0x2000);
        assert_eq!(run.context.register(Gpr::Rsp), 0x5ff8);
        assert_eq!(
            u64::from_le_bytes(
                run.arena
                    .read(0x5ff8, 8)
                    .expect("return address")
                    .try_into()
                    .unwrap()
            ),
            0x1005
        );
    }

    #[test]
    fn executes_inc_with_carry_preserved() {
        let mut context = GuestContext::new();
        context.registers[Gpr::Rax.index() as usize] = 0xffff_ffff;
        context.flags = 1 | (1 << 1);
        let run = execute(&[0xff, 0xc0], 0x1000, context); // inc eax
        assert_eq!(run.context.register(Gpr::Rax), 0);
        assert_eq!(
            arithmetic(run.context.flags),
            (1 << 0) | (1 << 2) | (1 << 4) | (1 << 6)
        );
    }

    const ALL_WIDTHS: [Width; 4] = [Width::Byte, Width::Word, Width::Dword, Width::Qword];

    fn width_mask(width: Width) -> u64 {
        match width {
            Width::Byte => 0xff,
            Width::Word => 0xffff,
            Width::Dword => 0xffff_ffff,
            Width::Qword => u64::MAX,
            _ => unreachable!(),
        }
    }

    fn parity(value: u64) -> bool {
        (value as u8).count_ones().is_multiple_of(2)
    }

    fn expected_add(a: u64, b: u64, width: Width) -> (u64, u64) {
        let mask = width_mask(width);
        let bits = width.bits();
        let sign = 1_u64 << (bits - 1);
        let a = a & mask;
        let b = b & mask;
        let sum = u128::from(a) + u128::from(b);
        let result = (sum as u64) & mask;
        let mut flags = 1 << 1;
        if sum > u128::from(mask) {
            flags |= 1 << 0;
        }
        if parity(result) {
            flags |= 1 << 2;
        }
        if width != Width::Byte && (a ^ b ^ result) & 0x10 != 0 {
            flags |= 1 << 4;
        }
        if result == 0 {
            flags |= 1 << 6;
        }
        if result & sign != 0 {
            flags |= 1 << 7;
        }
        if (a ^ result) & (b ^ result) & sign != 0 {
            flags |= 1 << 11;
        }
        (result, flags)
    }

    fn expected_sub(a: u64, b: u64, width: Width) -> (u64, u64) {
        let mask = width_mask(width);
        let bits = width.bits();
        let sign = 1_u64 << (bits - 1);
        let a = a & mask;
        let b = b & mask;
        let result = a.wrapping_sub(b) & mask;
        let mut flags = 1 << 1;
        if a < b {
            flags |= 1 << 0;
        }
        if parity(result) {
            flags |= 1 << 2;
        }
        if width != Width::Byte && (a ^ b ^ result) & 0x10 != 0 {
            flags |= 1 << 4;
        }
        if result == 0 {
            flags |= 1 << 6;
        }
        if result & sign != 0 {
            flags |= 1 << 7;
        }
        if (a ^ b) & (a ^ result) & sign != 0 {
            flags |= 1 << 11;
        }
        (result, flags)
    }

    fn expected_logical(result: u64, width: Width) -> u64 {
        let result = result & width_mask(width);
        let bits = width.bits();
        let mut flags = 1 << 1;
        if parity(result) {
            flags |= 1 << 2;
        }
        if result == 0 {
            flags |= 1 << 6;
        }
        if result & (1_u64 << (bits - 1)) != 0 {
            flags |= 1 << 7;
        }
        flags
    }

    fn expected_neg(a: u64, width: Width) -> (u64, u64) {
        let mask = width_mask(width);
        let bits = width.bits();
        let sign = 1_u64 << (bits - 1);
        let a = a & mask;
        let result = 0_u64.wrapping_sub(a) & mask;
        let mut flags = 1 << 1;
        if a != 0 {
            flags |= 1 << 0;
        }
        if parity(result) {
            flags |= 1 << 2;
        }
        if width != Width::Byte && (a ^ result) & 0x10 != 0 {
            flags |= 1 << 4;
        }
        if result == 0 {
            flags |= 1 << 6;
        }
        if result & sign != 0 {
            flags |= 1 << 7;
        }
        if a == sign {
            flags |= 1 << 11;
        }
        (result, flags)
    }

    fn mov_register(width: Width, register: u8, value: u64) -> Vec<u8> {
        let mut bytes = Vec::new();
        match width {
            Width::Byte => {
                bytes.push(0xb0 + register);
                bytes.push(value as u8);
            }
            Width::Word => {
                bytes.push(0x66);
                bytes.push(0xb8 + register);
                bytes.extend_from_slice(&(value as u16).to_le_bytes());
            }
            Width::Dword => {
                bytes.push(0xb8 + register);
                bytes.extend_from_slice(&(value as u32).to_le_bytes());
            }
            Width::Qword => {
                bytes.push(0x48);
                bytes.push(0xb8 + register);
                bytes.extend_from_slice(&value.to_le_bytes());
            }
            _ => unreachable!(),
        }
        bytes
    }

    fn binary_register(width: Width, byte_opcode: u8) -> Vec<u8> {
        match width {
            Width::Byte => vec![byte_opcode, 0xd8],
            Width::Word => vec![0x66, byte_opcode + 1, 0xd8],
            Width::Dword => vec![byte_opcode + 1, 0xd8],
            Width::Qword => vec![0x48, byte_opcode + 1, 0xd8],
            _ => unreachable!(),
        }
    }

    fn unary_bytes(width: Width, byte_opcode: u8, wide_opcode: u8, modrm: u8) -> Vec<u8> {
        match width {
            Width::Byte => vec![byte_opcode, modrm],
            Width::Word => vec![0x66, wide_opcode, modrm],
            Width::Dword => vec![wide_opcode, modrm],
            Width::Qword => vec![0x48, wide_opcode, modrm],
            _ => unreachable!(),
        }
    }

    fn run_binary(width: Width, a: u64, b: u64, opcode: u8) -> Run {
        let mut bytes = mov_register(width, 0, a);
        bytes.extend(mov_register(width, 3, b));
        bytes.extend(binary_register(width, opcode));
        let run = execute(&bytes, 0x1000, GuestContext::new());
        assert_eq!(run.context.exit(), Some(BlockExitKind::Next));
        run
    }

    #[test]
    fn add_and_sub_match_reference_for_all_widths() {
        for width in ALL_WIDTHS {
            let bits = width.bits();
            let sign = 1_u64 << (bits - 1);
            let max = width_mask(width);
            for (a, b) in [
                (0, 0),
                (sign - 1, 1),
                (max, 1),
                (sign, sign),
                (a_value(width), b_value(width)),
            ] {
                let run = run_binary(width, a, b, 0x00);
                let (expected, flags) = expected_add(a, b, width);
                assert_eq!(
                    run.context.register(Gpr::Rax) & max,
                    expected,
                    "add {width:?} {a:x}+{b:x}"
                );
                assert_eq!(
                    arithmetic(run.context.flags),
                    flags & ARITHMETIC_FLAGS,
                    "add flags {width:?} {a:x}+{b:x}"
                );

                let run = run_binary(width, a, b, 0x28);
                let (expected, flags) = expected_sub(a, b, width);
                assert_eq!(
                    run.context.register(Gpr::Rax) & max,
                    expected,
                    "sub {width:?} {a:x}-{b:x}"
                );
                assert_eq!(
                    arithmetic(run.context.flags),
                    flags & ARITHMETIC_FLAGS,
                    "sub flags {width:?} {a:x}-{b:x}"
                );
            }
        }
    }

    fn a_value(width: Width) -> u64 {
        match width {
            Width::Byte => 0x12,
            Width::Word => 0x1234,
            Width::Dword => 0x1234_5678,
            Width::Qword => 0x1234_5678_9abc_def0,
            _ => unreachable!(),
        }
    }

    fn b_value(width: Width) -> u64 {
        match width {
            Width::Byte => 0x34,
            Width::Word => 0x5678,
            Width::Dword => 0x9abc_def0,
            Width::Qword => 0xfedc_ba98_7654_3210,
            _ => unreachable!(),
        }
    }

    #[test]
    fn compare_and_test_produce_expected_flags() {
        for width in ALL_WIDTHS {
            let max = width_mask(width);
            let (a, b) = (a_value(width), b_value(width));
            let run = run_binary(width, a, b, 0x38); // cmp
            let (_, flags) = expected_sub(a, b, width);
            assert_eq!(
                run.context.register(Gpr::Rax) & max,
                a,
                "cmp leaves destination"
            );
            assert_eq!(arithmetic(run.context.flags), flags & ARITHMETIC_FLAGS);

            let run = run_binary(width, a, b, 0x84); // test
            assert_eq!(run.context.register(Gpr::Rax) & max, a);
            assert_eq!(
                arithmetic(run.context.flags),
                expected_logical(a & b, width) & ARITHMETIC_FLAGS
            );
        }
    }

    #[test]
    fn logical_operations_match_reference() {
        for width in ALL_WIDTHS {
            let max = width_mask(width);
            let (a, b) = (a_value(width), b_value(width));
            for (opcode, expected) in [(0x20, a & b), (0x08, a | b), (0x30, a ^ b)] {
                let run = run_binary(width, a, b, opcode);
                assert_eq!(run.context.register(Gpr::Rax) & max, expected & max);
                assert_eq!(
                    arithmetic(run.context.flags),
                    expected_logical(expected, width) & ARITHMETIC_FLAGS
                );
            }
        }
    }

    #[test]
    fn neg_not_inc_and_dec_match_reference() {
        for width in ALL_WIDTHS {
            let bits = width.bits();
            let sign = 1_u64 << (bits - 1);
            let max = width_mask(width);
            for value in [0, 1, sign - 1, sign, max] {
                let mut bytes = mov_register(width, 0, value);
                bytes.extend(unary_bytes(width, 0xf6, 0xf7, 0xd8)); // neg
                let run = execute(&bytes, 0x1000, GuestContext::new());
                let (expected, flags) = expected_neg(value, width);
                assert_eq!(
                    run.context.register(Gpr::Rax) & max,
                    expected,
                    "neg {width:?} {value:x}"
                );
                assert_eq!(arithmetic(run.context.flags), flags & ARITHMETIC_FLAGS);

                let mut bytes = mov_register(width, 0, value);
                bytes.extend(unary_bytes(width, 0xf6, 0xf7, 0xd0)); // not
                let run = execute(&bytes, 0x1000, GuestContext::new());
                assert_eq!(run.context.register(Gpr::Rax) & max, !value & max);
                assert_eq!(
                    arithmetic(run.context.flags),
                    0,
                    "not leaves flags unchanged"
                );

                for (increment, opcode, modrm) in [(true, 0xfe, 0xc0), (false, 0xfe, 0xc8)] {
                    let mut bytes = mov_register(width, 0, value);
                    bytes.extend(unary_bytes(width, opcode, opcode + 1, modrm));
                    let mut context = GuestContext::new();
                    context.flags |= 1; // carry preserved by INC/DEC
                    let run = execute(&bytes, 0x1000, context);
                    let (expected, mut flags) = if increment {
                        expected_add(value, 1, width)
                    } else {
                        expected_sub(value, 1, width)
                    };
                    flags = (flags & !1) | 1; // INC/DEC preserve the incoming CF.
                    assert_eq!(run.context.register(Gpr::Rax) & max, expected);
                    assert_eq!(
                        arithmetic(run.context.flags),
                        flags & ARITHMETIC_FLAGS,
                        "{} {width:?} {value:x}",
                        if increment { "inc" } else { "dec" }
                    );
                }
            }
        }
    }

    #[test]
    fn conditional_move_uses_the_decoded_condition() {
        for (value, expected) in [(0, 0), (1, 42)] {
            let mut context = GuestContext::new();
            context.registers[Gpr::Rax.index() as usize] = value;
            context.registers[Gpr::Rbx.index() as usize] = 42;
            let run = execute(
                &[
                    0x83, 0xf8, 0x00, // cmp eax, 0
                    0x48, 0x0f, 0x45, 0xc3, // cmovne rax, rbx
                ],
                0x1000,
                context,
            );
            assert_eq!(run.context.register(Gpr::Rax), expected);
        }
    }

    #[test]
    fn loads_and_stores_all_scalar_widths() {
        let mut context = GuestContext::new();
        context.registers[Gpr::Rax.index() as usize] = 0x1122_3344_5566_7788;
        context.registers[Gpr::Rbx.index() as usize] = 0x4000;
        let mut data = [0xaa_u8; 16];
        let run = execute_with_data(
            &[
                0x88, 0x03, // mov [rbx], al
                0x66, 0x89, 0x43, 0x01, // mov [rbx+1], ax
                0x89, 0x43, 0x04, // mov [rbx+4], eax
                0x48, 0x89, 0x43, 0x08, // mov [rbx+8], rax
            ],
            0x1000,
            context,
            &data,
            0x4000,
        );
        data[0] = 0x88;
        data[1] = 0x88;
        data[2] = 0x77;
        data[4] = 0x88;
        data[5] = 0x77;
        data[6] = 0x66;
        data[7] = 0x55;
        data[8..16].copy_from_slice(&0x1122_3344_5566_7788_u64.to_le_bytes());
        assert_eq!(run.arena.read(0x4000, 16).unwrap(), &data);
    }

    #[test]
    fn load_widths_sign_extend_only_for_movsx() {
        let mut context = GuestContext::new();
        context.registers[Gpr::Rbx.index() as usize] = 0x4000;
        let data = [
            0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06,
            0x07, 0x08,
        ];
        let run = execute_with_data(
            &[
                0x0f, 0xb6, 0x03, // movzx eax, byte [rbx]
                0x0f, 0xb7, 0x4b, 0x01, // movzx ecx, word [rbx+1]
                0x8b, 0x53, 0x04, // mov edx, dword [rbx+4]
                0x48, 0x8b, 0x73, 0x08, // mov rsi, qword [rbx+8]
                0x48, 0x0f, 0xbe, 0x03, // movsx rax, byte [rbx]
                0x48, 0x0f, 0xbf, 0x4b, 0x01, // movsx rcx, word [rbx+1]
                0x48, 0x63, 0x53, 0x04, // movsxd rdx, dword [rbx+4]
            ],
            0x1000,
            context,
            &data,
            0x4000,
        );
        assert_eq!(run.context.register(Gpr::Rax), 0xffff_ffff_ffff_ff88);
        assert_eq!(run.context.register(Gpr::Rcx), 0x6677);
        assert_eq!(run.context.register(Gpr::Rdx), 0x1122_3344);
        assert_eq!(run.context.register(Gpr::Rsi), 0x0807_0605_0403_0201);
    }

    #[test]
    fn negative_rip_relative_displacements_are_sign_extended() {
        let run = execute_with_data(
            &[0x48, 0x8b, 0x05, 0x00, 0xf0, 0xff, 0xff], // mov rax, [rip-0x1000]
            0x5000,
            GuestContext::new(),
            &0xfeed_face_dead_beef_u64.to_le_bytes(),
            0x4007,
        );
        assert_eq!(run.context.register(Gpr::Rax), 0xfeed_face_dead_beef);
    }

    #[test]
    fn large_negative_displacements_are_sign_extended() {
        let mut context = GuestContext::new();
        context.registers[Gpr::Rbx.index() as usize] = 0x5000;
        let run = execute_with_data(
            &[0x48, 0x8b, 0x83, 0x00, 0xf0, 0xff, 0xff], // mov rax, [rbx-0x1000]
            0x1000,
            context,
            &0x1122_3344_5566_7788_u64.to_le_bytes(),
            0x4000,
        );
        assert_eq!(run.context.register(Gpr::Rax), 0x1122_3344_5566_7788);
    }

    #[test]
    fn sib_and_rip_relative_addressing() {
        let mut context = GuestContext::new();
        context.registers[Gpr::Rbx.index() as usize] = 0x4000;
        context.registers[Gpr::Rcx.index() as usize] = 2;
        let value = 0x1122_3344_5566_7788_u64;
        let run = execute_with_data(
            &[0x48, 0x8b, 0x44, 0x8b, 0x10], // mov rax, [rbx+rcx*4+0x10]
            0x1000,
            context,
            &value.to_le_bytes(),
            0x4018,
        );
        assert_eq!(run.context.register(Gpr::Rax), value);

        let run = execute_with_data(
            &[0x48, 0x8b, 0x05, 0x00, 0x00, 0x00, 0x00], // mov rax, [rip+0]
            0x5000,
            GuestContext::new(),
            &value.to_le_bytes(),
            0x5007,
        );
        assert_eq!(run.context.register(Gpr::Rax), value);
    }

    #[test]
    fn executes_ret_and_ret_imm() {
        let mut context = GuestContext::new();
        context.registers[RSP_INDEX] = 0x4000;
        let run = execute_with_data(&[0xc3], 0x1000, context, &0x3000_u64.to_le_bytes(), 0x4000);
        assert_eq!(run.context.exit(), Some(BlockExitKind::Return));
        assert_eq!(run.context.exit_target, 0x3000);
        assert_eq!(run.context.register(Gpr::Rsp), 0x4008);

        let mut context = GuestContext::new();
        context.registers[RSP_INDEX] = 0x4000;
        let run = execute_with_data(
            &[0xc2, 0x08, 0x00],
            0x1000,
            context,
            &0x3000_u64.to_le_bytes(),
            0x4000,
        );
        assert_eq!(run.context.exit_target, 0x3000);
        assert_eq!(run.context.register(Gpr::Rsp), 0x4010);
    }

    #[test]
    fn immediate_forms_sign_extend_and_mask_correctly() {
        let run = execute(
            &[
                0x48, 0xc7, 0xc0, 0xff, 0xff, 0xff, 0xff, // mov rax, -1 (sign-extended imm32)
                0x48, 0x83, 0xc0, 0x01, // add rax, 1
            ],
            0x1000,
            GuestContext::new(),
        );
        assert_eq!(run.context.register(Gpr::Rax), 0);
        assert_eq!(
            arithmetic(run.context.flags),
            (1 << 0) | (1 << 2) | (1 << 4) | (1 << 6)
        );

        let run = execute(
            &[
                0xb8, 0x00, 0x00, 0x00, 0x00, // mov eax, 0
                0x83, 0xc0, 0xff, // add eax, -1
            ],
            0x1000,
            GuestContext::new(),
        );
        assert_eq!(run.context.register(Gpr::Rax), 0xffff_ffff);
        assert_eq!(run.context.flags & (1 << 11), 0);

        let run = execute(
            &[
                0xb8, 0xff, 0xff, 0xff, 0x7f, // mov eax, 0x7fffffff
                0x83, 0xc0, 0x01, // add eax, 1
            ],
            0x1000,
            GuestContext::new(),
        );
        assert_eq!(run.context.flags & (1 << 11), 1 << 11);

        let run = execute(
            &[
                0x48, 0xb8, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, 0xb4,
                0xaa, // mov ah, 0xaa
                0x80, 0xc4, 0x01, // add ah, 1
            ],
            0x1000,
            GuestContext::new(),
        );
        assert_eq!(run.context.register(Gpr::Rax), 0x1122_3344_5566_ab88);
        assert_eq!(arithmetic(run.context.flags), 1 << 7);
    }

    #[test]
    fn memory_destinations_update_memory_and_flags() {
        let mut context = GuestContext::new();
        context.registers[Gpr::Rbx.index() as usize] = 0x4000;
        let data = [5_u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let run = execute_with_data(
            &[
                0x48, 0x83, 0x03, 0x03, // add qword [rbx], 3
                0xff, 0x43, 0x08, // inc dword [rbx+8]
                0x48, 0x85, 0x03, // test qword [rbx], rax
            ],
            0x1000,
            context,
            &data,
            0x4000,
        );
        assert_eq!(
            u64::from_le_bytes(run.arena.read(0x4000, 8).unwrap().try_into().unwrap()),
            8
        );
        assert_eq!(
            u32::from_le_bytes(run.arena.read(0x4008, 4).unwrap().try_into().unwrap()),
            1
        );
    }

    #[test]
    fn stores_immediates_and_executes_setcc_to_memory() {
        let mut context = GuestContext::new();
        context.registers[Gpr::Rbx.index() as usize] = 0x4000;
        context.registers[Gpr::Rax.index() as usize] = 0x1122_3344_5566_7788;
        let data = [0xaa_u8; 16];
        let run = execute_with_data(
            &[
                0x48, 0xc7, 0x03, 0xff, 0xff, 0xff, 0xff, // mov qword [rbx], -1
                0x39, 0xd8, // cmp eax, ebx
                0x0f, 0x94, 0x43, 0x08, // sete byte [rbx+8]
            ],
            0x1000,
            context,
            &data,
            0x4000,
        );
        assert_eq!(
            u64::from_le_bytes(run.arena.read(0x4000, 8).unwrap().try_into().unwrap()),
            u64::MAX
        );
        assert_eq!(run.arena.read(0x4008, 1).unwrap()[0], 0);
    }

    #[test]
    fn executes_16_bit_push_and_pop() {
        let mut context = GuestContext::new();
        context.registers[Gpr::Rax.index() as usize] = 0x1122_3344_5566_7788;
        context.registers[Gpr::Rbx.index() as usize] = 0xaaaa_aaaa_aaaa_aaaa;
        context.registers[RSP_INDEX] = 0x6000;
        let run = execute(&[0x66, 0x50, 0x66, 0x5b], 0x1000, context);
        assert_eq!(run.context.register(Gpr::Rbx), 0xaaaa_aaaa_aaaa_7788);
        assert_eq!(run.context.register(Gpr::Rsp), 0x6000);
    }

    #[test]
    fn executes_16_bit_push_immediate_memory_and_pop_memory() {
        let mut context = GuestContext::new();
        context.registers[Gpr::Rax.index() as usize] = 0xaaaa_bbbb_cccc_dddd;
        context.registers[RSP_INDEX] = 0x6000;
        let run = execute(&[0x66, 0x6a, 0x80, 0x66, 0x58], 0x1000, context);
        assert_eq!(run.context.register(Gpr::Rax), 0xaaaa_bbbb_cccc_ff80);
        assert_eq!(run.context.register(Gpr::Rsp), 0x6000);

        let mut context = GuestContext::new();
        context.registers[Gpr::Rax.index() as usize] = 0xaaaa_bbbb_cccc_dddd;
        context.registers[Gpr::Rbx.index() as usize] = 0x4000;
        context.registers[RSP_INDEX] = 0x6000;
        let run = execute_with_data(
            &[0x66, 0xff, 0x33, 0x66, 0x58], // push word [rbx]; pop ax
            0x1000,
            context,
            &[0x34, 0x12],
            0x4000,
        );
        assert_eq!(run.context.register(Gpr::Rax), 0xaaaa_bbbb_cccc_1234);

        let mut context = GuestContext::new();
        context.registers[Gpr::Rbx.index() as usize] = 0x4000;
        context.registers[RSP_INDEX] = 0x6000;
        let run = execute_with_data(
            &[0x66, 0x8f, 0x03], // pop word [rbx]
            0x1000,
            context,
            &[0x78, 0x56],
            0x6000,
        );
        assert_eq!(run.arena.read(0x4000, 2).unwrap(), &[0x78, 0x56]);
        assert_eq!(run.context.register(Gpr::Rsp), 0x6002);
    }

    #[test]
    fn executes_16_bit_ret_and_rejects_16_bit_call() {
        let mut context = GuestContext::new();
        context.registers[RSP_INDEX] = 0x4000;
        let run = execute_with_data(
            &[0x66, 0xc3],
            0x1000,
            context,
            &0x3000_u64.to_le_bytes(),
            0x4000,
        );
        assert_eq!(run.context.exit(), Some(BlockExitKind::Return));
        assert_eq!(run.context.exit_target, 0x3000);
        assert_eq!(run.context.register(Gpr::Rsp), 0x4002);

        let mut context = GuestContext::new();
        context.registers[RSP_INDEX] = 0x4000;
        let run = execute_with_data(
            &[0x66, 0xc2, 0x08, 0x00], // ret 8, 16-bit stack width
            0x1000,
            context,
            &0x3000_u64.to_le_bytes(),
            0x4000,
        );
        assert_eq!(run.context.exit_target, 0x3000);
        assert_eq!(run.context.register(Gpr::Rsp), 0x400a);

        assert!(translate_block(&[0x66, 0xe8, 0, 0, 0, 0], 0x1000).is_err());
    }

    #[test]
    fn executes_a_pop_into_memory_addressed_by_rsp() {
        let mut context = GuestContext::new();
        context.registers[RSP_INDEX] = 0x4000;
        let data = 0x1122_3344_5566_7788_u64.to_le_bytes();
        let run = execute_with_data(
            &[0x8f, 0x04, 0x24], // pop qword [rsp]
            0x1000,
            context,
            &data,
            0x4000,
        );
        assert_eq!(run.context.register(Gpr::Rsp), 0x4008);
        assert_eq!(
            u64::from_le_bytes(run.arena.read(0x4008, 8).unwrap().try_into().unwrap()),
            0x1122_3344_5566_7788
        );
    }

    #[test]
    fn preserves_non_arithmetic_flag_bits() {
        let mut context = GuestContext::new();
        context.flags = (1 << 1) | (1 << 9) | (1 << 10); // reserved, IF, DF
        let run = execute(
            &[0xb8, 0x01, 0x00, 0x00, 0x00, 0x83, 0xc0, 0x01],
            0x1000,
            context,
        );
        assert_eq!(run.context.flags & (1 << 1), 1 << 1);
        assert_eq!(run.context.flags & (1 << 9), 1 << 9);
        assert_eq!(run.context.flags & (1 << 10), 1 << 10);
    }

    #[test]
    fn sign_extends_negative_words_and_dwords() {
        let mut context = GuestContext::new();
        context.registers[Gpr::Rbx.index() as usize] = 0x4000;
        let data = [0x00, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80];
        let run = execute_with_data(
            &[
                0x48, 0x0f, 0xbf, 0x03, // movsx rax, word [rbx]
                0x48, 0x89, 0x43, 0x08, // mov [rbx+8], rax
            ],
            0x1000,
            context,
            &data,
            0x4000,
        );
        assert_eq!(run.context.register(Gpr::Rax), 0xffff_ffff_ffff_8000);

        let mut context = GuestContext::new();
        context.registers[Gpr::Rbx.index() as usize] = 0x4000;
        let run = execute_with_data(
            &[0x48, 0x63, 0x5b, 0x04], // movsxd rbx, dword [rbx+4]
            0x1000,
            context,
            &data,
            0x4000,
        );
        assert_eq!(run.context.register(Gpr::Rbx), 0xffff_ffff_8000_0000);
    }

    #[test]
    fn cmov_can_read_memory() {
        let mut context = GuestContext::new();
        context.registers[Gpr::Rbx.index() as usize] = 0x4000;
        context.registers[Gpr::Rax.index() as usize] = 1;
        let run = execute_with_data(
            &[
                0x83, 0xf8, 0x00, // cmp eax, 0
                0x48, 0x0f, 0x45, 0x03, // cmovne rax, [rbx]
            ],
            0x1000,
            context,
            &0x1122_3344_5566_7788_u64.to_le_bytes(),
            0x4000,
        );
        assert_eq!(run.context.register(Gpr::Rax), 0x1122_3344_5566_7788);
    }

    #[test]
    fn push_immediates_sign_extend_to_the_stack_width() {
        let run = execute(
            &[0x6a, 0xff, 0x58], // push -1; pop rax
            0x1000,
            GuestContext::new(),
        );
        assert_eq!(run.context.register(Gpr::Rax), u64::MAX);

        let run = execute(
            &[
                0x68, 0x00, 0x00, 0x00, 0x80, // push 0x80000000
                0x58,
            ],
            0x1000,
            GuestContext::new(),
        );
        assert_eq!(run.context.register(Gpr::Rax), 0xffff_ffff_8000_0000);
    }

    #[test]
    fn lea_32_bit_zero_extends_the_address() {
        let mut context = GuestContext::new();
        context.registers[Gpr::Rbx.index() as usize] = 0x1_0000_0000;
        for level in [OptimizationLevel::None, OptimizationLevel::Basic] {
            let run = execute_with_data_at_level(
                &[0x8d, 0x43, 0x10], // lea eax, [rbx+0x10]
                0x1000,
                context,
                &[],
                0,
                level,
            );
            assert_eq!(run.context.register(Gpr::Rax), 0x10, "level {level:?}");
        }

        for level in [OptimizationLevel::None, OptimizationLevel::Basic] {
            let run = execute_with_data_at_level(
                &[0x8d, 0x05, 0x00, 0x00, 0x00, 0x00], // lea eax, [rip+0]
                0x1_0000_1000,
                GuestContext::new(),
                &[],
                0,
                level,
            );
            assert_eq!(
                run.context.register(Gpr::Rax),
                0x1006,
                "RIP-relative level {level:?}"
            );
        }
    }

    #[test]
    fn executes_direct_jump() {
        let run = execute(&[0xe9, 0xfb, 0x0f, 0x00, 0x00], 0x1000, GuestContext::new());
        assert_eq!(run.context.exit(), Some(BlockExitKind::Jump));
        assert_eq!(run.context.exit_target, 0x2000);
        assert_eq!(run.translated.end, BlockEnd::Jump { target: 0x2000 });
    }

    #[test]
    fn rejects_unsupported_forms_explicitly() {
        let error = translate_block(&[0x48, 0x11, 0xd8], 0x1000).expect_err("adc");
        assert!(matches!(error, BlockTranslationError::Translation(_)));

        let error = translate_block(&[0xf0, 0x48, 0x01, 0x03], 0x1000).expect_err("lock");
        assert!(matches!(
            error,
            BlockTranslationError::Translation(TranslationError {
                kind: TranslationErrorKind::LockedMemory,
                ..
            })
        ));

        let error = translate_block(&[0x64, 0x48, 0x8b, 0x03], 0x1000).expect_err("fs");
        assert!(matches!(
            error,
            BlockTranslationError::Translation(TranslationError {
                kind: TranslationErrorKind::UnsupportedAddressing { .. },
                ..
            })
        ));

        let error = translate_block(&[0xf3, 0x0f, 0x10, 0xc1], 0x1000).expect_err("simd");
        assert!(matches!(
            error,
            BlockTranslationError::Translation(TranslationError {
                kind: TranslationErrorKind::UnsupportedOperation(_),
                ..
            })
        ));

        let error = translate_block(&[0x67, 0x48, 0x8b, 0x03], 0x1000).expect_err("address32");
        assert!(matches!(
            error,
            BlockTranslationError::Translation(TranslationError {
                kind: TranslationErrorKind::UnsupportedAddressing { .. },
                ..
            }) | BlockTranslationError::Decode(_)
        ));

        let error = translate_block(&[0x48, 0xd1, 0xe0], 0x1000).expect_err("shl");
        assert!(matches!(
            error,
            BlockTranslationError::Translation(TranslationError {
                kind: TranslationErrorKind::UnsupportedOperation(_),
                ..
            })
        ));

        let error = translate_block(&[0x48, 0x8b], 0x1000).expect_err("truncated");
        assert!(matches!(error, BlockTranslationError::Decode(_)));
    }
}

fn translation_corpus(count: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(count * 7);
    for index in 0..count {
        let value = (42_u32).wrapping_add(index as u32);
        bytes.extend_from_slice(&[0x48, 0xc7, 0xc0]);
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes
}

fn mixed_translation_corpus(cycles: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(cycles * 22);
    for _ in 0..cycles {
        bytes.extend_from_slice(&[0x48, 0x89, 0xd8]); // mov rax, rbx
        bytes.extend_from_slice(&[0x48, 0x01, 0xd8]); // add rax, rbx
        bytes.extend_from_slice(&[0x48, 0x85, 0xc0]); // test rax, rax
        bytes.extend_from_slice(&[0x48, 0xff, 0xc0]); // inc rax
        bytes.extend_from_slice(&[0x48, 0x83, 0xe8, 0x01]); // sub rax, 1
    }
    bytes
}

#[test]
#[ignore]
fn benchmark_translation_throughput() {
    use std::time::Instant;

    let count = 256;
    let iterations = 2_000;
    let bytes = translation_corpus(count);
    for level in [OptimizationLevel::None, OptimizationLevel::Basic] {
        let start = Instant::now();
        let mut translated_words = 0;
        for _ in 0..iterations {
            let block = translate_block_with_options(&bytes, 0x1000, OptimizationOptions { level })
                .expect("translate corpus");
            translated_words += block.instruction_words();
        }
        let elapsed = start.elapsed();
        let instructions = (count * iterations) as f64;
        let ns_per_instruction = elapsed.as_nanos() as f64 / instructions;
        let per_second = instructions / elapsed.as_secs_f64();
        println!(
            "translation {level:?}: {ns_per_instruction:.1} ns/guest-instruction, {per_second:.0} instructions/s, {} generated words",
            translated_words / iterations
        );
    }
}

#[test]
#[ignore]
fn benchmark_mixed_translation_throughput() {
    use std::time::Instant;

    let cycles = 256;
    let instructions_per_cycle = 5;
    let iterations = 500;
    let bytes = mixed_translation_corpus(cycles);
    for level in [OptimizationLevel::None, OptimizationLevel::Basic] {
        let start = Instant::now();
        let mut translated_words = 0;
        for _ in 0..iterations {
            let block = translate_block_with_options(&bytes, 0x1000, OptimizationOptions { level })
                .expect("translate mixed corpus");
            translated_words += block.instruction_words();
        }
        let elapsed = start.elapsed();
        let instructions = (cycles * instructions_per_cycle * iterations) as f64;
        let ns_per_instruction = elapsed.as_nanos() as f64 / instructions;
        let per_second = instructions / elapsed.as_secs_f64();
        println!(
            "mixed translation {level:?}: {ns_per_instruction:.1} ns/guest-instruction, {per_second:.0} instructions/s, {} generated words",
            translated_words / iterations
        );
    }
}

#[test]
#[ignore]
fn benchmark_simd_translation_and_execution() {
    use arcane_mem::{GuestArena, Protection};
    use std::ffi::c_void;
    use std::hint::black_box;
    use std::time::Instant;

    extern "C" {
        fn sys_icache_invalidate(start: *mut c_void, len: usize);
    }

    let simd_bytes: Vec<u8> = [0x66, 0x0f, 0xef, 0xc1].repeat(64).into_iter().collect();
    let fp_bytes: Vec<u8> = [0x0f, 0x58, 0xc1].repeat(64).into_iter().collect();
    let scalar_bytes: Vec<u8> = [0x48, 0x01, 0xd8].repeat(64).into_iter().collect();
    for (name, bytes, guest_ops) in [
        ("simd-pxor", simd_bytes.as_slice(), 64_usize),
        ("simd-addps", fp_bytes.as_slice(), 64_usize),
        ("scalar-add", scalar_bytes.as_slice(), 64_usize),
    ] {
        for level in [OptimizationLevel::None, OptimizationLevel::Basic] {
            let translated =
                translate_block_with_options(bytes, 0x1000, OptimizationOptions { level })
                    .expect("translate benchmark block");
            let mut arena = GuestArena::reserve(0x10000).expect("reserve arena");
            let page = arena.page_size();
            arena
                .commit(0, arena.len(), true)
                .expect("commit arena writable");
            arena
                .write(0, translated.code_len_bytes())
                .expect("write code")
                .copy_from_slice(&translated.to_bytes());
            arena
                .commit_protected(0, page, Protection::ReadExecute)
                .expect("commit executable code page");
            let mut context = GuestContext::new();
            context.memory_base = arena.base() as u64;
            context.registers[Gpr::Rsp.index() as usize] = (page * 2 - 0x40) as u64;
            let function: unsafe extern "C" fn(*mut GuestContext) =
                unsafe { std::mem::transmute(arena.base()) };
            unsafe { sys_icache_invalidate(arena.base().cast(), translated.code_len_bytes()) };
            for _ in 0..1_000 {
                unsafe { black_box(function)(&mut context) };
            }
            let iterations = 1_000_000_u64;
            let start = Instant::now();
            for _ in 0..iterations {
                unsafe { black_box(function)(&mut context) };
            }
            let elapsed = start.elapsed();
            let ns_per_call = elapsed.as_nanos() as f64 / iterations as f64;
            let ops_per_second = (iterations as f64 * guest_ops as f64) / elapsed.as_secs_f64();
            println!(
                "{name} {level:?}: {} words ({} bytes), {ns_per_call:.2} ns/call, {:.3} ns/guest-op, {ops_per_second:.0} guest-ops/s",
                translated.instruction_words(),
                translated.code_len_bytes(),
                ns_per_call / guest_ops as f64
            );
        }
    }

    let iterations = 200;
    for level in [OptimizationLevel::None, OptimizationLevel::Basic] {
        let start = Instant::now();
        let mut words = 0_usize;
        for _ in 0..iterations {
            let translated =
                translate_block_with_options(&simd_bytes, 0x1000, OptimizationOptions { level })
                    .expect("translate SIMD corpus");
            words += translated.instruction_words();
        }
        let elapsed = start.elapsed();
        println!(
            "simd translation {level:?}: {:.1} ns/guest-op, {} words/block",
            elapsed.as_nanos() as f64 / (iterations as f64 * 64.0),
            words / iterations as usize
        );
    }
}

#[test]
#[ignore]
fn measure_generated_code_size() {
    for level in [OptimizationLevel::None, OptimizationLevel::Basic] {
        let one = translate_block_with_options(
            &translation_corpus(1),
            0x1000,
            OptimizationOptions { level },
        )
        .expect("one");
        let many = translate_block_with_options(
            &translation_corpus(64),
            0x1000,
            OptimizationOptions { level },
        )
        .expect("many");
        let marginal_words = (many.instruction_words() - one.instruction_words()) / 63;
        let mut repeated_bytes = Vec::new();
        for _ in 0..64 {
            repeated_bytes.extend_from_slice(&[0x48, 0xc7, 0xc0, 0x2a, 0x00, 0x00, 0x00]);
        }
        let repeated =
            translate_block_with_options(&repeated_bytes, 0x1000, OptimizationOptions { level })
                .expect("repeated");
        println!(
            "code size {level:?}: one mov = {} words ({} bytes); 64 distinct movs = {} words ({} bytes); 64 repeated movs = {} words ({} bytes); marginal {} words ({} bytes) per guest mov",
            one.instruction_words(),
            one.code_len_bytes(),
            many.instruction_words(),
            many.code_len_bytes(),
            repeated.instruction_words(),
            repeated.code_len_bytes(),
            marginal_words,
            marginal_words * 4
        );
    }
}

#[test]
#[ignore]
fn measure_per_operation_code_size() {
    let base_none = translate_block_with_options(
        &[0x90],
        0x1000,
        OptimizationOptions {
            level: OptimizationLevel::None,
        },
    )
    .expect("baseline legacy")
    .instruction_words();
    let base_basic = translate_block_with_options(
        &[0x90],
        0x1000,
        OptimizationOptions {
            level: OptimizationLevel::Basic,
        },
    )
    .expect("baseline optimised")
    .instruction_words();
    let cases: &[(&str, &[u8])] = &[
        ("mov r64,r64", &[0x48, 0x89, 0xd8]),
        ("mov r64,imm32", &[0x48, 0xc7, 0xc0, 0x2a, 0x00, 0x00, 0x00]),
        ("add r64,r64", &[0x48, 0x01, 0xd8]),
        ("add r64,imm8", &[0x48, 0x83, 0xc0, 0x03]),
        ("sub r64,r64", &[0x48, 0x29, 0xd8]),
        ("and r64,r64", &[0x48, 0x21, 0xd8]),
        ("or r64,r64", &[0x48, 0x09, 0xd8]),
        ("xor r64,r64", &[0x48, 0x31, 0xd8]),
        ("cmp r64,r64", &[0x48, 0x39, 0xd8]),
        ("test r64,r64", &[0x48, 0x85, 0xd8]),
        ("inc r64", &[0x48, 0xff, 0xc0]),
        ("neg r64", &[0x48, 0xf7, 0xd8]),
        ("not r64", &[0x48, 0xf7, 0xd0]),
        ("movzx r32,r8", &[0x0f, 0xb6, 0xc3]),
        ("movsx r64,r8", &[0x48, 0x0f, 0xbe, 0xc3]),
        ("lea r64,[rbx+16]", &[0x48, 0x8d, 0x43, 0x10]),
        ("push r64", &[0x50]),
        ("pop r64", &[0x58]),
        ("cmovne r64,r64", &[0x48, 0x0f, 0x45, 0xc3]),
        ("setne r8", &[0x0f, 0x95, 0xc0]),
        ("jne rel8", &[0x75, 0x00]),
        ("jmp rel8", &[0xeb, 0x00]),
        ("call rel32", &[0xe8, 0x00, 0x00, 0x00, 0x00]),
        ("ret", &[0xc3]),
        ("mov r64,[rbx]", &[0x48, 0x8b, 0x03]),
        ("mov [rbx],r64", &[0x48, 0x89, 0x03]),
        ("add [rbx],r64", &[0x48, 0x01, 0x03]),
    ];
    for (name, bytes) in cases {
        let legacy = translate_block_with_options(
            bytes,
            0x1000,
            OptimizationOptions {
                level: OptimizationLevel::None,
            },
        )
        .expect(name);
        let optimised = translate_block_with_options(
            bytes,
            0x1000,
            OptimizationOptions {
                level: OptimizationLevel::Basic,
            },
        )
        .expect(name);
        let _ = (base_none, base_basic);
        println!(
            "{name}: legacy {} words ({} bytes), optimised {} words ({} bytes)",
            legacy.instruction_words(),
            legacy.code_len_bytes(),
            optimised.instruction_words(),
            optimised.code_len_bytes()
        );
    }
}

#[cfg(target_arch = "aarch64")]
mod simd_execution {
    use super::execution::{execute, execute_with_data, execute_with_data_at_level};
    use super::*;
    use crate::arm64::{
        encode::{str_x, SP},
        vector_encode as vector,
    };

    #[test]
    fn legacy_pxor_preserves_upper_ymm() {
        let mut context = GuestContext::new();
        context.xmm[0] = 0x1122_3344_5566_7788_99aa_bbcc_ddee_ff00;
        context.xmm[1] = 0x00ff_00ff_00ff_00ff_00ff_00ff_00ff_00ff;
        context.ymm_high[0] = 0xaaaa_bbbb_cccc_dddd_eeee_ffff_0000_1111;
        let run = execute(&[0x66, 0x0f, 0xef, 0xc1, 0xc3], 0x1000, context);
        assert_eq!(
            run.context.xmm[0],
            0x11dd_33bb_5599_7777_9955_bb33_dd11_ffff
        );
        assert_eq!(
            run.context.ymm_high[0],
            0xaaaa_bbbb_cccc_dddd_eeee_ffff_0000_1111
        );
    }

    #[test]
    fn vex128_addps_clears_upper_ymm() {
        let mut context = GuestContext::new();
        context.xmm[1] = u128::from_le_bytes(
            [1.0_f32; 4]
                .map(f32::to_le_bytes)
                .concat()
                .try_into()
                .expect("first source"),
        );
        context.xmm[2] = u128::from_le_bytes(
            [2.0_f32; 4]
                .map(f32::to_le_bytes)
                .concat()
                .try_into()
                .expect("second source"),
        );
        context.ymm_high[0] = 0xffff_ffff_ffff_ffff_ffff_ffff_ffff_ffff;
        let run = execute(&[0xc5, 0xf0, 0x58, 0xc2, 0xc3], 0x1000, context);
        assert_eq!(run.context.ymm_high[0], 0);
        assert_eq!(
            run.context.xmm[0],
            u128::from_le_bytes(
                [3.0_f32; 4]
                    .map(f32::to_le_bytes)
                    .concat()
                    .try_into()
                    .expect("result")
            )
        );
    }

    #[test]
    fn legacy_pshufb_zeroes_high_bit_indices() {
        let mut context = GuestContext::new();
        context.xmm[0] =
            u128::from_le_bytes([0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]);
        context.xmm[1] =
            u128::from_le_bytes([15, 14, 13, 12, 11, 10, 9, 8, 0x80, 0, 0, 0, 0, 0, 0, 0]);
        let run = execute(&[0x66, 0x0f, 0x38, 0x00, 0xc1, 0xc3], 0x1000, context);
        let result = run.context.xmm[0].to_le_bytes();
        assert_eq!(&result[..8], &[15, 14, 13, 12, 11, 10, 9, 8]);
        assert!(result[8..].iter().all(|byte| *byte == 0));
    }

    #[test]
    fn legacy_paddd_and_pmovmskb() {
        let mut context = GuestContext::new();
        context.xmm[0] =
            u128::from_le_bytes([0xff, 0xff, 0xff, 0xff, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        context.xmm[1] = u128::from_le_bytes([1, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let run = execute(&[0x66, 0x0f, 0xfe, 0xc1, 0xc3], 0x1000, context);
        assert_eq!(
            run.context.xmm[0].to_le_bytes()[..8],
            [0, 0, 0, 0, 3, 0, 0, 0]
        );

        let mut context = GuestContext::new();
        context.xmm[0] =
            u128::from_le_bytes([0x80, 0xff, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let run = execute(&[0x66, 0x0f, 0xd7, 0xc0, 0xc3], 0x1000, context);
        assert_eq!(
            run.context.registers[Gpr::Rax.index() as usize] & 0xffff,
            0b11
        );
    }

    #[test]
    fn legacy_addps_and_memory_load() {
        let mut context = GuestContext::new();
        context.xmm[0] = u128::from_le_bytes(
            [1.0_f32; 4]
                .map(f32::to_le_bytes)
                .concat()
                .try_into()
                .expect("four floats"),
        );
        context.xmm[1] = u128::from_le_bytes(
            [2.0_f32; 4]
                .map(f32::to_le_bytes)
                .concat()
                .try_into()
                .expect("four floats"),
        );
        let run = execute(&[0x0f, 0x58, 0xc1, 0xc3], 0x1000, context);
        for index in 0..4 {
            let bytes: [u8; 4] = run.context.xmm[0].to_le_bytes()[index * 4..index * 4 + 4]
                .try_into()
                .expect("lane");
            assert_eq!(f32::from_le_bytes(bytes), 3.0);
        }

        let data = [4.0_f32; 4].map(f32::to_le_bytes).concat();
        let mut context = GuestContext::new();
        context.registers[Gpr::Rax.index() as usize] = 0x4000;
        context.ymm_high[0] = 0x1234_5678_9abc_def0_1234_5678_9abc_def0;
        let run = execute_with_data(&[0x0f, 0x10, 0x00, 0xc3], 0x1000, context, &data, 0x4000);
        assert_eq!(
            run.context.xmm[0],
            u128::from_le_bytes(data.try_into().expect("four floats"))
        );
        assert_eq!(
            run.context.ymm_high[0],
            0x1234_5678_9abc_def0_1234_5678_9abc_def0
        );
    }

    #[test]
    fn vzeroupper_zeroes_all_high_ymm_halves() {
        let mut context = GuestContext::new();
        context.xmm[0] = 0x1234_5678_9abc_def0_1234_5678_9abc_def0;
        context
            .ymm_high
            .fill(0xffff_ffff_ffff_ffff_ffff_ffff_ffff_ffff);
        let run = execute(&[0xc5, 0xf8, 0x77, 0xc3], 0x1000, context);
        assert_eq!(
            run.context.xmm[0],
            0x1234_5678_9abc_def0_1234_5678_9abc_def0
        );
        assert!(run.context.ymm_high.iter().all(|value| *value == 0));
    }

    #[test]
    fn vex256_addps_updates_both_lanes() {
        let low_a = [1.0_f32, 2.0, 3.0, 4.0].map(f32::to_le_bytes).concat();
        let low_b = [10.0_f32, 20.0, 30.0, 40.0].map(f32::to_le_bytes).concat();
        let high_a = [5.0_f32, 6.0, 7.0, 8.0].map(f32::to_le_bytes).concat();
        let high_b = [50.0_f32, 60.0, 70.0, 80.0].map(f32::to_le_bytes).concat();
        let mut context = GuestContext::new();
        context.xmm[1] = u128::from_le_bytes(low_a.try_into().expect("low a"));
        context.xmm[2] = u128::from_le_bytes(low_b.try_into().expect("low b"));
        context.ymm_high[1] = u128::from_le_bytes(high_a.try_into().expect("high a"));
        context.ymm_high[2] = u128::from_le_bytes(high_b.try_into().expect("high b"));
        let run = execute(&[0xc5, 0xf4, 0x58, 0xc2, 0xc3], 0x1000, context);
        let expected_low = [11.0_f32, 22.0, 33.0, 44.0].map(f32::to_le_bytes).concat();
        let expected_high = [55.0_f32, 66.0, 77.0, 88.0].map(f32::to_le_bytes).concat();
        assert_eq!(
            run.context.xmm[0],
            u128::from_le_bytes(expected_low.try_into().expect("low result"))
        );
        assert_eq!(
            run.context.ymm_high[0],
            u128::from_le_bytes(expected_high.try_into().expect("high result"))
        );
    }

    #[test]
    fn vector_prologue_saves_and_restores_callee_vector_registers() {
        let translated = translate_block(&[0x66, 0x0f, 0xef, 0xc1], 0x1000).expect("translate");
        for guest in 0_u8..8 {
            let offset = 96 + u16::from(guest) * 16;
            assert!(translated
                .code
                .contains(&vector::str_q(guest + 8, SP, offset)));
            assert!(translated
                .code
                .contains(&vector::ldr_q(guest + 8, SP, offset)));
        }
    }

    #[test]
    fn optimized_pmovmskb_saves_the_x20_accumulator() {
        let translated = translate_block_with_options(
            &[0x66, 0x0f, 0xd7, 0xc0],
            0x1000,
            OptimizationOptions {
                level: OptimizationLevel::Basic,
            },
        )
        .expect("translate");
        assert!(translated.code.contains(&str_x(20, SP, 8)));
    }

    #[test]
    fn register_to_register_vector_moves_use_the_right_host_register() {
        let value = 0x0123_4567_89ab_cdef_fedc_ba98_7654_3210_u128;
        let high = 0xaaaa_bbbb_cccc_dddd_eeee_ffff_0000_1111_u128;
        let mut context = GuestContext::new();
        context.xmm[1] = value;
        context.ymm_high[0] = high;
        context.ymm_high[1] = high ^ 0xffff;
        let run = execute(&[0x0f, 0x10, 0xc1, 0xc3], 0x1000, context);
        assert_eq!(run.context.xmm[0], value);
        assert_eq!(run.context.ymm_high[0], high);
        let optimised = execute_with_data_at_level(
            &[0x0f, 0x10, 0xc1, 0xc3],
            0x1000,
            context,
            &[],
            0,
            OptimizationLevel::Basic,
        );
        assert_eq!(optimised.context.xmm[0], value);
        assert_eq!(optimised.context.ymm_high[0], high);

        let mut context = GuestContext::new();
        context.xmm[1] = value;
        context.ymm_high[0] = high;
        let run = execute(&[0xc5, 0xf8, 0x10, 0xc1, 0xc3], 0x1000, context);
        assert_eq!(run.context.xmm[0], value);
        assert_eq!(run.context.ymm_high[0], 0);

        let low = 0x1111_2222_3333_4444_5555_6666_7777_8888_u128;
        let high_ymm = 0x9999_aaaa_bbbb_cccc_dddd_eeee_ffff_0000_u128;
        let mut context = GuestContext::new();
        context.xmm[1] = low;
        context.ymm_high[1] = high_ymm;
        let run = execute(&[0xc5, 0xfc, 0x10, 0xc1, 0xc3], 0x1000, context);
        assert_eq!(run.context.xmm[0], low);
        assert_eq!(run.context.ymm_high[0], high_ymm);

        let mut context = GuestContext::new();
        context.xmm[0] = value;
        context.ymm_high[0] = high;
        let run = execute(&[0xc5, 0xf8, 0x10, 0xc0, 0xc3], 0x1000, context);
        assert_eq!(run.context.xmm[0], value);
        assert_eq!(run.context.ymm_high[0], 0);
    }

    #[test]
    fn legacy_addps_memory_source_and_movups_store() {
        let data = [2.0_f32; 4].map(f32::to_le_bytes).concat();
        let mut context = GuestContext::new();
        context.registers[Gpr::Rax.index() as usize] = 0x4000;
        context.xmm[0] = u128::from_le_bytes(
            [1.0_f32; 4]
                .map(f32::to_le_bytes)
                .concat()
                .try_into()
                .expect("first source"),
        );
        let run = execute_with_data(&[0x0f, 0x58, 0x00, 0xc3], 0x1000, context, &data, 0x4000);
        assert_eq!(
            run.context.xmm[0],
            u128::from_le_bytes(
                [3.0_f32; 4]
                    .map(f32::to_le_bytes)
                    .concat()
                    .try_into()
                    .expect("result")
            )
        );

        let stored = [9.0_f32; 4].map(f32::to_le_bytes).concat();
        let mut context = GuestContext::new();
        context.registers[Gpr::Rax.index() as usize] = 0x4000;
        context.xmm[0] = u128::from_le_bytes(stored.clone().try_into().expect("stored"));
        let run = execute_with_data(
            &[0x0f, 0x11, 0x00, 0xc3],
            0x1000,
            context,
            &[0_u8; 16],
            0x4000,
        );
        assert_eq!(run.arena.read(0x4000, 16).expect("stored bytes"), stored);
    }

    #[test]
    fn vex256_addps_memory_source_and_nan_rounding() {
        let data = [10.0_f32, 20.0, 30.0, 40.0, 50.0, 60.0, 70.0, 80.0]
            .map(f32::to_le_bytes)
            .concat();
        let mut context = GuestContext::new();
        context.registers[Gpr::Rax.index() as usize] = 0x4000;
        context.xmm[1] = u128::from_le_bytes(
            [1.0_f32, 2.0, 3.0, 4.0]
                .map(f32::to_le_bytes)
                .concat()
                .try_into()
                .expect("low source"),
        );
        context.ymm_high[1] = u128::from_le_bytes(
            [5.0_f32, 6.0, 7.0, 8.0]
                .map(f32::to_le_bytes)
                .concat()
                .try_into()
                .expect("high source"),
        );
        let run = execute_with_data(
            &[0xc5, 0xf4, 0x58, 0x00, 0xc3],
            0x1000,
            context,
            &data,
            0x4000,
        );
        assert_eq!(
            run.context.xmm[0],
            u128::from_le_bytes(
                [11.0_f32, 22.0, 33.0, 44.0]
                    .map(f32::to_le_bytes)
                    .concat()
                    .try_into()
                    .expect("low result")
            )
        );
        assert_eq!(
            run.context.ymm_high[0],
            u128::from_le_bytes(
                [55.0_f32, 66.0, 77.0, 88.0]
                    .map(f32::to_le_bytes)
                    .concat()
                    .try_into()
                    .expect("high result")
            )
        );
    }

    #[test]
    fn legacy_addps_preserves_nan_and_infinity() {
        let mut context = GuestContext::new();
        context.xmm[0] = u128::from_le_bytes(
            [f32::INFINITY, f32::NEG_INFINITY, f32::NAN, 1.0]
                .map(f32::to_le_bytes)
                .concat()
                .try_into()
                .expect("first source"),
        );
        context.xmm[1] = u128::from_le_bytes(
            [1.0_f32, -1.0, 0.0, 2.0]
                .map(f32::to_le_bytes)
                .concat()
                .try_into()
                .expect("second source"),
        );
        let run = execute(&[0x0f, 0x58, 0xc1, 0xc3], 0x1000, context);
        let lanes = run.context.xmm[0].to_le_bytes();
        let lane = |index: usize| {
            f32::from_le_bytes(lanes[index * 4..index * 4 + 4].try_into().expect("lane"))
        };
        assert_eq!(lane(0), f32::INFINITY);
        assert_eq!(lane(1), f32::NEG_INFINITY);
        assert!(lane(2).is_nan());
        assert_eq!(lane(3), 3.0);
    }

    #[test]
    fn optimized_and_unoptimized_addps_match() {
        let data = [4.0_f32; 4].map(f32::to_le_bytes).concat();
        let mut context = GuestContext::new();
        context.registers[Gpr::Rax.index() as usize] = 0x4000;
        let none = execute_with_data_at_level(
            &[0x0f, 0x58, 0x00, 0xc3],
            0x1000,
            context,
            &data,
            0x4000,
            OptimizationLevel::None,
        );
        let basic = execute_with_data_at_level(
            &[0x0f, 0x58, 0x00, 0xc3],
            0x1000,
            context,
            &data,
            0x4000,
            OptimizationLevel::Basic,
        );
        assert_eq!(none.context.xmm[0], basic.context.xmm[0]);
        assert_eq!(none.context.ymm_high[0], basic.context.ymm_high[0]);
    }

    #[test]
    fn randomized_supported_sequences_match_across_optimisation_levels() {
        let cases: [&[u8]; 9] = [
            &[0x66, 0x0f, 0xef, 0xc1],       // pxor xmm0, xmm1
            &[0x66, 0x0f, 0xfe, 0xc2],       // paddd xmm0, xmm2
            &[0x66, 0x0f, 0xfa, 0xc3],       // psubd xmm0, xmm3
            &[0x0f, 0x58, 0xc4],             // addps xmm0, xmm4
            &[0x66, 0x0f, 0x38, 0x00, 0xc5], // pshufb xmm0, xmm5
            &[0x66, 0x0f, 0x76, 0xc6],       // pcmpeqd xmm0, xmm6
            &[0x66, 0x0f, 0x66, 0xc7],       // pcmpgtd xmm0, xmm7
            &[0xc5, 0xf4, 0x58, 0xc2],       // vaddps ymm0, ymm1, ymm2
            &[0xc5, 0xf0, 0x58, 0xc2],       // vaddps xmm0, xmm1, xmm2
        ];
        let mut bytes = Vec::new();
        for index in 0..32_usize {
            bytes.extend_from_slice(cases[(index * 7 + 3) % cases.len()]);
        }
        let mut context = GuestContext::new();
        let mut random = 0x9e37_79b9_7f4a_7c15_u64;
        for index in 0..16 {
            random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
            context.xmm[index] = ((random as u128) << 64) | random as u128;
            random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
            context.ymm_high[index] = ((random as u128) << 64) | random as u128;
        }
        let legacy = execute(&bytes, 0x1000, context);
        let optimised =
            execute_with_data_at_level(&bytes, 0x1000, context, &[], 0, OptimizationLevel::Basic);
        assert_eq!(legacy.context.xmm, optimised.context.xmm);
        assert_eq!(legacy.context.ymm_high, optimised.context.ymm_high);
    }

    #[test]
    fn pcmpgtd_uses_signed_lane_order() {
        let mut context = GuestContext::new();
        context.xmm[0] = u128::from_le_bytes([
            0x00, 0x00, 0x00, 0x80, 0xff, 0xff, 0xff, 0x7f, 0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0,
        ]);
        context.xmm[1] = u128::from_le_bytes([0, 0, 0, 0, 0, 0, 0, 0x80, 0, 0, 0, 0, 1, 0, 0, 0]);
        let run = execute(&[0x66, 0x0f, 0x66, 0xc1, 0xc3], 0x1000, context);
        let lanes = run.context.xmm[0].to_le_bytes();
        assert_eq!(&lanes[0..4], &[0, 0, 0, 0]);
        assert_eq!(&lanes[4..8], &[0xff, 0xff, 0xff, 0xff]);
        assert_eq!(&lanes[8..12], &[0, 0, 0, 0]);
        assert_eq!(&lanes[12..16], &[0, 0, 0, 0]);
    }
}

#[test]
fn encodes_the_expected_guest_register_map() {
    let translated = block(&[0x48, 0x89, 0xd8]); // mov rax, rbx
    let words = &translated.code;
    let prologue = 1 + 1 + 12 + 16 + 2;
    assert!(words.len() > prologue + 2);
    // The caller's x27 is saved before the context pointer replaces it.
    assert_eq!(words[0], encode::sub_imm(encode::SP, encode::SP, 224, true));
    assert_eq!(words[1], encode::str_x(19, encode::SP, 0));
    assert_eq!(words[9], encode::str_x(27, encode::SP, 64));
    assert_eq!(words[13], encode::mov_reg(27, 0, true));
    assert!(words[prologue..]
        .iter()
        .any(|word| *word == encode::mov_reg(16, 3, true)));
    assert!(words[prologue..]
        .iter()
        .any(|word| *word == encode::mov_reg(0, 16, true)));
}
