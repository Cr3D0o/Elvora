# Third-party notices

Elvora includes the third-party components below. They are not covered by the
Elvora Source-Available Licence, and their own licences continue to apply. This
file is a practical notice, not legal advice. The Licensor should have it
reviewed with the proposed licence.

The canonical licence texts supplied with the release are in
`THIRD_PARTY_LICENSES/`. Copyright in each component remains with its authors.
The exact resolved Rust versions are recorded in `rust/Cargo.lock`; the Swift
package versions are recorded in `Package.resolved`.

## Vendored and linked components

| Component | Version / source | Licence | Notes |
| --- | --- | --- | --- |
| Noto Sans fonts (`Fonts/`) | Noto Project Authors | SIL Open Font License 1.1 | `THIRD_PARTY_LICENSES/Noto-OFL.txt`; the full `Fonts/OFL.txt` travels beside the fonts |
| WebRTC Swift package (`stasel/WebRTC`) | 155.0.0 | BSD-3-Clause | `THIRD_PARTY_LICENSES/WebRTC-BSD-3-Clause.txt` |
| LiveKit client SDK (`livekit/client-sdk-swift`) | 2.18.0 | Apache-2.0 | `THIRD_PARTY_LICENSES/Apache-2.0.txt`, NOTICE included |
| LiveKit UniFFI XCFramework (`livekit/livekit-uniffi-xcframework`) | 0.1.9 | Apache-2.0 | `THIRD_PARTY_LICENSES/LiveKit-UniFFI-Apache-2.0.txt` |
| LiveKit WebRTC XCFramework (`livekit/webrtc-xcframework`) | 150.7871.3 | MIT | `THIRD_PARTY_LICENSES/LiveKit-WebRTC-MIT.txt` |

LiveKit's NOTICE is reproduced in `THIRD_PARTY_LICENSES/LiveKit-NOTICE.txt`.
Theme-song ATRAC9 decoding uses the pure-Rust `atrac9` crate (MIT), listed under
Rust dependencies; its licence is in `THIRD_PARTY_LICENSES/Atrac9-MIT.txt`.
The vendored VIctory source tree, `victory-bridge` and the `arcane-victory` client
were removed. VORTEX uses only a user-supplied external VIctory checkout, across a
process boundary; no VIctory code is linked or shipped in `Elvora.app`.

## Rust dependencies

Every third-party Rust crate resolved for the launcher workspace is listed
below. The project's own workspace crates are not third-party material and are
covered by the root `LICENSE`.

| Crate | Version | Declared licence |
| --- | --- | --- |
| `adler2` | 2.0.1 | 0BSD OR MIT OR Apache-2.0 |
| `arbitrary` | 1.5.0 | MIT OR Apache-2.0 |
| `atrac9` | 0.1.1 | MIT |
| `bitflags` | 1.3.2 | MIT/Apache-2.0 |
| `bitflags` | 2.13.2 | MIT OR Apache-2.0 |
| `block` | 0.1.6 | MIT |
| `block-buffer` | 0.10.4 | MIT OR Apache-2.0 |
| `bumpalo` | 3.20.4 | MIT OR Apache-2.0 |
| `cfg-if` | 1.0.5 | MIT OR Apache-2.0 |
| `core-foundation` | 0.9.4 | MIT OR Apache-2.0 |
| `core-foundation-sys` | 0.8.7 | MIT OR Apache-2.0 |
| `core-graphics-types` | 0.1.3 | MIT OR Apache-2.0 |
| `cpufeatures` | 0.2.17 | MIT OR Apache-2.0 |
| `crc32fast` | 1.5.6 | MIT OR Apache-2.0 |
| `crossbeam-utils` | 0.8.23 | MIT OR Apache-2.0 |
| `crypto-common` | 0.1.7 | MIT OR Apache-2.0 |
| `derive_arbitrary` | 1.5.0 | MIT OR Apache-2.0 |
| `digest` | 0.10.7 | MIT OR Apache-2.0 |
| `equivalent` | 1.0.3 | Apache-2.0 OR MIT |
| `errno` | 0.3.15 | MIT OR Apache-2.0 |
| `fastrand` | 2.5.0 | Apache-2.0 OR MIT |
| `flate2` | 1.1.11 | MIT OR Apache-2.0 |
| `foreign-types` | 0.5.0 | MIT/Apache-2.0 |
| `foreign-types-macros` | 0.2.4 | MIT/Apache-2.0 |
| `foreign-types-shared` | 0.3.1 | MIT/Apache-2.0 |
| `generic-array` | 0.14.7 | MIT |
| `getrandom` | 0.4.3 | MIT OR Apache-2.0 |
| `hashbrown` | 0.17.2 | MIT OR Apache-2.0 |
| `indexmap` | 2.14.2 | Apache-2.0 OR MIT |
| `itoa` | 1.0.19 | MIT OR Apache-2.0 |
| `libc` | 0.2.191 | MIT OR Apache-2.0 |
| `linux-raw-sys` | 0.12.1 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT |
| `log` | 0.4.35 | MIT OR Apache-2.0 |
| `malloc_buf` | 0.0.6 | MIT |
| `memchr` | 2.8.3 | Unlicense OR MIT |
| `metal` | 0.29.0 | MIT OR Apache-2.0 |
| `miniz_oxide` | 0.9.1 | MIT OR Zlib OR Apache-2.0 |
| `objc` | 0.2.7 | MIT |
| `once_cell` | 1.21.4 | MIT OR Apache-2.0 |
| `paste` | 1.0.15 | MIT OR Apache-2.0 |
| `proc-macro2` | 1.0.107 | MIT OR Apache-2.0 |
| `quote` | 1.0.47 | MIT OR Apache-2.0 |
| `r-efi` | 6.0.0 | MIT OR Apache-2.0 OR LGPL-2.1-or-later |
| `rustix` | 1.1.6 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT |
| `serde` | 1.0.229 | MIT OR Apache-2.0 |
| `serde_core` | 1.0.229 | MIT OR Apache-2.0 |
| `serde_derive` | 1.0.229 | MIT OR Apache-2.0 |
| `serde_json` | 1.0.154 | MIT OR Apache-2.0 |
| `sha1` | 0.10.7 | MIT OR Apache-2.0 |
| `sha2` | 0.10.9 | MIT OR Apache-2.0 |
| `simd-adler32` | 0.3.10 | MIT |
| `syn` | 3.0.10 | MIT OR Apache-2.0 |
| `tempfile` | 3.27.0 | MIT OR Apache-2.0 |
| `typenum` | 1.20.1 | MIT OR Apache-2.0 |
| `unicode-ident` | 1.0.27 | (MIT OR Apache-2.0) AND Unicode-3.0 |
| `version_check` | 0.9.5 | MIT/Apache-2.0 |
| `windows-link` | 0.2.1 | MIT OR Apache-2.0 |
| `windows-sys` | 0.61.2 | MIT OR Apache-2.0 |
| `zip` | 2.6.1 | MIT |
| `zlib-rs` | 0.6.8 | Zlib |
| `zmij` | 1.0.23 | MIT |
| `zopfli` | 0.8.4 | Apache-2.0 |

Most crates offer a choice of MIT or Apache-2.0. The standard texts are
included in `THIRD_PARTY_LICENSES/`. For a crate whose licence includes an
alternative (for example `MIT OR Apache-2.0 OR LGPL-2.1-or-later`), Elvora
selects a permissive alternative where the crate permits it; the full declared
expression is shown above so the choice is transparent. No third-party Rust
dependency in this list is GPL-only.

## Findings

- The Rust and Swift dependencies above are permissive (MIT, Apache-2.0,
  BSD-3-Clause, ISC/0BSD, Unlicense, Zlib, Unicode-3.0, or permissive
  alternatives). They do not require Elvora to grant redistribution rights to
  its own code.
- The previous `GPL-2.0-only` labels on the Elvora workspace and
  `rust/engine/LICENSE` referred to Elvora's own code, not to a third-party
  dependency. They have been replaced by the root licence. Prior releases that
  were actually distributed under GPL-2.0 remain under that licence; see
  section 14.3 of `LICENSE`.
- `r-efi` is dual-licensed with an LGPL-2.1-or-later alternative, but it is a target-specific crate for UEFI builds and is not linked into the macOS application. Counsel should confirm that no target-specific dependency with reciprocal obligations is shipped in a particular build.
- The WebRTC frameworks may carry additional third-party notices inside their binary distributions. Those notices have not been exhaustively enumerated here; counsel should inspect the packaged frameworks before a public binary release.
- Apache-2.0 components require preservation of their notices and licence
  texts; the LiveKit NOTICE and Apache text are included. BSD-3-Clause and MIT
  components require preservation of their copyright and permission notices;
  the supplied texts are included.
- This notice does not replace a full dependency-licence review for a public
  binary release. Legal counsel should confirm that the packaged frameworks and
  every resolved crate are accompanied by the notices their licences require.
- The vendored GPL-3.0-or-later VIctory source tree and `victory-bridge` are no
  longer part of this repository. The optional VORTEX path drives only the
  user's separate external VIctory checkout across a process boundary; no part
  of it is linked into or shipped with `Elvora.app`.
