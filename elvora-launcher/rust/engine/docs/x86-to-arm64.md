# x86-64 to ARM64 translator (Parts 3, 6 and 8)

Status: the scalar integer/control translator and the tested SSE/SSE2/AVX subset are implemented in
`arcane-cpu::arm64`. It consumes the Part 2 decoder IR and emits executable AAPCS64 code. It is a basic-block translator, not a JIT:
it does not allocate executable memory, run guest code, cache blocks, or dispatch the next block.
Part 4 adds those responsibilities in `arcane-cpu::jit`; Part 5 adds the optional persistent cache
in `arcane-cpu::jit::cache`; Part 6 adds the opt-in optimisation layer in
`arcane-cpu::arm64::optimize` and the optimised lowering path. Part 8 adds the tested SIMD subset,
the q8..q23 vector mapping and the lazy vector-register cache. See [jit.md](jit.md),
[jit-cache.md](jit-cache.md), the detailed [Part 6 report](part6-optimisation.md) and the
[Part 8 SIMD report](part8-simd.md).

The backend targets Apple silicon first. The generated tests run on the development M3 under
`cargo test`; the current launcher does not yet use a JIT entitlement, so in-app execution needs
the entitlement/fallback design described below.

## Pipeline

```text
x86-64 bytes
    -> arcane_cpu::x86::decode_one / Decoder        (Part 2)
    -> arcane_cpu::x86::Instruction (fixed-size IR)
    -> arcane_cpu::arm64::analyze_block             (Part 6 facts and peepholes)
    -> arcane_cpu::arm64::translate_with_options    (Part 3 + Part 6 lowering)
    -> TranslatedBlock { Vec<u32>, BlockEnd }
    -> executable page + sys_icache_invalidate      (tests; Part 4)
    -> optional verified .arcjit cache              (Part 5)
```

`translate_block(bytes, address)` decodes sequential instructions until the first control-flow
end and translates them with the original Part 3 shape. A caller that already has decoded
instructions can call `translate(&[Instruction])`. The optimised entry points are
`translate_with_options` and `translate_block_with_options`; `OptimizationLevel::None` is the
legacy reference, `OptimizationLevel::Basic` is the Part 6 path. `JitConfig::default()` selects
`Basic` for the existing JIT.

The backend is modular: `arm64::encode` is a checked instruction-word encoder, `arm64::context`
defines the ABI, `arm64::optimize` owns block facts and safe peepholes, and `arm64::translate` owns
lowering. The original decoded positions, instruction count and guest byte count are preserved even
when an instruction is skipped or folded.

## Guest register map

| x86-64 | ARM64 | Purpose |
|--------|-------|---------|
| `rax`..`r15` | `x0`..`x15` | Direct guest GPR mapping. |
| flags | `x25` | Packed x86 flags, not ARM64 NZCV. |
| guest memory base | `x26` | Host pointer for guest address zero. |
| context | `x27` | `*mut GuestContext`. |
| scratch | `x16`, `x17`, `x19`..`x24`, `x28`..`x30` | Per-instruction temporaries. |
| reserved | `x18` | Never used; reserved by the platform ABI. |
| guest XMM/YMM low half | `q8`..`q23` | `q8 + index`; separate register file from `x0`..`x15`. |
| guest YMM high half | `GuestContext.ymm_high[index]` | Loaded/stored only by 256-bit operations and `VZEROUPPER`. |
| vector scratch | `q24`..`q31` | Caller-saved; no spill. |

### Prologue and epilogue

The legacy path keeps the Part 3 fixed shape: reserve a 224-byte frame, save `x19`..`x30`, point
`x27` at the context, load all sixteen guest GPRs, flags and the memory base, then store all of
them back on exit. A block that uses vectors also saves `q8`..`q15` in bytes 96..224 once in the
prologue and restores them once in the epilogue, because AAPCS64 preserves the low 64 bits of
those registers.

The optimised path is built after its body so it can use block facts and the scratch registers that
were actually allocated:

- The first two words remain `sub sp, sp, #224` and `str x19, [sp]`; the executable-page validator
  depends on that envelope.
- `x19` is always saved, and `x27` is always saved before it becomes the context pointer.
- `x25` is saved/loaded only when the block reads or writes flags.
- `x26` is saved/loaded only when the block uses guest memory.
- Other used callee-saved scratch registers (`x20`..`x24`, `x28`, `x29`) are saved, and `x30` is
  saved only when a complex lowering allocates it as scratch. If it is not allocated, `x30`
  remains the caller's link register.
- Only guest GPRs read or written by the block are loaded; only written GPRs are stored.
- The final epilogue stores only the written GPRs and flags, then restores exactly the saved host
  registers and returns.

The frame size is 224 bytes. The first 96 bytes hold the callee-saved GPR slots; bytes 96..224 hold
the eight saved vector registers for a vector block. Byte/word writes use `BFI` and therefore mark
the old destination as read; a dword write clears the upper 32 bits and does not need the old value.

## Generated-code ABI

A block is an `extern "C"` function:

```c
void block(struct GuestContext *context);
```

`GuestContext` is `#[repr(C)]` and its layout is fixed:

| Offset | Field | Meaning |
|--------|-------|---------|
| 0 | `registers[0]` | `rax` |
| 8..120 | `registers[1..15]` | `rcx`..`r15` |
| 128 | `flags` | Packed x86 flags; low arithmetic bits are used. |
| 136 | `memory_base` | Host address corresponding to guest address zero. |
| 144 | `exit_kind` | 0 = next, 1 = jump, 2 = call, 3 = return. |
| 152 | `exit_target` | Guest address of the next block. |
| 160 | `xmm[0..16]` | Low 128 bits of each guest XMM/YMM register, 16-byte stride. |
| 416 | `ymm_high[0..16]` | High 128 bits of each guest YMM register, 16-byte stride. |
| 672 | `mxcsr` | Guest MXCSR value; preserved across vector blocks. |

`BlockExitKind` mirrors the numeric values. `TranslatedBlock::end` gives the static shape:
`Fallthrough`, `Jump`, `Conditional`, `Call`, or `Return`. A conditional block writes `Jump` or
`Next` at runtime; every other end writes one fixed kind.

Guest memory is accessed directly as `memory_base + effective_address`; the backend does not perform
bounds or guest-page checks. The JIT must supply a committed mapping and keep the interpreter as the
fallback.

## Part 6 optimisations

The detailed coverage, benchmark table and handoff are in
[part6-optimisation.md](part6-optimisation.md). In summary:

- Liveness-based guest-register, flag and memory-base loads/stores.
- Usage-driven callee-saved save/restore.
- Direct guest-register destination forms for qword/dword MOV, ALU, INC/DEC, NEG, NOT, MOVZX,
  MOVSX, LEA and CMOV.
- Direct immediate add/sub forms when flags are dead.
- Removal of the optimised block's always-taken branch placeholder.
- Direct packed-flag condition reads.
- Qword self-MOV removal; dword self-MOV retained for upper-bit clearing.
- Adjacent constant folding for a full-qword `MOV imm` followed by an immediate ALU operation when
  the second flags are dead.
- Dead register/immediate CMP/TEST removal; memory compares are retained because a load can fault.
- Adjacent idempotent duplicate removal (MOV, MOVZX, MOVSX, LEA, AND, OR), excluding
  high-byte operands, self-referential or RIP-relative LEA, and segment/lock-prefixed instructions.
- Self `AND`/`OR` removal when flags are dead.
- Optimised `LEA` and `CMOV` write directly to the destination guest register.

The optimised path never removes a memory load or store for scheduling or forwarding. The backend
does not model precise guest faults, so memory elimination is deliberately restricted. No M3-only
instruction is used; the same generic AArch64 sequence is valid on other Apple Silicon generations.

## Flags

x86 flags are kept as an explicit packed word. Mapping x86 flags directly onto ARM64 NZCV is wrong
for subtraction (x86 CF is a borrow, ARM64 C is a carry) and cannot represent PF or AF.

The backend computes and writes:

- `CF` (bit 0), `PF` (bit 2), `AF` (bit 4), `ZF` (bit 6), `SF` (bit 7), `OF` (bit 11).
- Reserved bit 1 is kept as 1.
- TF, IF and DF are preserved; arithmetic does not write bits 8..10.
- For byte operations, AF is architecturally undefined and is left at zero.
- `INC`/`DEC` preserve CF, as x86 requires; the other arithmetic flags are recomputed.
- `NOT`, `MOV`, `LEA`, `PUSH`, `POP`, `CALL` and `RET` do not change flags.

The formulas are explicit rather than relying on NZCV:

- Add CF: `result < lhs`; subtract CF: `lhs < rhs`.
- OF add: `((lhs ^ result) & (rhs ^ result) & sign) != 0`.
- OF subtract: `((lhs ^ rhs) & (lhs ^ result) & sign) != 0`.
- OF negate: `lhs == sign_bit` (the minimum signed value).
- AF: bit 4 of `lhs ^ rhs ^ result` (for width > 8).
- PF: even parity of the low byte.
- SF/ZF: sign bit and zero test at the operation width.

`write_flags` writes the low byte with one BFI and OF with one extracted BFI, preserving TF/IF/DF.
`INC`/`DEC` add a third BFI to restore the incoming CF. This is longer than a single NZCV copy,
but it gives one observable x86 flag model for all conditions.

Block-level liveness removes a flag write when a later full arithmetic write overwrites it before
any read. A block exit is always an observer, so the final writer is materialised. The optimised
path also removes a register/immediate CMP or TEST when its flags are dead and a later arithmetic
instruction overwrites them; it never removes a memory operand because the load can fault. A
`CMP`/`TEST` destination is an input and is marked as read; this was a correctness fix found by the
Part 6 differential tests.

## Memory addressing

Supported `MemoryOperand` forms:

- `base + index * scale + displacement`, with scale 1, 2, 4 or 8.
- Absolute displacement with no base or index.
- RIP-relative addressing; the decoder's absolute target is computed from the IR address and
  encoded as a constant.
- 64-bit address size only.
- Read and write widths 1, 2, 4 and 8 bytes; `MOVSX` uses signed loads.

Rejected forms are segment-based operands (FS/GS bases need guest segment state), 32-bit
address-size overrides, vector widths, and LOCK-prefixed memory operations. The backend does not
silently ignore a segment override or treat a locked operation as ordinary memory.

Scalar order is little-endian, matching x86 and ARM64. The backend relies on normal memory for
unaligned scalar accesses; it does not model device memory or precise faults.

## Supported instruction coverage

All widths below mean 8, 16, 32 and 64 bits unless stated otherwise. The SIMD subset is documented
separately below and in [part8-simd.md](part8-simd.md).

| Operation | Forms translated |
|-----------|------------------|
| `NOP`, `PAUSE` | No-op; `PAUSE` emits an ARM64 hint. |
| `MOV` | reg/reg, reg/memory, memory/reg, imm/reg, imm/memory; legacy high-byte registers; `B8+rd` imm64; sign-extended imm32 for qword forms. |
| `MOVZX` | byte/word source to a wider register. |
| `MOVSX`/`MOVSXD` | sign-extending byte, word, or dword source. |
| `LEA` | any supported memory operand, 16/32/64-bit destination. |
| `ADD`, `SUB` | reg/reg, reg/memory, memory/reg, imm/reg/memory; all widths. |
| `AND`, `OR`, `XOR` | reg/reg, reg/memory, memory/reg, imm forms; all widths. |
| `CMP` | register or memory destination with register, memory, or immediate source; flags only, no destination write. |
| `TEST` | register or memory destination with register or immediate source; flags only, no destination write. |
| `INC`, `DEC` | register or memory; preserves CF. |
| `NEG`, `NOT` | register or memory. |
| `BSWAP` | 32/64-bit register; the 32-bit form zero-extends, and flags are unchanged. |
| `PUSH` | 16/64-bit immediate, register, or memory. |
| `POP` | 16/64-bit register or memory. |
| `JMP` | direct near jump. |
| `Jcc` | all sixteen condition codes; static target plus fallthrough. |
| `CALL` | direct near call; pushes the return address, then exits with kind `Call`. |
| `RET` | 16/64-bit stack width; optional `imm16` adjustment.[^ret16] |
| `CMOVcc` | all sixteen conditions; register destination, register or memory source. |
| `SETcc` | all sixteen conditions; byte register or memory destination. |

[^ret16]: The 16-bit `RET` follows Part 2's AMD-style `66` form. Intel's SDM forces near `RET` to
64-bit operand size in 64-bit mode. This is a documented divergence, not an Intel compatibility
claim.

The complete blocks tested include arithmetic, register transfers, all scalar memory widths,
SIB and RIP-relative addressing, high-byte registers, signed/unsigned extensions, stack operations,
conditional branches, conditional moves, `SETcc`, `CALL`/`RET`, and unsupported-form rejection.

### SIMD and vector coverage (Part 8)

Legacy SSE/SSE2: `MOVUPS/MOVUPD/MOVAPS/MOVAPD/MOVDQA/MOVDQU` register and unaligned-memory forms,
`ADDPS/PD`, `SUBPS/PD`, `MULPS/PD`, `DIVPS/PD`, `SQRTPS/PD`, scalar register forms of
`ADDSS/SD`, `SUBSS/SD`, `MULSS/SD`, `DIVSS/SD`, `SQRTSS/SD`, `ANDPS/PD`, `ANDNPS/PD`, `ORPS/PD`,
`XORPS/PD`, `PAND`, `PANDN`, `POR`, `PXOR`, `PADDB/W/D/Q`, `PSUBB/W/D/Q`, `PCMPEQB/W/D`,
`PCMPGTB/W/D`, `PSHUFB` and `PMOVMSKB`.

AVX: 128/256-bit `VMOVUPS/UPD/APS/APD/DQA/DQU` register and unaligned-memory moves,
`VADDPS/PD`, `VSUBPS/PD`, `VMULPS/PD`, `VDIVPS/PD`, `VSQRTPS/PD`, `VANDPS/PD`, `VANDNPS/PD`,
`VORPS/PD`, `VXORPS/PD`, `VPAND`, `VPANDN`, `VPOR`, `VPXOR`, `VPADDB/W/D/Q`, `VPSUBB/W/D/Q`,
`VPCMPEQB/W/D`, `VPCMPGTB/W/D`, `VPSHUFB`, `VPMOVMSKB` and `VZEROUPPER`.

SIMD registers map to `q8`..`q23`; high YMM halves live in `GuestContext.ymm_high`. Legacy 128-bit
operations preserve the high half; VEX.128 clears it; VEX.256 writes both halves. Aligned vector
memory forms and all unlisted SIMD families are rejected explicitly rather than approximated.

### Explicitly unsupported

The translator returns a `TranslationError` and never guesses:

- `ADC`, `SBB`, `XCHG`, `MOVBE`, `CMPXCHG`, `XADD`.
- `MUL`, `IMUL`, `DIV`, `IDIV`, `BSF`, `BSR`, `POPCNT`, `LZCNT`, `TZCNT`.
- `SHL`, `SHR`, `SAR`, `ROL`, `ROR` (including count forms).
- `LEAVE`, `PUSHFQ`, `POPFQ`, `HLT`, `INT3`, `CPUID`, `RDTSC`, `FENCE`.
- SIMD forms outside the Part 8 subset, including SSE3/SSSE3 (except `PSHUFB`), SSE4.1, SSE4.2,
  AVX2 gather/permute/broadcast, AVX-512, scalar `MOVSS/MOVSD`, `MOVD/MOVQ`, `PSHUFD`,
  `UCOMISS/COMIS*` and aligned vector memory forms.
- Indirect `JMP` and `CALL`.
- LOCK-prefixed operations; atomicity is not implemented.
- Segment-based addressing and 32-bit address-size overrides.
- 16-bit `CALL`; 16-bit `RET` is accepted only through Part 2's AMD-style IR form (see the note
  above).
- Stack widths other than 2 and 8 bytes.
- Return stack adjustment greater than 4095 bytes.

Part 2 still decodes many of these so the backend can report a precise translation error. A decode
failure is reported separately as `BlockTranslationError::Decode`. In the JIT, a backend rejection
of an otherwise valid block now uses the interpreter fallback by default; the translator table
above still describes generated-code coverage, not fallback availability.

## Tests and validation

The Part 3/6 tests contain three layers:

1. Translation-only tests check block shape, register mapping, liveness facts and explicit
   rejection.
2. Pure encoder/word tests run on every host.
3. ARM64 execution tests allocate a `GuestArena`, copy the generated words into a committed RX
   page, call `sys_icache_invalidate`, and execute the block on the development M3.

Execution tests compare guest registers, guest memory, packed flags, and runtime exit kind/target
with independent expected-value calculations. They do not run game code or modify game binaries.
The arithmetic tests cover all four widths, carry/borrow, signed overflow, half-carry, parity,
zero, sign, `INC`/`DEC` carry preservation, `BSWAP` zero-extension and flag preservation, and
preservation of non-arithmetic flag bits. All
sixteen `SETcc`, `Jcc` and `CMOVcc` condition codes are executed, and dead-flag elimination has a
code-size test and an execution test.

Part 6 adds differential optimised-versus-legacy execution over mixed operations, memory, all
condition codes, partial-width writes, signed/unsigned arithmetic, overflow/underflow and 40
deterministic pseudo-random supported instruction sequences. The full `arcane-cpu` library result is:

```text
296 passed; 0 failed; 14 ignored
```

The 14 ignored tests are release-only measurement probes, including the Part 7 parallel
compilation benchmark and the Part 12 BSWAP/fallback comparison. Decoder/IR verification remains the Part 2 result. See the [Part 6 report](part6-optimisation.md) for the exact benchmark tables.

## Measurements

Measured on the development Apple M3, macOS arm64, `--release`, December 2026. These are synthetic
translator and generated-code measurements, not game performance.

| Measurement | Part 3 (`None`) | Part 6 (`Basic`) |
| --- | ---: | ---: |
| One MOV block | 70 words / 280 B | 15 words / 60 B |
| 64 distinct MOV block | 196 words / 784 B | 78 words / 312 B |
| 64 repeated MOV block | 196 words / 784 B | 46 words / 184 B |
| Mixed translation | 65.3 ns/instr, 4,446 words | 59.4 ns/instr, 1,077 words |
| Direct generated call, 2-instruction block | 4.83–7.09 ns/call | 2.10–2.43 ns/call |
| JIT generated block | 408 B / 102 words | 244 B / 61 words |

The direct call loop measured 282–415M guest instructions/s for the legacy block and 824–951M for
the optimised block over two runs. The JIT adds about 100 ns of dispatch/context overhead for a tiny block, so its hot
per-execution change was only about 4%. Translation of the mixed corpus improved about 9% and
generated words fell 76%. No game benchmark, frame time or FPS measurement exists for this backend;
none is claimed. Run-to-run variance is expected on a laptop.

## Part 4 dispatch contract

Part 4 should treat a translated block as an immutable function plus metadata. A minimal dispatch
loop:

```text
repeat:
    key = guest_rip
    block = cache.get(key) or translate_block_with_options(fetch(key), key, options)
    if block was just generated:
        copy words to a writable code page
        make the page executable
        sys_icache_invalidate(page, block.code_len_bytes())
    context.exit_kind = 0             # BlockExitKind::Next, defensively
    context.exit_target = key
    ((fn(*mut GuestContext))page)(&mut context)
    guest_rip = context.exit_target
    if context.exit_kind == return: return to caller
    if context.exit_kind == call: continue at the call target
```

Integration requirements and boundaries:

- **Code pages:** allocate writable, copy, then change to RX. On macOS, use the JIT entitlement and
  `pthread_jit_write_protect_np`/`MAP_JIT` when available; the test harness only proves anonymous RX
  in a `cargo test` process. If RX is refused, keep the interpreter as the fallback.
- **I-cache:** always invalidate after writing or patching code.
- **Memory base:** `GuestContext.memory_base` is `arena.base()` in tests. Part 4 must update it if
  the guest arena moves; generated code contains no absolute host address for data.
- **Faults:** generated loads/stores are direct. There is no exception table, guard-page recovery,
  or guest protection check. Part 4 must map or guard guest memory before dispatch, or keep the
  interpreter for untrusted/unmapped pages.
- **Self-modifying code:** not detected by the translator. The Part 4 live cache checks a source
  fingerprint before reuse, and the Part 5 persistent cache checks a source SHA-256 before a hit;
  neither catches a mid-block store. A mapping change must still invalidate the block.
- **Threads:** blocks are immutable and context is per-thread. Do not share a `GuestContext` between
  threads. The current backend has no globals and no shared mutable state.
- **Flags:** `GuestContext.flags` is the source of truth. Generated code uses packed x86 flags, not
  ARM64 NZCV.
- **Guest RIP:** not stored in `GuestContext`. Use `exit_target`; the block itself does not advance
  RIP.
- **Stack:** generated code updates guest RSP (x4) for PUSH/POP/CALL/RET. The host stack is only
  used by the prologue/epilogue and is balanced.
- **Block boundaries:** a block ends at JMP, Jcc, CALL, RET, or the end of the byte window. Part 4
  owns target validation, block linking, and loop formation.
- **Caching:** the translator has no cache. Part 4 provides the live block/page cache, and Part 5
  provides the versioned persistent cache. A persistent entry is never executed directly; it is
  source-checked and republished through the RX page path. Cache identity includes the optimisation
  level and `JIT_TRANSLATION_VERSION = 5` / `JIT_ABI_VERSION = 3`; older entries are rejected.
- **Diagnostics:** surface `TranslationError.address`, `opcode`, and `kind`; do not retry an
  unsupported instruction as if it were a decoder failure.

## Remaining bottlenecks

1. **Explicit x86 flags.** A live ADD/SUB/compare is still about 30 ARM64 words. Lazy flags or
   native NZCV for local conditions needs a cross-block flag contract.
2. **Block-end flags.** Full compare-and-branch fusion is not safe while the next block may observe
   the final flags.
3. **JIT dispatch overhead.** A tiny block costs about 100 ns through the engine but about 2 ns as a
   direct generated call. Page pooling, block linking and a lighter dispatcher are larger wins.
4. **Byte/word and stack forms.** Partial writes and PUSH/POP/stack memory still use scratch copies
   and the explicit flag model.
5. **One page per block.** The 16 KiB reservation per compiled block is unchanged.
6. **No general memory elimination.** Direct unguarded memory and precise-fault semantics block
   forwarding/removal until the guest-memory contract has guard or fault recovery.
7. **No game measurement.** CPU-bound game and FPS gains remain unproven.

## Known limitations

- Scalar integer/control plus the documented SSE/SSE2/AVX subset; no full SSE3/SSE4/AVX2,
  AVX-512, x87, atomics or string operations.
- The translator itself has no executable allocation, block cache, or dispatch loop. Part 4's
  `arcane-cpu::jit` supplies execution and the live cache; Part 5 adds the persistent cache. Neither
  is wired into `Engine::run`.
- No exception table or guest fault recovery; direct memory accesses can fault the host process.
  The Part 4 JIT inherits this boundary and rejects a null memory base, but it cannot catch a host
  fault from an unmapped guest address.
- No segment bases or 32-bit address-size forms.
- Byte `AF` is undefined and emitted as zero.
- 16-bit `RET` follows Part 2's AMD-style form; Intel forces 64-bit near `RET` in 64-bit mode.
- The translator does not claim complete x86-64 compatibility.
- The backend is not wired into the launcher's execution path; it is a library component with tests,
  a Part 4 ABI, the opt-in `arcane-cpu::jit` layer, and the Part 6 optimiser documented in
  [part6-optimisation.md](part6-optimisation.md).
