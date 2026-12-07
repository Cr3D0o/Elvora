# Third-party source

Material here belongs to its authors and keeps its own licence. It is not
covered by Elvora's root licence.

| Directory | Component | Licence | Linked into Elvora? |
| --- | --- | --- | --- |
| `victory-macos/` | VIctory for macOS, commit `d6436a3cf84c40c4621619578fbc10235e1e5ef2` | GPL-3.0-or-later | **No** |

## The boundary

`victory-macos` is a complete, unmodified source tree. It is **not** a member
of Elvora's Cargo workspace, no Elvora crate depends on it, and no Elvora
binary links it. `crates/victory-pe` and `crates/victory-game` are used only by
`elvora-launcher/gpl/victory-bridge/`, a separate GPL-3.0-or-later program that
ARCANE runs as a child process and reads JSON from.

That separation is a licence requirement, not a style choice:

- GPL-3.0 section 5 requires a work based on GPL code to be conveyed under
  GPL-3.0 as a whole, and section 10 forbids additional restrictions.
- Elvora's own licence grants no right to distribute Elvora and prohibits it
  without written permission. A binary linking both could not lawfully be
  conveyed under either licence.
- Running a separate program and exchanging data over argv, stdout and stderr
  is aggregation, not linking. Each side keeps its own licence.

If you want to link these crates directly into an Elvora component, the
licensor must put that component under GPL-3.0-or-later and convey the combined
work under GPL-3.0. That decision has not been made here.

## Elvora-owned runtime build

The runtime remains a separate GPL process, but Elvora can own and verify its build:

```sh
scripts/build-victory.sh
```

The script builds the vendored source once and writes
`target/elvora-victory-runtime.json` beside the executable. `VXRuntimeManager` verifies the
source HEAD, the GPU host and diagnostics flag, a content/stat fingerprint of the dirty paths, executable
size/SHA-256/mtime and optional Metal host DLLs before asking `victory.sh` to skip its Cargo build with
`VICTORY_SKIP_BUILD=1`. A stale or missing record falls back to the normal build. This removes
a per-launch runtime Cargo build; it does not move the Windows PE runtime into the Elvora
process and does not change the licence boundary.

## Provenance and integrity

`victory-macos/ELVORA-PROVENANCE.md` records the upstream commit, the import
date, the DMCA status of the origin, the file manifest and the fact that the
tree is unmodified. Verify it with:

```sh
cd elvora-launcher/third_party/victory-macos
shasum -a 256 -c ELVORA-SHA256SUMS
```

The canonical GPL text also sits in `elvora-launcher/THIRD_PARTY_LICENSES/`.
