# Persistent ARM64 translation cache (Part 5)

Status: the Part 5 cache is implemented in `arcane-cpu::jit::cache` and tested on Apple silicon. It
is an **opt-in layer beside the Part 4 JIT**. It is not wired into `Engine::run`, the launcher or a
game process. The interpreter remains the default path. No FPS result is claimed.

The cache reuses a verified basic-block translation only when the source bytes, the block bounds,
the translation/ABI versions, the relevant JIT configuration and the guest image identity still
match. A cache hit never supplies executable memory directly: the normal `ExecutablePage` RX path
still checks the function envelope and publishes the bytes.

## Layers

| Layer | Implementation | Responsibility |
| --- | --- | --- |
| 1. Live block cache | `JitEngine.blocks` (`HashMap<u64, CachedBlock>`) | Fast repeated dispatch of a compiled page in one run. Source fingerprint checked before every reuse. |
| 2. Persistent cache | `TranslationCache` | Immutable validated entries indexed by source address; loaded from disk at startup. A hit returns `Arc<CacheEntry>` and releases the mutex before page publication or execution. |
| 3. Management | `TranslationCache` and `JitEngine` | Identity, invalidation, LRU eviction, limits, integrity checks, statistics and error accounting. |

The persistent index is in memory after startup, so a normal lookup is a hash-table lookup, an
`Arc` clone and a timestamp update. Disk I/O happens only on `open`, `insert`, `remove`, `clear` and
eviction.

## API and startup

The caller supplies a cache directory outside the game root. One directory is one namespace for
one image and one JIT identity.

```rust
use arcane_cpu::jit::{
    cache_identity, CacheLimits, JitConfig, JitEngine, TranslationCache,
};
use std::sync::Arc;

let config = JitConfig::default();
let limits = CacheLimits::default();
let image_sha256 = image.sha256(); // supplied by the launcher
let identity = cache_identity(&config, image_sha256);

let cache = TranslationCache::open(cache_dir, identity, limits)?;
let mut jit = JitEngine::with_cache(config, Arc::new(cache))?;
```

For the shorter form:

```rust
let mut jit = JitEngine::open_cache_with_image(config, cache_dir, limits, image_sha256)?;
```

`JitEngine::open_cache` is the same call with an all-zero image hash. Use it only for tests or an
unversioned probe; a real launcher must pass the loaded image hash. `JitEngine::new` does not use a
persistent cache and keeps the Part 4 behaviour.

A cache-open failure is returned as `JitError::Cache`. The caller can fall back to `JitEngine::new`
and the interpreter. A store failure does not fail the run; it increments
`JitStats::cache_store_errors`.

The cache directory must not be under a game directory. Part 8 should use an application-support
directory, set ownership/permissions, and keep one subdirectory per image identity.

## Identity and keys

Two identities gate a hit.

**Namespace identity.** Every file stores:

- cache format version (`CACHE_FORMAT_VERSION`, currently 1);
- translator/generated-code version (`JIT_TRANSLATION_VERSION`, currently 5);
- generated-code ABI version (`JIT_ABI_VERSION`, currently 3);
- SHA-256 of the relevant JIT configuration;
- SHA-256 of the loaded guest image.

The configuration hash covers `max_block_instructions`, `max_block_bytes`, the decoder's
`MAX_INSTRUCTION_LEN`, the `JitConfig::optimization` level (`None` or `Basic`), and the
translation/ABI versions. When adaptive mode is enabled, it also covers the initial native level
and the Level 3 source bounds. Hotness thresholds, run budgets, profile limits and cache limits do
not change the persisted initial translation and are excluded. The image hash is separate so two
images cannot share a namespace by accident. Runtime Level 3 pages are not stored; see
[part13-adaptive.md](part13-adaptive.md).

`JIT_TRANSLATION_VERSION` is 5 because Part 8 changed generated code: the vector mapping, the
224-byte frame vector save area, the lazy vector-register cache and the SIMD lowering all change the
bytes for the same guest source. The optimisation level is also hashed into the configuration
namespace. Older entries are rejected at `open` and translated again rather than mixed with Part 8
code.

**Block identity.** A block is stored under `source_start`, with a SHA-256 of the source bytes and
up to 15 bytes of readable lookahead. The lookahead detects a changed fallthrough boundary even
when the block body is unchanged. The key also includes the namespace identity, so a source hash
alone is never enough.

The file name is `{source_start:016x}-{source_sha256_hex}.arcjit`. The address is in the name so
identical instruction bytes at two guest addresses use two files.

## Stored data

Each `CacheEntry` stores:

| Field | Purpose |
| --- | --- |
| `source_start`, `source_bytes`, `validation_bytes` | Original guest block identity and hashed window. |
| `guest_bytes` | Guest bytes covered by the translation. |
| `instruction_count`, `boundaries` | Decoded x86-64 instruction offsets and lengths. |
| `end` | Static `BlockEnd` (fallthrough, jump, conditional, call, return). |
| `code`, `code_sha256` | Complete ARM64 block bytes and integrity checksum. |
| `source_sha256` | SHA-256 of the source plus readable lookahead. |
| `created_unix_ms`, `last_used_unix_ms`, `access_count` | Creation and access information for diagnostics and eviction. |

The cache does not store relocation state, host pointers or absolute code addresses. Generated
code uses the Part 3 ABI and the current memory base supplied at run time. A cached translation is
therefore position-independent in the same sense as the Part 4 page.

## File format

Files are little-endian. The fixed header is 262 bytes:

| Offset | Size | Field |
| --- | --- | --- |
| 0 | 8 | magic `ELVJITC1` |
| 8 | 2 | format version |
| 10 | 4 | translation version |
| 14 | 4 | ABI version |
| 18 | 32 | configuration hash |
| 50 | 32 | image hash |
| 82 | 8 | source start |
| 90 | 4 | source bytes |
| 94 | 4 | validation bytes |
| 98 | 4 | guest bytes |
| 102 | 4 | instruction count |
| 106 | 4 | boundary count |
| 110 | 4 | code bytes |
| 114 | 4 | code words |
| 118 | 1 | `BlockEnd` tag |
| 119 | 7 | zero padding |
| 126 | 8 | target |
| 134 | 8 | next |
| 142 | 32 | source SHA-256 |
| 174 | 32 | code SHA-256 |
| 206 | 8 | created Unix milliseconds |
| 214 | 8 | last-used Unix milliseconds |
| 222 | 8 | access count |
| 230 | 32 | header SHA-256 |

The header checksum covers bytes 0..230 plus the complete boundary sequence. The code checksum
covers the code bytes. Boundaries are five bytes each (little-endian `u32` offset and `u8` length);
code follows them. The loader requires an exact file length, a non-empty code word count, sequential
boundaries that cover `source_bytes`, and a code length that fits the cache and host-page bounds.
Unknown block-exit tags, bad padding assumptions, truncated headers and trailing bytes are rejected.

## Startup and read path

`TranslationCache::open`:

1. Creates the directory if needed.
2. Reads only regular `.arcjit` files. Unrelated files and symlinks are left alone.
3. Rejects and removes files larger than the configured cache byte limit.
4. Verifies magic, header/boundary checksum, exact length, identity, code checksum, boundary
   sequence and code size.
5. Loads valid entries into the in-memory index and applies the storage limits.

A removed invalid file is counted in `invalid_files`; corrupt or unreadable files also increment
`load_errors`. An identity mismatch removes the file from this namespace. This is deliberate: a
changed translation or configuration must not leave reusable code behind.

A JIT lookup does not execute a cache entry immediately. It first:

1. Reads the current source window from guest memory.
2. Recomputes the source SHA-256 and compares it with the entry.
3. Checks the configured block instruction and byte bounds.
4. Recomputes the code SHA-256 and compares it with the entry.
5. Publishes the code through `ExecutablePage::from_bytes`, which checks the Part 3 prologue/final
   return envelope and the one-page bound, then applies RX and i-cache invalidation.

If any check fails, the entry is removed, the block is decoded and translated fresh, and the
current run continues. A cache file is never mapped directly or executed from its file bytes.

## Write path

A fresh block is cached only after all of these succeed:

1. Decode and block planning.
2. Translation.
3. Generated-length checks against the decoded block.
4. RX page publication.

The engine captures the decoded source bytes and readable lookahead during planning, hashes that
snapshot, and keeps the hash with the plan. It re-reads the current source before insertion and
rejects the store if the current hash differs from the snapshot. The block is never paired with a
source hash read after compilation. On success it calls `TranslationCache::insert`. The cache writes a new owner-only temporary file, closes it, and renames
it atomically over the destination. A failed write increments `store_errors`; it does not undo the
live page or fail execution. A failed translation or page publication creates no persistent entry.

The write path does not call `fsync` for every translated block. Atomic rename means a normal
process restart sees either the old complete file or the new complete file, never a partially
published one. A host crash can lose the newest entry; the loader then rejects a missing or damaged
file and compiles fresh. A synchronous fsync per block measured milliseconds on APFS and would make
cache stores the dominant compile cost. The trade-off is recorded here, not hidden.

## Invalidation

Invalidation is layered:

- **Live source change:** the Part 4 FNV fingerprint over the block plus lookahead is checked before
  every live-page reuse. A mismatch drops the page and the persistent entry.
- **Persistent source change:** the full source SHA-256 is checked on every persistent hit. A
  mismatch removes the entry before translation.
- **Translation/backend change:** bump `JIT_TRANSLATION_VERSION` (or the format/ABI version). Old
  files are removed at `open`; `with_cache` also rejects an identity that does not match the
  engine configuration.
- **Configuration change:** the configuration hash covers only inputs that change generated code or
  block bounds, including the optimisation level. A changed hash is a different namespace.
- **Image change:** the image SHA-256 is part of the namespace. Part 8 must supply the real loaded
  image hash.
- **Explicit invalidation:** `JitEngine::invalidate(address)` removes the live block and matching
  persistent entry. `invalidate_all` clears live blocks and the cache's owned files.

A cache clear removes the files indexed by this cache and its temporary files. It does not delete
unindexed `.arcjit` files, unrelated files, game files, loader caches or compatibility caches. The
caller should still use one directory per namespace so opening a different image does not treat
another namespace's files as incompatible.

## Eviction and limits

`CacheLimits { max_entries, max_bytes }` bounds the persistent namespace. The limits apply to
validated entries and their encoded bytes. Eviction runs after insertion and after startup loading:

1. The newly inserted address is protected from its own insertion eviction.
2. The victim is the least-recently-used entry by last-use timestamp, then access count, then
   creation timestamp, then address.
3. The victim's file is removed. A missing file is not an error.
4. `evictions` increases.

The Part 4 live map still uses `max_cached_blocks`; a full live map returns `CacheFull` rather than
silently evicting an executing page. Persistent eviction does not invalidate a live page. A later
hit can restore it from disk.

## Concurrency

`TranslationCache` is `Clone` and thread-safe. Clones share one `Arc<Mutex<CacheInner>>`, one
write mutex and one directory. A lookup holds the index mutex only for the timestamp update and the
entry `Arc` clone, then releases it before page publication or execution. Inserts take the write
mutex, publish the file, then take the index mutex for the map update and eviction. A lookup can
continue against the old index while a file is being written; it does not wait for disk I/O. Eviction
and removal take the write mutex so a removed entry cannot be resurrected by an in-flight writer.
A poisoned mutex is recovered so one panicking caller does not disable the cache.

`JitEngine` itself is still single-threaded. Sharing one engine between threads requires external
serialization of `run`, `invalidate` and `invalidate_all`. Multiple cache objects in one process can
see last-writer-wins files because writes use atomic rename. Multiple processes have no cross-process
lock; use one cache directory per process or accept last-writer-wins. The cache does not execute files as files; a writer with access to the cache directory can still
craft code bytes with valid checksums, so protect the directory and keep the Part 3 trust boundary.
The cache does not execute an unverified file directly.

## Statistics

`JitEngine::stats` adds:

| Field | Meaning |
| --- | --- |
| `cache_hits` | Persistent entries accepted and published by this engine. |
| `cache_misses` | Lookups that found no entry before planning. |
| `cache_invalidations` | Stale, corrupt or explicitly invalidated entries. |
| `cache_stores` | Successful persistent inserts. |
| `cache_store_errors` | Failed inserts; the run continued. |

`JitEngine::cache_stats` returns the cache snapshot: `entries`, `code_bytes`, `disk_bytes`, `hits`,
`misses`, `invalidations`, `evictions`, `invalid_files`, `load_errors`, `stores`, `store_errors`,
limits and identity.

## Safety boundaries and limitations

Implemented:

- Cache files are never executed directly; RX publication and Part 3 envelope checks still run.
- Source SHA-256, full header/boundary checksum, code SHA-256 and exact length checks.
- Namespace versioning for format, translation, ABI, configuration and image.
- Bounded entries/bytes and LRU eviction.
- Atomic temp write and rename; owner-only directory and file mode on Unix.
- The cache never derives a path under the game root. The caller must supply a dedicated directory
  outside the game root; the library cannot infer that root from a path.
- Store errors are non-fatal and visible in statistics.
- One cache directory can be cleared without touching unrelated files.

Not implemented, and therefore explicit limitations:

- **Deep ARM64 verification.** The cache checks the Part 3 function envelope, code hash and page
  bound. It does not decode every ARM64 instruction or prove semantic equivalence. The Part 3
  translator remains the trust boundary for code bytes.
- **Cross-process locking.** Atomic rename makes concurrent writers safe at the file level, but
  there is no lease or reader/writer lock. The last writer wins.
- **Crash durability.** The write path is atomic but not fsynced per entry. A host crash may lose the
  newest entries; the loader rejects incomplete files.
- **Automatic access persistence.** Last-use and access counts update in memory. They are written on
  a new entry but are not flushed on every hit. Eviction across a restart therefore uses the values
  stored at the last insert.
- **TOCTOU on guest source.** Source bytes are read and hashed just before execution. A guest write
  after that check can change the source while the page runs, exactly as in Part 4.
- **Application wiring.** Part 5 is a library layer. The launcher does not open the cache, supply an
  image hash, set a production path or measure real startup yet.
- **JIT entitlement.** A signed hardened launcher may refuse anonymous RX pages. Part 8 must probe
  the entitlement and fall back to the interpreter before enabling the cache.
- **Part 3 subset.** Indirect control flow, full SSE3/SSE4/AVX2, x87, atomics, traps and host-call
  boundaries remain
  outside this backend. Unsupported blocks create no cache entry.
- **No FPS claim.** The measurements are synthetic release-build block timings, not a game benchmark.

## Tests

Commands:

```sh
cd elvora-launcher/rust
cargo test -p arcane-cpu --lib jit
cargo test -p arcane-cpu --lib
cargo clippy -p arcane-cpu --all-targets -- -D warnings
```

Cache and JIT tests cover:

- creation, in-memory lookup and exact metadata round-trip;
- reopen/restart restoration;
- repeated execution and cached-versus-fresh result equality;
- source modification and stale-entry removal;
- version and configuration mismatch;
- corrupt code, boundary, magic, truncation and trailing bytes;
- invalid entry metadata and oversized entries;
- byte-limit and entry-limit eviction, including identical code at different addresses;
- explicit invalidation and cleanup that preserves unrelated files;
- concurrent insert/lookup;
- failed translation produces no entry;
- a source write between compilation and cache insertion cannot create a stale entry;
- a structurally invalid cached code page is never published;
- cache hit/miss/error statistics.

The restart tests exercise the library boundary (drop the engine, reopen the cache directory). A
true launcher/process restart is Part 8 work. The source-race test mutates guest bytes immediately
before the post-compile cache read and asserts that no file is stored.

## Measurements

Release build, Apple M3, 2026-12-09, one 3-instruction block (`mov rax, 5; add rax, 3; ret`).
These are observations with `OptimizationLevel::Basic`, the current default; process startup and host
load add variance.

| Measurement | Result |
| --- | --- |
| Fresh cold interpreter run | about 113 µs (one sample, high variance) |
| Fresh translation + page compile | about 20.5 µs |
| Populate run with cache store | about 341 µs |
| Cache startup/open, median of 20 | about 57.7 µs |
| First restored cached run | about 18.1 µs |
| Fresh hot execution | about 111 ns |
| Cached hot execution | about 107 ns |
| Cache lookup (hit), direct in-memory | about 32 ns |
| Cache lookup (miss), direct in-memory | about 25 ns |
| Cache entry | 1 |
| Generated code | 244 bytes |
| Cache file | 521 bytes |
| Generated memory reservation | 16,384 bytes |
| Generated executable bytes | 244 bytes |

The lookup rate is a deliberately mixed 50% hit/50% miss microbenchmark, not a game hit rate. A
restored engine in the same benchmark had 1 hit, 0 misses, 0 translations and 0 compilations on its
first run. The first cached run includes the source check, cache lookup, code check, RX page
publication and execution; it does not include decode, translate or compile.

The small block is a warning against overclaiming. Its restored first run (about 18 µs) can be
slower than one warm cold run, because the cache pays SHA-256 and page publication costs for only
three instructions. It avoids the later translation/compile. The result depends on block size and
hotness. A real workload reuses many blocks and runs them repeatedly; no game or application
startup speedup is claimed from this synthetic block.

A second one-block observation uses 64 `add rax, 1` instructions plus `ret` (257 source bytes):

| Measurement | Result |
| --- | --- |
| Fresh cold interpreter run | about 32.8 µs |
| Fresh translation + page compile | about 24.5 µs |
| Populate run with cache store | about 485 µs |
| Restored cached run | about 11.7 µs |
| Generated code | 492 bytes |
| Cache file | 1,079 bytes |
| Cache translations / compilations on restored run | 0 / 0 |

The cache-store cost is visible: about 341 µs for the small file (521 bytes), against about 20.5 µs
for translation and page compile without a store. The store is paid once per newly compiled block.
This is why lookup is separated from disk I/O and why the write path does not fsync every block. It
is not a claim that cache stores are free. The 64-add block generated 492 bytes under Part 6; the
Part 5 baseline for the same source was 1,408 bytes.

Reproduce with:

```sh
cargo test -p arcane-cpu --release --lib jit::tests::benchmark_persistent \
  -- --ignored --nocapture
cargo test -p arcane-cpu --release --lib jit::tests::benchmark_persistent_cache_larger \
  -- --ignored --nocapture
```

## Part 8 handoff

Part 5 is intentionally not wired into the shipping execution path. Part 6 adds the optimisation
level to the cache namespace. Part 7 adds parallel batch publication and page leases but keeps the
cache at the library boundary. Part 8 should:

1. **Derive a stable image identity.** Hash the loaded guest image (or a documented loader image
   digest) and pass it to `open_cache_with_image`. Do not use the all-zero test identity in
   production. Keep the identity stable across launches for the same image.
2. **Choose and own the cache directory.** Use an Application Support path, not the game root. Use
   one namespace per image and configuration; apply user-only permissions and a size budget.
3. **Probe the JIT path first.** Attempt the anonymous RX probe; if the signed launcher refuses it,
   keep `Engine::run` and the interpreter, and do not create misleading cache statistics.
4. **Wire the optional backend.** Add a launcher/runtime switch that creates the cache, attaches it
   with `with_cache`, and keeps the interpreter as the fallback. Do not replace `Engine::run` or
   disable the existing image/compatibility caches.
5. **Expose diagnostics.** Report cache hits/misses, invalid files, evictions, store errors, disk
   and code bytes, and the identity versions. Keep store errors non-fatal.
6. **Define cleanup.** Clear only this namespace on an explicit rebuild or incompatible version
   change. Never clear unrelated loader or game caches.
7. **Measure a real startup.** Repeat the startup, first-run, repeated-run and disk/memory
   measurements with the launcher and a real image. The library numbers above are not application
   startup times.
8. **Revisit durability.** If the product requires crash-safe persistence, add a bounded background
   writer or an explicit flush policy. Do not make every execution wait on fsync.
9. **Keep the safety gate.** Re-check source hashes, cache identity and the RX function envelope on
   every load. Do not add direct execution from cache files.
10. **No FPS claim.** Measure a reproducible game scene only after the backend, memory guard and HLE
    path are integrated.

Part 5 is complete at the library boundary: cached and fresh blocks were executed, compared, and
verified with corrupted, stale, version-mismatched and evicted entries. Part 6 is complete at the
same boundary with an opt-in optimised code shape. Part 7 is complete with parallel batch
publication and safe page leases. Part 8 owns launcher wiring, real image identity, signed-app
entitlement testing and game measurements.
