# Custom runtime: GPU page manager and RDNA optimization passes

Date: 2026-12-19. This note records the custom runtime layer added to ARCANE, its diagnostics and
its limits. It does not claim GTA VI playability, title GPU workload execution, a 10 GB-card
result or real VRAM spill on Apple silicon. No PengVIn code was copied.

## Custom runtime and GPU page manager

`arcane_xbox::custom_runtime` provides a platform-neutral `GpuPageManager` and one
`page_manager_probe` diagnostic function:

| Piece | Behavior |
| --- | --- |
| Page size | 64 KiB GPU pages (`GPU_PAGE_BYTES = 0x1_0000`), matching the GDK physical-page granularity. |
| Physical allocator | Buddy allocator over 2 MiB regions (`GPU_REGION_BYTES = 0x20_0000`, 32 pages). Regions grow on demand. Blocks split to pages, coalesce with free buddies on release, and report 4 KiB frame numbers from `0x10_0000` in steps of 16. Regions skip page-index slots whose frames GDK already reserved. Each allocated page owns a zeroed backing: a real 64 KiB Metal shared buffer (`MTLBuffer`) when a Metal backend is attached on macOS, otherwise host memory. |
| GDK physical-page sections | The manager is the single owner of `XMemAllocatePhysicalPages` sections, arbitrary counts up to 2^20 pages, partial frees and monotonic 4 KiB frame numbers up to the 2^25 frame limit. GDK sections start after any buddy page-index frames and buddy regions skip GDK frames, so the two namespaces never overlap in either allocation order. Planning a section does not advance frames; committing it advances them, and a failed guest write leaves them unchanged. `Gdk` maps the lazy guest backing and writes the guest arrays, then commits the section. |
| GPU virtual space | Sparse page table above a configured GPU VA base (`DEFAULT_GPU_VA_BASE = 0x1_0000_0000`). `reserve_va` is first-fit with page alignment; `map_va` maps reserved pages, can replace existing mappings, and allows several VA ranges to alias the same PFN with `map_count` tracking; `unmap_va` and `release_va` tear mappings down only when no page remains mapped. |
| Access | `read_va`, `write_va` and `copy_va` resolve page-table entries per 64 KiB page, support partial and cross-page ranges, enforce read-only protection before changing state, and are coherent across aliases because every path uses the same physical backing. With Metal attached, reads and writes use the shared `MTLBuffer` contents, so bytes written through a page mapping are visible to Metal at that buffer's GPU address. |
| Budget and residency | Uses `arcane_platform::residency::ResidencyPolicy`. Admission is soft: allocations are never refused only because they exceed the soft limit. Resident pages are trimmed LRU-first among unpinned pages until they fit; if no candidate exists the overage increments `overflow_events` and updates `peak_overflow_bytes`. |
| Logical eviction | An evicted page clears its resident flag, counters and LRU order, but keeps its backing, including a shared Metal buffer. A later read or write faults it resident (`restores`, `faults`) with its bytes intact. On Apple silicon shared Metal buffers and host memory are both unified memory, so this is **logical residency accounting only**: it does not move bytes to another memory pool, does not free or reduce physical RAM use and is not a VRAM-spill claim. |
| Pinning and lifetime | Pinned pages are skipped by eviction and refused by free. Freeing any page in a mapped run is refused with `PageMapped`. Freed backing, including its Metal buffer, is dropped and the buddy block coalesces. |
| Stats | `GpuPageStats` reports physical/resident/mapped/pinned pages, Metal-backed pages, mappings, resident and peak bytes, budget/headroom/soft limit, evictions and evicted bytes, restores/faults, overflow events and peak overflow, regions and free blocks. `metal_backing_pages` counts allocated real shared buffers, including logically evicted pages because those buffers stay allocated until free. |

### Runtime probe

`Gdk::custom_runtime_probe()` runs `custom_runtime::page_manager_probe` with an explicit
synthetic four-page budget (one page headroom, three-page soft limit). The deterministic
scenario expects exactly that three-page soft limit, so the probe refuses other policies with
`InvalidProbePolicy` rather than changing its eviction and overflow steps. It checks buddy split/coalesce, two VAs aliasing one PFN, cross-page alias
coherence, read-only refusal, remapping map counts, LRU eviction that skips a pinned page,
restore with intact bytes, pinned soft overflow, and refusal to free a mapped run. On macOS the
installed Metal device budget is appended as informational `device_budget=` when present; the
probe's eviction scenario still uses the synthetic four-page budget.

Enable the app diagnostic with:

```sh
ELVORA_ARCANE_CUSTOM_RUNTIME_PROBE=1 arcane xbox-start ...
```

It prints `C RUNTIME: READY — runtime=custom-gpu-pager v1 ...` or `C RUNTIME: BLOCKED — <reason>`.
The probe report contains `scope=logical-unified-memory`.

### Limits and boundary

- The manager owns GPU-side VA/PFN state, page backing, GDK physical-page sections and their frame
  numbers. It does **not** map CPU guest memory by itself: `Gdk` allocates each XMem section's lazy
  `"physical pages"` region in `GuestSpace`, writes the frame numbers, commits the section to the
  manager, and unmaps the region only after the manager frees the section's last live page. A
  failed write unmaps the region without advancing frame numbers. Freeing through the manager's
  unmap callback restores the failed section and any unprocessed sections when an unmap fails.
  `GuestSpace` is a single linear arena without shared host-page aliasing, so guest
  `XMemMapPhysicalPages` and `XMemTransferMemory` remain unresolved/unsupported rather than being
  faked with snapshot copies. Existing `XMemAllocatePhysicalPages`/`XMemFreePhysicalPages` guest
  behavior is preserved.
- With a Metal backend attached (`Gdk::set_metal_backend`, which `Gdk` calls at startup, or
  `GpuPageManager::new_with_metal`), each page allocated by `allocate_physical` is backed by a
  real 64 KiB shared `MTLBuffer`. Allocation failure returns `PageError::MetalBacking`. `Gdk`'s
  runtime page manager attaches the backend when it is installed, so its `allocate_physical`
  GPU pages use shared Metal buffers; attaching a backend later converts existing host-backed
  pages when possible. The separate GDK physical-page sections used by
  `XMemAllocatePhysicalPages` (`gdk_physical_pages`) keep their own guest backing and do not
  allocate Metal buffers. The deterministic `page_manager_probe` still builds fresh host-backed
  managers and reports `scope=logical-unified-memory`, so it does not allocate Metal objects.
- No title GPU command consumes these pages yet. The macOS unit test writes through a page
  mapping and checks the shared `MTLBuffer` contents, GPU address and readback; it does not
  demonstrate a title render, VRAM spill or memory savings. On Apple silicon the shared buffers
  live in unified memory: `resident_bytes` is logical accounting and a soft-budget eviction keeps
  the shared buffer allocated instead of freeing physical RAM or moving it to VRAM.

## RDNA decode-to-IR optimizations

`arcane_xbox::rdna_opt` decodes the one supported GTA VI image-copy group (`GTA_IMAGE_COPY_WORDS`,
`shaders.rpf` stream 477) into structured IR instead of comparing 16 words and emitting fixed
text. `optimize_gta_image_copy` is the module entry point; the decoder and optimizer passes are
private. The shared program and error types live in `shader` and are re-exported by `graphics`.
The decoder validates opcode, register, descriptor, modifier and producer/consumer fields; any
altered or unsupported word returns `TranslateError::Unsupported { index, word }` with the first
offending index, and no guessed Metal lowering is emitted.

Passes on the decoded IR:

1. **Copy propagation** substitutes `v_mov_b32` copies into later consumers, so the store's
   `v5`/`v6`/`v7` channels resolve to `v4`.
2. **Dead-move elimination** removes the now-unused vector moves.
3. **Coordinate simplification** folds shift/add identities and constants and recognizes the
   compact `(s5 << 3) + gid.x` and `(s6 << 3) + gid.y` tile-coordinate forms.
4. **Wait folding** removes `s_waitcnt lgkmcnt(0)` and `s_waitcnt vmcnt(0)` from emitted code;
   Metal command ordering supplies the ordering they requested.
5. **MSL emission** writes the kernel from the optimized IR.

For the real 16-word shader the stats are: 11 decoded instructions (the descriptor load,
two coordinate computations, two waits, image load, three moves, image store and terminator),
4 emitted body instructions, 3 moves removed, 2 waits folded, 0 coordinate simplifications (the
real shift-add coordinates are already compact; only actual identity/constant folds are counted)
and 5 instructions removed. The emitted MSL keeps `arcane_gta_image_copy`, `texture(0)`,
`texture(1)`, `buffer(0)` s5, `buffer(1)` s6 and the same shift-add semantics, and writes
`float v4 = source.read(coord).x;` followed by `destination.write(float4(v4), coord);`.

The shader probe (`S SHADER`, `ELVORA_ARCANE_SHADER_PROBE=1`) now uses
`optimize_gta_image_copy`; its persistent MSL cache identity is bumped to
`metal:msl3.1:gta-image-copy-msl:v3` because the emitted source contract changed. The report
adds `rdna_optimizer=v1 decoded= emitted= moves_removed= waits_folded= instructions_removed=
coordinate_simplifications=` before the existing compile/dispatch fields. The negative probe
mutates word 7 and still reports `index=7 word=0xdeadbeef msl=NotCompiled pipeline=NotCreated`.

### RDNA limits

- One verified 16-word operation group is decoded and optimized. The rest of the RDNA ISA,
  other shader stages, descriptor/root state reconstruction and guest shader requests are not
  decoded. Any other instruction is refused by index and word.
- Optimizations are local to this group and its IR; there is no general shader optimizer or
  performance measurement. The reported counts are static pass metrics, not measured speedup.

## Verification

Checks for this change:

- `cargo test --manifest-path elvora-launcher/rust/Cargo.toml -p arcane-platform -p arcane-xbox -p arcane`
- `cargo clippy --manifest-path elvora-launcher/rust/Cargo.toml -p arcane-platform -p arcane-xbox -p arcane --all-targets -- -D warnings`
- `cargo fmt --manifest-path elvora-launcher/rust/Cargo.toml --all -- --check`
- `git diff --check`

Unit tests cover buddy splitting/coalescing and region growth, VA reservation/alignment/remap/
release, alias coherence and cross-page access, read-only protection, LRU eviction with pinning,
restore-on-fault, overflow telemetry, mapped-free refusal, the probe report, and a macOS check
that mapping writes appear in a real shared Metal buffer. RDNA tests cover
strict decode, operand-level refusal, copy propagation and dead-move counts, coordinate folding,
wait folding, MSL contract and optimizer stats. A macOS test compiles the optimized MSL and
dispatches it on Metal with zero and nonzero tile offsets, checking the readback. A full game run
and a real title GPU consumption of paged memory were not performed or claimed.
