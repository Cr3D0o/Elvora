# KRYPTA baseline

This directory preserves the audit and reproducible measurements for the existing Elvora
Toolkit and the KRYPTA CLI increments, including RPF9 extraction. It is deliberately separate
from the launcher's release notes: these are one-machine observations, not universal
performance claims.

No game data is stored in this repository.

## Machine and date

| Item | Value |
| --- | --- |
| Mac | `Mac15,3`, Apple M3, 8 GiB unified memory |
| OS | macOS 27.2.1, build 26B131, arm64 |
| Rust | `rustc 1.100.1` (the release build used the launcher workspace) |
| Swift | Apple Swift 6.4.2 |
| Date | 2026-12-08 |
| External volume | `/Volumes/T7 Shield` (read-only for these runs) |

## Existing Toolkit

The installed Toolkit is external to this repository and has no source tree here:

```text
$HOME/Library/Application Support/Elvora/Toolkits/0.2.42-arm-nightly.20261123.1-d035bffef36c
```

- `version.txt`: `0.2.42-arm-nightly.20261123.1-d035bffef36c`
- `relinker --version`: `relinker v0.2.42-arm-nightly.20261123.1`
- `toolkit.json`: 419 hashed files; `libs/` holds 413 `.prx` files.
- `relinker` is an x86-64 Mach-O executable and runs through Rosetta 2 on this Apple-silicon Mac.
- The installed tree is 159 MB (`libs/` is 145 MB).

The existing Toolkit is a black-box conversion bundle. Its relinker source is not present in
this checkout, so KRYPTA cannot port or fairly reproduce its internals. Benchmarks below use
the installed binary and the repository's own reading tools.

## Datasets

All paths are read-only inputs. Sizes and hashes below identify the exact files used; the files
themselves are not committed.

| Dataset | Path | Bytes | SHA-256 |
| --- | --- | ---: | --- |
| GTA VI Xbox RPF9 payload | `/Volumes/T7 Shield/PS5/GTA6/Game/data.rpf` | 481,544,304 | `e5af629ef458bb7be55cae3dc890c69613c8028060ac765d54a4ccd73991640c` |
| GTA VI Xbox executable | `/Volumes/T7 Shield/PS5/GTA6/game_scarlett_master.exe` | 120,181,760 | `e95020b2fa4a721db3df59fdecf75621730ac559d8835252f6c3b658d5a08993` |
| GTA V PS5 eboot (SELF) | `/Volumes/T7 Shield/PS5/GTA5/PPSA04264-app/eboot.bin` | 70,874,174 | `3d8227862aa7b931c5eb4f30760ba4b9437c6a03abe5f5bec50df7d1a6f1582c` |
| PvZ PS5 eboot (SELF) | `/Volumes/T7 Shield/PS5/Plants Vs. Zombies/PPSA29802-app/eboot.bin` | 37,339,513 | `0c4c978fdf9681271d980d720b3eaee650d7f2a225fa128a55fce76916743dfc` |

The PvZ app folder contains 349 entries, of which 157 are regular files, 191 are AppleDouble
sidecars and 1 is another skipped entry; it is about 1.9 GiB. The GTA V app folder contains 60
regular files and is about 164 MiB. There is no PS5 `.pkg`, `.ffpfsc`, `.ucas` or `.utoc` fixture in
the workspace or on the mounted volume; both PS5 datasets are unpacked app folders.

The GTA VI Xbox package folder contains 109 entries and is about 209 GiB. The benchmark uses
`data.rpf`, not the whole folder, so it does not read the other assets.

### PvZ relink inputs

The launcher unwraps SELF/PRX inputs to ELF before invoking the relinker. The benchmark used the
same shape:

```sh
elvora-backend unwrap-self "$APP/eboot.bin" "$TMP/source/eboot.bin"
# and each non-AppleDouble .prx under sce_module, Media/Modules and Media/Plugins
```

The resulting source tree was 145,040,444 bytes. Its SHA-256 values were:

```text
0008ab43f95ea730c316bbc03ee4ecd0aaf403daa3d31f54e826691516d1f82c  ./eboot.bin
486ed229079a0d469a9363474a58519f8d382d48cb97639c9b75edd60abce478  ./sce_module/libc.prx
d9886be19b2c2c69233792edc8f359817ddc29f78af72fd846e7fe2914542d8d  ./sce_module/libSceNpCppWebApi.prx
1bbd3a534ffddb18bcc234739bf372679e6e39127558982c770a11f574bbb086  ./Media/Plugins/sentry.prx
689454f48e2d29a74b9956e4640fa6528d37abf9d44833794215ffd63a5354bb  ./Media/Plugins/lib_burst_generated.prx
a8bfa8c32f1d21785f8bdf51ed3d650a31a849a631a850a44ad7dafea326165d  ./Media/Plugins/CommonDialog.prx
b170ae19158b7f269042c7d0b94be6f48e4eb87a838832566cd9a8b3b086e72c  ./Media/Plugins/PSN.prx
f0e2e8815cee77407bc56b2f5d98b1e202a9953c469db83781ec08c5059163d1  ./Media/Plugins/SaveData.prx
7dc7ba426fee8bf466b159581c8df8d4072e9c73adc03ffbf2e409c06500234e  ./Media/Modules/PS5Util.prx
e0ec9c6933e741e0631e4a11945aa5707f32078edc48b6fc8942988cba9c979d  ./Media/Modules/Il2cppUserAssemblies.prx
```

The GTA V unwrapped eboot was 70,773,934 bytes, SHA-256
`e4adfddae1d11cbaf7ef56fa21edb6dcfe88f0cff8821ba4140e845966769151`.

## Measurements

`/usr/bin/time -l` supplied wall time, user/sys CPU time and maximum resident set size (RSS).
The `xbox-scan` and `xbox-extract` tools are release builds from the launcher's Rust workspace.

| Operation | Wall | User | Sys | Peak RSS | Result |
| --- | ---: | ---: | ---: | ---: | --- |
| Xbox RPF scan, cold | 4.14 s | 2.48 s | 0.34 s | 4,440,064 B | 28,358 zlib streams; 459.1 MiB payload; 402.7 MiB stored; 1.3 GiB inflated |
| Xbox RPF scan, warm | 2.89 s | 2.51 s | 0.25 s | 4,161,536 B | same stream/index totals |
| Xbox RPF extraction | 9.87 s | 6.68 s | 1.69 s | 305,971,200 B | 21,918 files; 289.4 MiB decoded |
| PvZ PS5 full relink, run 1 | 19.11 s | 18.19 s | 0.71 s | 1,355,165,696 B | 10 outputs; eboot 41,197,520 B |
| PvZ PS5 full relink, run 2 | 20.46 s | 18.96 s | 0.94 s | 1,100,668,928 B | 10 outputs; same bytes |
| GTA V PS5 relink, `--skip-sce-module` | 12.41 s | 11.49 s | 0.59 s | 750,350,336 B | exit 2; failure at offset `0xb0d542` |
| GTA V PS5 relink, no skip | 1.25 s | 0.02 s | 0.41 s | 74,493,952 B | exit 2; missing `sce_module/*.prx` |

The scan's 4.14 s cold run was the first invocation in the sequence; the 2.89 s run was the
next. This is a page-cache observation, not a controlled storage benchmark. The exact scan
index was not persisted as a file, so there is no index hash. The scan reported:

```text
28358 zlib streams
459.1 MiB payload
402.7 MiB stored
1.3 GiB inflated
36.1 MiB zero padding
20.3 MiB unread in 351 ranges
```

The extraction's `manifest.tsv` contained the header plus 21,918 data rows; its SHA-256 was:

```text
165d57cb8314d5cb577df05b5262d39487a2d9ab1d17bcbb72a7670e5d477338
```

The decoded total was 289.4 MiB. `find` counted 21,919 files including `manifest.tsv`; the
21,918 figure is the decoded-file count from the tool's own summary.

### PvZ output hashes

Both PvZ runs wrote 10 files under the same relative paths. Every file compared byte-for-byte
between the two runs. The SHA-256 values from the first output were:

```text
d331f79ea4096981b96aa4e6de2a81adbac534caa6677ec69b50b7cbb378d6c4  eboot
1e4aaef549dd97f9adc46734dc876db4d5c94e6b37523f25d61163ddc108283b  app0/sce_module/libSceNpCppWebApi.prx.guest.prx
527aa6eeaf6322144d12a4e66f58cc03d197757d314430b72e694f8c4b3ac586  app0/sce_module/libc.prx.guest.prx
6547be9f16e976aad189030bae8289b46c67d6c2e020d6aedd3c7dfa687fbd1c  app0/Media/Plugins/lib_burst_generated.prx.guest.prx
64f64e661460fa839ea57351cefcce70f64a45b25fde738b7a297896f7f7b93e  app0/Media/Plugins/SaveData.prx.guest.prx
fdd8a41ead574ec6b2f1c36e1574cd86236d9a8a6978b89ca4da9b52bc9e6081  app0/Media/Plugins/PSN.prx.guest.prx
3edc02f8d2e945d9b1ca2d154c2f9a65dfd908ae12b1fe5b46d3744e64be11b5  app0/Media/Plugins/sentry.prx.guest.prx
050a56ed1617e49672daf3c8a57f070d1ffae2403ac445af136422d07ea2a578  app0/Media/Plugins/CommonDialog.prx.guest.prx
daffd084c57f024d46b5020c2ba85246f92ffda01d672fd51e08efafd3a88667  app0/Media/Modules/PS5Util.prx.guest.prx
d6009322c18fecfbd4819a61b40a0291ab943f6d4996b34643f6076d9ca215bb  app0/Media/Modules/Il2cppUserAssemblies.prx.guest.prx
```

The eboot output occupied 41,197,520 bytes. Total output bytes were 158,528,208. The rerun
produced the same 10 paths and the same hashes.

### GTA V failure

With the launcher-equivalent `--skip-sce-module` flag, the relinker exited 2 at:

```text
FAIL: AMD-only instruction is also a guest TLS access (offset 0xb0d542)
Input: /private/tmp/elvora-gta5-relink/source/eboot.bin
```

Without `--skip-sce-module`, it stopped before conversion because the app folder has no
`sce_module/*.prx`:

```text
FAIL: sce_module/*.prx was not found in: /private/tmp/elvora-gta5-relink/source. Use --skip-sce-module to disable guest module processing.
```

This is a real unsupported case in the installed Toolkit, not a KRYPTA success.

## KRYPTA RPF9 extraction increment

KRYPTA now has a real RPF9 extraction path: `krypta extract <archive.rpf> --out DIR`. It reuses
the existing `xbox-detect` carver and decoders, preserves the existing naming, joining, blank
stream, collision, manifest and default-kind rules, and writes the same `meshes/`, `meta/`,
`psi/`, `xml/`, `rbf0/` and optional `raw/` trees. It does not overwrite-protect an existing
output tree; like the existing extractor, it replaces files with the same names.

On the 481,544,304-byte GTA VI `data.rpf`, both tools produced **21,918 decoded files**
(21,919 files including `manifest.tsv`) and **303,430,691 decoded bytes**. The manifests were
byte-for-byte identical (`cmp`, 1,250,608 bytes each), both with SHA-256
`165d57cb8314d5cb577df05b5262d39487a2d9ab1d17bcbb72a7670e5d477338`; `diff -qr` reported no
differences.

The final paired run, after the test and harness fixes (fresh output directories, same defaults):

| Tool | Wall | User | Sys | Peak RSS | Files/s | MiB/s |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Existing `xbox-extract` | 10.30 s | 7.07 s | 2.05 s | 339,296,256 B | 2,128.2 | 28.10 |
| KRYPTA `extract` | 10.38 s | 7.00 s | 1.96 s | 342,294,528 B | 2,111.7 | 27.88 |

Files/s and MiB/s use the 21,918 decoded files and 303,430,691 decoded bytes; wall time includes
reading the archive, inflating, decoding and writing. Peak RSS was noisy across runs, so this table
is not evidence of a memory improvement. Two earlier paired runs measured 17.76/17.95 s and
10.31/13.96 s; the direction of both wall and RSS differences changed between pairs. An unpaced
pair measured 10.52 s for the existing tool and 8.94 s for KRYPTA, but repeated runs did not
reproduce that difference. **No stable speedup or 2× result is claimed.** Both front ends now
share one `xbox-detect` implementation and parser; the exact parity is an output comparison, not
an independent semantic oracle.

### Extraction-only recheck (2026-12-07)

The harness now has an extraction-only mode that does not require or invoke the external
Toolkit:

```sh
benchmarks/krypta/run-baseline.sh --extract --json --out /tmp/krypta-rpf9.json
```

It asserts the preserved manifest fingerprint for both tools: **21,918 decoded files**,
**303,430,691 decoded bytes**, a **1,250,608-byte** manifest and SHA-256
`165d57cb8314d5cb577df05b5262d39487a2d9ab1d17bcbb72a7670e5d477338`. It fails on a tree,
file-count, byte-count, manifest-size or manifest-hash mismatch. The full 21,918-row manifest is
not committed because it contains game-derived names; the fingerprint is the preserved
reference.

The isolation check was repeated with `TOOLKIT`, `XBOX_SCAN` and `ELVORA_BACKEND` set to
nonexistent paths; `--extract` still passed, confirming it does not depend on those tools.

Four sequential extraction-only pairs, each with fresh output directories and the existing
extractor first:

| Pair | Existing wall | KRYPTA wall | Existing peak RSS | KRYPTA peak RSS |
| --- | ---: | ---: | ---: | ---: |
| 1 | 11.33 s | 10.70 s | 354,811,904 B | 329,039,872 B |
| 2 | 10.81 s | 9.54 s | 385,859,584 B | 339,673,088 B |
| 3 | 12.02 s | 9.68 s | 276,611,072 B | 373,473,280 B |
| 4 | 11.12 s | 10.39 s | 356,974,592 B | 315,654,144 B |
| **Median** | **11.23 s** | **10.04 s** | **355,893,248 B** | **334,356,480 B** |

The medians imply **1,952.8 files/s and 25.78 MiB/s** for the existing extractor and **2,186.9
files/s and 28.87 MiB/s** for KRYPTA. Every pair matched the preserved fingerprint exactly.
KRYPTA had the lower wall time in all four pairs, but peak RSS was lower in three and higher in
one. This is one machine and four runs, so it is not a universal speedup or memory result; the
historical pairs above show the run-to-run variation. No 2× claim is made for that increment.

### One-pass extraction optimization (2026-12-08)

Profiling the extraction phase found the avoidable cost: the carver inflated every one of the
**28,358** streams to find its boundary (about **2.8 s** on this archive), and the extractor then
opened and inflated the selected streams again (about **6.25 s** in the extraction phase). zlib
work was roughly 60% of all samples. The default output selects 21,918 files; 5,957 other
streams (524 MiB inflated) still had to be inflated by the carver to find their boundaries, but
were not decoded on the second pass.

The implementation now carries the bytes the carver already inflated to an ordered consumer
(`carve_with_recycle`), overlaps carving and writing on separate threads, returns each stream
buffer to the carver for reuse, and writes through one lazily started writer thread. Resource
joining, naming, collision suffixes, blank handling, manifest order and `--max-bytes` remain the
shared `xbox-detect` rules; the harness still requires an exact tree and byte-identical manifest.
The writer is created on the first file, so a run that writes nothing starts no writer.
`xbox-extract` uses the shared implementation synchronously: a file-write error is returned at
the failing write and stops later files and `manifest.tsv`, as it did before the one-pass change.
KRYPTA uses the one-pass path and its writer; its output bytes and manifest are unchanged.

Eight sequential extraction-only pairs from the earlier per-directory-writer implementation,
same command and fresh directories:

| Pair | Existing wall | KRYPTA wall | Existing peak RSS | KRYPTA peak RSS |
| --- | ---: | ---: | ---: | ---: |
| 1 | 8.51 s | 4.98 s | 395,624,448 B | 383,614,976 B |
| 2 | 9.40 s | 4.92 s | 389,758,976 B | 408,666,112 B |
| 3 | 10.16 s | 5.36 s | 388,202,496 B | 381,337,600 B |
| 4 | 9.90 s | 4.95 s | 351,535,104 B | 390,627,328 B |
| 5 | 10.17 s | 6.52 s | 386,351,104 B | 267,239,424 B |
| 6 | 9.23 s | 5.13 s | 444,579,840 B | 348,815,360 B |
| 7 | 8.96 s | 5.24 s | 425,050,112 B | 430,309,376 B |
| 8 | 9.42 s | 6.15 s | 453,754,880 B | 331,579,392 B |
| **Median** | **9.41 s** | **5.19 s** | **392,691,712 B** | **382,476,288 B** |

These eight pairs span the final optimization rounds rather than one frozen binary; the later
audit revisions changed only error/lifecycle and malformed-XML handling, not normal extraction or
writing. They are therefore a batch observation, not a controlled single-build benchmark.

The eight-run batch has a median pair of **1.81×**. Against the three pre-change KRYPTA runs
recorded earlier (9.54 s, 9.45 s and 9.09 s; median 9.45 s) the 5.19 s median is **1.82×**. Two
later audit runs under higher background load measured 11.15/6.90 s and 9.72/6.04 s (1.62× and
1.61×), so the observed band is about **1.6–1.8×**, not a stable figure. A warm direct run without
the paired existing-tool extraction measured 3.8–5.5 s across batches. Those direct numbers are
not interchangeable with the paired harness table because the harness keeps two output trees and
runs the existing extractor first.

**This is not a 2× result.** It is about 1.6–1.8× on this one machine and archive. The remaining
residual is the single-threaded zlib walk required to discover every stream boundary, plus
filesystem metadata work for 21,918 files; both output trees and page-cache state affect the
paired wall time. No universal speed or memory claim is made, and peak RSS did not improve
consistently (it was higher in three of the eight pairs).

### Writer lifecycle recheck (2026-12-08)

The six eager per-directory writer threads were replaced by one writer started on the first
asynchronously written file. `xbox-extract` now uses synchronous writes, so a file-write error is
returned at the failing write and stops later files and `manifest.tsv`; KRYPTA keeps the one-pass
async path. A run that writes no files starts no writer thread. Four sequential extraction-only
pairs on the current release binaries, with fresh output directories and the existing extractor
first:

| Pair | Existing wall | KRYPTA wall | Existing peak RSS | KRYPTA peak RSS |
| --- | ---: | ---: | ---: | ---: |
| 1 | 7.21 s | 3.31 s | 440,025,088 B | 554,909,696 B |
| 2 | 7.21 s | 3.24 s | 452,509,696 B | 372,342,784 B |
| 3 | 7.30 s | 3.19 s | 452,509,696 B | 605,863,936 B |
| 4 | 7.35 s | 3.34 s | 452,214,784 B | 545,341,440 B |
| **Median** | **7.255 s** | **3.275 s** | **452,362,240 B** | **550,125,568 B** |

Every pair matched the preserved fingerprint exactly: 21,918 decoded files, 303,430,691 decoded
bytes, a 1,250,608-byte manifest and SHA-256
`165d57cb8314d5cb577df05b5262d39487a2d9ab1d17bcbb72a7670e5d477338`. The medians imply
**3,021.2 files/s and 39.89 MiB/s** for `xbox-extract` and **6,693.3 files/s and 88.37 MiB/s**
for KRYPTA. KRYPTA was faster in all four pairs and peak RSS was higher for KRYPTA in three of
four, so this is not a memory result.

This run is not an A/B of the writer count: the current release also uses the zlib-rs backend and
the paired harness shape differs from the earlier direct zlib-rs runs. The 2.22× median is
therefore a current one-machine observation, not a claim that the single writer caused a speedup.
It does show the writer consolidation kept parity and the current KRYPTA time near the earlier
**3.00 s** zlib-rs direct-run median. The JSON is preserved in
[`results/2026-12-08-writer-recheck.json`](results/2026-12-08-writer-recheck.json).

A separate local A/B used a temporary six-writer control built from the same source. After a
warm-up for both binaries, six alternating rounds measured **3.242 s** median for one writer and
**3.280 s** for six, with exact tree and manifest parity in every round. That is within about 1%
and is supporting evidence that the collapse did not trade away KRYPTA throughput; the temporary
control binary is not part of the repository and this is not a new benchmark claim. The zlib-rs backend
used by this build is described in the next section.

### zlib-rs extraction backend (2026-12-08)

The extractor's zlib work used `flate2`'s `miniz_oxide` backend. The same `flate2` API with its
`zlib-rs` backend was built and measured on the real GTA VI `data.rpf`, with a fresh output
directory and the preserved tree/manifest checks each run:

| Run | miniz wall | miniz user | zlib-rs wall | zlib-rs user |
| --- | ---: | ---: | ---: | ---: |
| 1 | 5.42 s | 4.62 s | 3.31 s | 3.85 s |
| 2 | 3.82 s | 4.66 s | 3.00 s | 3.83 s |
| 3 | 3.62 s | 4.66 s | 2.98 s | 3.82 s |
| **Median** | **3.82 s** | **4.66 s** | **3.00 s** | **3.83 s** |

Every run produced the exact same **21,919-file** output tree and manifest SHA-256
`165d57cb8314d5cb577df05b5262d39487a2d9ab1d17bcbb72a7670e5d477338`. The median wall time fell
by about **21%** and user CPU by about **18%** on this archive and machine. The first miniz run
was cold and is included as measured; no memory improvement is claimed (peak RSS was noisy and
zlib-rs was higher in this batch). This is one machine and three runs, not a universal result.

## KRYPTA first increment

The first KRYPTA CLI increment is a read-only file/folder scanner. It reuses the existing
`xbox-detect` readers and parallelises inspection; it does **not** replace the PS5 relinker. The
measurement below is an identification-only comparison, not an archive-processing comparison.

Twenty-one warm runs per command in randomized order; reproduce with
`python3 benchmarks/krypta/scan-medians.py --json-out /tmp/krypta-scan.json`. The script runs
the command directly with `time.perf_counter()` and uses a separate `/usr/bin/time -l` sample for
peak RSS:

| Workload | Existing `xbox-scan` | KRYPTA `scan --jobs 1` | KRYPTA `scan --jobs 8` | Result |
| --- | ---: | ---: | ---: | --- |
| PvZ app folder, 157 regular files of 349 entries | 15.43 ms median | 13.80 ms median | 13.94 ms median | 1.11× at 8 jobs; within noise |
| GTA VI `Game` folder, 108 files | 14.24 ms median | not measured | 15.03 ms median | 0.95×; slower |

Both tools found the same PvZ file count (157) and the same AppleDouble/symlink skips (191
sidecars, 1 other entry). KRYPTA's single-file scan identifies `data.rpf` as a high-confidence
RPF9 archive; extraction is measured separately above. Earlier 21-run batches measured
0.99–1.07× on PvZ and 0.95–1.07× on GTA VI, so the small lead is not stable; no speedup,
lower-memory result or 2× target has been demonstrated.

## Exact commands

All commands were run with the repository's release binaries. Outputs went under `/tmp` and
were removed or retained only as temporary evidence; no game file was written.

### Xbox scan

```sh
cd elvora-launcher/rust
/usr/bin/time -l ./target/release/xbox-scan --archives --carve 0 \
  "/Volumes/T7 Shield/PS5/GTA6/Game/data.rpf" \
  > /tmp/elvora-scan-cold.log 2> /tmp/elvora-scan-cold.time
# repeat immediately for the warm run
```

### Xbox extraction

```sh
rm -rf /tmp/elvora-extract-1 /tmp/krypta-extract-1
/usr/bin/time -l ./target/release/xbox-extract \
  "/Volumes/T7 Shield/PS5/GTA6/Game/data.rpf" --out /tmp/elvora-extract-1
/usr/bin/time -l ./target/release/krypta extract \
  "/Volumes/T7 Shield/PS5/GTA6/Game/data.rpf" --out /tmp/krypta-extract-1
cmp /tmp/elvora-extract-1/manifest.tsv /tmp/krypta-extract-1/manifest.tsv
diff -qr /tmp/elvora-extract-1 /tmp/krypta-extract-1
```

### PvZ PS5 relink

```sh
APP="/Volumes/T7 Shield/PS5/Plants Vs. Zombies/PPSA29802-app"
TMP=/tmp/elvora-pvz-relink
mkdir -p "$TMP/source/sce_module" "$TMP/source/Media/Modules" \
  "$TMP/source/Media/Plugins" "$TMP/out"
./target/release/elvora-backend unwrap-self "$APP/eboot.bin" "$TMP/source/eboot.bin"
# unwrap each non-AppleDouble .prx under sce_module, Media/Modules and Media/Plugins
# into the same relative path under "$TMP/source"
cd "$TMP/source"
/usr/bin/time -l "$TOOLKIT/relinker" --macos --to-rosetta \
  --module-dir Media/Modules --module-dir Media/Plugins \
  eboot.bin "$TMP/out/eboot"
```

`--module-dir` paths are relative to the guest module parent directory. Absolute paths are
rejected by the relinker.

### GTA V PS5 relink

```sh
APP="/Volumes/T7 Shield/PS5/GTA5/PPSA04264-app"
TMP=/tmp/elvora-gta5-relink
mkdir -p "$TMP/source" "$TMP/out"
./target/release/elvora-backend unwrap-self "$APP/eboot.bin" "$TMP/source/eboot.bin"
cd "$TMP/source"
/usr/bin/time -l "$TOOLKIT/relinker" --macos --to-rosetta --skip-sce-module \
  eboot.bin "$TMP/out/eboot"
```

## Accuracy checks

- The real GTA VI archive passed all 8 RPF9 header checks.
- Extraction produced exactly 21,918 decoded files. KRYPTA's tree, file bytes and
  `manifest.tsv` matched `xbox-extract` exactly on the real archive. Both front ends now share
  one `xbox-detect` implementation and parser, so this is an output comparison, not an
  independent semantic oracle, and it does not validate every decoded byte against the original
  game's intent.
- The PvZ relink produced 10 files; two independent runs matched byte-for-byte by SHA-256.
- The GTA V failure was reproduced with the exact unsupported-instruction text above.
- PS5 outputs were not executed as games. No frame, gameplay or runtime-compatibility claim is
  made.
- Xbox extraction was not compared against an independent reference extractor; the existing
  Toolkit has no such reference for this RPF9 path. The KRYPTA comparison is against the shared
  `xbox-extract` implementation, not an independent semantic oracle.

## Reproduce

Light mode scans the real RPF and, when a KRYPTA binary exists, records its scan row. It does not
extract or relink, and a failed KRYPTA scan aborts the run. The 21-run medians are measured
separately by `scan-medians.py`, so the preserved harness keeps its single-run baseline shape.

```sh
benchmarks/krypta/run-baseline.sh --light
```

Extraction-only mode compares the 21,918-file extraction with both tools, asserts the preserved
fingerprint, and never invokes the external Toolkit. A single harness run uses `xbox-first` by
default; for paired measurements use `recheck.py`, which alternates the order. To force one order,
set `EXTRACT_ORDER=krypta-first`.

```sh
benchmarks/krypta/run-baseline.sh --extract --json
python3 benchmarks/krypta/recheck.py --pairs 4 --out /tmp/krypta-recheck.json
```

Full mode adds both PS5 relink cases to the extraction check. It is intentionally opt-in because
it writes several hundred MiB under a temporary directory and the PS5 runs take about 30 seconds
plus setup.

```sh
benchmarks/krypta/run-baseline.sh --full --json
```

The runner accepts:

- `DATASET_ROOT` (default `/Volumes/T7 Shield/PS5`)
- `TOOLKIT` (default the installed `0.2.42...` directory)
- `XBOX_SCAN`, `XBOX_EXTRACT`, `ELVORA_BACKEND` and `KRYPTA`
- `--light`, `--extract` or `--full` mode selection
- `--out FILE` to save the machine-readable result instead of printing it

It refuses missing game inputs and missing existing tools. The KRYPTA binary is optional in
light mode and required in extract and full modes. It never runs `sudo` and never writes to the
mounted volume.

## Limitations

- **No disk-I/O counter.** `/usr/bin/time -l` reported zero block input/output operations on
  this APFS/external-volume setup. Wall time includes page-cache effects, but bytes read and
  written were not independently measured.
- **No PS5 package fixture.** The PS5 datasets are unpacked app folders. PFS/PFSC, UCA/UTOC,
  `.pkg` and similar containers cannot be benchmarked here.
- **No native relinker source.** The installed Toolkit is an x86-64 binary. KRYPTA cannot
  reproduce or inspect its conversion logic, so no KRYPTA-vs-Toolkit conversion speedup is
  claimed.
- **GTA V is unsupported by the installed Toolkit.** `--skip-sce-module` is required to reach
  the instruction failure.
- **One machine, few runs.** These figures are not universal, and cold/warm is not a controlled
  storage benchmark. The PvZ relink and RPF extraction runs have noticeable run-to-run wall-time
  and RSS variation.
- **KRYPTA extraction has parity; its speed result is a one-machine observation.** The bounded
  one-pass recheck measured **2.01×** faster with **1.91×** lower median peak RSS across four
  alternating-order pairs on one archive, with exact tree/manifest parity. Pair speedups ranged
  from 1.72× to 2.11×. Earlier eight-pair runs measured about 1.8×, and two under-load pairs
  about 1.6×. A fixed-order pass and a reverse-order check showed the first tool gets a cache
  advantage; the preserved batch now alternates the order. The scan increment measured
  0.99–1.11× on the PvZ folder and 0.95–1.07× on the GTA VI `Game` folder. These are observations,
  not universal claims for every archive, filesystem state or machine.
- **2026-12-10 bounded one-pass recheck.** Four sequential pairs with the one-pass producer
  queue bounded to 16 resources and the writer queue bounded to 4 measured medians of 7.34 s /
  445,890,560 B for `xbox-extract` and 3.65 s / 232,882,176 B for KRYPTA (2.01× faster, 1.91×
  lower median peak RSS). The pairs alternate which tool runs first; pair speedups ranged from
  1.72× to 2.11×. Every pair matched the preserved 21,918-file fingerprint. This is one archive
  and four runs, not a universal speed or memory claim. The raw record is build-pinned in
  [`results/2026-12-10-bounded-pipeline.json`](results/2026-12-10-bounded-pipeline.json).
- **No GUI launch.** These measurements exercise command-line tools only.

The preserved JSON is in [`results/`](results/); provenance is described in
[`results/README.md`](results/README.md).
