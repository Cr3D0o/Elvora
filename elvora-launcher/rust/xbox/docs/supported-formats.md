# Supported formats

"Identification only" means the format is recognised from its signature and header, and contents are not inspected.
Unless a row says otherwise, tests use synthetic files. Rows marked **real** were also run against files from the
GTA VI Xbox package on 2026-11-29.

| Format | Identification | Metadata | Structure | Status |
|---|---|---|---|---|
| XBE (original Xbox executable) | magic, header sanity | header sizes and addresses only | no | Identification only |
| XEX2 (Xbox 360 executable) | magic, header sanity | module flags, offsets, header count | no | Identification only |
| STFS (CON, LIVE, PIRS) | magic, header sanity | content type number (byte order assumed) | no | Identification only |
| XDBF | magic, table sanity | version, counts | no | Identification only (little-endian form: Medium) |
| XDVDFS / XISO | magic at trimmed and three full-disc offsets | root directory location | no | Identification only |
| XVD / XVC | magic at 0x200 | version and type numbers | no | Identification only (real: `gameos.xvd`, High); XVD and XVC not told apart |
| FATX / XTAF partition | magic at file start | id, cluster fields | no | Identification only (original Xbox form: Medium) |
| ZIP, 7-Zip, RAR, ELF, PE | magic (PE also its second header) | none | no | Identification only (real: `Bink2Scarlett.dll` and `Catalog000.bin`, High, PE runtime assessment included) |
| REGF (Windows registry hive), PRI (MRM index), PNG, XML | magic | none | no | Identification only (real: `microsoft_gameconfig.bin` REGF, `resources.pri` PRI, `xbs_logo_150.png` PNG, `MicrosoftGame.Config`/`layout_*_xs.xml` XML) |
| RPF9 (GTA VI / Rockstar) | magic, 64-byte header, table geometry, 0x40 sentinel | table lengths, record width, declared entries, payload span, trailer | payload streams carved and indexed; graphics pages decoded with meshlet indices, rendered and exported as named OBJ; RBF0, PSIN, PRD0 meta and XML resources decoded; demand-driven async streaming with bounded LRU cache and parallel decompression (`streaming`, `xbox-assets`) | Header: High on the real 22-archive package (all 8 checks). Names and extents unavailable: both tables are enciphered |
| TTDB texture pool (RDS5) | magic, 16-byte header | none | no | Identification only |
| XEX1, XPR, XACT wave banks (XWB/XSB), TTDB contents | none | none | no | Unsupported (not yet verified) |
| PS5 files, Mach-O | none | none | no | Unsupported (reported as unknown) |

## RPF9 payload streams

These are not files: they are the zlib streams carved out of an RPF9 payload. The kind comes from the
first bytes of each stream's inflated data, so it describes the stream at its start, not a logical
resource that may span several streams.

| Kind | Signature | Decoded here | Status |
|---|---|---|---|
| drawable system page | zero u64 at +0x00, 0x5xxxxxxx pointers | recovered `name.#dr` asset names; paired with the next graphics page | Measured; exported |
| mesh blob / graphics page | `42 40 00 00` at +0x00 | vertex count, slot table, position base/step, bounds, positions, triangles | Measured; rendered and exported as OBJ |
| meshlet index buffer | `u16 meshlets, u16 0x8000, u32 triangles, u32 remap` after the blobs | meshlet records, triangle words, remap table, vertex indices | Measured; rendered |
| RBF0 resource | `RBF0` at +0x00 | descriptor tree, attributes, values, texts, XML | Measured; all 1,262 `data.rpf` resources decode after 16-byte-aligned chunk joining |
| PSIN | `PSIN` at +0x00 | big-endian section chain (`LSCH`, `LENM`, `LSNS`, `LGID`, `LRSC`, `CHKS`), struct/member and enum tables | Measured; 2,217 of 2,241 `data.rpf` and all 1,012 `script.rpf` files reach `CHKS`/EOF |
| PRD0 meta page | `0DRP` at +0x10, version 0x7A at +0x14 | root block, struct table (32 B), member table (16 B), enum table (24 B), block directory (16 B); field names are joaat hashes | Measured; all 15,767 parse |
| XML/text resource | `<?xml` with or without a UTF-8 BOM at +0x00 | 64 KiB parts reassembled until a part is not full | Measured; 257 documents from `common.rpf`, all well-formed |
| data page | `15 00 01 00` at +0x14 | no | Identified only |
| Bink 2, TTDB pool | `KB2`, `RDS5` at +0x00 | no | Identified only |
