//! Elvora: Open Road — an original, self-contained Rust title owned by Elvora.
//!
//! The crate contains a deterministic city-driving game simulation, a software 2D
//! renderer with its own 5x7 font and PNG encoder, and a thin AppKit window shell.
//! No game assets, third-party engines or external runtimes are used.

#![allow(unexpected_cfgs)]

pub mod font;
pub mod png;
pub mod render;
pub mod sim;
pub mod window;

pub const TITLE: &str = "Elvora: Open Road";
pub const VERSION: &str = "1.0";
