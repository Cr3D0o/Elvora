//! Non-UI VORTEX logic owned by Rust: file hashing, cache identity, quarantine and manifests.
//!
//! The Swift launcher keeps the interface and the file layout. It calls the backend for the
//! byte-level work so hashing, identity digests and quarantine safety have one implementation.

pub mod cache;
pub mod evidence;
pub mod frame_log;
pub mod hash;
pub mod manifest;
pub mod prebuild;
pub mod prebuild_log;
pub mod report;
pub mod runtime_log;
