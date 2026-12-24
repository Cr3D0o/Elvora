# Xbox memory compatibility for Elvora

## Status

This change adds a verified **read-only Xbox image and memory plan** to Elvora. It does not claim
that GTA VI runs.

> **Update (2026-11-30):** gates 1 and 2 below are now implemented. `arcane-xbox::mapper`
> reserves the image, copies section bytes, zero-fills BSS and applies protections at the 4 KiB
> guest / 16 KiB host page boundary, refusing a host page that would be writable and executable.
> The read-only plan below is still the input to that mapper. See
> `docs/elvora-xbox-runtime.md` for the mapper, the x86-64 interpreter subset, the GDK HLE
> modules, the graphics boundary and the remaining gaps. The retail package is present at
> `/Volumes/T7 Shield/PS5/GTA6`; it was mapped and executed read-only through CRT initialisation,
> not to playability. See `docs/gta6-runtime-status.md` for the current staged evidence.
>
> **Update (2026-12-01):** the loaded runtime path now uses one `GuestSpace` for image, TLS,
> thread stacks and a lazily reserved GDK heap. `XMemVirtualAlloc` returns guest-dereferenceable addresses,
> the GDK heap has a coalescing free list with zeroing and reuse, and `GuestSpace` exposes
> fragmentation/diagnostic counters. The full decision is in
> [`elvora-memory-review.md`](elvora-memory-review.md). The `mapper` above remains the legacy
> `xbox-map` probe, not the loaded execution path.

The verified path is:

```text
GTA VI folder -> xbox-detect scan -> PE32+ header/import/section reader
                              -> guest memory plan (base, entry, regions, permissions, TLS, relocations)
                              -> elvora-xbox bridge -> `arcane xbox <dump>`
```

```sh
cd elvora-launcher/rust
cargo run -p arcane -- xbox /path/to/GTA6
```

The command is read-only. It identifies the title, RPF9 archives and missing console providers,
and prints the title's preferred base, entry, reservation size and section protections. The plan
keeps each section's file offset, file-backed size and zero-fill tail, so a future mapper can load
it without re-parsing the PE. It does not map the PE or transfer execution.

## What was added

| Layer | Change | Verification |
| --- | --- | --- |
| PE reader | preferred image base, entry RVA, image/header size, subsystem, DLL characteristics, section names/flags, TLS and relocation directories | synthetic PE unit tests, existing import tests |
| Memory plan | 4 KiB guest pages, 64 KiB allocation granularity, headers/sections, R/X/RW protection, file-backed/zero-fill bytes, W^X rejection, overlap, aligned-base, image/entry/TLS/relocation bounds and executable-entry validation | ten focused plan tests |
| Compatibility report | title/support PE split, deduplicated missing modules, terminal-safe names, memory summary | 12 CLI integration tests |
| Engine bridge | `arcane-xbox` crate, `arcane xbox` command | engine tests, an automated synthetic title plan and an external smoke run |
| Engine diagnostics | guest arena reserved/committed/writable/page statistics in `run` | `arcane selftest` reports 16 KiB guest memory |

## Xbox versus Apple silicon memory

Public Microsoft documentation says the GDK memory manager behaves like Windows: reservation and
commit are separate, `VirtualAlloc`/`VirtualFree` are the normal interfaces, and GDK adds
`XMemVirtualAlloc`/physical-page operations. Public pages identify 64 KiB physical-page numbering
and 2 MiB clusters, but do **not** establish the protection page size or the user virtual-address
limit; those details are NDA-gated. The plan therefore records its assumptions rather than treating
them as console facts.

Apple silicon uses a unified CPU/GPU memory pool and 16 KiB host VM pages (Intel Macs may differ).
Unified memory removes a PCIe copy, not synchronization. Metal `.shared` resources still need
explicit CPU/GPU ordering. A 4 KiB guest protection change cannot always be represented as an
independent 16 KiB host protection; the eventual mapper must either coalesce protections or trap
and emulate the finer granularity.

## Deliberate boundaries

- The plan is not a mapper: it reserves no host memory, commits no pages, applies no `mprotect`,
  creates no aliases and does not track GPU shared resources.
- It does not enforce a Series X/Series S title budget, because a hardcoded console budget would be
  wrong on a Mac under macOS/WindowServer memory pressure.
- It does not resolve PE imports, run TLS callbacks, relocate the image or enter guest code.
- It does not claim TTPF/BCPack/ADAT/AWC decoding. The reader identifies TTDB/RDS5 headers only.
- The browser controller, SwiftUI redesign, release replacement and real-title startup remain
  unimplemented in this pass.

## Next engineering gate

1. ~~Map the planned image in a separate x86-64 helper~~ — done: `arcane-xbox::mapper` maps the
   image, reports guest→host protection coalescing and refuses host pages that would be `RWX`.
2. ~~Add a host reservation/commit backend with 4 KiB guest protection tracking~~ — done: the
   arena now applies `R`, `RW` and `RX` and the mapper tracks 4 KiB guest pages inside 16 KiB
   host pages. Allocation alignment is 64 KiB; a title memory budget is still not enforced.
3. Bind the first boot-critical HLE imports (`xmem`, console identity, file/package services) and
   log the first unsupported call with its exact identity. *The GDK identity/xmem and kernel32
   thread imports are bound now; file/package services are not.*
4. Add Metal shared buffers and fences only after the guest synchronization model is represented.
   There is no `MTLDevice` or GPU resource allocator yet, so no CPU/GPU memory path is claimed.
5. Run the plan and startup trace against the actual GTA VI files and record each completed stage;
   do not infer playability from a parsed header. The real image is now exercised through CRT
   initialisation and stops in an unsignaled CRT initialization wait; it has not reached a frame.