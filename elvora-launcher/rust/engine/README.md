# ARCANE engine

The native Rust runtime for Elvora, built into the launcher. This is the replacement program for
the external AnyPS5/AnyPS5-ARM C++ runtime, not a wrapper around it. The `ARCANE` binary owns its
loader, guest execution, import boundary and platform services; it does not invoke a downloaded
relinker, MoltenVK dylib or C++ engine.

The engine is part of the launcher rather than a project of its own: its crates are members of the
launcher's Rust workspace, the launcher's build script builds them, and `Elvora.app` carries the
engine in `Contents/Resources/arcane`. It still runs as its own process so a GPU device loss, JIT
fault or guest crash cannot take down the SwiftUI app; that is isolation, not a separate product.

> **Status: the replacement workspace and verified execution spine are here; compatibility is not.**
>
> The verified spine is: clean ELF → relocations → NID/GOT binding → native HLE call → guest
> return, plus a launcher protocol, contained game-root filesystem, software GPU, audio mixer and
> pad state. SELF/fSELF containers are unwrapped in-tree before the ELF loader runs, and the
> session verifies the image SHA-256 the launcher supplied. The current bring-up interpreter
> executes the instruction subset needed to exercise that spine. A real title still stops at the
> first unsupported instruction or unbound library. The reusable Metal window presenter exists
> for `arcane gpu-present`, `arcane run --present` software frames and Xbox `xbox-start --window`
> `PresentX` frames; the full module graph, commercial HLE coverage, AGC/PM4, general RDNA shaders,
> general guest-rendered frames, CoreAudio, HID and the native JIT are the remaining implementation
> phases. Nothing below claims those are complete.

## What "the whole engine" means here

| Layer | Owned by the engine | Current state |
| --- | --- | --- |
| NID identity | `arcane-nid` | Clean-room algorithm, canonical vector, name index |
| Guest ABI | `arcane-abi` | Addresses, import keys, host registry, page math |
| Container | `elvora-self` | Decrypted SELF/fSELF unwrap with layout/entropy checks; shared with the conversion backend |
| ELF inspection | `arcane-elf` | ELF64, PS5 dynamic tags, import libraries, NID symbols and RELA/JMPREL relocations |
| Guest memory | `arcane-mem` | Reserved arena, tracked commits, checked read/write |
| Image loading | `arcane-loader` | PT_LOAD/BSS, entry/protection validation, relocation-import extraction, GOT binding |
| CPU | `arcane-cpu` | Correctness interpreter with stack, call/return, indirect GOT calls and host dispatch; JIT is next |
| HLE boundary | `arcane-hle` | Exact `(module, library, NID)` registry, token binding, explicit missing-import errors |
| Platform services | `arcane-platform` | Contained game root, software GPU, Metal frame renderer and window presenter, bounded mixer, pad state/merge |
| Runtime | `arcane-runtime` | Session lifecycle, container/ELF loading, HLE wiring, frame production |
| Launcher protocol | `arcane-protocol` | Versioned typed NDJSON messages, hash-bearing Initialize and limits |
| Xbox bridge | `arcane-xbox` | Read-only GTA VI/Xbox report and guest memory plan |
| Executable | `ARCANE` | `hello`, `inspect`, `xbox`, `run`, `session`, `selftest` |

The launcher's conversion backend in `rust/core` depends on the engine's `elvora-self` crate, so
there is one SELF implementation rather than a second copy. The runtime accepts either a bare ELF
or a decrypted SELF container.

## Verified commands

```sh
cd elvora-launcher/rust
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

cargo run -p arcane -- hello
cargo run -p arcane -- selftest
cargo run -p arcane -- inspect /tmp/gta5-eboot.elf
cargo run -p arcane -- xbox /path/to/GTA6
# One control-channel job: send Initialize on stdin; paths and SHA-256 come from it.
printf '%s\n' '{"protocol_version":1,"session_id":"s","nonce":"n","game_root":"/tmp","image":"/tmp/elvora-tiny.elf","image_sha256":"<64 hex chars>","width":64,"height":64,"max_frames":2}' \
  | cargo run -p arcane -- session
```

`selftest` builds a tiny ELF in memory and runs it through the real runtime; it is expected to
print `rax = 42`. `inspect` on the real GTA V image reports 14 program headers, 52 `DT_NEEDED`
libraries, 55 SCE import libraries, 1,411 NID imports and its relocation table. `run` registers
clean-room PS5 CRT/libc, pthread mutex lock/unlock and pthread attribute init, detach-state and
inheritsched handlers and gives every remaining import an explicit diagnostic trap by default:
the real image enters guest code, calls `scePthreadAttrInit`, `scePthreadAttrSetdetachstate` and
`scePthreadAttrSetinheritsched`, and stops at the next unsupported import (`4+h9EzwKF4I#A#B`,
the public NID of `scePthreadAttrSetschedpolicy`) with its exact identity and arguments. The
`__stack_chk_guard` data export points at a dedicated read-only guest page holding the 8-byte
canary; it never aliases the image entry bytes. Traps are never counted as providers. `--strict-imports` restores the fail-fast unbound-import error, and
`--execute <n>` sets the instruction budget. The runtime never installs a silent zero for a
missing host implementation.

## Runtime contract

The launcher starts the signed `ARCANE` process, reads one `engine.hello` line, sends a
versioned `Initialize` (including `game_root`, `image` and `image_sha256`), and observes
`Ready`/`LogLine`/`Progress`/`Finished` events. The engine loads exactly those Initialize paths,
resolves the image below the contained root when relative, and rejects a hash mismatch before
parsing. The protocol module defines the messages, version gate and 1 MiB line limit. A future
Swift integration should also pass game-root/image/session file descriptors; the current CLI uses
the Initialize paths for development and diagnostics.

The engine is built into the launcher and still runs as its own process, so a GPU device loss, JIT
fault or guest crash cannot take down the SwiftUI launcher. It must never orphan: a control-channel
EOF will become a shutdown signal when the fd transport lands.

## Implementation rules

- Clean-room only. No copied AnyPS5, Kyty, shadPS4, RPCSX, SDK, firmware or game code/data.
- A missing import is an error with its exact identity, not a guessed success.
- A fatal guest-worker error stops the run and wakes blocked guest waits; it is never
  silently dropped or left to hang another thread.
- Guest code pages are data. The CPU backend reads them; a JIT will publish its own executable
  arena and invalidate translated blocks when guest pages change.
- No game dumps, decrypted executables, saves, profiles or keys belong in this repository.
- Performance claims require measurements against the old engine on the same title and Mac.
  Rust alone is not a speedup.

## Next phases

1. **Module graph**: load `sce_module` `.prx` files, build the module graph, resolve exports and
   relocations across modules, and establish initialization order. SELF/fSELF unwrapping is now
   in `elvora-self`.
2. **CPU**: replace the interpreter with `iced-x86` + Cranelift AArch64, add TSO barriers, TLS,
   threads and exception/unwind boundaries; keep the interpreter as the oracle.
3. **HLE**: implement boot-critical `libkernel`/`libc`, then filesystem, time, sync, threads and
   service libraries in coverage order. Every export gets a contract test.
4. **Graphics**: extend guest frame delivery beyond Xbox `PresentX` into the Metal presenter, add
   AGC/PM4 command processing, RDNA shader IR → SPIR-V/Metal, pipeline/resource caches.
5. **Audio/input**: CoreAudio callback and DualSense/HID backends behind the existing traits.
6. **Launcher switch**: make the unlock path launch the bundled engine, pass fds, verify
   image/module hashes, and make toolkit downloads data-only. Only then is the external toolkit
   removed from the unlock path.

The detailed subsystem map and migration rules are in
[docs/REPLACEMENT.md](docs/REPLACEMENT.md) and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).
