# Architecture

    xbox-inspect  xbox-compat  xbox-scan  xbox-stream  xbox-render  xbox-extract  xbox-assets   (CLI)
          \           |           |          |            |            /             /
           +----------+-----------+----------+------------+------------+-------------+
                                  |
                             xbox-detect
                                  |
                            binary-reader
                                  |
                             file (read-only)

- `binary-reader`: every read is bounds-checked with checked arithmetic; only requested bytes are read; no write API.
  Refuses anything that is not a regular file (checked before opening, so a pipe cannot hang it).
- `xbox-detect`: one function per format (`Detector`), listed in `formats::detectors()`. Each returns the fields it
  read, the checks it ran, and notes about assumptions. Confidence: High = signature and all checks; Medium = signature
  only or a failed check, or an unverified layout; Low = a very weak signature.
- `carve`: walks the RPF9 payload, inflates each zlib stream and records `offset`, `stored`, `inflated` and `kind`.
  A resource stored in 64 KiB parts continues at the next 16-byte boundary after the previous part's stored bytes
  (`carve::continues`); the 0–15 bytes between parts are zero padding. Joining on an exact zero gap misses every part
  whose compressed size is not already 16-byte aligned. `carve::inflate_stream_into` inflates an indexed stream
  directly from the file in buffered reads, with no temporary copy of the compressed bytes, and appends into a
  pre-sized output buffer; it rejects truncated streams that lack a zlib end marker. `inflate_run`, the probe and
  the extractor use it to remove per-chunk temporary buffers.
- `streaming`: demand-driven, asynchronous resource loading over a carved index. `AssetStreamer::open` carves once
  (each stream is inflated transiently to measure and classify it, and the decoded bytes are discarded) and starts
  a bounded worker pool; `request` and `load` decode a resource again only when requested, `prefetch` queues
  low-priority work, concurrent requests for the same resource share one decode, and completed resources live in a
  byte-bounded LRU cache handed out as shared `Arc<Vec<u8>>` handles (no copy on cache hits). `probe_archive` and
  `probe_package` load candidate resources through this streamer.
- `decode`: pure functions over inflated bytes (`graphics_page` for `0x4042` mesh blobs and their meshlet index
  buffers, `rbf0` for binary XML). They do not read files and are tested with synthetic fixtures.
- `asset`: resource-level recovery and text output: drawable names, OBJ, PRD0 meta dumps, PSIN dumps, system-page
  detection.
- `pe`/`compat`/`memory`: bounded PE32+ metadata and import census; the read-only GTA VI compatibility
  report; and the guest memory plan with 4 KiB pages, 64 KiB allocation granularity, section
  protections and image/entry/TLS/relocation bounds.
- Commands: `xbox-inspect` identifies one or more files; `xbox-compat` reports the read-only macOS compatibility boundary for a GTA VI dump, including the title/support DLL split and missing console providers; `xbox-scan` walks a folder and can carve archives;
  `xbox-stream` decodes one resource by kind or offset; `xbox-render` rasterises one page to PNG; `xbox-extract`
  decodes a whole archive into a directory plus `manifest.tsv`; `xbox-assets` loads selected resources through the
  asynchronous demand streamer and prints cache, sharing and decompression counters. A synthetic integration test builds an RPF9 archive
  with a two-part XML document and a two-part PSIN, runs the extractor and checks the joined files and the manifest's
  total stored/inflated sizes per resource.

## Decisions

- Two crates, not seven. `xbox-metadata`, `xbox360-metadata` and `xvd-metadata` split off when there is metadata to
  parse (Phase 2); integrity checks live with each detector until they are shared.
- One dependency: `flate2` with its zlib-rs backend for zlib payload streams. `unsafe` is forbidden for the workspace.
- No GUI. The Rust core is usable from the command line; a graphical browser is not needed to read or extract assets.
- Decoders reject truncated or foreign input instead of guessing. RBF0 and PSIN joins stop when the record is
  complete, XML joins stop at a part shorter than 64 KiB or at a new declaration, and graphics pages join the whole
  aligned run; a following resource head stops any run, so unrelated streams are not absorbed.

## Known limits

- The RPF9 table of contents is enciphered; names, extents and the directory tree are unavailable. This is why
  multi-chunk resources are joined by adjacency and why 24 PSIN files remain incomplete rather than being resolved
  through the archive index.
- Raw-deflate bodies (no zlib header) are not carved. A nested RPF9 archive stored raw in the payload is covered by
  the flat stream walk, but a nested archive that is itself inflated is not recursively walked.
- A file replaced between the type check and the open is not guarded against beyond a second check on the open handle.
- Only one disc partition layout is reported per image, and FATX only at the start of a file.
- TTDB/RDS5 texture-pool headers are identified but no texture is decoded; there is no BCn/BCPack, TTPF, ADAT, AWC or Bink decoder.
