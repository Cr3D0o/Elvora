# VORTEX — Elvora's Xbox layer

**VORTEX** (**V**irtualized **O**rchestration **R**untime for **T**ranslated **E**Xecution) is
Elvora's Xbox product identity. It owns the policy around an Xbox title: readiness,
staging, per-title cache identity, recorded pipeline manifests, bounded warm/prebuild preparation,
launch lifecycle, logs and the evidence shown in Settings → Performance lab.

VORTEX is an **orchestration runtime** in the launcher sense, not a guest CPU, GPU or shader
runtime. It does not execute the title, link VIctory code or ship a Windows runtime. The separate
GPL-3.0-or-later **VIctory** process still executes the title under Wine and Metal. VORTEX is the
Elvora-owned layer that prepares and measures that process.

This document records the naming decision, the identities, both engine comparisons, and the
improvements worth making on each side. "New internal engine" can mean two different things in
Elvora, so both readings are covered: **§2 compares VORTEX with VIctory**, and **§3 compares the
native internal engine ARCANE with VIctory**. It is a design and evidence record, not a
playability or performance claim.

## 1. Three identities, one boundary

| Identity | What it is | What it owns | What it does not own |
| --- | --- | --- | --- |
| **ARCANE** | Elvora's built-in native Rust engine | PlayStation loader, guest memory, x86-64 interpreter, HLE boundary, the native Xbox `xbox-stages`/`xbox-start` diagnostic, and a Metal window presenter for its own frames | The Xbox Play path, VIctory's Windows runtime, guest-rendered game frames |
| **VORTEX** | Elvora's Xbox orchestration, caching and evidence layer. Formerly **VX (Victory eXecution)**. | Readiness, staging, cache identity and quarantine, manifest capture, warm/prebuild policy, one heavy-job lock, launch lifecycle, logs, startup and A/B evidence | Guest execution, graphics, shaders, memory semantics, VIctory internals |
| **VIctory** | The external GPL-3.0-or-later Xbox runtime at the user's checkout | Windows PE execution under Wine/Rosetta, D3D12 through D3DMetal (or its own D3D12-on-Metal host), shader translation, HLE, driver and host-pipeline caches | Elvora's product identity, cache policy, readiness UI or evidence schema |

**The primary product comparison is VORTEX (the new Elvora layer) versus VIctory (the old
external engine).** If "internal engine" means the component that executes guest instructions
natively, that component is **ARCANE**, not VORTEX. VORTEX does not replace ARCANE and does not
become a second native runtime.

> Historical note: this page describes the repository on 7 December 2026. The 4 GB runtime
> source is now in this repository at [`elvora-launcher/rust/victory/`](../elvora-launcher/rust/victory/),
> as a member of Elvora's Rust workspace under GPL-3.0-or-later; statements below that VIctory is
> not in this repository describe the earlier state. See [GTA VI on 4 GB cards](gta6-4gb-runtime.md).

The historical boundary was deliberate: no VIctory crate was in Elvora's Cargo workspace or
`Package.swift`, the runtime and its source were not copied into `Elvora.app`, and VORTEX drove
only the user's separate external VIctory checkout across a process boundary. VORTEX is an
aggregation and control layer, not a combined work. The earlier vendored VIctory tree and
`victory-bridge` were removed. The 4 GB runtime source now lives at
`elvora-launcher/rust/victory/` as a separate GPL workspace member; it still runs as its own
process and is not shipped in `Elvora.app`.

## 2. VORTEX vs VIctory: the new Elvora layer and the old external engine

| Area | VORTEX | VIctory |
| --- | --- | --- |
| **Execution model** | Does not execute the title. Builds the launch plan, prepares the cache and starts/stops the separate runtime process. | Loads and runs the Xbox PE under CrossOver Wine plus Rosetta 2. It contains no x86-64 interpreter or JIT. |
| **Loader / CPU** | No loader or CPU. Its native sibling, ARCANE, has the clean-room PE/ELF loader and interpreter used by the diagnostic path. | `victory-loader::prepare` copies and patches the title into a DLL; the real Windows loader maps it. TLS and thread attach/detach are redirected around that conversion. |
| **Graphics / shaders** | No device, queue, swapchain or shader compiler. It passes the launch environment and reads the runtime's frame report. | D3D12 through Apple D3DMetal, or its own `d3d12.dll` over DXMT `winemetal`. GFX10/DXBC/DXIL is lowered to DXIL 6.6 and passed to Metal Shader Converter; console wave64 runs as two 32-lane waves with illegal cross-half exchanges refused. |
| **Memory** | Applies a documented, opt-in launch profile; samples the process tree; records pressure; bounds warm workers and memory. It does not implement guest memory. | Owns `xmem.dll` over host `VirtualAlloc2`, pagefile-backed physical pages, texture heaps, the shader arena and compiling workers. |
| **Filesystem / RPF** | Stages a nested dump as an APFS symlink view, keeps saves outside the cache, and reports storage readiness. It has no RPF parser. | Virtual drives, long-path handling and DirectStorage worker queues. It has **no RPF/RPF9 table-of-contents decoder or mounter**; an archive is still an opaque byte stream to it. |
| **Preparation / cache** | Owns per-title identity and placement under `~/Library/Caches/Elvora/Victory/<title>/<identity>/cache`, quarantine, manifest recording, `warm --selection`, `translate --cache --pipeline-selection` and the host-library backup. | Provides the pipeline book (`known-pipelines.bin`), `early-pipelines.txt`, `warm`, `host-pipelines.bin`, `prebuilt-pipelines.txt` and the driver's own cache. |
| **Evidence** | Defines the A/B schema, cache and warm state, startup evidence, frame-log parsing and the partial host capture. It never invents a frame. | Emits the runtime's frame report, pipeline counts, exit line, HLE/GPU refusals and the library load/save counters. |
| **Lifecycle / failure handling** | Readiness checklist, one run at a time, a shared heavy-job lock, unique log and quit file, graceful stop, explicit missing-runtime errors and a visible tail. | Owns the guest lifecycle and its own failures; it exits, refuses an API or loses its GPU device. VORTEX surfaces the result but cannot make an unsupported runtime call succeed. |
| **Licensing / boundary** | Elvora source-available code. No VIctory code is linked or shipped. | GPL-3.0-or-later, separate process, upstream attribution and complete corresponding source kept beside the build. |

The practical conclusion is the same as the ranked transfer plan: most of the hard execution
technology already exists in VIctory. Elvora's gap is **policy, orchestration and evidence** —
exactly the VORTEX layer — not a second pipeline system.

## 3. ARCANE vs VIctory: the native internal engine and the old external engine

If "new internal engine" means the component that loads and executes guest instructions inside
Elvora, that component is **ARCANE**, not VORTEX. ARCANE is a clean-room native engine with a real
bring-up spine; VIctory is a mature external runtime that reaches playable titles first because it
runs the guest natively under Wine/Rosetta instead of interpreting it.

| Area | ARCANE | VIctory |
| --- | --- | --- |
| **Execution model** | Native x86-64 interpreter in Elvora, with an HLE boundary and a Metal-backed D3D12.X device path. The current native start is bounded and diagnostic: it executes guest code, creates the device and reports the exact stop, but presents no frame. | Runs the Xbox PE under CrossOver Wine plus Rosetta 2. No interpreter or JIT of its own; the host CPU executes translated Windows code. |
| **Loader / CPU** | Clean-room ELF/PE loader, overlay and relocation handling, guest thread and TLS setup, and an interpreter with ASTRIX metrics. It still needs broader support-DLL coverage and a JIT before it can carry retail titles. | `victory-loader::prepare` converts the title into a DLL and lets the Windows loader map it. TLS and thread attach/detach are redirected around that conversion. |
| **Graphics / shaders** | Metal-backed D3D12.X resources, queues, fences and a native Xbox GPU path; command-list recording and connecting guest frames to the Metal presenter are still bring-up work. A reusable Metal presenter already draws ARCANE's synthetic/software frames. RDNA shader blobs have a parser and scalar MSL scaffold, not a complete shader compiler. | D3D12 through Apple D3DMetal, or its own `d3d12.dll` over DXMT `winemetal`. GFX10/DXBC/DXIL is lowered to DXIL 6.6 and passed to Metal Shader Converter; console wave64 runs as two 32-lane waves. |
| **Memory** | Guest arena, unified heap and partial 64 KiB GDK heap semantics; memory ownership is native and explicit. | `xmem.dll` over host `VirtualAlloc2`, pagefile-backed physical pages, texture heaps, the shader arena and compiling workers. |
| **Filesystem / RPF** | Read-only package provider over the dump; it can expose files but has no complete RPF/RPF9 table-of-contents mounter. | Virtual drives, long-path handling and DirectStorage worker queues. It also has **no RPF/RPF9 table-of-contents decoder or mounter**; an archive is an opaque byte stream. |
| **HLE** | The Xbox HLE boundary exists for the native diagnostic, but coverage is deliberately narrow and refuses what it cannot implement. | Broad XMem, DirectStorage, GameInput, XGameRuntime and D3D12.X implementations, with explicit refusals where the API is unsupported. |
| **Evidence** | ASTRIX metrics, a staged native-start report and explicit stop reasons. There is a synthetic/software-frame presenter path, but no guest game-frame evidence yet. | Frame report, pipeline counts, exit line, HLE/GPU refusals and library load/save counters. |
| **Licensing** | Elvora source-available code, no GPL runtime linked into the app. | GPL-3.0-or-later at the user's separate external checkout; no VIctory code is linked into the app or shipped in this repository. |

**What ARCANE already does well.** It has a real loader, interpreter and guest-memory model rather
than a mock; its HLE boundary refuses unimplemented calls instead of pretending success; its
Metal-backed D3D12.X device path creates real resources and queues; and its native-start report
names the exact stop. That is the right foundation for a native engine, and it is why ARCANE is not
being replaced by VORTEX.

**Improvements for ARCANE.** These are engineering follow-ups, not claims that the native path is
playable:

1. **Close the support-DLL gap before widening the title set.** Track every unresolved import and
   HLE refusal by title, and make the native-start report say which DLL or call stopped it. A
   retail title should fail with a named missing contract, not a generic stop.
2. **Connect guest frames to the presenter and finish the command-list path.** The device,
   resources, queues, fences and a reusable Metal presenter exist; the next honest milestone is a
   recorded guest command list that reaches a present call and produces a guest frame. Until then,
   the presenter shows only ARCANE's own synthetic/software frames. Do not call the native path
   playable before that guest frame exists.
3. **Add an RPF/RPF9 table-of-contents reader.** The package provider can expose files, but a
   complete TOC mounter is still missing. Read the TOC, validate offsets and expose the archive as
   a read-only filesystem view; do not scan the whole archive for every lookup.
4. **Raise shader coverage from parser to compiler.** The RDNA blob parser and scalar MSL scaffold
   need a real DXBC/DXIL path, wave64 handling and a refusal for unsupported opcodes. Reuse the
   Metal Shader Converter boundary where it fits, without copying VIctory code into ARCANE.
5. **Add a JIT behind a measurement gate.** The interpreter is the safety net; a JIT is the path
   to retail performance. Gate it on a differential test against the interpreter and on ASTRIX
   evidence, not on a synthetic FPS claim.
6. **Keep the boundary testable.** Native-start, RPF reads, shader compilation and frame output
   each need a fixture and a refusal test. A native engine earns trust by making its stops
   reproducible.

## 4. What each side already does well

### VORTEX

- **Cache identity and manifests are real.** The Rust `elvora-vortex` crate hashes the title
  build, runtime executable, host, D3DMetal version and profile, and derives the cache digest
  and driver identity; `VXCacheLayout` places the cache outside the Wine prefix and keeps saves
  in the prefix. Rust quarantine (`vx-cache-quarantine`) moves an old identity aside rather than
  deleting it. Manifest key normalization, the first-pass cap and the SHA-256 fingerprint live
  in `elvora-vortex::manifest` behind `vx-manifest-build` and `vx-manifest-verify`. A
  persistent `vx-evidence-serve` helper answers manifest and frame-summary requests over one
  pipe, and Swift keeps only the sidecar model and file store. Host-library seal verification and the verified
  prebuild backup copies (size caps, symlink and overwrite refusal, copy, double SHA-256
  check) live in `elvora-vortex::prebuild` behind `vx-prebuild-library-verify` and
  `vx-prebuild-backup`. Pack archive discovery (canonical folder and symlink checks) and
  manifest/pack validation live there too, behind `vx-prebuild-pack-root` and
  `vx-prebuild-validate`. Warm preflight shares the same manifest checks through
  `vx-warm-validate`, and a missing backend for pack discovery is an error, not "no pack
  root". Runtime prebuild ledger parsing (streaming lines, CRLF, strict UTF-8 and the
  `selection`/`pipelines` summary grammar, with counts bounded to Swift `Int`) lives in
  `elvora-vortex::prebuild_log` behind `vx-prebuild-parse`. The partial-prebuild marker is
  written, cleared and read in Rust behind `vx-prebuild-marker`; parser and marker failures
  are reported as errors, not as missing data. The persisted prebuild result store
  (`vx-prebuild.json`: schema checks, terminal-state normalization, 32-record pruning, symlink
  rejection, cross-process locking and atomic replacement) lives in
  `elvora-vortex::prebuild_store` behind `vx-prebuild-store-load`, `vx-prebuild-store-record`
  and `vx-prebuild-status`; Swift keeps the result models, display helpers and its in-process
  write lock. The status classification rule lives only in Rust. Frame report parsing and nearest-rank summaries
  live in `elvora-vortex::frame_log` behind `vx-frame-log`; repeated summaries reuse the
  shared evidence helper (`vx-frame-summarize`), and the live overlay sends one batch of
  candidate report lines instead of one parser call per line. Frame summaries also classify
  slow report windows at 50 ms and 100 ms (count, percentage, longest consecutive run and
  median preparing/GPU times on slow windows), following the long-frame diagnostic thresholds
  in [VODKA](https://github.com/skuza-oss/vodka). The unit is the runtime's five-second report
  window; these diagnostics never claim a per-frame hitch rate. Older evidence without the
  fields still decodes and reports them as unavailable rather than zero. Frame parsing and summary calls
  throw when the backend fails, and the live overlay records that failure instead of showing
  an empty graph. Runtime log evidence (pipeline counters, the last `pipeline ahead summary`,
  RFC 3339 `frame presented` timestamps for startup, and the out-of-memory, thread-crash and
  GPU-failure signals) lives in `elvora-vortex::runtime_log` behind `vx-log-evidence`; callers
  that only need the failure flags use `vx-run-signals`. The app and CLI parse each finished log
  once for all of it; ANSI colour, field order, malformed values and GPU-cause precedence follow
  the old parser, and a backend failure is recorded as a limitation instead of hidden. An
  unreadable log sets `logUnreadable` on the run signals and stays out of clean history without
  claiming a crash. `VXPlay.Status` (build, console, host, title DLLs, missing DLLs, title exit,
  GPU failure and tail) is parsed in Rust behind the shared helper command `vx-play-status`;
  Swift keeps the status model and display only. File requests read the bounded head and tail
  window; live polls send the memoized head and incremental tail in one request. The bounded `prebuilt-pipelines.txt` index parser and the scoped
  warm done/bad ledger parser live in `elvora-vortex::evidence` behind `vx-prebuild-index`
  and `vx-warm-ledger`; both reject symlinked files and oversized inputs, and Swift keeps
  only the models and the UI. Cache reporting now runs in `elvora-vortex::report` behind
  `vx-cache-report`, `vx-cache-report-prefix` and `vx-library-mapped`: one bounded directory
  walk covers the shader and pipeline totals, the warm ledger, the prebuilt index and partial
  marker, the shared driver cache and the optional runtime log tail in one process; cancellation
  stops the scan, and a reporter failure is shown as an explicit report error instead of an
  empty cold cache. Runtime manifest inspection and selection live in `elvora-vortex::runtime`
  behind `vx-runtime-recorded`, `vx-runtime-inspect` and `vx-runtime-environment`; cache layout
  and state live in `vx-cache-layout` and `vx-cache-state`. Readiness, setup discovery, environment
  validation, one-lever tuning, title policy, cache-list migration, launch planning,
  pipeline-ahead decisions and storage reporting live in `elvora-vortex::launch` behind
  `vx-readiness`, `vx-setup-script`, `vx-environment-validate`, `vx-wide-list-count`,
  `vx-wide-lists-migrate`, `vx-pipeline-history-migrate`, `vx-title-policy`,
  `vx-tuning-automatic`, `vx-tuning-environment`, `vx-launch-plan`,
  `vx-pipeline-ahead-decide` and `vx-storage-report`. Resolution-governor, GPU-budget-ladder and
  tuning-state transitions live in `elvora-vortex::tuning` behind `vx-resolution-governor`,
  `vx-gpu-budget-ladder`, `vx-tuning-record-run`, `vx-tuning-record-pressure`,
  `vx-tuning-settle-resolution` and `vx-tuning-record-report`; warm limits and selection
  validation live in the same module behind `vx-warm-limit`, `vx-warm-workers`,
  `vx-warm-memory-limit` and `vx-warm-validate-selection`. Evidence comparison, A/B and single-lever
  evaluation, bootstrap intervals, version assembly and archive IO live in `elvora-vortex`
  behind `vx-evidence-versions`, `vx-evidence-compare`, `vx-evidence-latest-pair`,
  `vx-ab-evaluate`, `vx-ab-bootstrap`, `vx-single-lever-evaluate`, `vx-evidence-write` and the
  `vx-evidence-archive-*` commands. Swift keeps the DTOs, summaries, staging, process/lock/log
  lifecycle and UI formatting.
- **Preparation is bounded.** `VXWarmPolicy` delegates its cap and selection policy to
  `elvora-vortex::tuning`; it caps warm preparation at two workers (one after memory pressure)
  and a 4,096 MB resident budget. The selected prebuild path is capped to one
  verified shader archive and a 1 GiB scope; `--pack-root` exists in the runtime CLI.
- **The heavy jobs share one lock.** `VXPrepareRunner` acquires the same `plan.lockFile` that Play
  uses, and the GUI refuses warm/prebuild while a title is live. This is the right ownership
  model: one heavy job at a time on an 8 GB Mac.
- **Evidence is honest.** `VXStartupEvidence` derives time-to-first-frame from the runtime's own
  timestamped `frame presented` lines and the log creation time, not from a wall-clock guess.
  `VXFrameLog` refuses a log without frames, counts unmeasurable frames, and exposes warm-up
  trimming. `VXABPolicy` and `VXStartupEvidence` keep startup, host captures and steady-state
  claims separate.

### VIctory

- **It executes real title code.** The macOS route uses native x86-64 under Wine/Rosetta rather
  than an interpreter, which is why it can run a retail title where ARCANE's bring-up interpreter
  cannot yet.
- **It has the compiled-pipeline machinery.** The pipeline book, host-pipeline library, driver
  shader cache and selected prebuild are the mechanisms a cold-start improvement needs.
- **It has broad HLE and graphics coverage.** XMem, DirectStorage, GameInput, XGameRuntime,
  D3D12.X and the shader recompiler are real implementations, not stubs presented as success.
- **It records enough to be measured.** Frame lines, pipeline load/save counters and library
  mapped/loaded counts are the raw evidence VORTEX consumes.

## 5. Improvements for VORTEX

These are engineering follow-ups, ordered by how much they improve trust in the layer. None is a
performance claim.

1. **Expose one runtime capability descriptor.** `VXRuntimeManager` already verifies the build
   record, host, diagnostics setting and dirty source state before a launch. Surface that record
   as one descriptor beside the cache identity: runtime SHA-256, host (`d3d12`/`metal`), D3DMetal
   version, build record state and the selected cache layout. Today the information exists across
   the panel, log and build record; one descriptor makes a support report unambiguous.

2. **Audit every heavy-job entry point against the shared lock.** The GUI warm/prebuild path and
   Play use the same lock, but the lock must be mandatory for every CLI and internal caller too.
   A lock-contention error should name the holding PID/token and the job type, rather than
   surfacing a generic contention message that does not identify the holder.

3. **Put cache state into startup evidence.** `VXStartupEvidence` currently carries
   time-to-first-frame, the first frame offsets and the pipeline-ahead counters. Add the cache
   fingerprint, cache state (`cold`/`recorded`/`warm`/`partial`/`stale`), manifest count, warm
   made/bad counts and prebuild matched/built/refused counts. `VXABRun` already carries
   `cacheIdentity`, `peakResidentMB` and lever switches; the startup record should carry the
   preparation facts that explain the number.

4. **Normalize failure reasons in the panel.** `VXPlay.Status` reads build, console,
   host, title DLLs, missing DLLs and the title exit in Rust. It already carries an explicit
   out-of-memory or stopped-host-queue GPU failure; add a runtime refusal field so the panel
   does not require the user to infer it from the tail. Never turn a missing field into a
   successful run.

5. **Poll faster only where it matters.** `AppModel.pollVX` sleeps two seconds per tick, and
   samples the process tree every third tick. A 0.5 s poll for the first few seconds, then a
   return to two seconds, would give startup evidence the resolution it needs without forking
   `ps` five times a second for a ten-minute run.

6. **Keep the product name independent of upstream.** VORTEX names Elvora's layer; it does not
   rename VIctory, its executable, its environment variables or its GPL notices. This is what
   lets Elvora's UI and evidence stay stable while the upstream runtime changes.

7. **Do not duplicate VIctory internals.** VORTEX should not grow a loader, CPU, shader compiler
   or second pipeline cache. Its value is policy and evidence. The native execution alternative
   is ARCANE, a separate project with its own migration gates.

## 6. Improvements for VIctory

These are runtime-side changes. They belong in the vendored or user-supplied VIctory checkout;
VORTEX can measure them but cannot substitute for them. The ranked transfer plan and the code
references below are the evidence.

1. **Make the warm fingerprint include the driver.** `known::fingerprint()` hashes the translation
   and, only when `host::host()` is already initialized, the driver
   (`crates/victory-gpu/src/pipeline/known.rs`). `warm.rs` computes the fingerprint before any
   device exists, so a D3DMetal/driver update may not invalidate `warm-done.txt`. Initialize the
   host before fingerprinting, or fail explicitly when no host is available; otherwise a warm can
   be reused across a driver change.

2. **Fingerprint `warm-bad` entries and let `--again` retry them.** The bad file is written as
   `<key> <why>` and read with `l.split(' ').next()`, without a fingerprint
   (`apps/victory/src/warm.rs`). The filter is unconditional, so `--again` does not retry a bad
   key. Write `<fingerprint> <key> <why>`, skip only entries for the current fingerprint, and make
   `--again` bypass the bad set.

3. **Make `--selection` the primary warm path and preserve order everywhere.** `warm --selection`
   now reads a manifest, deduplicates, prints requested/known/skipped and keeps the manifest's
   order (`apps/victory/src/warm.rs`). That is the path VORTEX uses. The fallback `--used` path
   still reads `early-pipelines.txt` into a `HashSet` and sorts selected keys by key, not by the
   file's most-recent-first order. Preserve file order there too, or remove the fallback from the
   prepared path.

4. **Keep the scoped prebuild mandatory.** The selected prebuild now accepts `--pack-root` and
   refuses a scope above 1 GiB; it reads one verified archive rather than walking every file up to
   2 GiB (`apps/victory/src/prebuild.rs`, `main.rs`, `translate.rs`). Make that scoped path the
   only path VORTEX uses, keep the full-catalogue scan for maintainers who explicitly ask for it,
   and keep the “no shader pack found for pipeline selection” refusal rather than silently
   scanning a dump root.

5. **Cap warm workers by memory inside the runtime.** VORTEX already asks for two workers and a
   4,096 MB budget (`VXWarmPolicy`), but `warm.rs` still defaults to two thirds of the logical
   cores and has no memory cap of its own. A direct `victory warm` with no `--jobs` on an 8 GB Mac
   can start five workers. Either default the runtime to a memory-aware cap or print and enforce
   a refusal above the installed-memory budget.

6. **Make the timestamp contract explicit.** VORTEX's time-to-first-frame reader depends on RFC
   3339 timestamps on `frame presented` lines (`VXStartupEvidence`), while the generic
   `victory-core/src/logging.rs` setup does not configure a timestamp format. Specify the format
   as part of the runtime log contract, or keep the frame line's timestamp independent of the
   subscriber configuration. A startup measurement must never depend on an accidental default.

7. **Do not copy the wrong LARP defaults.** The ranked plan is explicit: do not retain 6,000 drawn
   PSOs resident, do not warm all ~84,000 created pipelines on 8 GB, and do not use five preload
   workers. The safe VIctory-side improvements are invalidation, ordering and bounds, not a larger
   resident cache.

## 7. Naming rationale and compatibility

**VORTEX** is an abbreviation, not a replacement for the upstream project's name. It expands to
*Virtualized Orchestration Runtime for Translated EXecution*. It describes the layer Elvora
actually owns: the orchestration around a virtualized Windows runtime, measured from the macOS
launcher. The Xbox platform is separate from the acronym: the exact letters are V-O-R-T-E-X.

It starts with **V**, not **A**, because the existing internal names already cluster on A:
**ARCANE**, **ARCAS** and **ASTRIX**. VORTEX also avoids implying that it is a native execution
engine; the native engine remains ARCANE.

The rename is deliberately **product-facing only**:

- `ConsoleEngine.vx` and its persisted raw value `"vx"` stay, so saved engine settings continue to
  decode.
- `VX*` Swift types and file names, l10n key names such as `engineVXDetail` and `xboxPlayVX`, panel
  row IDs such as `engineVX` and `performance-vx`, and capture methods such as
  `vx-process-tree-ps` stay as the legacy internal prefix.
- `VX_PERFORMANCE_MODE`, `VX_LOW_DETAIL`, `VX_GPU_BUDGET_LADDER` and `ELVORA_VX_*` stay as
  compatibility switches.
- Cache, log and Application Support paths under `Elvora/Victory` stay where they are; renaming
  them would orphan existing caches and evidence. No cache migration is claimed or required.
- The upstream **VIctory** name, `victory.exe`, `tools/macos/victory.sh`, `VICTORY_ROOT`,
  `VICTORY_*` variables, GPL notices and vendored source stay untouched.

Historical release notes keep the names that were current when they were written. In particular,
`docs/releases/0.7.0.md` records the ARCANE/VX identity split; it is history, not a current naming
guide. This document is the current naming reference.

## 8. Sources and evidence

- The ranked transfer plan **“VX on the 8 GB M3”** (the open planning document) supplies the
  manifest, warm/prebuild and 8 GB memory findings. Its implementation names remain `VX*` even
  though the product identity is now VORTEX.
- [`docs/performance-lab.md`](performance-lab.md) — the measurement-first protocol, current
  evidence and the limits of the 8 GB menu/loading runs.
- [`docs/gta6-frame-measurement-2026-12-05.md`](gta6-frame-measurement-2026-12-05.md) — the
  measured frame and pipeline counts used by the preparation plan.
- [`docs/victory-elvora-engineering-audit-2026-12-03.md`](victory-elvora-engineering-audit-2026-12-03.md)
  — VIctory's loader, HLE, graphics, shader and licensing boundary.
- [`docs/xbox-architecture-alignment-2026-12-03.md`](xbox-architecture-alignment-2026-12-03.md)
  — the native/VIctory execution comparison and the decision to keep ARCANE native.
- Code references: `elvora-launcher/Sources/ElvoraCore/ConsoleEngine.swift`, `VXPlay.swift`,
  `VXRuntimeManager.swift`, `VXCacheIdentity.swift`, `elvora-launcher/rust/vortex/src/cache.rs`,
  `VXWarm.swift`, `VXStartupEvidence.swift`,
  `VXPerformance.swift`, `VXPrepareRunner.swift`; `elvora-launcher/Sources/Elvora/PerformancePanel.swift`
  and `AppModel.swift`.

## 9. Non-claims

- No FPS, frame-time, memory, CPU or GPU improvement is claimed. The measured evidence remains the
  menu/loading A/B in [`performance-lab.md`](performance-lab.md); the 8 GB M3 is below VIctory's
  documented memory range.
- No native VORTEX frame exists. VORTEX does not render. ARCANE has a bounded native start but no
  presented frame yet.
- No VIctory source was renamed, copied into Elvora, or linked into `Elvora.app`.
- The release app is ad-hoc signed, not Developer ID signed or notarized; that is unrelated to the
  engine comparison.
- The improvement list is a plan. Each item needs its own test and measurement gate before it can
  be called a win.
