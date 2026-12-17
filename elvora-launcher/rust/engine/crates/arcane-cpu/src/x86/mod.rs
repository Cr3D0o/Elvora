//! Native x86-64 decoding and the architecture-independent instruction IR.
//!
//! This module is independent of the interpreter. It consumes bytes, returns an [`ir::Instruction`]
//! and never executes guest code or generates host code.

pub mod decode;
pub mod error;
pub mod ir;

#[cfg(test)]
mod tests;

pub use decode::{decode_at, decode_one, Decoder};
pub use error::{
    DecodeError, DecodeErrorKind, InvalidEncoding, PrivilegedInstruction, UnsupportedInstruction,
};
pub use ir::*;
