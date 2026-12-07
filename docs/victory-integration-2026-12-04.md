# VORTEX / VIctory-macOS integration: 2026-12-04

This is the engineering record of integrating the GPL-3.0-or-later
VIctory-macOS codebase into Elvora: what was imported, what was built, how the
two programs talk, what the licence boundary is, and what was actually
measured. It is not legal advice; the specific licensing questions are flagged
for counsel at the end.

> **Update (2026-12-07):** the launcher's Xbox Play action is **VORTEX**
> (Virtualized Orchestration Runtime for Translated EXecution), formerly **VX**:
> `AppModel.playViaVX` calls `VXPlay`, which starts the user's separate GPL
> VIctory checkout under Wine. The bundled
> `xbox-stages` native start remains as the **ARCANE native diagnostic**. No
> VIctory code is linked into Elvora or shipped in `Elvora.app`; the process and
> licence boundary in §2 is unchanged. The 2026-12-04/05 notes below are kept as
> history. Performance evidence gates are in [performance-lab.md](performance-lab.md).

## 1. What was integrated

| Piece | Location | Licence | Relationship to Elvora |
| --- | --- | --- | --- |
| Complete VIctory-macOS source, commit `d6436a3cf84c40c4621619578fbc10235e1e5ef2`, 576 files | `elvora-launcher/third_party/victory-macos/` | GPL-3.0-or-later | Unmodified third-party material; not in any workspace |
| `victory-bridge`, a JSON executable over `victory-pe` and `victory-game` | `elvora-launcher/gpl/victory-bridge/` | GPL-3.0-or-later | Separate program; separate Cargo workspace |
| `arcane-victory`, the client and protocol types | `elvora-launcher/rust/engine/crates/arcane-victory/` | Elvora licence | Links no VIctory code; spawns the bridge |
| `arcane victory ...`, the CLI | `elvora-launcher/rust/engine/crates/arcane/src/victory.rs` | Elvora licence | Calls the client; cross-checks imports against Elvora's tables |
| `arcane xbox-load --victory`, the runtime applier | `arcane/src/main.rs`, `arcane/src/victory.rs` | Elvora licence | Queries the bridge, verifies each build patch against guest memory and applies it; no file is written |
| `VXPlay`, the VORTEX Xbox play path | `Sources/ElvoraCore/VXPlay.swift` | Elvora licence | Starts the separate VIctory checkout as a process; no VIctory code is linked |

Four capabilities are now available to ARCANE from VIctory's parsers:

1. **PE32+ census** — sections, imports and delay imports with IAT slots,
   exports and forwards, TLS callbacks, CodeView identity, BLAKE3, and build
   recognition from `victory-game::KNOWN_BUILDS`.
2. **COFF import libraries** — `dll!export` pairs, code/data/const kinds,
   per-DLL counts and non-import members.
3. **Shader containers** — SGD5 stage counts, shader names/kinds/hashes,
   effects and techniques; shader-pack driver, compiler, fingerprint and
   pipeline counts. Metadata only: no shader program is unpacked or emitted.
4. **Runtime build data** — the recognised build label, startup archive and
   the build's watchdog patch list, with an in-file presence check for every
   patch. `arcane xbox-load --victory` applies the patches to mapped guest
   memory only after re-checking the expected original bytes there.

The tree is byte-identical to the pre-takedown clone. `ELVORA-SHA256SUMS` has
576 entries; the manifest digest is `109e245f…55c57` and the GPL text digest is
`3972dc97…36986`. Provenance and the origin's HTTP 451 status are recorded in
`elvora-launcher/third_party/victory-macos/ELVORA-PROVENANCE.md`.

## 2. The licence question, specifically

Elvora's root licence is source-available, not open source. It defines a
"Modified Version" to include works created by "linking, combining or otherwise
building upon the Software" (§1.4), grants no right to distribute (§2), and
prohibits distribution without written permission (§3(a)). It also recognises
third-party material governed by its own licence, and says that licence prevails
for that material (§1.7, §6.3, §9).

Three operations were considered. Two create a real conflict and were **not**
performed.

### 2.1 Linking the crates into an Elvora binary — conflict, not done

If `arcane` (or any Elvora crate) depended on `victory-pe`/`victory-game`, the
resulting binary would be a work based on GPL-3.0 code. GPL-3.0 §5 requires the
whole to be conveyed under GPL-3.0-or-later, and §10 forbids additional
restrictions. Elvora's licence is not GPL-3.0 and forbids the distribution that
GPL §5/§6 would require. Such a binary could not lawfully be conveyed under
either licence unless the licensor relicensed the linking Elvora component
under GPL-3.0-or-later.

That relicensing is a decision only the copyright holder can make, and it was
not made here. The only compliant direct-link path, if it is ever wanted, is:
put the linking component under GPL-3.0-or-later, convey the combined work under
GPL-3.0, and keep Elvora's own licence for the parts that do not link.

### 2.2 Shipping the bridge inside `Elvora.app` — conflict, not done

An app bundle containing `victory-bridge` would distribute a GPL-3.0-or-later
binary. GPL §6 requires corresponding source and §10 forbids extra terms, while
Elvora's licence grants no distribution right at all. The bridge is therefore
built on demand, lives outside the app, and is located at run time through
`--bridge`, `ELVORA_VICTORY_BRIDGE`, a sibling path, or the development build.

### 2.3 Vendoring the source and running it as a separate program — permitted

The vendored tree and the separate bridge workspace are aggregation, not a
combined work: they exchange bytes over argv, stdout and stderr, which is the
ordinary separate-program boundary. Each side keeps its own licence, the GPL
text and copyright notices are preserved, and no additional restriction is
placed on the GPL material. This is the arrangement Elvora's §1.7/§6.3/§9
contemplate.

If the bridge is ever distributed, the distributor must supply the complete
corresponding source (this tree, the bridge workspace and its lockfile), keep
the GPL text and notices, add no restrictions, and honour GPL §11's patent
grant. Conveying the Elvora application itself remains governed by Elvora's
own licence and its no-distribution clause — a separate question from the GPL.

Counsel should confirm the aggregation analysis for the intended distribution
model; it is fact-specific, and this record states the reasoning rather than a
legal conclusion.

### 2.4 The bridge's own licence: a textual scope conflict, mitigated

The bridge is Elvora-authored but GPL-3.0-or-later. The root licence's
definitions do not carve it out: §1.2 calls Elvora source "Software" unless it
is Third-Party Material, and §1.7 limits Third-Party Material to material *owned
by a third party*. A literal reading therefore puts `gpl/victory-bridge/` under
the root licence, while GPL-3.0 §10 forbids the additional restrictions that
licence imposes.

This is a conflict in the licence text, not in the running system. The
mitigation, recorded in `elvora-launcher/gpl/README.md` and in the notices, is
that the directory is a separately licensed component governed by its own
`LICENSE`; it is not built into `Elvora.app` and no Elvora crate links it. The
licensor should make that textual by adding a "Separately Licensed Component"
category to §1.2/§1.7, or by moving the directory outside the Elvora repository.
This record does not amend the licence.

## 3. Architecture

```
arcane victory pe <file> --check-providers
  │
  ├─ arcane_victory::Bridge::discover
  │    explicit --bridge → ELVORA_VICTORY_BRIDGE → sibling of arcane
  │    → elvora-launcher/gpl/victory-bridge/target/{release,debug}/victory-bridge
  │
  ├─ bridge.info()                    identity + licence check, every run
  │    protocol must be 1, tool "victory-bridge", licence "GPL-3.0-or-later"
  │
  ├─ bridge.pe(path)                  one child process, argv + stdout
  │    bounded read (64 MiB stdout, 1 MiB stderr), 30 s default timeout,
  │    strict protocol-1 decode, unknown fields rejected
  │
  └─ check_providers(&report)         static lookup in Elvora's GDK tables
       per import: bound | partial | unresolved | missing-module
```

The client never writes to the input. The bridge opens the file read-only,
maps nothing, executes nothing and has no game-data store.

### Protocol 1

Success: one JSON object on stdout, exit 0:

```json
{"protocol":1,"tool":"victory-bridge","tool_version":"0.1.0","command":"pe",
 "input":{"path":"…","bytes":120181760,"blake3":"…"},
 "known_build":"Series 1.0.2.1",
 "image":{"machine":34404,"machine_name":"amd64","imports":[…],"tls":{…}}}
```

Failure: one JSON object on stderr, exit 1 (bad input), 2 (usage) or 3 (I/O or
over `--max-bytes`):

```json
{"protocol":1,"tool":"victory-bridge","tool_version":"0.1.0",
 "error":{"kind":"malformed","message":"export table: …"}}
```

Bounds: 2 GiB input cap; shader lists capped at 4,000 shaders, 2,000 effects
and 4,000 pack entries with explicit `omitted` counters; pack search skipped
above 512 MiB unless the file starts with the pack magic; no shader program is
unpacked. If a file yields both a database and a pack candidate that fails to
parse, the database is still reported and `pack_error` records the pack
failure, so a corrupt pack is never silently absent.

The `arcane victory --json` output is one envelope for every command. The
bridge's own `protocol`, `tool`, `tool_version` and `command` fields are
validated and then removed, so `report` holds only the report body:

```json
{"protocol":1,"tool":"victory-bridge","command":"pe","tool_version":"0.1.0",
 "report":{…},"providers":{…}}
```

`providers` appears only with `--check-providers`; `info` uses the same shape
with a `{licence, upstream, program}` report.

The `runtime` command returns the build and its watchdog patches:

```json
{"protocol":1,"tool":"victory-bridge","tool_version":"0.1.0","command":"runtime",
 "input":{"path":"…","bytes":120181760,"blake3":"…"},
 "build":{"label":"Series 1.0.2.1","blake3":"…","startup_archive":"appdata0.rpf",
          "patches":[{"rva":35757532,"original":"732e","replacement":"6690","present":true}]}}
```

`present` says the input file contains the expected original bytes. The engine
checks the mapped bytes independently before writing a replacement, because the
mapped image has relocations applied and a mismatched build must fail rather
than be patched at the wrong site.

## 4. What was measured

### 4.1 The retail title, read-only

Command:

```sh
arcane victory pe '/Volumes/T7 Shield/PS5/GTA6/game_scarlett_master.exe'
```

Result:

| Fact | Value |
| --- | --- |
| File size | 120,181,760 bytes |
| BLAKE3 | `b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93` |
| Recognised build | `Series 1.0.2.1` (from `victory-game::KNOWN_BUILDS`) |
| Image | PE32+ amd64, `windows-gui`, base `0x140000000`, image `0xb06d000`, entry RVA `0x56a1ec8` |
| Sections | 10, 184,966,180 section virtual bytes |
| Imports | 587 in 68 modules |
| Exports | 1 |
| TLS | 2 callbacks at RVAs `0x55dd4f4`, `0x55e2ebc` |
| CodeView | `game_scarlett_master.pdb`, key `2A6912BAEB4F427F4C4C44205044422E1` |

The BLAKE3 is exactly the hash in VIctory's `KnownBuild` table, so VIctory's own
build identification recognises Elvora's dump. That is a genuine cross-project
check, not a copied constant: the parser computed the hash from the file.

Elvora's independent reader agrees on the module count (68) and the image
geometry (`0x140000000`, `0xb06d000`, entry VA `0x1456a1ec8`), and lists 11
memory regions = headers + 10 sections. The earlier note of "68 sections" was
the module count, not sections; this run corrects it.

### 4.2 Import/provider cross-check

Command:

```sh
arcane victory pe <title> --check-providers
```

Result:

```
providers (static table lookup, not an IAT bind; delay imports count only as delay-unbound):
  155 bound, 4 partial, 335 unresolved, 93 missing-module, 0 delay-unbound across 68 module(s)
```

The check reads the delay-load table too, but does not count those imports as
bound: ARCANE has no delay-import binding, so a delay import whose provider
exists is reported as `delay-unbound` (with its own count, list and per-module
flag) rather than as a capability. The retail title has no delay imports, so
these totals are unaffected. `335 + 93 = 428` not provided;
`155 + 4 + 428 = 587`. This reproduces exactly
the loader's measured `--no-support-dlls --execute 400` split of **155 bound /
4 partial / 428 unresolved**, from a static read that executes nothing. It also
agrees with the earlier `xbox-architecture-alignment` record, which listed 587
title imports with provider/state from the loader, and with Elvora's own
68-module count. The bridge adds the complete per-symbol list without mapping
the image.

The comparison is deliberately against the **no-support-images** configuration.
The cross-check models only host providers, so the 93 `missing-module` rows
include modules that a shipped guest DLL supplies: `Bink2Scarlett.dll`,
`XboxBvhBuilder.dll` and `libHttpClient.GDK.dll` among them. With support images
loaded, the loader binds those to guest exports and measures 354 bound (209 to
shipped-DLL exports), 4 partial and 229 unresolved. Both numbers are correct for
their configuration; neither is a boot claim. The
partial entries are the four `xmem.dll` default-heap hooks, each carrying its
recorded limitation text. The JSON form is valid and carries all 68 module
summaries, 428 issues and the 4 partial entries:

```sh
arcane victory pe <title> --json --check-providers
```

The cross-check is a table lookup against `arcane_xbox::gdk`; it does not touch
guest memory, install a stub, read a support image, or make `startable()` true.
A "bound" line means a host provider exists in the table, not that this run
executed it, and a `missing-module` line means only that the static table has no
entry: a shipped guest DLL can still answer it at load time.

### 4.3 A shipped DLL

```sh
arcane victory pe '/Volumes/T7 Shield/PS5/GTA6/Game/XboxBvhBuilder.dll'
```

884,224 bytes; PE32+ DLL, base `0x180000000`, image `0xde000`, entry `0x227cc`;
7 sections; 57 imports in 21 modules; 12 exports; TLS directory present with no
callbacks; relocations, exception table and load config present. No build
recognition, correctly: the table identifies the title, not its DLLs.

### 4.4 Runtime build recognition and watchdog patches

Command:

```sh
arcane xbox-load <title.exe> --victory --probe-unresolved --execute 1
```

Result:

```
victory: build "Series 1.0.2.1"; 3/3 watchdog patch(es) applied; startup archive appdata0.rpf present
execute: stopped at entry=0x1456a1ec8: instruction limit of 1 reached (instructions=1)
```

The bridge reported all three patch sites present in the input (`0x2215bdc`,
`0x2215c70`, `0x2215d84`; `732e`/`7404` replaced by `6690`). The engine then
re-read each RVA in mapped guest memory, matched the expected original bytes,
temporarily made the containing `.text` section writable, wrote the replacement
and restored read-execute protection. No file was modified. The recognised
build's startup archive lives under `Game/` in this dump, so both the
executable's directory and its `Game/` child are checked.

A 250,000,000-instruction run with the same flags reached the limit with no
fault: `instructions=250000000`, 214.6 s, 1,162,817 instructions/s, guest-heap
peak 1,245,184 bytes. Before the locked byte-ALU fix, a 500M attempt stopped at
193,044,714 instructions on `f0 20` (`lock and byte ptr [...]`); that form is
now implemented. A 500M-budget run then reached **263,231,341** instructions and
stopped on the diagnostic probe for `api-ms-win-crt-utility-l1-1-0.dll!qsort`,
the next unresolved CRT import. The probe is diagnostic; a normal run is still
refused by the unresolved-import gate. No frame or device exists.

### 4.5 Cost

| Measurement | Value |
| --- | --- |
| Release bridge, `pe` on the 114.6 MiB title | cold 0.35 s; warm 0.07 s (best of three), 0.05 s user |
| Debug bridge, same | 1.70 s wall, 1.53 s user |
| Release binary size | 757 KiB |
| Per-run process overhead in `arcane victory` | one `info` check + one report process |

The bridge is a separate process; only the one-time `runtime` query is on the
launch path. The measured run has moved from the older 150 M budget to
263,231,341 instructions before the `qsort` probe (see §4.4).

## 5. Verification

| Check | Result |
| --- | --- |
| `cargo test` in `elvora-launcher/gpl/victory-bridge` | 12 passed, 0 failed |
| `cargo test -p arcane-victory` | 21 passed, 0 failed (5 unit, 16 integration) |
| `cargo test -p arcane` | 27 passed, 0 failed (25 unit + 2 CLI integration), including runtime-plan and mapped-site error paths |
| `cargo test -p arcane-xbox --lib` | 218 passed, 0 failed, including an RX code-patch protection test |
| `cargo test -p arcane-cpu --lib` | 105 passed, 0 failed, including locked byte ALU |
| `cargo test --workspace` | 553 passed, 0 failed |
| `swift test --filter VXPlayTests` | 28 passed, 0 failed at the time (2026-12-05); 42 on the 0.8.3 tree |
| `swift test --filter ElvoraTests` | 246 passed, 8 skipped, 0 failed (includes the Xbox panel order and localisation keys) |
| Real title read + provider check | 587 imports, 155/4/335/93, as above |
| Real title runtime apply | build `Series 1.0.2.1`, 3/3 watchdog patches, startup archive found; 250M limit, 263,231,341 before the `qsort` probe |
| Real shipped DLL read | parsed, 57 imports, 12 exports |
| `shader` on a non-container | refused, exit 1, `unsupported-format` |
| `--timeout u64::MAX`, `--bridge /tmp` | refused as usage / `InvalidPath`; no panic, no fallback |
| Vendored integrity | 576 SHA-256 entries verify |

The bridge tests build synthetic fixtures: a hand-made PE32+ with an import
descriptor, a named and an ordinal import, an export directory and a TLS
callback array; a COFF archive with two import objects and one ordinary member;
an SGD5 database with one shader; a pack header; a database followed by a
broken pack (reported through `pack_error`); a runtime report for an
unrecognised image; plus malformed, oversized and usage paths. No game file is
used by the test suite.

## 6. What is not done

- **No linking.** No Elvora crate depends on VIctory code. Only a process
  boundary exists.
- **No application bundling.** `Package.swift` is unchanged; neither the bridge
  nor the VIctory checkout is copied into `Elvora.app`. The play action uses
  `/Users/kanishk/Documents/VIctory-macOS` when present, the vendored checkout
  otherwise, or `VICTORY_ROOT` / `ELVORA_VICTORY_SCRIPT`.
- **No Windows-only crates built or linked by Elvora.** `victory-metal`,
  `victory-d3d12`, `victory-dxgi`, `victory-hle`, `victory-loader`,
  `victorymsc*` and `victoryfx*` are not compiled or tested by Elvora. The
  external checkout's own `setup.sh` has built CrossOver Wine and
  `victory.exe`; on 2026-12-04 GPTK 4.0b3 and `target/wineprefix-play` were
  installed there.
- **No shader data in the dump.** The shipped folder has no `.sgd` or `.lib`
  file, so `implib` and `shader` are verified against synthetic fixtures only.
  Shader databases live inside the game's archives; extracting them is a
  separate, user-driven step. `shader` refuses a file that merely contains the
  ASCII "SGD5" (the retail EXE does), because only a parsed database table is
  evidence of a container.
- **ARCANE runtime path is partial.** `arcane xbox-load --victory` queries the
  build, verifies and applies all three watchdog patches to guest memory, checks
  the startup archive and then executes. It does not implement the unresolved
  imports, the graphics device, the shader compiler or the RPF9 table of
  contents, and it presents no frame. The measured stop is recorded in
  `gta6-runtime-status.md`. The separate VIctory/Wine path did present a frame
  on 2026-12-04; that is not an ARCANE frame.
- **No Metal/D3D12 device, swapchain, PSO or frame on the ARCANE path.**

### 6.1 The VORTEX Xbox play path (formerly VX; restored 2026-12-05)

The launcher's Xbox Play action calls `AppModel.playViaVX`, which starts the
user's VIctory checkout through `tools/macos/victory.sh` as a separate process.
The bundled ARCANE `xbox-stages` start remains as the native diagnostic; it is
not the play path. The runtime is deliberately **not** the Elvora engine: the
button says "Play in VORTEX", and the panel names VIctory (GPL-3.0-or-later),
CrossOver Wine and Metal so the attribution and boundary stay visible.

The plan follows the runtime's contract, not a reimplementation:

- root: `/Users/kanishk/Documents/VIctory-macOS` when present, then the vendored
  checkout, then `VICTORY_ROOT` / `ELVORA_VICTORY_SCRIPT` overrides;
- script: `<root>/tools/macos/victory.sh`, executable;
- Wine: `WINE` when set, otherwise `<root>/target/wine-cx` or the
  `~/Library/Caches/victory-macos` fallback;
- `<wine-root>/lib/external/D3DMetal.framework` exists with a real D3DMetal
  binary and version;
- `victory.exe`, the selected VIctory profile and wineserver exist;
- the title is readable and outside the VIctory checkout;
- the package layout is flat, using an APFS symlink stage for a nested dump.

The command is exactly the script's positional form:

```sh
tools/macos/victory.sh run 'Z:\Volumes\…\game_scarlett_master.exe' --console series-s --execute
```

The profile comes from the Mac's RAM (`16gb`, `24gb`, then `m1max`) unless
`VICTORY_SET` is already set; `m5pro`, `m5air-16gb`, `fps30` and `zerocopy` are
available through that override. Series S is used below 32 GB. The launcher sets
`WINEPREFIX` (the persistent default), `VICTORY_GAME_DIR`, and a unique
`VICTORY_QUIT_FILE` under `/tmp`. Before Play it checks `appdata0.rpf` and the
nested layout. For a nested dump it creates or reuses an APFS symlink stage in
`~/Library/Caches/Elvora/Victory/<folder>-<hash>-stage`; the pre-hash
`<folder>-stage` path is reused only after its links are re-verified. Staging
happens automatically before Play; the panel's **Recheck** belongs to the
native diagnostic. The original dump is never copied or modified.

Lifecycle:

- a lock at `~/Library/Application Support/Elvora/victory-run.lock` refuses a
  second run before `victory.sh` can run `wineserver -k`; a stale lock whose PID
  is gone is reclaimed;
- stdout and stderr go to a per-run log under
  `~/Library/Logs/Elvora/Victory/`;
- the launcher polls the log every two seconds and shows `build`, `console`,
  `title dll`, `missing dlls` and `title exited with` markers (the host capture is
  every six seconds since 0.8.3);
- while any VORTEX session is live, starting another title is refused, an
  in-flight report scan is cancelled, and the panel hides the native diagnostic,
  Retry and (once stopping) Stop so no second heavy job can run;
- Stop writes `VICTORY_QUIT_FILE`, waits 20 s, then uses `wineserver -k` with the
  same prefix and says it did; the quit file and lock are removed either way;
- a nonzero exit keeps the last 12 log lines in the panel; the full log and the
  `crashes.log` path under the prefix are on disk, reachable through **Open VORTEX log**
  (the panel does not add a separate crash-log row).

State on this machine (2026-12-04): the external checkout exists, its CrossOver
Wine is built, and GPTK 4.0b3, `victory.exe` and `target/wineprefix-play` were
installed. The happy path ran end to end on 2026-12-04: the title rendered its
Account Picker at 30 fps, then stopped cleanly with exit 0; the screenshot and
hashes are in `gta6-runtime-status.md`. This is a VIctory/Wine frame, not an
ARCANE frame and not gameplay. No frame was produced by the 2026-12-05 launch
profile; it is launch configuration, not a frame-rate claim.

The 28 Swift focused tests cover the plan and exact arguments, profiles,
readiness, staging, the lock, a real quit-file stop, long-log status parsing, a
corrupt lock and the crash-log locator. The launcher also has an **Open VORTEX log**
row, a live status row and **Stop the VORTEX session**; quitting the launcher stops a
live run through the same quit file. Starting the retail title still requires
the user to install Apple's Game Porting Toolkit and run VIctory's `setup.sh`;
the result runs under Wine, not on ARCANE.

#### Launch profile added 2026-12-05

VORTEX starts in `checkout` mode by default: it leaves every checkout value untouched. The following
candidate profile is applied only when the caller explicitly sets
`VX_PERFORMANCE_MODE=optimised`. `VXPlay.applyPerformance` keeps the checkout's set as the base and
adds only values the caller has not set; the GPU budget is the one exception, clamped to the policy
range below even when supplied:

- `VICTORY_GPU_BUDGET_MB` is capped at 30% of physical memory up to 16 GB, 35%
  up to 32 GB and 40% above, rounded up to 512 MiB and clamped to 2–48 GiB. On
  this 8 GB M3 that is 2,560 MB. It is a conservative host-heap cap, not a
  measured target, and 8 GB is below the Macs VIctory's testers used.
- the m5pro/24gb CPU switches: `WINEMSYNC=1`, `VICTORY_ASYNC_SUBMIT=1`,
  `VICTORY_QUICK_SYNC=1`, `VICTORY_DISJOINT_SPANS=1` and
  `VICTORY_CENSUS_FAST=1`.
- at 24 GB or less, `VICTORY_STEP_OVER=pool`; at 16 GB or less,
  `VICTORY_UPSCALER=6` (the runtime's documented FSR4 workaround).
- `VICTORY_HOST=metal` only when the checkout's Wine has both `winemetal.dll`
  and `victorymsc.dll`; otherwise the default D3DMetal path is used and named
  in the panel. On this machine those DLLs are absent, so the launch profile
  selects D3DMetal. Both paths put the GPU work on Metal.

## 7. Reproduce

```sh
cargo build --release --manifest-path elvora-launcher/gpl/victory-bridge/Cargo.toml
cargo build -p arcane --manifest-path elvora-launcher/rust/Cargo.toml

cd elvora-launcher/gpl/victory-bridge && cargo test
cd elvora-launcher/rust && cargo test -p arcane-victory && cargo test -p arcane

./elvora-launcher/rust/target/debug/arcane victory info
./elvora-launcher/rust/target/debug/arcane victory pe <title.exe>
./elvora-launcher/rust/target/debug/arcane victory pe <title.exe> --check-providers
./elvora-launcher/rust/target/debug/arcane victory implib <library.lib>
./elvora-launcher/rust/target/debug/arcane victory shader <shaders.sgd>
./elvora-launcher/rust/target/debug/arcane victory runtime <title.exe>

./elvora-launcher/rust/target/debug/arcane xbox-load <title.exe> \
  --victory --probe-unresolved --execute 250000000
```

If the bridge is elsewhere:

```sh
ELVORA_VICTORY_BRIDGE=/path/to/victory-bridge arcane victory info
arcane victory pe <file> --bridge /path/to/victory-bridge
```

## 8. Files

| File | Change |
| --- | --- |
| `elvora-launcher/third_party/victory-macos/**` | new: unmodified upstream tree, GPL text, manifest |
| `elvora-launcher/third_party/README.md` | new: licence boundary |
| `elvora-launcher/gpl/README.md` | new: separate-licence scope note |
| `elvora-launcher/gpl/victory-bridge/{Cargo.toml,src,tests,README.md,LICENSE}` | new: GPL bridge and its tests; `src/runtime.rs` adds build patches |
| `elvora-launcher/rust/engine/crates/arcane-victory/**` | new: client, protocol types, tests |
| `elvora-launcher/rust/engine/crates/arcane/src/victory.rs` | new: CLI, provider cross-check and runtime patch applier |
| `elvora-launcher/rust/engine/crates/arcane/src/main.rs` | dispatch, usage and `xbox-load --victory` |
| `elvora-launcher/rust/engine/crates/arcane-xbox/src/loader.rs` | reads/writes guest memory; `patch_guest` crosses RX protection |
| `elvora-launcher/rust/engine/crates/arcane-cpu/src/lib.rs` | locked byte ALU forms (`0xf0 0x20` and siblings) |
| `elvora-launcher/rust/engine/crates/arcane/Cargo.toml` | `arcane-victory` dependency |
| `elvora-launcher/Sources/ElvoraCore/VXPlay.swift` | new: labelled Wine/VIctory launch plan and prerequisite checks |
| `elvora-launcher/Sources/Elvora/{AppModel,Panels,HomeView,Localization}.swift`, `l10n/en.json` | Xbox Play action, panel row and texts |
| `elvora-launcher/Tests/ElvoraCoreTests/VXPlayTests.swift` | new: plan, failures and child-process tests |
| `elvora-launcher/THIRD_PARTY_NOTICES.md`, `THIRD_PARTY_LICENSES/GPL-3.0-or-later.txt` | notices |
| `.gitignore` | bridge `target/` |

## Rank 7 runtime maintenance (2026-12-07)

The vendored `third_party/victory-macos` runtime now scopes warm state to the translator and
launcher driver identity (`VICTORY_DRIVER_ID`), records `warm-bad.txt` as
`<runtime-fingerprint> <key> <why>`, retries current bad keys with `--again`, compacts done/bad
ledgers atomically, rejects unreadable ledgers, refuses an all-unknown `--selection`, and treats a
missing shader book or a worker with no host pipeline as a terminal outcome rather than a silent
no-op. The launcher passes the driver identity, validates the exact manifest before warm/prebuild,
and owns a child-PID heavy-job lock with a real wall-clock timeout.

The launcher normally prefers the user's external `~/Documents/VIctory-macOS` checkout. That
external tree was not modified during this work. It does not report `warm-ledger v2` /
`prebuild-ledger v2`, so the launcher now refuses warm and prebuild from it instead of accepting
legacy bad records or a missing-shader no-op as warm. Integration runs that must exercise these
changes set `VICTORY_ROOT` to the vendored checkout; the external checkout must be updated through
the normal runtime update path before those commands work again. Play is unchanged. The cache
identity changes when the runtime executable changes, so a warm or manifest from the other
checkout is not reused.

The full operational detail and the reproduced failure cases are in
[`vx-warmup-2026-12-07.md`](vx-warmup-2026-12-07.md).
