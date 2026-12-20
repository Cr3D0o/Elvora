# Part 10 — Shader caching and compilation optimisation

Status: implemented for the existing Metal compute-shader path. The game shader request path,
general RDNA translation and a safe persistent compiled-pipeline cache are **not** present. There is
no game frame-time, FPS or stutter result.

Estimate announced before implementation: **15–25 engineer-days / 10–16 agent-hours**. A general
guest shader compiler, a safe cross-launch compiled-pipeline archive and game frame-time validation
remain **80–150+ engineer-days**.

## Verified shader boundary

| Path | What exists | What is missing |
| --- | --- | --- |
| `MetalBackend::compile_compute_pipeline` | Real `new_library_with_source`, function lookup and `MTLComputePipelineState`; in-memory cache | General pipeline descriptors and a persistent compiled pipeline |
| GTA VI image-copy probe | One real RDNA image-copy group translated to MSL, compiled and dispatched | A general RDNA decoder; the running title never requests this shader |
| D3D12.X | Device, queues, fences, resources and command-list recording | Draw/render shader creation and non-empty command-list lowering |
| Swift ASTRIX Vision | Separate host frame generator | Not connected to the ARCANE guest CPU or graphics path |

There is no DirectX shader compiler, Vulkan shader path or general Metal shader backend in this tree.

## Profiling before the change

A temporary, removed test measured ten unique real MSL compute compiles on the Apple M3 in release
mode:

- **p50: 76 ms**
- **p95: 76.4 ms**
- **mean: 91 ms**

The first compile in a fresh process can be much slower. The Metal driver also caches compiled
functions, so a later "cold" sample can be only 1–3 ms. These facts make a single cold sample a poor
before/after metric. The final report does **not** claim a cold-compile speedup.

## Implemented shader cache layer

### Identity

`ShaderIdentity` contains:

- SHA-256 of the shader source bytes;
- entry point and shader stage;
- device registry ID, name, unified-memory flag and maximum buffer length;
- compiler version, translation version and cache format version;
- pipeline configuration string, which also names the graphics API and shader model
  (`metal:msl3.1:...`); a backend or language change invalidates the entry.

`ShaderCacheKey` is a SHA-256 over an unambiguous length-prefixed encoding of every field. A source
text match alone cannot reuse an entry from another device, entry point, stage, compiler or
configuration.

The supported MSL inputs are self-contained, so the full source hash is also the dependency
identity; there is no external include graph to track. If includes or generated headers are added,
their bytes and versions must enter this identity before reuse is safe.

### Persistent cache

The platform-neutral `shader_cache` module stores `<key>.meta` and `<key>.artifact` in a dedicated
Elvora cache directory:

- default: `$HOME/Library/Caches/Elvora/Arcane/shaders`, never a game root;
- 256 entries and 256 MiB maximum by default;
- atomic temporary-file writes and renames;
- Unix directory mode 0700 and file mode 0600;
- metadata magic, format version, full identity, artifact length, artifact SHA-256 and metadata
  checksum;
- validation before every restore, including a file-length check before artifact bytes are read;
- removal of only the corrupt key pair on a bad checksum, length, identity or version;
- open-time removal of invalid metadata pairs and own temp/orphan files older than one hour, plus
  a limit enforced on open;
- least-recently-modified eviction by entry count and byte limit;
- statistics for lookups, hits, misses, stores, evictions, invalid files, store errors, entries and
  disk bytes;
- no game-file writes and no unrelated-file deletion.

The 16 cache tests cover identity sensitivity, restart restoration, corruption, wrong versions,
eviction, oversized artifacts, open-time cleanup, a lower limit on reopen, invalid configuration and
unrelated-file preservation.

### In-memory reuse and deduplication

`MetalBackend` now uses the full identity key instead of `entry + source`:

- a hot pipeline returns the same `Arc<MetalComputePipeline>`;
- the hot cache is bounded to 128 pipelines and a 64 MiB estimated source budget, with LRU
  eviction and an eviction counter;
- one slot per key deduplicates concurrent requests;
- one caller compiles, waiters receive the same result or the same error;
- a failed compile is not cached and can be retried;
- a post-slot hot-cache re-check closes a race where a late caller could start a duplicate compile;
- distinct keys can compile concurrently;
- at most two synchronous or background compilations are active at once.

`compile_compute_pipeline_async` returns a `ShaderCompileHandle` immediately. `wait` blocks for the
result; `try_wait` returns `None` while compiling. At most two compiles run at once, and at most 16
asynchronous requests can be pending; a burst beyond that returns an explicit error instead of
creating an unbounded number of waiting threads. The handle is not yet connected to a game render
loop because no game shader request reaches it.

### Persistent translated-MSL cache

The GTA image-copy probe stores the **optimized MSL**, not a compiled Metal pipeline. The RDNA
body is decoded and optimized before the cache lookup for validation and metrics (`rdna_optimizer=v1`
fields in the `S SHADER` report); a cache hit reuses the stored source, and Apple's Metal compiler
still runs on it. The cache identity is `metal:msl3.1:gta-image-copy-msl:v3`. It stores MSL only
after Metal accepts it. A stale cached MSL that fails to compile is removed and rebuilt from the real
RDNA input. A cached MSL whose dispatch produces wrong pixels is also invalidated, so the next probe
rebuilds it. The `S SHADER` line reports `msl_cache=Hit/Miss`, byte count and store state.

This is a real persistent cache and recovery path, but it is not a compiled-pipeline hit.

### Metal binary archive blocker

The real `MTLBinaryArchive` round trip was implemented and tested:

- archive creation, adding the compute pipeline and `serialize_to_url` succeed;
- the archive is a valid 14,176-byte MetalLib;
- a **new process** can load it as a library with `source_compiles=0`, `archive_hits=1` and identical
  compute-copy pixels;
- the process that writes the archive crashes with `SIGSEGV` at exit, in debug and release;
- loading the archive through `MTLBinaryArchiveDescriptor` or `MTLLibrary` in the writer process also
  crashes.

The write/load path was removed rather than shipping a crash. `archive_*` counters stay zero. Persistent
compiled-pipeline reuse is therefore **not active** on this host. No incompatible archive is reused.

## Benchmark command

`arcane gpu-shader-bench [--iterations <n>] [--cache-dir <path>]` uses an embedded synthetic MSL
compute-copy shader:

- cold compile of five unique sources;
- hot in-memory requests (default 20, maximum 100);
- eight concurrent same-source requests;
- one asynchronous request and wait;
- a small artifact-cache store/lookup probe;
- one JSON object with timings, compile counts, cache statistics and disk bytes.

The default cache directory is a unique temporary directory and is removed after the run. An explicit
`--cache-dir` is preserved so a second invocation can prove restoration. The command is not a game
frame-time or FPS benchmark.

## Test results

| Check | Result |
| --- | --- |
| `cargo test -p arcane-platform --lib` | **65 passed, 0 failed** |
| `cargo test -p arcane-xbox --lib` | **262 passed, 0 failed** |
| `cargo test -p arcane-runtime --lib` | **4 passed, 0 failed** |
| `cargo test --workspace` | passed |
| `cargo clippy -p arcane-platform -p arcane-xbox -p arcane --all-targets -- -D warnings` | passed |
| `cargo fmt --all --check` | passed |
| Concurrent same-key and distinct-key tests | passed in the workspace run |
| 10,000 repeated hot requests | one compile, same pipeline, no new compile |
| Bounded hot-cache eviction | oldest pipeline evicted at the test limit |
| `arcane gpu-shader-bench --iterations 20` | passed |
| `arcane gpu-triangle` | 512 triangle pixels, centre red |

Shader tests cover hot reuse, concurrent same-key deduplication, distinct-key concurrency, async
success and failure, retry after a failed compile, cache restoration after reopen, corruption
recovery, eviction, format/identity mismatch and the existing compute-copy pixel path.

## Measurements

Release, Apple M3, synthetic compute-copy shader. These are **not** game FPS or frame-time values.

### Baseline before implementation

Ten unique compiles in a fresh process:

| Metric | Value |
| --- | ---: |
| p50 compile | 76 ms |
| p95 compile | 76.4 ms |
| mean compile | 91 ms |

### Final shader benchmark

Two runs with an explicit persistent cache directory, 20 iterations. The first run stores the test
artifact. The second run finds it before storing again.

| Metric | First run | Second run |
| --- | ---: | ---: |
| Cold p50, five unique sources | 75.37 ms | 75.95 ms |
| Cold p95 | 75.65 ms | 76.39 ms |
| Cold mean | 80.53 ms | 80.13 ms |
| Hot p50 | 1.25 µs | 1.21 µs |
| Hot p95 | 3.38 µs | 3.00 µs |
| Hot source compiles | 0 | 0 |
| Hot hit rate | 100% | 100% |
| 8-request dedup total | 76.30 ms | 74.50 ms |
| 8-request source compiles | 1 | 1 |
| Async return | 18.2 µs | 20.1 µs |
| Async wait | 74.73 ms | 75.78 ms |
| MSL compile total, 7 unique | 551.5 ms | 549.1 ms |
| Pipeline creation total, 7 | 1.50 ms | 1.50 ms |
| Hot pipeline entries | 7 | 7 |
| Hot source-budget bytes | 4,198 | 4,198 |
| Artifact store | 11.5 ms | 0 |
| Artifact lookup | 25.8 µs | 26.3 µs |
| Artifact lookup hit rate | 50% (1/2) | 100% (2/2) |
| Artifact hit before store | false | true |
| Cache entries | 1 | 1 |
| Cache disk bytes | 264 | 264 |

The cold p50 is within noise of the earlier 76 ms baseline, so this layer does **not** reduce a unique
Metal compile. Unique source comments bypass Metal's driver cache. Seven unique compiles accumulated
551 ms in MSL compilation but only 1.50 ms in pipeline-state creation; pipeline creation is about
0.21 ms per shader, about 0.27% of the compile total. The Metal source compiler is the bottleneck, not
PSO construction.

Hot requests avoid a source compile and return in about 1.2–1.3 µs. Eight simultaneous duplicate
requests caused exactly one ~75 ms source compile and shared one pipeline, instead of eight serial
compiles. The asynchronous request returned in about 18–20 µs; its wait covered the one compile. This
is compile scheduling evidence, not a game frame-time or stutter measurement.

The persistent artifact is 37 bytes of test data with 264 bytes total disk metadata/artifact. This
proves the cache format and restart path, not persistent compiled-pipeline speed. The second run did
not store again and reported `hit_before_store=true`.

### Process CPU and memory

Two release-binary runs with `/usr/bin/time -l` measured 0.59–0.62 s real, user and system time at the
timer's reporting resolution, and 13.7 MiB maximum resident set size. The Metal compiler runs in a
separate service, so this process CPU figure does not cover all compiler work and is not a game CPU
measurement. The cache directory held 264 bytes. No before-change CPU or memory capture exists, so
no improvement is claimed.

### Frame time, FPS and 1% lows

No game frame reaches this shader path. The running title stops before requesting shaders, and there
is no presented game frame. Therefore shader-related frame-time spikes, 1% lows, average FPS and
gameplay CPU use are unmeasured. The compile benchmark must not be presented as a stutter or FPS
result.

## Cache correctness and recovery

- A repeated request after a successful compile is a hot hit (`source_compiles=0`).
- Eight concurrent identical requests produce one `Arc` and one source compile.
- Different entry points or sources produce different keys.
- A stale or corrupt artifact is removed; the next request compiles fresh.
- A failed compile returns an error, is not cached, and can be retried.
- A restart with the same cache directory restores the artifact entry.
- Entries over the byte limit are refused; least-recently-modified entries are evicted.
- Only Elvora cache files are removed. Unrelated files remain.

## Remaining limitations

- No general guest shader compiler. Only the selected GTA VI image-copy group is translated.
- No game shader request, command-list shader creation or presented frame. Shader stutter, average
  FPS, 1% lows and frame-time spikes are unmeasured.
- The Metal binary-archive writer crashes this host. Persistent **compiled-pipeline** reuse is
  disabled; persistent translated-MSL reuse is active.
- Apple's Metal compiler still runs after a translated-MSL cache hit. Cold-compile latency is not
  reduced by this layer.
- Async compilation is not connected to a game render loop. There is no prewarming based on captured
  pipeline state objects.
- No GPU utilisation or gameplay CPU was measured. The process CPU, memory and MSL-vs-PSO split
  above are synthetic benchmark values only.
- No Vulkan or general DirectX shader path exists. The separate VIctory runtime is not part of this
  claim.
- Part 10's completion criterion of demonstrated shader-related frame-time improvement is **not met**
  because no game workload reaches the shader path. The implementation and tests cover the
  infrastructure and the real compute path.

## Part 11 handoff

1. Re-test `MTLBinaryArchive` on a macOS version where the writer process exits cleanly, or prepare
   archives in a separate bounded helper process. Never load an archive that crashes the writer.
2. Add a general RDNA→MSL path and pipeline descriptors, then key shaders by API, shader model,
   resource layout and render state.
3. Connect async compilation to command-list pipeline creation with a safe fallback while a
   pipeline is pending. Do not block the whole frame on every new shader.
4. Prewarm only shader/pipeline identities observed from the title or a captured pipeline cache.
   Do not compile every combination.
5. Add a real game shader corpus, frame capture, Metal GPU counters and frame-time percentiles.
   Keep synthetic compile results separate from game FPS and stutter.
6. Add cache telemetry to the launcher: hit rate, compile count, disk use, evictions and archive
   failures. Do not expose game data or paths unnecessarily.

## Reproduction

```sh
cd elvora-launcher/rust
cargo test -p arcane-platform --lib
cargo test -p arcane-xbox --lib
cargo run --release -p arcane -- gpu-shader-bench --iterations 20
rm -rf /tmp/elvora-p10-cache
cargo run --release -p arcane -- gpu-shader-bench --iterations 20 --cache-dir /tmp/elvora-p10-cache
cargo run --release -p arcane -- gpu-shader-bench --iterations 20 --cache-dir /tmp/elvora-p10-cache
```

The second explicit-cache run should report `artifact_cache.hit_before_store=true`. No game file is
read or written by this benchmark.
