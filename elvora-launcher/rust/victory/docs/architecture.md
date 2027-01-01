# Architecture

```
 user's files (outside repo)             VIctory
 ───────────────────────────             ─────────────────────────────────────────
 game assets ──────────────────────────► victory-pipeline + victory-game
                                         (victory-formats, victory-shader)
                                                    │
                                                    ▼
                                         cache_dir: converted data
                                                    │
 game executable ─► victory-loader ────► title code (native x86-64)
                    prepare, map, bind      │ imports
                                            ▼
                                         victory-hle ── host Windows (shared APIs)
                                            │ D3D12.X
                                            ▼
                                         victory-gpu ─► host D3D12
                                            │ shaders at pipeline creation
                                            ▼
                                         victory-shader ◄─► cache_dir
```

Shaders are translated when the title creates a pipeline, from the bytes it
passes, wherever it loaded them from (executable, archive, memory).
Converting them ahead of time from files is only a warm-up.

## Crates

| Crate | Role |
|-------|------|
| `victory-core` | config, asset-policy guard, logging |
| `victory-pe` | read-only PE32+ and import-library analysis |
| `victory-loader` | prepare, map, bind and start the title image |
| `victory-hle` | console API implementations, host pass-through policy |
| `victory-gpu` | D3D12.X objects, command lists and GPU memory → host D3D12 |
| `victory-shader` | Xbox shader containers → host shaders |
| `victory-formats` | the GPU's texture layouts (sizes, tiling, detiling), BCPack, audio codecs |
| `victory-pipeline` | converter trait, content-addressed cache |
| `victory-game` | the title-specific formats, build identities, hooks |
| `apps/victory` | command-line front end |
| `xtask` | asset-policy check, git hooks |
| `tests/fixtures/hle-probe` | a stand-in "title" (our own code) for loader tests |

Everything except `victory-game` is platform-level and can be tested with
any Xbox Series title.

## Import resolution

For every `dll!function` the title imports, in order:

1. our implementation in `victory-hle::modules` (always wins);
2. the host's own function, if `HostPolicy` allows that DLL;
3. an export of a DLL the title ships beside its executable, mapped like
   the executable (only DLLs neither of the above serves);
4. a generated stub that names the import when called (`--unimplemented
   trap` breaks into the debugger and aborts; `zero` logs once and returns 0).

`LoadLibrary*` of a console-only DLL we implement (e.g. `xgameruntime.dll`)
returns a pseudo handle; `GetProcAddress` on it finds our functions.
`LoadLibrary*` of a title DLL returns its mapped image, mapping it first if
nothing imports it. By name, as by import, a title gets only host DLLs
`HostPolicy` passes through, and `GetProcAddress` on one returns our
override where import binding would.
`QueryApiImpl` hands out our runtime objects by provider and interface id
(`victory-hle::modules::xgameruntime` lists the areas); online areas answer
as an offline console. Game saves are files under `VICTORY_DATA_DIR`.

Title storage is a drive on the console, and titles build paths on that.
`victory-hle::modules::files` binds every path-taking title import
(kernel32 and the C/C++ runtime) and rewrites paths on a virtual drive to
the host folder behind it; persistent local storage is one such drive over
a folder under `VICTORY_DATA_DIR`. Other paths reach the host unchanged.

An exe's code reaches its static TLS as slot 0; mapped as a DLL it gets
another slot, so the loader redirects those loads (`victory-loader::tls`).
`victory run --execute` installs a crash reporter that names faults as
`module+rva` and unwinds the faulting thread's stack
(`victory-loader::crash`).

`victory census` shows this classification without running anything (it
does not map title DLLs; `victory run` without `--execute` does).

## Shadow memory

Title buffers are title memory, which the host GPU cannot read. `victory_gpu::shadow`
gives the GPU a shadow of each title buffer a draw uses: either a whole host
copy or a range of one (a window), materialised on demand.

Small buffers (below `LARGE`, 16 MiB) get one persistent host buffer of their
size on first use, as before. Large buffers are not copied whole: `register`
keeps only their metadata (start, length, whether ranges serve them) and
`decide` marks a large buffer as range-served for its whole life. The grid is
4 MiB (`WINDOW`; `VICTORY_WINDOW_KB` can cut sized asks to 64 KiB–4 MiB).
Each ask (`find`, `find_view`, `find_any`) is answered by the window table
(`LOOSE`, `loose_in`), one host buffer per 4 MiB cell of the title's address
space or a span over the cells an ask crosses, shared by every ask inside it
and reused while a list or a slot holds it. `crate::inplace` still opens
title memory in place where it can (no copy at all). `VICTORY_SHADOW_WHOLE=1`
restores whole copies for large buffers (comparison and fallback only).

Part 5 defines the windows:

- a cell window is 4 MiB aligned on the title's address space (the 4 MiB grid;
  a sized ask may use a finer grid with `VICTORY_WINDOW_KB`, root views stay
  on 4 MiB cells). A range inside one cell is served by that cell's window;
- a request that crosses a window line (a cell boundary) is served by each
  cell it touches, or, when no cached window holds it, by one contiguous span
  of the touched cells (`len > grid`): a temporary contiguous representation
  for one GPU view that needs one address. A span is counted as a cross-window
  ask (`cross_window`, `spans`, `span_bytes`) and each touched cell is counted
  as a hit (a cached window already holds it) or a miss;
- a cached window that already holds the whole ask is reused for it
  (`covering`, the smallest such window). This covers unaligned asks, partial
  overlaps and a cell window under a smaller ask. A root view takes its cell
  window when cached, else a cached window that holds its cell (a span); it
  never makes a new window over a cached one. At most 256 keys behind the ask
  are scanned;
- a new window supersedes the cached windows it wholly contains (a cell
  window under a new span): they leave the table, are marked invalidated
  (`Shadow::invalidated`) and are counted (`stats::invalidated`); holders keep
  their bytes alive until the submission watermark passes (`host::retire`). A
  cached window the new one only partly overlaps stays cached: two spans that
  share a cell, or a finer-grid window inside a span, do not evict each other,
  so alternating asks reuse them instead of allocating and copying a window
  every time. Windows that only partly overlap duplicate their shared bytes
  while both are cached;
- root views (asks without a length, `len <= 1`) stay inside the ask's 4 MiB
  cell or a cached window that holds it: a large title buffer is never copied
  whole for them. The Wine title run showed why: its 174 MiB buffer asked
  through root views made two tail windows of 180 MiB at once and another per
  new address. With `VICTORY_WINDOW_TAILS=1` a root view may take a tail inside
  its cell. The root view's descriptor ends at its window's end (the cell
  boundary, unless an existing span covers the cell), so a title shader that
  read past the cell through one root view would now read zero or lose writes;
  the startup-screen run cannot check that;
- every window names its parent title buffer (`Shadow::parent`: resource and
  buffer start). Unregistering that buffer takes its windows out of the
  table at once (`forget_windows`), and windows made outside any buffer that
  overlap the range go too; a later buffer at the same addresses makes fresh
  windows and cannot be served stale bytes;
- cell windows that leave the table or are dropped with nothing holding them
  go into a small slot pool (`SLOT_POOL`, at most 8 buffers) and are reused
  for later windows of the same size (`slot_pool_take`), so a dropped and
  remade cell window costs no new host allocation. Pooled bytes are counted
  apart from live allocated bytes (`pooled`, `pooled_bytes`); a pooled buffer
  stops being a live shadow buffer until it is reused.

Each window carries its metadata: the window flag, its parent buffer, start,
length and allocated capacity, an allocation identity (`Shadow::id`), the
range asked of it (`asked`: lowest address, highest end), the last use tick
(`used`), its GPU state and write state (`pending`, `flights`, `before` and
the optional card side), its lifetime (the `Arc<Shadow>` strong count and
`host::references` on its buffer) and the invalidation flag.

The memory kinds stay apart:

- original title memory: the ranges `register`/`unregister` names on the
  title's own address space; a reference alone copies nothing;
- shadow metadata: `Entry` (start, end, `windows`), window keys
  `(start, len)` and `Shadow` fields; no bytes;
- materialised host ranges: windows (`Shadow` with `window`; cell windows and
  spans), pooled slot buffers (no shadow until reused) and per-view copies
  (`exact`); host bytes are allocated only when a range is asked for;
- GPU-visible resources: the host buffers shaders read (`Shadow::buffer`,
  `Shadow::gpu` address) and, where the card options are on, their card sides;
- cached data: the before-submission snapshots (`before`, `crate::land`; kept
  between submissions only with `VICTORY_KEEP_SNAPSHOTS=1`).

Refresh and write-back stay per shadow: the 64 KiB pages the title wrote since
the last copy come from title memory before a submission (`Shadow::update`),
and ranges shaders write go back after it (`Shadow::gpu_writes`,
`Shadow::copy_back`). A window holds one grid cell or a span of cells; the
pages copied are those the range covers, and the rest is zeroed host memory
until asked for (`window_use` with diagnostics). A view of a range-served
buffer gets a window of the range the view reads (`find_view`).

Lifetime: every window or copy is an `Arc<Shadow>`; lists, descriptor slots
and the pass over the heap hold it while they name it. A window removed from
the table is marked invalidated but keeps its bytes while anything still holds
it; a superseded window or one whose buffer unregistered is `host::retire`d,
so its buffer is released only after the GPU work that named it is done (no
use after free). Idle windows are let go by `let_go_idle`; title memory given
up or remapped lets in-place views go (`in_place_let_go`). Ranges are
validated before use: an empty range, one whose rounded end would pass the top
of the address space (`loose_in`), or an ask or view past its buffer's end
(`find`, `find_view`) is refused, and a `debug_assert` checks that every
window handed out holds its ask.

Diagnostics (`shadow::stats`, logged once a second by `host::Meter::frame` as
`shadow memory:` when anything happened): title buffers newly served by
ranges and logical KiB served by ranges of KiB registered (`logical_bytes`,
`range_logical_bytes`); whole copies made and KiB allocated; range asks of
range-served buffers, windows materialised and KiB allocated, window hits
reused, invalidated (count and KiB); KiB released; allocation failures; live
shadow buffers (whole copies, windows and view copies together) and KiB
allocated; then the Part 5 counters: window requests and KiB asked
(`window_asks`, `asked_bytes`), cross-window requests, spans and their
contiguous KiB (`cross_window`, `spans`, `span_bytes`), cell hits and misses
(`cell_hits`, `cell_misses`), KiB copied from title memory on refresh
(`copied_bytes`), active windows cached in the table now (`active_windows`), slot buffers
reused and their KiB (`slots_reused`, `slot_bytes`), and KiB pooled in how
many buffers (`pooled`, `pooled_bytes`). `copied_bytes` counts the copies of
`Shadow::copy` (the host refresh path); the opt-in card-window fetch paths are
not counted.
Logical sizes and allocated host capacity are named apart, and allocated is
not called resident (no resident reading is taken). The `copystat` memory line
still reports live copies and bytes from `LIVE`.

Measurements (D3DMetal under Wine, `measure_shadow_memory`, ignored by
default):

- `host.shared_buffer` allocation and map, mean of five: 64 KiB 464 µs, 1 MiB
339 µs, 4 MiB 1,224 µs, 16 MiB 908 µs, 64 MiB 2,464 µs. This is why small
buffers keep whole copies and `LARGE` is 16 MiB: a small whole copy costs
about one window allocation, while a 16 MiB buffer is four windows and its
whole copy is one allocation and one offset space.
- Representative 4.25 GiB set of 20 title buffers (4 × 512 MiB, 4 × 256 MiB,
8 × 128 MiB, 4 × 64 MiB), one 64 KiB range asked in each and a second in
four: 24 cell windows materialised (98,304 KiB allocated, 2.2% of the
4,456,448 KiB logical), 0 whole copies; all 24 first asks in 19.6 ms; a
reused window ask 0.058 µs; 2,024 range asks counted and 2,000 reused window
asks; after unregister 0 windows stay in the table, 24 are invalidated
(98,304 KiB), and after the holders are dropped and the submission watermark
passes: 0 KiB live allocated, 65,536 KiB released and 32,768 KiB pooled in 8
slot buffers (the pool keeps at most 8 buffers); 0 KiB copied from title
memory because the asks alone copy nothing until a refresh.
- Wine title run (D3DMetal, 240 s): 1,098,997 KiB (1.05 GiB) of title buffers registered at the end; the one large buffer (174 MiB) was served by ranges (178,176 KiB), with 0 whole copies of it and 45 small-buffer whole copies in all (24,768 KiB). 36 windows were materialised in all (159,744 KiB: 33 cell windows and 3 spans of 8 MiB), 114,300 window hits were reused, 3 cross-window requests made 3 spans (24,576 KiB) with 2 cell hits and 4 cell misses, 4 windows were invalidated (16,384 KiB), 2 slot buffers were reused (8,192 KiB), 0 KiB pooled at the end and 0 allocation failures. Live shadow buffers peaked at 81 (179,433 KiB allocated, not resident), with 32 windows cached at the end; 0 KiB was released. 114,336 window requests asked 62,178,598 KiB (about 59 GiB) and 8,045,538 KiB (about 7.7 GiB) were copied from title memory on refresh. The title stayed at 30.0-30.6 fps with 13 draws a frame on the startup screen, then moved past it into a scene change (6-12 draws a frame, 15.4-31.5 fps, compute shaders compiled) where the spans appeared; at the end it slowed to 0.3 fps (3,932.8 ms) at 5 draws and 1.4 fps (729.1 ms) at 3 draws while 11 mesh shader pipelines failed to compile under Wine/D3DMetal and were marked no-op, and the 240 s timeout ended the run before a playable world. The window was not viewed: the startup screen and the world-load stages (Prestream) are not confirmed, and the 4.5 GB host-copy baseline is not comparable because the world was not reached.
- The GTA VI world-load diagnostic baseline this targets: host copies of title
memory 306 MB → 4,469 MB (about 4.5 GB), card memory 1,752 MB → 6,201 MB
(about 6.2 GB), host textures 713 MB, pool 384 MB, RAM shortfall up to
1,395 MB, the Metal `required > max` warning and the Prestream stage. None of
these was re-measured in-game: the 4.25 GiB measurement above is synthetic (it
does not refresh from title memory; the addresses are not backed by title
memory), and the world-load growth and the Prestream stage were not reproduced
in the Wine title run.

Limits: a span duplicates the touched cells' bytes while it is alive (wholly
contained cell windows leave the table, holders keep theirs until retired),
and two windows that only partly overlap (two spans sharing a cell) duplicate
their shared cell while both are cached; covering reuse scans at most 256 keys
behind the ask; the slot pool keeps at most 8 buffers (32 MiB for 4 MiB cells)
and releases the rest; a root view's descriptor ends at its window's end (the
4 MiB cell boundary, or an existing spanning window), which bounds what a
shader reaches through that view; windows are
4 MiB cells unless `VICTORY_WINDOW_KB` is set, so one small range allocates
4 MiB of host capacity, of which only the pages read are copied; per-view
`exact` copies are unchanged; an allocation failure is counted and the ask is
refused (`None`, as before); no resident memory is measured; card-side copies
of windows stay opt-in (`VICTORY_CARD_WINDOWS_MB`, `VICTORY_WINDOWS_BAR_MB`).
Part 5 does not add an adaptive memory-pressure policy (Part 6), command-list
splitting, crash recovery or unified GPU diagnostics; the GTA VI world scene
was not reached in the Wine title run.

### Adaptive memory management (Part 6)

> Part 10 adds unified-memory admission against the card target for host and
> GPU reservations (see below), and drops empty texture-pool spares to zero
> near/over the target or when RAM is short.

`victory_gpu::mem` builds on Parts 4–5. It keeps a unified accounting of the
memory the host already allocates, detects memory pressure in four states, and
changes allocation and cache decisions with the state. Accounted bytes are the
layer's own counters (disjoint buckets, allocated capacity); they are not
resident or wired memory, and the Metal/D3DMetal figures the system reports are
named as the system's count.

Accounting (`mem::accounted`) counts every byte in one bucket: host shadow
buffers (`ALLOCATED` less the visible card sides), the visible buffers of
carded copies and windows (`CARD_BYTES[0]`, `WINDOW_CARD_BYTES`,
`WINDOW_MAPPED_BYTES`), the "before" twins (`CARD_BYTES[1]`), the CPU-side
("shared") buffers of carded copies and windows (`CARD_STAGING`), direct
title-filled host texture copies and tile heaps (`resource` and `tiles`),
render-target, depth and twin
host textures and the twin copy-through buffer (`RENDER_TARGET_BYTES`),
compute buffers (`ambient` stand-in cells and points, `texture` alias copy
buffers), indirect command buffers (`host` list budgets, scratch and batches),
the staging pool (host), the slot pool (host), the texture pool (card) and
retired shadow buffers awaiting GPU completion (`PENDING_RETIRED`). A carded
shadow's visible bytes are counted once under the GPU, never also as host
shadow; totals are checked sums (no wrap). `pending_retired` is the part of
the live shadow buckets retired and awaiting GPU completion: it is reported
apart and is not added again in `committed()` or the unified share. Direct
title-filled host textures that are not cut from a pool block and tile heaps
count in `host_textures`; pooled copies count only in `texture_pool`;
render-target, depth and twin host textures that are not title-filled or
pooled, and the twin copy-through buffer, count in `render_targets`; compute
and indirect buffers count in `compute` and `indirect`. Pipeline objects and
GPU textures outside those buckets have no bucket here and enter pressure and
limits only through the system's card count. Logical sizes stay in the
`shadow memory:` line; the adaptive line reports allocated capacity. A ring of
64 events records allocation, free, reuse, eviction, reclamation and refusal
events with their owner category (shadow, card, host texture, render target,
compute, indirect, pool, staging, slot pool and admission); filled host
textures, tile heaps and pool blocks record alloc/free events, and non-filled
host textures and twins record render-target events; it is written only on
real allocations, frees, evictions, reclamations and refusals, not on cache
hits.

Pressure (`mem::tick`, once a second from `host::sweep`) is one of NORMAL,
ELEVATED, HIGH and CRITICAL. Signals: the card budget's use by the system's
count and the accounted unified total against physical memory (where memory is
unified), both with hysteresis; `residency::pressured` raises ELEVATED; RAM
shortfall (`resource::ram_excess_now`) raises HIGH; `residency::critical_commit`
or a shortfall of `VICTORY_MEM_RAM_CRITICAL_MB` (default 256) raises CRITICAL.
Entry thresholds are `VICTORY_MEM_ELEVATED_PCT` (65), `VICTORY_MEM_HIGH_PCT`
(78) and `VICTORY_MEM_CRITICAL_PCT` (88) percent of the card budget or of
physical memory; a state is left only `VICTORY_MEM_HYSTERESIS` (5) points
below its entry. A rise is immediate; a fall also needs five consecutive lower
one-second observations (`settle`, four seconds of de-bounce), because in the
Wine runs the RAM-shortfall signal jumped between 0 and about 400 MB from one
second to the next and flapped CRITICAL/ELEVATED before this. Transitions are
logged once with the signals. The card budget is never simply lowered;
`recommendedMaxWorkingSetSize`
(the card budget/target here) is not treated as the kernel's `maxWired` limit,
and no wired-memory measurement is available through D3DMetal.

Policies per state (`mem::Policy`):

| Decision | NORMAL | ELEVATED | HIGH | CRITICAL |
| --- | --- | --- | --- | --- |
| smallest buffer copied whole | 16 MiB | 8 MiB | 4 MiB | 4 MiB |
| slot-pool buffers kept | 8 | 4 | 2 | 0 |
| pressure eviction, idle time | none | 8 s | 1.5 s | any age, at once |
| most windows evicted per sweep | 0 | 8 | 16 | 32 |
| empty texture and staging pool blocks | kept | kept | kept | trimmed each sweep |
| admission classes refused | none | Optional > 64 MiB | Optional; Cached > 16 MiB; Temporary > 8 MiB | Cached, Optional, Temporary |

The existing `VICTORY_SWEEP` idle sweep (`let_go_idle`) still runs and now also
refuses dirty windows (`dirty_without_writeback`). `evict_pressure` takes
cached windows least recently used first, only when nothing but the table
holds them (`Arc` count 1, one host reference), they are not invalidated, have
no place and are not dirty (no un-written-back data; neither dirty nor
pending/flights), and at most the state's count. Each one is marked
invalidated and retired through the existing submission watermark, so a holder
or GPU work that named it keeps its bytes until completion, no global GPU
synchronisation is added and no invalidated window is handed out. Its buffer
goes to the slot pool (up to the state's cap) or is released when the last
holder drops; slot-pool trimming and `pool::trim_all` release buffers at once.

Admission (`mem::reserve`) runs before a new whole copy, window buffer, view
copy or card side is allocated (never on a cache hit or reuse). Under one
mutex it checks the state's policy gates, accounted memory plus outstanding
reservations, and for the card's own memory the card target (budget for
essential and pending work). Limits: physical memory from
`GlobalMemoryStatusEx` less `VICTORY_MEM_RESERVE_MB` (default total/8, clamped
256 MiB–2 GiB); Essential and Pending may use the reserve up to physical
memory, so a machine already over its target can still load. Requests over
`i64::MAX` bytes are refused as overflow. A refused reservation makes one
bounded reclamation pass and retries once only when something was released
immediately; only a Budget or CardBudget refusal reclaims (Policy and Overflow
do not), and it never loops. Reclamation's window eviction tries the window
table's lock (`try_write`) rather than waiting: a refusal raised inside
`loose_in` already holds that lock and blocking there would deadlock; when the
table is busy the pass evicts nothing. `by_address` reserves twice its length
(CPU side plus visible buffer). The returned `Ticket` releases the reservation
on drop, after the owner added the allocation to its books. `mem::reserve` is
called before shadow allocations and card sides, host-texture and twin copies,
render-target host textures, texture and staging pool blocks, tile heaps,
compute buffers (ambient buffers and alias copy buffers), indirect budgets,
scratch and batches, and card budget resources. Pipeline objects and GPU
textures outside those buckets keep their existing budgets and gauges and do
not pass through it. Refusals are recoverable (`Option`/`None` or
`Result<_, Refusal>`, and the same slot can be retried): the first 16 and then
every 64th log the exact resource, size, need class, space, reason (pressure
policy, accounted memory limit, card budget limit, arithmetic overflow),
pressure state and card figures.

Diagnostics: `host::Meter::frame` logs an `adaptive memory:` line once a second
when its key changed (state, percentage, committed/reserved totals, transitions,
admissions, rejections, evictions, reclaimed bytes, cached windows, pooled
buffers): pressure state, thresholds and transitions; accounted host and GPU
buckets; pending retired and outstanding reservations; window cache and slot
pool occupancy; eviction and reclaim counts and failures; admissions, attempts,
rejections by reason and deferred count; the system card budget/target/in-use
count ("system count, not a wired-memory measurement"); admission latency and
host shadow buffer allocation latency (shared-buffer alloc+map); and events
recorded. Its change key includes separate host/GPU reservations, evicted
bytes, failed reclamation attempts and cached window bytes. `shadow memory:` and the existing
lines are unchanged.

Measurements (D3DMetal under Wine; `measure_adaptive_memory`, ignored by
default, final run):

- Accounting snapshot 21 ns/call (20,000 calls); admission core (`Book`, no
  lock or system query) 7 ns per reserve+release; real `reserve`+release of
  64 KiB 2.48 µs per call, 256/256 admitted. 16 fresh 4 MiB windows 743.3 µs
  each under Wine (709–1,311 µs across runs), a reused window hit 0.036 µs
  (2,000 hits), 64 MiB materialised. The final accounting print: host
  69,632 KiB (57,344 KiB of it pending retired, reported apart and not added
  again), committed 69,632 KiB. NORMAL and HIGH evicted 0 (fresh windows
  kept); CRITICAL evicted 14 windows (57,344 KiB), keeping 2 held windows; one
  evicted window was rematerialised later (4 MiB churn, 3 cached); after the
  submission watermark 8 buffers (32,768 KiB) were pooled and a CRITICAL
  reclaim pass released them at once; 15 evictions (61,440 KiB), 32,768 KiB
  reclaimed in 1 pass, 0 failed reclamation attempts.
- Final Wine title run, 240 s, final build after all Part 6 fixes (D3DMetal):
  stayed on the startup screen at 30.0 fps, 13 draws a frame. 1 pressure
  transition: NORMAL -> ELEVATED (22:39:40, 15 % card use, host pressured,
  RAM short 0 MB, 2,159 MB available), ELEVATED for the rest; no CRITICAL
  this run. 8 admissions of 8 attempts, 0 refusals, 0 evictions, 0 invalidated
  windows, 8 windows cached (32 MiB), 0 allocation failures, 0 reclamation
  passes. Last adaptive line: accounted host 987 MB (32 MB shadow, 891 MB
  host textures, 64 MB staging pool), GPU 640 MB (texture pool), of which
  0 MB retired, 0 MB reserved; system card count in use up to 2,021 MB of
  the 5,461 MB budget (target 5,120 MB); admission mean 51.12 µs (max
  350 µs), shadow allocation mean 1,197.1 µs (max 3,705 µs); 8 events
  recorded. Registered title buffers 1,049,661 KiB; live shadow buffers
  peaked at 8 (32,768 KiB); 0 mesh shader errors. The run did not reach the
  scene change or a playable world.
- Earlier Wine title runs: 240 s of the same policy before the
  accounting/deadlock fixes: 3 transitions (CRITICAL at RAM short 411 MB,
  back to ELEVATED 9 s later, held through a short dip by the five-tick
  de-bounce), 8/8 admissions, 8 windows (32 MiB), reclaimed 448 MB in 3
  passes from empty pools, accounted host 829 MB (32 MB shadow, 797 MB host
  textures), GPU 512 MB (texture pool), system card count up to 1,876 MB,
  admission mean 57.62 µs, shadow allocation mean 1,095.1 µs. 240 s before
  `settle`: 5 transitions, CRITICAL at RAM short 663 MB and again at 591 MB
  with critical commit, 8/8 admissions, 8 windows (32 MiB), reclaimed 384 MB
  in 3 passes, system card count up to 2,132 MB. 420 s before `settle`: 15
  transitions, several 1 s apart (RAM shortfall / critical commit
  flickering), 9/9 admissions, 9 windows (40 MiB), reclaimed 256 MB in 2
  passes. 300 s with the two-tick `settle`: 37 transitions still, because
  1–3 s RAM-shortfall gaps (0 <-> ~416 MB) fell and rose again; the five-tick
  de-bounce followed. None reached the scene change. Compared with the Part 5 baseline (240 s,
  v0.4.0: live shadow peak 179,433 KiB, 36 windows materialised, 3 spans; it
  reached a scene change only in its final seconds and ended at 0.3–1.4 fps
  with 11 mesh shader compile failures), the Part 6 runs stayed at the startup
  screen (up to 40,960 KiB live shadow, 0 whole copies of the large buffer,
  0 allocation failures), so the scene-change peaks are not comparable.

Limits: accounted bytes are Elvora's own counters (allocated capacity,
disjoint buckets for shadow memory, host texture copies, render targets,
compute and indirect buffers, the staging, slot and texture pools, with
retired shadows reported apart), not resident or wired memory; pipeline
objects and GPU textures outside those buckets are not bucketed and enter
pressure and limits only through the system's card count. `mem::reserve` is
called by shadow and card-side allocations, host-texture copies, pool blocks,
tile heaps, render targets, compute and indirect buffers, and card budget
resources. No Metal wired-memory measurement is available through
D3DMetal, and the system card count, budget and target are named as the
system's figures, not `maxWired`. The
4.5 GB host copy, 6.2 GB card, 713 MB host texture, 1.5 GB RAM shortfall and
`required > max` baselines were not reproduced in-game: the Wine runs never
reached Prestream or a playable world, and no `required > max` error was seen.
`Need::Frequent` and `Need::Temporary` are admission classes exercised by
tests and ready for callers; existing allocators pass Essential, Cached and
Optional. Card-side copies (off with `VICTORY_CARD_BUFFERS=0`) and the
opt-in card windows/bars held 0 MB in the title runs; their reservation is in
place (taken before their gauges are touched, so a refusal leaves them
unchanged). Event entries name a category and bytes, not addresses. A floor
that stays high for one one-second tick raises the state at once and a fall
needs five lower ticks. Part 6 adds no command-list splitting, cross-queue
crash recovery or GPU diagnostics beyond these memory counters.

### Adaptive command submission (Part 7)

A submission is prepared under the host's one submission lock, its runs are
put on a flat list array (each run is an optional prelude list followed by
its own list), the array is cut into parts, and each part goes to the host
queue with `ExecuteCommandLists`. One `Signal` on the host fence follows the
last part; the synchronous path then registers the fence event and waits;
the late path (`execute_late`/`execute_parts` → `Sent`/flight) returns
without waiting and is settled later on the existing fence. D3DMetal makes a
Metal 4 commit of each `ExecuteCommandLists` call, and the wired memory a
commit needs grows with what that call holds.

**Sizing policy.** `mem.rs::Policy` has a `submission` field per pressure
state with limits for title runs, command lists, commands, resource
references and estimated payload bytes (0 means no limit):

| Pressure | Runs | Lists | Commands | Refs | Estimated payload |
| --- | ---: | ---: | ---: | ---: | ---: |
| NORMAL | 0 | 16 | 4096 | 1024 | 256 KiB |
| ELEVATED | 0 | 8 | 2048 | 512 | 128 KiB |
| HIGH | 0 | 4 | 1024 | 256 | 64 KiB |
| CRITICAL | 1 | 2 | 512 | 128 | 32 KiB |

Estimated payload is `commands × 64 B + refs × 16 B`. The payload cap is the
primary budget and binds before the command and reference caps when
references push the estimate over it (for example NORMAL's 4096 commands +
1024 refs estimate 272 KiB, above its 256 KiB cap); a test checks this.
These constants are sizing estimates for Metal command preparation, not
measured descriptor sizes; the estimate is never reported as measured wired
memory. Commands are the recorded
draw/dispatch/copy/clear/resolve/barrier/indirect count already
kept by `HostList::commands()`. Resource references come from
`HostList::resource_refs()`: deferred copies, uploads, plane uploads, kept
host objects, textures, writes, read-backs, texture backs, texture states,
twins and a made prelude; they are a structural count, not every descriptor
a command binds, and large copy/upload byte sizes are not included in the
estimate. Every submitted list counts in these sizes: a run's size includes
its own list plus its optional prelude list (with the prelude's commands and
references reported separately so a two-list run can be split accurately),
and internally recorded card-steps and card compare check lists are counted
as runs of their own. If two or more earlier submissions are outstanding (four:
two states) or Part 6 has an allocation reservation outstanding, sizing
steps one pressure state more conservative. Environment overrides are
`VICTORY_SUBMIT_RUNS`, `VICTORY_SUBMIT_LISTS`, `VICTORY_SUBMIT_COMMANDS`,
`VICTORY_SUBMIT_REFS` and `VICTORY_SUBMIT_PAYLOAD_KB` (0 = no limit for that
field); `VICTORY_SUBMIT_ADAPTIVE=0` restores the static Part 5 policy of 16
lists and 4096 commands with no run/ref/payload cap.

**Splitting algorithm.** `submit::plan` walks the runs in recorded order and
accumulates a part. A part ends before a run when the title's own cut
(`parts`) says so or when adding the run would exceed any limit. Cuts only
start at existing list indices, so command order and resource barriers are
unchanged. A two-list run (its prelude followed by its own list) that alone
exceeds a limit is cut between the prelude and the list: the prelude's
transitions stay in their own earlier part and its own list follows in the
next part. Any other oversized run, including every single closed host
command list, is an atomic part of its own at submission time and is
counted as an oversized atomic run; `Host::submit` never splits inside a
closed host command list. Small submissions fit all limits and produce an
empty cut list, so no extra call is made. Empty parts issue no
`ExecuteCommandLists` call. The single fence `Signal` after all parts is
unchanged, so every accepted submission has one completion value and the
existing fence/event wait.

**Recording-time splitting.** `list::split_check` runs at the entry of each
top-level title recording call before it records into the current host list.
When the current segment has reached the submission limits (commands,
resource references or estimated payload) and `draw::State::splittable()`
holds (no open query pair, no indirect clamp window or batch), the segment is
closed and moved to `List::earlier`; a fresh host list continues recording.
`draw::State::replay` sets topology, targets, viewports, scissors, blend
factor, stencil reference and depth bounds on the new segment at once, resets
the host pipeline/root/heap caches so the next `bind`/`prepare_for` replays
the pipeline, root signature, descriptor heaps, root arguments, vertex and
index views, and clears the new segment's indirect window/batch. Splits
happen only between complete title calls; render passes, query begin/end
pairs, indirect clamp windows/batches, resource alias sequences and wait-cut
parts stay whole. If no fresh host list can be made, splitting stops for that
recording and the remaining commands stay in the current segment; commands
are never dropped or reordered. Uploads, dynamic descriptor slots and shadow
ranges belong to the last piece and survive until all segments finish; the
title list's reset/reuse follows the combined fence. `list::detach`,
`list::detach_parts`, `queue::submit_split` and `Host::execute_taken` submit
all segments in recording order in one submission with one final `Signal`.
Each segment and submitted list is logged with its commands and references.

**Queue, fence and lifetime guarantees.** All parts are sent on the same
queue in order before the one `Signal`; no signal is inserted between parts
and no list is reordered. Dependent queues, title fences and waits keep
their existing D3D12 ordering. Command lists, resources, uploads, indirect
argument buffers and argument pools stay owned by the same `HostList`,
`Detached` and `Flight` values until the single fence completes and the
existing `settle`/`bury` path releases them; Part 6's memory reclamation
continues to use the existing submission watermark and never sees a split
part as a separate completion. Under CRITICAL pressure a late submission
drains prior flights through `settle(WHY_MOST)` before preparing, so at most
that one flight is prepared while memory is critical; the drain is counted
as deferred. Title command submissions are essential and are not rejected;
nonessential allocations are refused by Part 6 admission as before.

**Failure handling.** In the synchronous and timed-diagnostics paths a
failed `Signal`, `SetEventOnCompletion` or `WaitForSingleObject` now calls
`host::fail` with the error instead of warning and continuing without a
waited fence; `settle` likewise fails if its event registration or wait
fails, instead of proceeding to copy-back and bury. Failure and fence
counters are updated before the fatal call. `ExecuteCommandLists` returns no
error in D3D12; a device removed after a wait is still reported by the
existing device-removal check. Full fence-failure recovery and cross-queue
crash recovery are Parts 8–9 and are not implemented here.

**Diagnostics.** `submit::line` runs once a second from the frame meter when
any submission counter changed and reports: requests (empty), original lists,
commands, refs and estimated payload (labelled an estimate, not measured
wired memory), maximum original request, parts, split requests, extra parts,
maximum and mean per-part lists/commands/refs/estimated payload, oversized
atomic runs, empty parts, preparation mean/max, measured `ExecuteCommandLists`
commit mean/max (on D3DMetal this includes the Metal commit made inside the
call), GPU wait mean/max, failures (fence), deferred, outstanding
(`STARTED − FINISHED`), fence signalled/completed/failed, pressure, current
limits and requests by pressure. The existing `a submission of …` log keeps
its prefix and adds runs, refs, estimated payload KiB, pressure and oversized
count; it is throttled to the first 16, every 256th and new command maxima.

**Measurements (Wine, Apple M3, ignored `submit::tests::measure_submission_splitting`).**
The benchmark records 32 host lists, each with one real 4-byte copy and 100
counted commands added only to exercise sizing, waits for a warm-up run, then
reruns each policy limit set:

| Policy | Parts | Max lists | Max commands | Max estimated payload | Total commit µs | Total wait µs | Wall µs |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Original static (16/4096) | 2 | 16 | 1600 | 100.0 KiB | 5.9 | 456.7 | 510 |
| Adaptive NORMAL | 2 | 16 | 1600 | 100.0 KiB | 6.4 | 449.5 | 483 |
| Adaptive ELEVATED | 4 | 8 | 800 | 50.0 KiB | 6.0 | 469.6 | 499 |
| Adaptive HIGH | 8 | 4 | 400 | 25.0 KiB | 13.1 | 627.1 | 695 |
| Adaptive CRITICAL | 32 | 1 | 100 | 6.2 KiB | 32.6 | 3095.8 | 3223 |

The original static row runs the legacy 16-list/4096-command limits through
the same current code path with test limits forced; a separately built old
binary was not benchmarked (the old cut algorithm differed only in limits
and fields). Planning took about 263 ns for a 32-run request and creating 32
host lists took about 29 µs each. The tiny GPU work makes latency
measurements vary run to run; CRITICAL's 32 calls cost about 2.7 ms extra
wall time in this run, showing the commit-overhead trade-off of one-run
calls. Peak process and Metal wired memory are not measurable through
D3D12/D3DMetal, so peak wired usage is not claimed. A synthetic plan built
from the six observed Part 5 baseline submission sizes (with an estimated 64
refs each) produced 8/9/9/9 parts for NORMAL/ELEVATED/HIGH/CRITICAL, with
3/4/6/6 oversized atomic runs and a 22,656-command maximum part in every
state. That historical plan predates recording-time splitting, so a single
closed command list could not then be split at submission time; recording-
time splitting now divides oversized title lists into host segments that the
planner can cut between.

**Tests.** 22 planner/policy unit tests and one device test pass under Wine
(the device test forces one-list parts and checks planner parts plus actual
`ExecuteCommandLists` call counts, later-list copy order, fence completion,
an empty submission making no call, list reuse after completion, and two
actual calls for two runs under real CRITICAL pressure without forced
limits). Focused recording-time splitter tests cover query-pair and
resource-reference split boundaries, ordered detached segment execution,
prelude/own-list size accounting, and title-list texture readback parity
between split and unsplit recordings.
Existing suites passing: `host::submit_tests` (7), `mem::tests::` (8 passed,
1 ignored), `queue::tests::` (5), `fence::tests::` (2), `indirect::tests::host_*`
(9 passed, 1 pre-existing ignored), indirect stats (1), `host::late_tests::`
(4), `host::relay_tests::` (4), `shadow::` (55 passed, 2 ignored),
`list::tests::` (2), `host::tests::` excluding unrelated descriptor tests
(13); clippy reports 0 warnings. Two untouched `descriptor::host::tests`
cases fail on Wine with a view-cache assertion (`left: None, right: None`),
unrelated to submission.

**GTA VI direct-launch integration (Wine, Apple M3, 8 GB).** The final
240 s run timed out on the startup screen at 30.0 fps and 13 draws/frame
(0 dropped) and did not reach Prestream, a scene change or a playable
world. It had 17 pressure transitions (9 rises, 8 falls, ELEVATED and
CRITICAL; final ELEVATED), accounted host 829 MB, GPU 448 MB, system card
in use 1,802 MB, reclaimed 1,152 MB in 11 passes, 8/8 admissions and 0
evictions. Submission totals were 26,836 requests, 53,269 lists, 148,156
commands, 412,093 refs, 39,337 parts, 6,667 split requests, 8 oversized
atomic runs, 9,236 deferred late submissions, 26,835 completed fences (one
last flight was in the air when the timeout killed the process) and 0
failures. Maxima per window: request 5 lists/757 commands/669 refs/56.2 KiB
estimated, part 5 lists/756 commands/666 refs/56.1 KiB estimated, prep
31.6 ms, `ExecuteCommandLists` commit 3.6 ms, GPU wait 119.2 ms. Requests by
pressure were NORMAL 4, ELEVATED 14,506, HIGH 0, CRITICAL 12,326. An
earlier run of the same submission behaviour reached 2,855 frames, 2.0 fps
and 267 host pipelines, then Metal 4 queue completion reported 20
`Insufficient Memory (kIOGPUCommandBufferCallbackErrorOutOfMemory)` errors
and the title crashed with unhandled 0xc0000005 after about 3 minutes, with
accounted host 2,025 MB (host textures 1,913 MB, shadow 48 MB, staging
64 MB), GPU texture pool 1,472 MB, RAM short 738 MB and card use 57 % of
budget. That historical run recorded 117 oversized atomic runs and a largest atomic
part of 23,397 commands, 19,306 refs and 1,764.0 KiB estimated payload
(CRITICAL limit 32 KiB): at that time a single closed command list was
indivisible at submission time. Neither run logged `IOGPUCommandDescriptor`
or `required > max`. Splitting did not fix world loading; the remaining
blockers were the atomic closed command list (recording-time splitting was
added later) and the Metal queue OutOfMemory under host-texture and
texture-pool memory exhaustion. Peak Metal wired memory is not measurable.

**Known limits.** A single closed host command list is still atomic at
submission time, so an individual closed host list larger than the device's
Metal preparation limit can still produce
`IOGPUCommandDescriptor::prepare required > max`; recording-time splitting
now keeps title lists within the limits between safe recording calls, but
one title call that records too many commands on its own remains atomic.
Resource references are counted as entries; large copy/upload byte sizes are
not part of the estimated payload. Peak wired memory is not measurable;
estimated payload is an estimate only. Policy thresholds come from the Part
5 baseline submission sizes and the benchmarked commit/wait overhead, not
from measured Metal descriptor memory (not exposed by D3DMetal). Recovery
beyond fatal error propagation and the existing device-removal report
belongs to Parts 8–9.

### GPU synchronisation, cross-queue reliability and crash recovery (Part 8)

Part 8 inserts a bounded, single-mutex synchronisation tracker
(`crates/victory-gpu/src/sync.rs`) beside the existing Part 7 submission
path. It does not add command buffers, global GPU waits or a second allocator.
Every host submission gets a unique id and queue id, passes through
`CREATED → RECORDED → QUEUED → SUBMITTED → EXECUTING → COMPLETED` (or a
terminal `FAILED`/`CANCELLED`/`TIMED_OUT`) and is bound to the host fence and
the host-list resource identities. Part 7 split parts stay one submission
with one final fence value. Title queue waits/signals, the async lane and the
upload-ahead copy worker register queue kinds, consumer waits and producer
fence mappings; cycles and missing producers are rejected. Virtual fences use
unique keys allocated at creation, monotonic signal values, idempotent
duplicates, ignored stale values and a separate failure state that wakes CPU
waiters without advancing completion. Host waits use bounded event slices
that check fence failure and device removal instead of infinite waits.

Timeouts use monotonic time with soft 10 s / hard 60 s defaults
(`VICTORY_SYNC_TIMEOUT_MS`, `VICTORY_SYNC_HARD_TIMEOUT_MS`). Hard timeout
applies only to submissions waiting on dependencies, fences or queue state;
execution-only GPU work gets throttled slow warnings and is not force-failed.
Recovery levels: L1 fails an isolated submission and propagates to dependents,
fence waiters and resources; L2 stalls an affected queue, drops its held and
async-lane work and refuses unsafe resume; L3 marks the device unavailable,
refuses new host work, fails live submissions/fences/waiters and releases
resources only after confirmed device termination, with no Metal reset or
re-creation; L4 `Host::fail` takes a 4,096-byte snapshot before marking the
device lost and uses the existing fatal crash path. Resources held by
unconfirmed GPU work are `Abandoned` and cannot be reclaimed; completion,
pre-submission cancellation or confirmed device loss makes them safe.
Throttled diagnostics and the snapshot list last completed/submitted/failed
work, live submissions, unresolved fences with expected/observed values,
cross-queue edges, recovery history, Metal error fields (when supplied) and
memory pressure. Details and limits: [`GPU_SYNCHRONISATION.md`](GPU_SYNCHRONISATION.md).

`sync::tests` adds 20 deterministic Wine tests for normal/multiple queues,
cross-queue dependencies, fence signal/wait and duplicate/stale values, failed
submission propagation, unsignaled fences, cycles, queue timeout, resource
lifetime, split ordering, device failure, shutdown, diagnostics, snapshot
bound and overhead (20,000 tracked submissions in 359.94 ms, 18.00 µs each in
a Wine debug build; bookkeeping only). Relevant suites total 163 passed, 5
ignored, 0 failed. These tests simulate failures; no real Metal error
injection is available. The earlier saved GTA VI crash was Metal queue
OutOfMemory followed by 0xc0000005 under memory exhaustion; no saved log or
source string `Unsignaled CrossQueueBarrier` was found. Part 8 does not claim
to fix that crash or world loading.

Part 8 direct launch (final build, Wine D3DMetal, 180 s): stayed on the
startup screen at 30.0 fps, 13 draws/frame, 0 dropped frames, 26 cached
shaders, 0 compile failures, 0 failed fences (last window 124 requests, 154
parts, 124/124/0 fences), ELEVATED pressure, host 829 MB, GPU 512 MB; no
Metal error before timeout and no Prestream, scene change or playable world.
An earlier run before the final audit fixes reached a low-draw
loading state under CRITICAL pressure, hit Metal queue OutOfMemory at about
143 s and exited code 1; it logged no `Unsignaled CrossQueueBarrier` and no
Elvora device-lost diagnostic. That Metal OOM is not delivered through
D3D12 and remains unfixed.

### World-load GPU recovery and diagnostics (Part 9, unreleased)

Part 9 is a working-tree milestone and not a released version. Its aim is the
GTA VI world-load frame on Apple Silicon under Wine/D3DMetal.

**ExecuteIndirect.** Indexed-TGSM argument clamps and ambient
`RWTexture2D.GetDimensions` compatibility use the existing corrected shader
sources and compile with Wine D3DCompile/vkd3d-shader; `the_clamps_compile`,
`argument_clamp_builds` and `the_passes_build` pass under Wine. Indirect
pipelines are requested through `pipeline::host_pipeline_indirect`, with a
separate per-frame budget `VICTORY_INDIRECT_WAIT_MS` (default 10,000 ms; valid
`0` disables extra waiting). Unlike ordinary waiters, indirect (kind 2)
waiters do not reserve budget up front: each thread sees the remaining budget
and adds only what it actually waited after returning. This fixes the observed
world-load starvation where one waiter reserved the shared budget and other
recording threads dropped calls before their pipelines were made. The wait log
reports `budget_ms` and `made`; `draw::State::execute_indirect` returns a
rejection `Reason`, propagated to throttled `list` drop logs, so no indirect
execution is dropped silently. Existing batching paths and indirect argument
semantics are unchanged.

**Host copies and pressure.** Title textures already default to held-only mip
levels (`held_only`; `VICTORY_HELD_LEVELS=0` opts out) and large buffers use
4 MiB range windows where safe. Part 9 adds `peak_allocated` and
`largest_allocated` to shadow statistics and a pressure eviction pass:
`mem::Policy` sets `whole_evict_idle_ms`/`whole_evict_most` to NORMAL none,
ELEVATED 3000 ms/64, HIGH 1000 ms/128 and CRITICAL 200 ms/256.
`shadow::evict_whole_pressure` scans under the buffer-table write lock, bumps
`BUFFERS_CHANGED` to invalidate thread-local lookup answers, and takes only
idle, clean, non-invalidated, placed-free, non-carded whole copies whose `Arc`
strong count is 1 and whose host resource has a single reference (no list,
slot, refresh or flight owns them). It drops the allocation immediately when
sole ownership holds and returns the immediately freed bytes so admission can
retry and reclaim counters include them, otherwise retires it through the
usual submission window; `touch` keeps copies in active use out of the LRU
list. The five-second memory line reports `whole-copy evictions`. In the recorded GTA VI
world frame, every whole copy still had another owner, so zero whole copies
were evicted and the pressure pass did not prevent that frame's Metal OOM.

**Metal wired limits.** `host::MetalLimits` queries DXGI local and shared
memory groups. On the test Apple M3 8 GB under D3DMetal, local Budget is
5,726,633,984 bytes (5461 MiB), identical to
`MTLDevice.recommendedMaxWorkingSetSize`; local CurrentUsage is the driver's
system card use, not per-process `MTLDevice.currentAllocatedSize`. There is no
Metal `descriptorBytes` query exposed through D3DMetal, so the field is `None`
and every log line says `descriptorBytes unavailable`. Limits are logged at
swap-chain creation and at the five-second monitor summary in release builds.
No 5.33 GiB constant is hardcoded: query results feed the line and existing
card-memory accounting.

**Submission and synchronisation.** Existing Part 7 splitting already keeps
one queue, one fence `Signal` after the last part, original list order and
all cross-queue dependencies; Part 9 keeps those paths and adds no extra GPU
synchronisation. Real limits show the world-load failure happens on the
D3DMetal Metal 4 command-queue path after host buffer copies are denied, before
any further host split could reduce the process's wired working set.
`VICTORY_INPLACE=2` now disables late wait/relay with a warning because this
D3DMetal stack refuses `CreatePlacedResource` (`Call failed (0x80004005)`), so
title memory cannot safely be used in place without racing unrun flights.

**Observed GTA VI result.** The post-paid-fix run reached world-load frame
3415 at 02:39:58, logged 0 E5017/E5005 and 0 indirect drops, waited
1531/1539 ms with `made=true` for two indirect pipelines, recorded shadow live
45,056 KiB / peak 49,152 KiB / largest 4,096 KiB and 178,176 KiB served by
ranges of 1,062,090 KiB registered. The cumulative denied title buffer copy
counter reached 3,360 at 02:40:04.817; D3DMetal logged
`MTL4CommandQueueErrorDomain Code=3 Insufficient Memory
(kIOGPUCommandBufferCallbackErrorOutOfMemory)` at 02:40:05 with about 5.3 GB
card use against the measured 5461 MiB limit; the process was killed at the
420 s timeout (rc -9). A separate original saved log had the same Metal OOM
followed by `0xc0000005`, exit code 5. Experimental caps
(`VICTORY_CARD_BUDGET_PERCENT=75`, `VICTORY_WAIT_RESIDENT=0`) stalled on the
loading screen for 420 s and are not defaults. Part 9 is not
acceptance-complete; the full test list and caveats are in
[`docs/RELEASE_STATUS.md`](RELEASE_STATUS.md).

### World-load stabilisation and validation (Part 10, unreleased)

Part 10 keeps the Parts 1–9 architecture and changes only bounded failure
paths and diagnostics.

- **Per-value fence producer tracking.** `sync::FenceRecord` stores
  `producer_queues: BTreeMap<u64, QueueId>` beside the submission producer
  map. `fence_producer`, `submit_with_fence`, `bind_fence` and successful or
  duplicate `fence_signal` calls record the queue for that value, and the map
  is bounded to 64 entries like `producers`. `stall_queue` now fails fence
  waiters only when the stalled queue produces their expected value (or the
  waiter is on that queue), instead of comparing against the last single
  `producer_queue`. This prevents a stalled queue from falsely failing a
  shared fence value another queue produced. Crash snapshots show
  `producer_q=<value>:q<id>` for unresolved fence waiters, and
  `evaluate_timeouts` copies `failed_fences` out of the local report returned
  by `stall_queue`. D3D12 execution semantics, ordering and barriers are
  unchanged; no barrier is removed.
- **Unified memory admission.** `mem::Book::try_take` treats unified memory
  as one shared pool: `Space::Host` and `Space::Gpu` both check the card
  target when `Figures` are available, including `Need::Essential`/`Pending`
  and peer reservations (`reserved_host + reserved_gpu`). The target is
  `maxWired` minus the reserved headroom (1/16 of budget, 256 MiB–1 GiB; 341
  MiB on the 5,461 MiB M3 card), never the raw `5,726,633,984`-byte limit.
  Dedicated-GPU admission keeps its existing policy (ordinary work to target,
  essential work to budget). The physical-memory soft/hard limits and
  RAM-short pressure state remain in place. `cardmem`/`pool` also keep zero
  empty texture-pool spares over the target or while RAM is short.
- **Crash diagnostics.** `victory-loader/src/crash.rs` adds `rip`, `rflags`
  and `mxcsr` to every report; `locate` prints executable anonymous mappings
  as `dynamic code` with their range and unmapped addresses as `[unmapped]`;
  `memory_at` reports a committed region's address range and walks back up to
  1 MiB of pages to name the previous mapping when an access lands in free
  memory; leaf stack unwinding follows a return address only when it points
  into committed executable memory through an allocation-free `VirtualQuery`
  check (safe on suspended threads). `victory-hle`'s unhandled filter
  has a per-thread re-entry guard so a title WER/dbghelp fault cannot
  recursively re-enter the filter; the guard returns
  `EXCEPTION_CONTINUE_SEARCH`. Existing registers, stack walk, bounded
  40-frame listing and minidump-save hooks are kept. Crashes are reported,
  not masked.
- **Validation and observed GTA VI.** `tools/macos/validate-part10.sh`
  builds the Wine test binaries and runs 14 Wine unit/bookkeeping checks
  mapped to the Part 10 areas (device setup table, queue/fence bookkeeping,
  resource layout, host copies, compute clamp shader compile, ExecuteIndirect
  units, CPU pipeline translation, cross-queue tracker, submission split
  bookkeeping, completion tracker, reclaim, memory pressure, synthetic
  long-duration soak) plus crash diagnostics. It fails a check whose filter
  passes 0 tests. On this M3 it passes 15/15; it is **not a live
  D3D12/D3DMetal or Metal run**, WARP is unavailable so WARP-assisted
  indirect tests early-return, and the optional `tests/replay.rs`
  D3D12/D3DMetal integration test still fails under Wine at a shader compile
  (`E5017` unbounded resource arrays). The
  GTA VI direct launch reached `Prestream`
  (`fbk_stry000_FBK_STRY000_INTRO_min`), then recorded the title
  `0xc0000005` at unmapped address `0x2126bd453` reading
  `0x7feb6f800000` and finally D3DMetal's Metal 4 `Insufficient Memory` at
  `currentWired 5315 MiB` against `maxWired 5461 MiB`. World loading does not
  complete. Full metrics, timeline and limits are in
  [`docs/RELEASE_STATUS.md`](RELEASE_STATUS.md).

## Shaders

`victory_shader::ir::build` turns a native program into SSA, one
instruction per machine instruction. `victory_shader::structure` then
removes EXEC: lane masks become per-lane booleans, wave-wide mask tests
become per-lane branches, and vector instructions keep a guard only where
a lane can reach them with its EXEC bit clear. `victory_shader::resource`
traces each descriptor and scalar memory address to the root parameter it
comes from (table, heap, root descriptor or constant). A descriptor a
waterfall loop reads from the first lane (`v_readfirstlane_b32`) is traced
to the per-lane load or choice that gives each lane its own (a mask's
`v_cndmask_b32`, or an if/else whose arms each set it: traced on the paths
the lanes take, from structurisation), and accessed with a non-uniform heap
index in one pass. `victory translate`
runs every shader it finds (containers, SGD5 files) through these and
lists what they cannot handle yet.

### Indirect argument clamps

`victory_gpu::indirect` (one execution) and `indirect::batch` (many) clamp
the title's indirect arguments on the GPU before an indirect draw or
dispatch reads them. Each is an HLSL compute shader (`cs_5_1`) compiled on
first use with `D3DCompile` from `d3dcompiler_47`: Microsoft's on Windows,
`vkd3d-shader` under Wine. The root signature is made in code, because
under Wine `D3DCompile` does not embed `[RootSignature]`.

Compiler compatibility rules, from what `vkd3d-shader` 1.18 rejected:

- No indexed stores to `groupshared` memory (`E5017: Store to indexed TGSM`).
  Thread 0 of each group charges the group's records alone: it walks the
group's records (at most 64) again from the source or jobs buffer and zeros
those that do not fit, after a `DeviceMemoryBarrierWithGroupSync`. There
are no shared arrays.
- No stores to structured buffers: clamped arguments are written through a
  `RWByteAddressBuffer`; the list's `budget` is a `RWStructuredBuffer<uint>`
  touched by `Interlocked*` atomics only.

Registers: one execution binds `Record` (b0), `src_args` (t0), `count_buf`
(t1), `dst_args` (u0) and `budget` (u1); the batch binds `src0`-`src3`
(t0-t3), `jobs` (t4), `dst_args` (u0) and `budget` (u1).

When a clamp fails, the log names the shader (`clamp` or `batch`), the failing
stage (root signature, compile, pipeline state), the variant (`WIDEST`,
`REST`), the compiler's message and that no retry was made. A last warning
with stage `fallback` says what is done instead: a failed batch clamp falls
back to clamping one record at a time; a failed single clamp drops indirect
execution. With no host device the stage is `device` and the message says so.
Tests in `victory-gpu`
(`the_clamps_compile`,
`the_clamps_compile_to_cs_5_1_with_the_expected_bindings`,
`the_clamps_avoid_indexed_groupshared_stores`,
`an_indexed_groupshared_store_fails_on_wine`) check both shaders with the
compiler on the machine, their bytecode model and registers, and reproduce
the old E5017 failure.

### Indirect execution path

`list.rs`'s `execute_indirect` is the title's `ExecuteIndirect` entry. It
reads the signature layout (`crate::signature::layout`), which must name one
argument: draw (0), indexed draw (1), dispatch (2), mesh dispatch (10); the
console's single-pass dispatch (105) runs as a dispatch. It checks that the
argument buffer and the optional count buffer lie in title buffers, maps
the request to `draw::HostState::execute_indirect` and counts it
(`indirect::stats`). A request that does not run is counted with a
`Reason` (`signature`, `range`, `pipeline`, `clamp`, `prepare`, `other`)
and logged once per signature (`indirect execution dropped (first time for
this signature)`).

`HostState::execute_indirect(kind, stride, max, arguments, count)`:

1. The bound pipeline must be a host pipeline that matches the kind
   (graphics for draws, compute for dispatches, mesh for mesh dispatches).
   Skipped pipelines and switched-off builder pipelines are rejected before
   the clamp.
2. The argument copy is `stride * max(1)` bytes at `arguments`, and the
   count buffer, if given, 4 bytes at `count`; the count bounds the records
   in the clamp shader. `draw::host_signature(kind, stride)` makes and
   caches a command signature per `(kind, stride)` with no root arguments,
   so a signature never changes root state.
3. Records are clamped on the GPU before they run:
   - one execution, or any execution with a count buffer or `max != 1`:
     `indirect::bound` clamps `max` records into the list's scratch buffer
     at offset 0;
   - one record without a count buffer (`max == 1`): `open_batch` places up
     to 256 jobs (4 sources, 32 bytes a slot) in a batch clamp ahead of the
     executions that fill its table, or a `Window` clamps the records a
     title buffer walks in one pass ahead for draws by pipelines that store
     to no buffer (`bound_ahead`).
   The scratch buffer is `HostList::indirect_scratch`, reused across
   executions and submissions; it stays in `INDIRECT_ARGUMENT` until the
   next clamp moves it back to `UNORDERED_ACCESS`. The arguments' host copy
   is refreshed before the clamp so the GPU reads what earlier dispatches
   wrote. A clamp failure (`validate_layout` fails, or no pipeline) rejects
   the request (`Reason::Clamp`); unclamped arguments are never executed.
4. After the clamp, the execution's own prepare or bind runs and
   `ExecuteIndirect` is recorded with the scratch buffer, the count buffer
   and offset, followed by `list.count_command()`.

Barriers, per clamp (a single record, a window, or a batch of jobs):

- before the clamp dispatch, a UAV barrier and the scratch buffer's
  transition to `UNORDERED_ACCESS` order earlier shader writes (the title's
  argument and count passes) before the clamp reads;
- after it, a UAV barrier and the transition to `INDIRECT_ARGUMENT` order
  the clamp's writes before the indirect execution reads. The batch clamp
  omits the second UAV barrier: only the records must be visible, and the
  transition orders them.

Moving the scratch buffer out of `INDIRECT_ARGUMENT` also orders the next
clamp's writes after every earlier execution's reads of it; nothing else
writes it. Execution-to-execution ordering is the command list's own. The
scratch buffer, host copies and clamp resources stay alive through the
list. No global synchronisation is added: the host never waits on the
list's GPU work.

Diagnostics (`indirect::stats`): atomic counters for requests, validated
executions, records given to clamps, executions by path (single, windowed,
batched; `individual` includes the windowed subset), submitted draws and
dispatches, drops by reason, and clamp build failures. `records clamped`
counts the records a clamp was asked to clamp (a count buffer can leave
some inactive), and a batch job is counted when it is placed, even if its
execution later fails. There is no separate counter for a clamp dispatch
recorded, a clamp completed, or a GPU execution failure: the host does not
wait on GPU work and cannot see them. `host::Meter::frame` logs one line a
second while there are requests:

    indirect executions: <n> requests, <n> validated, <n> records clamped; <n> individual (<n> windowed), <n> batched, <n> submitted (<n> draws, <n> dispatches; recorded in lists, not GPU completions); <n> dropped (<reasons>); <n> clamp shader failures

A submitted execution is never counted as a GPU completion: the host does
not wait for a list's GPU work, so it cannot see one. Completion is shown
only by tests, which wait on a fence and read back what the executed
dispatches wrote.

Test workers under Wine: `vkd3d-shader` 1.18 has no `Interlocked*` methods
on `RWByteAddressBuffer` and embeds no `[RootSignature]` (warning W5302, no
RTS0 chunk), so `compile_cs` builds the worker's root signature in code
from its `RS` string when the compiled blob has none, and workers use
structured-buffer atomics at fixed words. On D3DMetal under Wine, atomics
to dynamically indexed structured-buffer elements lose every fifth group
(a plain `Dispatch` loses them the same way), so the wide-dispatch worker
marks each group with a raw byte store and keeps totals in the structured
buffer's fixed words. A worker whose root signature uses a static sampler
or another term `worker_root` does not parse is refused (and would stay
ignored under Wine). The other ignored worker tests stay `#[ignore]`d as
at HEAD: card measurements (`raw_loads_past_views`,
`descriptors_written_under_readers`, `new_blocks_under_readers`, ...),
WARP-only checks, and `host_list_budget_starts_empty_at_each_submission`
(its budget expectation fails on this branch at HEAD).

Measured on the D3DMetal device under Wine (`measure_indirect_paths` and
`batch_costs`, ignored by default): 256 single-record indirect dispatches
record in 1.33 ms with one clamp each and 1.35 ms batched, but submit and
wait take 3.48 ms against 1.03 ms (4.81 ms against 2.38 ms in total). At
2,355 dispatches, one clamp each takes 9.11 ms of GPU time, a batch every
48 executions 3.02 ms, every 5 executions 4.32 ms and every execution
10.67 ms (worse than none). The existing batching heuristics stay as they
are.

Limits: production has no GPU completion counter (a rejected execution is
counted with its reason; a GPU fault is not told apart from a hang), no
clamp-completed counter and no GPU execution failure counter. The device
tests call the clamp functions and `ExecuteIndirect` directly; the title
entry points (`list::execute_indirect` and `draw::HostState::
execute_indirect`) are covered by the stats test and code review, not by an
end-to-end test through a title signature stub. In-game validation is
incomplete: the title under Wine reached its account picker at 30 fps (13
draws a frame, `indirect=0`), not the world scene of the earlier failing
log (`frames=27 ... draws=3 dropped=230 indirect=239`, where `indirect=`
counts dropped indirect executions).

### Ambient stand-in

`victory_gpu::ambient` is the stand-in for the title's traced indirect light
(`VICTORY_AMBIENT`). Its passes are HLSL compute shaders (`cs_5_1`) in one
source (`SOURCE`), each compiled on first use with `D3DCompile` from
`d3dcompiler_47`: Microsoft's on Windows, `vkd3d-shader` under Wine. Their
compute pipeline states are made in code against one root signature built in
code (`[RootSignature]` is not embedded under Wine): root constants b0 (14
words, `Set`), `SRV(t0)` (depth), `UAV(u0)` (typed output image), root UAVs
u1 and u2 (cells and points, structured reads) and u3 and u4 (the same two
buffers, byte-address writes).

Passes: `keep` and `mean` (KEEP: light cells and the slow mean), `place`
(PLACE: where the cells are), `gather` (GATHER: per-point light; `SHARE`,
with `VICTORY_GATHER_SHARED`, shares the cell loads through 32 scalar
groupshared variables `sw0`..`sw31` and `sl0`..`sl31`, read and written in
the same unrolled order), `raise` (RAISE: the packed light image),
`clear_air` (AIR: clamps the air volume), `clear_march` (MARCH: clamps the
marched in-scatter) and the skin fill (`FILL`; `VOLUME` fills a 3D image).

Root cause of the Wine failure (E5005): the earlier KEEP shader asked a
`RWTexture2D<float3>` for `GetDimensions`; `vkd3d-shader` 1.18 rejects it
with `E5005: Method 'GetDimensions' is not defined on type
'RWTexture2D<float3>'` (Microsoft's compiler accepts it). Image sizes now
come to the shader through the root constants (`width`, `height`, `slices`).
The host validates each image before a pass records work (`views_ok`,
`dims_ok`, `fill_ok`, `march_ok`): non-zero sizes, dispatch groups within
65,535, the expected format and unordered-access flag; `seen` clamps texel
samples into the image and `fill` and `raise` return before writes outside
the image.

The cells and points are four-word (16-byte) records in two device buffers,
read through `RWStructuredBuffer<uint>` views (u1, u2) and written through
`RWByteAddressBuffer` views of the same buffers (u3, u4), with a UAV barrier
between passes. Neither single route works under Wine on D3DMetal:

- `vkd3d-shader` 1.18 does not implement stores to structured buffers
  (`Structured buffers store is not implemented`) and has no `Load` on
  `RWByteAddressBuffer`; it compiles `Store` and `Store4`.
- `InterlockedExchange` on a structured buffer compiles, but D3DMetal under
  Wine addresses element `i` at word `i + i / 4`: vkd3d emits the coordinate
  as a scalar, and D3DMetal reads its y component as an extra byte offset.
  vkd3d's own SPIR-V emitter reads the same coordinate the same way. Probes:
  a structured atomic at elements 0, 4, 8, 12 lands at words 0, 5, 10, 15,
  while a plain structured load and a raw `Store` give the exact word.
- Typed `RWBuffer<T>` shaders compile with vkd3d 1.18, but D3DMetal's
  pipeline compiler overflows its stack creating their compute pipeline
  state, so they are not used.

Writes therefore go through `put_cells`/`put_points` (`Store` at `i * 16`
and +4, +8, +12) and reads through `cell`/`get_point`
(`cells[4 * i + 0..3]`). Typed `RWTexture2D` UAVs (u0) still carry the
outputs (radiance, scattered, marched, filled, light).

Validation and diagnostics: a request the stand-in cannot record is refused
and counted with a `Reason` (`allocation`, `missing view`, `dimensions`,
`format`), with a warning logged at most once for that case. A failed shader
compile or pipeline creation logs the pass, stage and compiler text and is
counted once in the compile/pipeline failure counters; it is not counted as
a rejected request. A required pass fails `make` (the stand-in does not run,
with warnings) and an optional pass (shared gather, march, fill) is disabled
with a warning; a failure never turns the stand-in off silently. While the
stand-in or an optional pass is absent, calls record nothing and do not count
a rejection on every call. `ambient::stats` counts compile attempts, compiled
shaders, compile failures, created pipelines, pipeline failures, dispatches
recorded in lists, and refusals by reason. `host::Meter::frame` logs one line
a second while anything happened:

    ambient stand-in: <n> compile attempts (<ok> shaders compiled, <failed> failed), <n> pipelines created (<failed> failed); <n> dispatches recorded in lists (not GPU completions); <n> rejected (<reasons|none>)

A recorded dispatch is not a completed one: production does not wait on GPU
work and cannot see completion. The device tests wait on a fence and read
the outputs back.

Compiler compatibility: validated with `vkd3d-shader` 1.18 under Wine
(`target/wine-cx`, Apple D3DMetal, Apple M3 host) through `D3DCompile`
(`d3dcompiler_47`), shader model `cs_5_1`. Other compiler versions may
accept the old `GetDimensions` form or plain structured stores and behave
differently; Microsoft's `d3dcompiler_47` accepts the current shader.

Tests (`ambient::device`, on the host's D3D12 device under Wine on D3DMetal,
skipped when there is no host device): the old GetDimensions shader still
fails with E5005 on the machine's compiler; fill against the CPU reference
on 7 × 5 × 3, non-square, 9 × 9 × 3 volume and 1920 × 1080 images; keep and
mean against the CPU reference on 128 × 72 R11G11B10 (the slow mean reads
and writes one cell through two views); place, gather and raise against the
CPU reference on 1 × 1, 7 × 5, 13 × 9 and 160 × 90 images with non-zero
light cells; clear_air on a 5 × 3 × 4 volume and clear_march on 6 × 4
R16G16B16A16 (NaN, infinity, the cap, alpha kept); broken shaders and failed
allocations counted once and not as rejected requests. Pure unit tests (no
device) cover the settings, role names, dual-resolve checks, the invalid and
oversized dimensions and wrong formats and flags in
`fill_ok`/`march_ok`/`dims_ok`/`views_ok`/`resolve_uav`, and the stats line.
There are no runtime tests for the missing-view or wrong-format refusals in
`draw.rs`, `fill` or `clear_march`: those refusals are counted and warned
once. The shared gather (`SHARE`, only with `VICTORY_GATHER_SHARED`) is not
run on Wine by the tests: vkd3d-shader 1.18 rejects indexed groupshared stores with
E5017, so the shader uses 32 scalar groupshared variables with unrolled
constant-index reads and writes; it compiles there and its pipeline is
created when the switch is set, but the device reference test dispatches
only the non-SHARE `gather`. Sizes that are not multiples of the group size
cover boundary coordinates and thread-group boundaries. R11G11B10 results
allow one step of that format: D3DMetal truncates its mantissa on store.

Measured on the D3DMetal device under Wine (`measure_ambient_costs`, ignored
by default): compiling RAISE (`cs_5_1`) 36.8 ms (43,308 bytes); root
signature 0.13 ms; `CreateComputePipelineState` 0.11 ms; `make` of all
passes, root signature and both buffers 285 ms; `uav_buffer(73,744)`
0.23 ms; FILL 640 × 360 recorded in a list 24 µs, the same submitted and
waited for 340 µs. GPU memory: cells 73,744 B, points 691,200 B, and 4,096
descriptor slots of 24 B (98,304 B) for the fill views.

Limits: production has no GPU-completion or GPU-failure counter (dispatches
are counted when recorded in a list); compile and pipeline creation happen
once per pass, so a failure is logged once. GTA VI under Wine reached the
account picker at 30 fps (13 draws a frame) with no ambient compile error
and no ambient dispatch; the world scene was not reached, so in-game
ambient rendering is not verified and this part does not claim the title's
world loading is fixed.
