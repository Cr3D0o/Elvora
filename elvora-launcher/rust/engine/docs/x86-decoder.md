# x86-64 decoder and instruction IR

## Status

The public decoder lives in `arcane-cpu::x86`. It turns guest x86-64 bytes into a fixed-size
`Instruction` value. It does not execute guest code, resolve guest addresses or generate AArch64
code. It is independently testable and is not yet used by the interpreter's execution path.

The decoder is deliberately smaller than full x86-64. Unknown, invalid, truncated, unsupported and
privileged encodings fail with a structured `DecodeError`; the decoder never guesses an
instruction. No claim of full x86-64 compatibility is made.

Part 2 covers the decoder, its IR, tests and this document. Part 3 will consume the IR for native
translation. No ARM64 code generator or JIT is part of this work.

## API

```rust
use arcane_cpu::x86::{decode_at, decode_one, Decoder};

let instruction = decode_one(&code, 0x1000)?;
let instruction = decode_at(&memory, 0x1000)?;

let mut decoder = Decoder::new(&code, 0x1000);
while !decoder.is_empty() {
    let instruction = decoder.decode_next()?;
    // instruction.address, instruction.length, instruction.operation, ...
}
```

- `decode_one(&[u8], address)` decodes one instruction from a slice. Trailing bytes are allowed.
- `Decoder` keeps a byte window and a base address. Its cursor advances only after a successful
  decode, so a failed decode can be inspected without desynchronising the stream.
- `decode_at(&dyn Memory, address)` uses `Memory::fetch`. It tries one wide fetch, then falls back
  to byte-by-byte fetches, so an instruction that starts at an executable page boundary can still
  be decoded. A short guest fetch becomes `DecodeErrorKind::Memory`.
- `DecodeError` carries the address, the available bytes, the bytes consumed before the failure
  and a typed reason. Its `Display` implementation is allocation-free.

## IR contract

`Instruction` contains:

| Field | Meaning |
| --- | --- |
| `address`, `length` | Guest address and encoded length, including every prefix |
| `operation` | Semantic operation, not a mnemonic string |
| `operands` | Up to four explicit operands in Intel order |
| `flags` | Flags read, written and left undefined; values are not computed |
| `control` | Sequential flow, direct jump/call target, indirect transfer, return, halt or trap |
| `stack` | Push/pop/call/return effect in bytes |
| `encoding` | Prefix, REX/VEX and opcode provenance for validation and tracing |

Important operand properties:

- `Operand::Register(RegisterOperand { register, width })` keeps the encoded width. Thus `al`,
  `ax`, `eax` and `rax` remain distinct, and `ah`, `ch`, `dh`, `bh` are a separate `HighByte`
  variant. XMM and YMM numbers are stored unchanged.
- `Immediate` keeps the raw encoded value, its encoded width, and whether the form sign-extends it.
- `MemoryOperand` keeps base, index, scale (1, 2, 4 or 8), displacement, segment, address width,
  access kind and `rip_relative`. The decoder never adds a segment base or a register value.
- `MemoryAccess::None` marks an address that is formed but not read or written, such as `LEA` and
  `NOP`.
- Direct branch targets in `ControlFlow` are already absolute, using the address after the full
  instruction. `Instruction::next_address()` gives the sequential successor.
- `MUL`, `DIV`, `IDIV`, `CMPXCHG` and some other operations have implicit registers. The IR stores
  the explicit operands; Part 3 must apply the architectural implicit operands for the operation.

All types are fixed-size and the decode path does not allocate.

## Coverage

### Integer core

- 8-, 16-, 32- and 64-bit general-purpose operands, high-byte registers and REX extensions.
- `MOV`, `MOVZX`, `MOVSX`, `MOVSXD` (REX.W form), `LEA`, `XCHG` and `MOVBE`.
- `ADD`, `OR`, `ADC`, `SBB`, `AND`, `SUB`, `XOR`, `CMP`, `TEST`, `INC`, `DEC`, `NEG` and `NOT`.
- `MUL`, `IMUL` (one- and two-operand forms), `DIV` and `IDIV`.
- `BSF`, `BSR`, `POPCNT`, `LZCNT` and `TZCNT` for the supported 16/32/64-bit forms.
- `SHL`, `SHR`, `SAR`, `ROL` and `ROR` with an immediate, `1` or `CL` count.
- `CMPXCHG`, `XADD` and `BSWAP`.
- `CWDE`, `CDQE`, `CDQ` and `CQO`.
- `PUSH`, `POP`, `PUSHFQ`, `POPFQ`, `LEAVE`, including 16-bit push/pop and return forms.
- `JMP`, `Jcc`, `CALL`, `RET`, `CMOVcc` and `SETcc` for all sixteen condition codes.
- `NOP`, `PAUSE`, `HLT`, `INT3`, `UD2`, `CPUID`, `RDTSC` and `LFENCE`/`MFENCE`/`SFENCE`.

### Addressing

- ModR/M register and memory forms.
- SIB with base, index, scale and optional 8- or 32-bit displacement.
- RIP-relative `disp32` for 64-bit addressing.
- 32-bit address-size override, recorded as `AddressWidth::Bits32`.
- Segment prefixes, recorded on the memory operand.
- `LOCK` validation: only lockable arithmetic/read-modify-write operations with a memory
  destination are accepted. LOCK on a register or on a non-lockable operation is rejected.

### SSE

- Moves: `MOVUPS`, `MOVUPD`, `MOVSS`, `MOVSD`, `MOVAPS`, `MOVAPD`, `MOVDQA`, `MOVDQU`, `MOVD`
  and `MOVQ`.
- Arithmetic: `ADDPS/PD/SS/SD`, `SUBPS/PD/SS/SD`, `MULPS/PD/SS/SD`, `DIVPS/PD/SS/SD`,
  `SQRTPS/PD/SS/SD`.
- Logical: `ANDPS/PD`, `ANDNPS/PD`, `ORPS/PD`, `XORPS/PD`.
- Compare: `UCOMISS/SD`, `COMISS/SD`.
- Integer: `PAND`, `PANDN`, `POR`, `PXOR`, `PADDB/W/D/Q`, `PSUBB/W/D/Q`,
  `PCMPEQB/W/D`, `PCMPGTB/W/D`.
- Shuffle and mask: `PSHUFD`, `PSHUFB` and `PMOVMSKB`.

### AVX (VEX)

- VEX2 and VEX3 decoding with R/X/B extensions and `L`, `W` and `pp` fields.
- `VZEROUPPER`.
- `VMOVUPS`, `VMOVUPD`, `VMOVAPS`, `VMOVAPD`, `VMOVDQA` and `VMOVDQU` in their two-operand forms.
- `VMOVSS` and `VMOVSD` in their two-operand store form and three-operand load form.
- `VADDPS/PD/SS/SD`, `VSUBPS/PD/SS/SD`, `VMULPS/PD/SS/SD`, `VDIVPS/PD/SS/SD`,
  `VSQRTPS/PD`.
- `VANDPS/PD`, `VANDNPS/PD`, `VORPS/PD`, `VXORPS/PD`.
- `VPCMPEQB/W/D`, `VPCMPGTB/W/D`, `VPAND`, `VPANDN`, `VPOR`, `VPXOR`,
  `VPADDB/W/D/Q`, `VPSUBB/W/D/Q`.
- `VPSHUFD`, `VPSHUFB`, `VPMOVMSKB`.
- VEX compare forms use `Operation::Simd(SimdOp::Ucomiss/...)`, not `Operation::Vex`, so scalar
  compare handling is shared with the legacy SSE form.

The Part 8 ARM64 backend translates a tested subset of these decoded operations and rejects the
rest with a typed translation error. The exact subset, register mapping and unsupported report are
in [part8-simd.md](part8-simd.md).

## Unsupported and rejected families

These return `DecodeErrorKind::Unsupported` unless marked privileged or invalid:

- x87, legacy MMX and 3DNow!
- AVX-512 / EVEX and XOP
- VEX `0F 3A` forms and VEX `0F 38` forms other than `VPSHUFB`
- Legacy `0F 3A` forms
- BMI/BMI2, FMA, AES, SHA, SSE4.2 string compare and most SSE4/SSE5 extensions
- TSX, VMX, SGX, CET and other system extensions
- String instructions (`MOVS`, `CMPS`, `STOS`, `LODS`, `SCAS`) and REP string forms
- Far calls and jumps, segment push/pop and `ENTER`
- 16-bit relative branches (including `66` short `Jcc`/`JMP`), 16-bit `PUSHF`/`POPF`, 16-bit
  `LEAVE`, and 16-bit indirect `CALL`/`JMP` (`66 FF /2` and `66 FF /4`). A 16-bit `PUSH`
  (`66 FF /6`) and a 16-bit near `RET` are supported.
- Prefetch hints and most system-table instructions
- `SYSCALL` and `SYSENTER` return `DecodeErrorKind::Unsupported` (system calls are outside the
  subset). `SYSRET`, `SYSEXIT`, `WRMSR`, `RDMSR`, `CLI`, `STI`, `IN` and `OUT` return
  `DecodeErrorKind::Privileged`.
- `HLT` is represented as `Operation::Hlt` with `ControlFlow::Halt`. The consumer decides whether
  the guest is allowed to halt; the decoder does not apply CPL checks.

A missing mandatory prefix, a forbidden `F2`/`F3` combination, an invalid VEX reserved field, a
truncated immediate or displacement, and an instruction longer than 15 bytes are all errors. The
decoder does not silently ignore a prefix that changes the encoding.

## Tests

The decoder tests are in `engine/crates/arcane-cpu/src/x86/tests.rs`. They are representative
encodings for each supported family, not an exhaustive proof of every encoding. They cover:

- register widths, high bytes, REX extensions and VEX extensions
- ModR/M, SIB, displacement, RIP-relative and 32-bit addressing
- immediate widths, sign extension, accumulator forms and 16-bit stack forms
- direct and conditional branches, call/return and wrapping targets
- stack effects and condition-code families
- integer groups, shifts and bit operations
- a family matrix for XADD, CMPXCHG, POPCNT, TZCNT, IDIV, fences, MOVBE, MOVD/MOVQ, MOVDQU,
  VEX3, 256-bit VEX integer/logical/shuffle/mask forms, VSQRTPS, CPUID, RDTSC, HLT and
  PUSHFQ/POPFQ/LEAVE
- invalid prefixes, LOCK misuse, missing mandatory prefixes, truncation and the 15-byte limit
- every one-byte and two-byte input without a panic
- 105,000 deterministic random byte sequences without a panic
- sequential decoding and `decode_at` fetch fallback

Run the focused tests:

```text
cargo test -p arcane-cpu --lib x86::tests
```

Run the existing engine regression tests in the same crate:

```text
cargo test -p arcane-cpu --lib
```

The full `arcane-cpu` library suite passes with the decoder tests included: 142 passed, 0 failed,
2 ignored (the decoder benchmark and the existing image-fetch benchmark). The interpreter tests are
unchanged. The decoder is a separate module and does not alter the interpreter's private decode
path.

## Throughput benchmark

The ignored test `x86::tests::benchmark_decoder_throughput` decodes five fixed corpora. Each
measurement is the median of seven samples after two warm-up passes. The corpus is decoded with
`Decoder`, and the result is passed through `std::hint::black_box` so the work is not optimized
away. The benchmark measures decoding only, not interpreter execution, guest memory access or
translation.

Command:

```text
cargo test -p arcane-cpu --lib benchmark_decoder_throughput --release -- --ignored --nocapture
```

Measured on 2026-12-09 on the development Mac (Apple silicon, arm64), release test profile,
Rust 1.100.1. This is one baseline run; repeated runs vary by a few percent with CPU frequency,
thermal state and scheduler noise.

| Corpus | ns/instruction | M instructions/s |
| --- | ---: | ---: |
| ALU | 32.76 | 30.52 |
| ModR/M + SIB | 33.63 | 29.74 |
| SSE/AVX | 37.60 | 26.60 |
| Branches | 26.41 | 37.86 |
| Mixed | 33.17 | 30.15 |

These numbers are a baseline for the decoder in isolation. They are not a claim about end-to-end
emulation speed or about a commercial title. A later Part 3 measurement must use the same machine,
build profile and corpus when comparing translation backends.

## Part 3 integration

Part 3 should consume the IR, not the raw bytes:

1. Read `operation`, then `operands` and `operand.width`.
2. For a memory operand, compute the effective address from `base`, `index`, `scale`,
   `displacement`, `segment`, `address_width` and `rip_relative`. For RIP-relative operands the
   base is the address after the complete instruction.
3. Use `ControlFlow` for direct targets and block boundaries. Direct targets are already absolute.
   `IndirectCall` and `IndirectJump` still need the target from the explicit operand.
4. Use `StackEffect` for stack accounting and `FlagEffects` for flag liveness. The decoder does not
   calculate flag values.
5. Use `Instruction::next_address()` for the sequential successor and `length` for instruction
   boundaries.
6. Do not re-decode the bytes from `encoding`; it is provenance for validation, tracing and tests.

The decoder is stateless, so a higher layer can key a block by guest address plus a code generation.
The Part 4 live cache and Part 5 persistent cache handle source invalidation; the decoder itself
keeps no cache.

## Limitations

- Coverage is the documented subset, not full x86-64.
- 32-bit address-size override is supported, but 32-bit EIP-relative addressing is rejected.
- The register form of the multi-byte `0F 1F` NOP is rejected; the memory form is supported.
- Alignment faults, page faults, segment-base resolution and canonical-address checks are not
  performed by the decoder. `MOVDQA` and `MOVDQU` are distinguished by operation, but neither is
  faulted here.
- `MUL`, `DIV`, `IDIV`, `CMPXCHG` and similar operations need their architectural implicit
  registers applied by the consumer.
- The decoder validates `LOCK` and prefix combinations, but it does not model bus locking or
  memory ordering.
- The benchmark is a synthetic instruction corpus, not game code. It establishes a decoder
  baseline only.
- Part 2 does not add ARM64 code generation, a JIT, a block cache or a replacement execution
  pipeline. Part 4 and Part 5 add those layers in `arcane-cpu::jit`; they are opt-in.
