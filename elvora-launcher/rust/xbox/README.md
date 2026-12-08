# Xbox tools

Reads and identifies Xbox-related files on macOS. They never run, modify, decrypt or patch game files.

**Status: Phase 4 (decoding and extraction).** Two Rust crates and six command-line tools, built by
the launcher from its Rust workspace. There is no separate app: `Elvora.app` carries the preflight
in `Contents/Resources/xbox-compat` and runs it from an Xbox title's panel, and the other tools
build alongside it.

## Build and run

From the launcher's Rust workspace (`elvora-launcher/rust`):

    cargo test -p xbox-detect
    cargo build --release -p xbox-detect
    ./target/release/xbox-inspect path/to/file ...
    ./target/release/xbox-compat path/to/gta6-dump [--out report.txt]
    ./target/release/xbox-compat --json path/to/gta6-dump-or-executable
    ./target/release/xbox-scan [--files] [--archives] [--carve BYTES] [--index PATH] path ...
    ./target/release/xbox-stream archive.rpf [--index FILE] [--limit BYTES]
                                             [--first mesh|rbf0|psin] [--mesh N] [--offset HEX] [--xml FILE]
    ./target/release/xbox-render archive.rpf [--out mesh.png] [--mesh N] [--list]
                                             [--width N] [--height N] [--yaw DEG] [--pitch DEG] [--limit BYTES]
    ./target/release/xbox-extract archive.rpf --out DIR [--only mesh,rbf0,psi,meta,xml,raw]
                                              [--max-bytes N] [--limit BYTES]

Needs stable Rust (tested with 1.100 on Apple Silicon). One third-party crate: `flate2`, with its
zlib-rs backend, for reading zlib payload streams.

## What it does

- Opens files read-only and reads only the header bytes it needs, so size does not matter.
- Identifies formats from their contents, never from the file name, with a confidence level and the checks run.
- Shows the header fields it used, with offsets. Unknown files still show name, size and first bytes.
- `xbox-compat` gives a read-only macOS compatibility preflight for a GTA VI/Xbox Series dump: it
  reports the RPF9 archives, the console executable's imported modules and missing providers, the
  guest memory plan (preferred base, entry, section protections, TLS/relocations), the file paths
  that already work, and the runtime layers (PE loader, HLE, Metal, shaders, audio, input) that are
  still missing. It never maps or runs the title. See
  [docs/macos-compatibility.md](docs/macos-compatibility.md).
- `xbox-compat --json` is the launcher's small metadata interface. For a dump folder it picks the
  title executable the same way the launcher always did: the known `game_scarlett_master.exe`
  first, else the first x86-64 PE32+ executable that imports a GDK module. It prints one JSON
  object, or `null` when the folder has no Xbox title. The object is:

  ```json
  {
    "identifier": "XBX73854",
    "titleName": "GTA VI",
    "executable": "game_scarlett_master.exe",
    "path": "/games/GTA6/game_scarlett_master.exe",
    "imageBase": 5368709120,
    "entryRva": 4096,
    "imageSize": 12288,
    "modules": ["xgameruntime.dll"]
  }
  ```

  `identifier` is the existing FNV-1a hash over the 64-bit image base, 32-bit entry RVA and
  32-bit image size (each as eight little-endian bytes, fields in that order), keeping its low 20
  bits as `XBX` plus five uppercase hex digits. `titleName` is the known mapping for
  `game_scarlett_master.exe` (`GTA VI`), else the executable's file stem. A missing path or a PE
  read error exits 1 with a message on stderr; `null` is a valid answer, not a failure.
- For a Windows executable, reads its import table and says which imported modules only a console
  provides, which the build ships itself (found in the executable's folder or one level below it),
  and which are missing.
- For an RPF9 archive (the GTA VI container), reads the plaintext header: both table lengths, the
  record width, the declared entry count, the payload span and the trailer. The two tables are
  enciphered, so names and file extents are not available; the payload's zlib streams can be carved
  and measured without them.
- `xbox-scan` walks a game folder — every regular file in every subdirectory — and totals bytes by
  format, prints RPF9 geometry, and can carve each payload up to a byte budget.
- Carving always builds a per-stream index: archive offset, stored (compressed) size, inflated size
  and kind. `--index PATH` writes it as TSV (offset in hex; header comments record the archive, its
  payload span and how much was read). A directory scan mirrors archive paths under `PATH` as
  `<name>.streams.tsv`; a single-file scan writes exactly `PATH`. Rows are zlib streams, not logical
  files: a resource stored as several chunks appears as several rows.
- `xbox-stream` carves one archive, optionally writes its index, and decodes the first graphics page
  (the `0x4042` mesh blobs plus their meshlet index buffers: vertex count, triangles, bounds), the
  first `RBF0` resource (descriptor tree, attributes, values, texts, XML via `--xml`) or the first
  `PSIN` file (section chain and schema tables). A resource that spans continuation chunks is
  inflated and joined before parsing: each next part starts on the 16-byte boundary after the
  previous part, with 0–15 zero bytes between them. `--offset HEX` decodes the mesh, RBF0 or PSIN
  at that archive offset without also passing `--first`. All decoders are read-only and checked
  against synthetic tests.
- `xbox-render` finds the graphics page with the most triangles, rasterizes its positions with the
  decoded meshlet indices, flat shading and a depth buffer, and writes a PNG. `--mesh N` renders a
  specific page, `--list` prints every page with its stream, blob, vertex, triangle and chunk counts,
  and `--yaw`/`--pitch` set the camera (degrees; defaults 39 and 26).
- `xbox-extract` decodes a whole archive into files: every graphics page becomes an OBJ mesh named
  from the drawable's recovered `name.#dr` string, every `RBF0` becomes XML, every `PSIN` becomes its
  section chain and `LSCH`/`LENM` schema, every PRD0 type 0x7A meta resource becomes a dump of its
  struct, member, enum and block tables, and XML/text resources are reassembled from their 64 KiB
  parts into `xml/`. `manifest.tsv` records each file with its stream offset, its total stored and
  inflated bytes across every joined chunk, and its chunk count.
  `--only` selects categories (including `xml`), `--max-bytes` caps the output, and `--raw` also
  writes every remaining stream verbatim (including each drawable's system page).
- The whole pipeline streams: the archive is carved with 1 MiB buffers, one resource is inflated at
  a time, and only the best page is kept. Measured peak RSS on the real 459 MiB `data.rpf` is 12.5 MiB
  to scan and decode all 3,366 pages, about 51 MiB to render one at 1100x1100 with 2x supersampling,
  and 373 MiB to write all 289.4 MiB of decoded files (the largest single resource is 14.9 MiB).
  Chunked XML and multi-chunk PSIN extraction are covered end to end by a synthetic integration
  test that runs the real binary and checks the joined files and manifest totals.
  The current release writes 21,918 files from `data.rpf` (2,672 meshes, 15,767 meta dumps, 2,217
  PSIN dumps and 1,262 RBF0 trees), 257 XML documents from `common.rpf` and 1,012 PSIN dumps from
  `script.rpf`; all 257 XML documents parse with a standard XML parser.

## Limits

- Identification only for most Xbox disc and package formats: no directory listings, no metadata
  beyond a few header fields, no contents. XVD and PE detection were also run against real files
  (`gameos.xvd`, `Bink2Scarlett.dll`, `Catalog000.bin`), as were PRI, REGF, PNG, XML and the RPF9
  header; the other format readers are tested against synthetic files built from published layouts.
- XVD and XVC are not told apart: no XVC sample was available to establish what the type field means.
- RPF9's table of contents is enciphered. No key is published, so file names, extents and the
  directory tree cannot be read; carved streams are reported by offset. This also prevents resolving
  the 24 PSIN resources whose continuation parts are not stored next to them.
- The carver cannot inflate what is not zlib. Raw shader, script, video and audio bytes are counted as
  unread, with Bink 2 signatures and 41 nested RPF9 headers counted separately. Streams stored as raw
  deflate (no zlib header) are not carved. Streams of a nested archive stored raw in the payload are
  still found by the flat walk; a nested archive that is itself inflated from a stream is not
  recursively walked. Published stream counts are a little higher because they include some of those.
- The renderer uses positions and indices only: no UVs, normals, colours, textures, skinning or
  materials, and flat shading (camera angle is adjustable). Index buffers are expected after the
  vertex blobs on 16-byte boundaries with the measured `u16 meshlets, u16 0x8000, u32 triangles,
  u32 remap` header; a page whose layout differs is skipped rather than guessed. 2,672 of the 3,131
  mesh streams on `data.rpf` decode this way; the rest are mesh blobs without the measured index
  layout and are only written by `xbox-extract --raw`.
- Extracted names are the lowercase `name.#dr` / `.#td` / `.#dd` / `.#ft` strings inside a resource's
  system page: 2,922 distinct names on `data.rpf`, and 2,664 of the 2,672 exported meshes carry one.
  A resource without a name is written under its stream offset. Field names in PRD0 and PSIN schemas
  are joaat hashes and no name table is published, so those tables are decoded structurally, not
  resolved to field names. TTDB/RDS5 texture-pool headers are identified; no texture, audio or video
  data is decoded.
  All 1,262 RBF0 streams decode and 2,217 of the 2,241 PSIN streams reach `CHKS`/end-of-file; the
  remaining 24 PSIN section chains end before `CHKS` and their next aligned chunk is not the rest of
  the chain. All 1,012 PSIN files in `script.rpf` decode. `common.rpf` yields 257 XML documents
  (40.6 MiB, all well-formed); the remaining 128 streams are mid-document fragments or binary
  data whose start is not adjacent, so they are not stitched into a guessed document.
- Formats are in `docs/supported-formats.md`; sources and uncertainties in `docs/research.md`.
- `xbox-compat` is a preflight, not a compatibility runtime. A full macOS title path still needs an
  x86-64 helper, PE loader, GDK HLE, Metal GPU backend and RDNA shader translation; the report
  names the missing modules rather than implying they work.
