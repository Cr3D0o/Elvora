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
reproduce that difference. **No stable speedup or 2× result is claimed.** The exact parity is a
same-logic port, not an independent semantic oracle.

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
  `manifest.tsv` matched `xbox-extract` exactly on the real archive. This is a same-logic port,
  not an independent semantic oracle, and it does not validate every decoded byte against the
  original game's intent.
- The PvZ relink produced 10 files; two independent runs matched byte-for-byte by SHA-256.
- The GTA V failure was reproduced with the exact unsupported-instruction text above.
- PS5 outputs were not executed as games. No frame, gameplay or runtime-compatibility claim is
  made.
- Xbox extraction was not compared against an independent reference extractor; the existing
  Toolkit has no such reference for this RPF9 path. The KRYPTA comparison is against the
  same-logic `xbox-extract` implementation, not an independent semantic oracle.

## Reproduce

Light mode scans the real RPF and, when a KRYPTA binary exists, records its scan row. It does not
extract or relink, and a failed KRYPTA scan aborts the run. The 21-run medians are measured
separately by `scan-medians.py`, so the preserved harness keeps its single-run baseline shape.

```sh
benchmarks/krypta/run-baseline.sh --light
```

Full mode adds the 21,918-file extraction with both tools (and verifies their trees match),
plus both PS5 relink cases. It is intentionally opt-in because it writes several hundred MiB
under a temporary directory and the PS5 runs take about 30 seconds plus setup.

```sh
benchmarks/krypta/run-baseline.sh --full --json
```

The runner accepts:

- `DATASET_ROOT` (default `/Volumes/T7 Shield/PS5`)
- `TOOLKIT` (default the installed `0.2.42...` directory)
- `XBOX_SCAN`, `XBOX_EXTRACT`, `ELVORA_BACKEND` and `KRYPTA`
- `--out FILE` to save the machine-readable result instead of printing it

It refuses missing game inputs and missing existing tools. The KRYPTA binary is optional in
light mode and required in full mode. It never runs `sudo` and never writes to the mounted
volume.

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
- **KRYPTA extraction has parity but no demonstrated speedup.** Its RPF9 output matched the existing extractor byte-for-byte, but one paired run measured 17.95 s versus 17.76 s and higher peak RSS; repeated runs were noisy. Its scan increment measured 0.99–1.11× on the PvZ folder and 0.95–1.07× on the GTA VI `Game` folder. No stable lower-memory result or 2× claim is made. The harness records the KRYPTA scan rows when the binary is present and both extraction rows in full mode.
- **No GUI launch.** These measurements exercise command-line tools only.

The preserved JSON is in [`results/2026-12-08-baseline.json`](results/2026-12-08-baseline.json);
provenance is described in [`results/README.md`](results/README.md).
