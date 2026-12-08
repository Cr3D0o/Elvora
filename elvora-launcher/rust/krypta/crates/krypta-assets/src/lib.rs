//! KRYPTA's stable RPF9 decoded-resource extraction surface.
//!
//! The implementation and the `--out`/`--limit`/`--max-bytes`/`--only` parser live in
//! [`xbox_detect::extract`], the same module used by the `xbox-extract` binary. This crate
//! re-exports them under KRYPTA's existing names so `krypta-cli` and the parity tests keep one
//! public API without maintaining a second copy.
//!
//! RPF9's tables of contents are enciphered, so this is not a reconstruction of the original
//! directory tree. Extraction carves zlib streams and preserves the existing naming, collision,
//! joining, blank-stream, manifest and default-kind rules. The archive is only ever opened
//! read-only.

pub use xbox_detect::extract::{
    extract, parse_args, parse_bytes, ExtractArgs, ExtractArgsError, ExtractOptions, ExtractReport,
    KindTotals, Kinds, MAX_RESOURCE,
};
