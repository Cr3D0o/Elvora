//! Xbox/GTA VI bridge for Elvora.
//!
//! Two halves live here:
//!
//! * [`inspect`] is read-only: it exposes the compatibility report and the guest memory plan.
//! * [`mapper`] is the real host side: it reserves the image, installs section bytes, zero-fills
//!   BSS and applies host-page protections. [`gdk`] provides the first GDK host modules and
//!   [`graphics`] lowers translated command lists and emits Metal shader source.
//! * [`support`] maps the DLLs shipped beside the title into the same guest space and [`exports`]
//!   indexes their export tables, so an import binds to real guest code instead of a probe.

pub mod custom_runtime;
#[cfg(target_os = "macos")]
pub mod d3d12;
pub mod dispatch;
pub mod exports;
pub mod gdk;
pub mod graphics;
pub mod imports;
pub mod loader;
pub mod mapper;
pub(crate) mod native_lower;
pub(crate) mod native_shader;
pub(crate) mod pe_view;
pub mod rdna_opt;
pub mod relocations;
pub(crate) mod section_stream;
pub mod shader;
#[cfg(target_os = "macos")]
pub mod shader_probe;
pub mod support;
pub mod threads;
pub mod tls;
pub mod windows;

use std::io;
use std::path::Path;
pub use xbox_detect::compat::{clean, CompatibilityReport};
pub use xbox_detect::probe::{probe_package, AssetProbe, AssetProbeError};
pub use xbox_detect::streaming::{
    AssetBytes, AssetId, AssetStreamer, AssetTicket, ResourceInfo, StreamError, StreamOptions,
    StreamStats,
};

#[derive(Clone, Debug)]
pub struct Inspection {
    pub report: CompatibilityReport,
}

impl Inspection {
    pub fn render(&self) -> String {
        self.report.render()
    }
}

/// Inspects an Xbox/GTA VI dump without mapping, modifying or executing anything.
pub fn inspect(root: &Path) -> io::Result<Inspection> {
    let report = xbox_detect::compat::analyze(root)?;
    Ok(Inspection { report })
}

#[derive(Debug)]
pub enum StartupError {
    Io(String),
    NotAConsoleImage(String),
    Plan(String),
    Map(mapper::MapError),
}

impl std::fmt::Display for StartupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(message) | Self::NotAConsoleImage(message) | Self::Plan(message) => {
                f.write_str(message)
            }
            Self::Map(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for StartupError {}

/// Reads, plans and maps one PE32+ image into a fresh host arena.
///
/// Mapping is a host operation: it reserves anonymous memory, streams section bytes through a
/// reusable buffer and applies protections. It still does not run the title; execution is a
/// separate, explicit step.
pub fn map_image(
    path: &Path,
    options: mapper::MapOptions,
) -> Result<mapper::MappedImage, StartupError> {
    let file = arcane_mem::MappedFile::open(path).map_err(|error| {
        StartupError::Io(format!(
            "cannot read {}: {error}",
            clean(&path.display().to_string())
        ))
    })?;
    let bytes = file.as_slice();
    let parsed = xbox_detect::pe::read_bytes(bytes)
        .map_err(|error| StartupError::Io(error.to_string()))?
        .ok_or_else(|| {
            StartupError::NotAConsoleImage(format!(
                "{} is not a PE image",
                clean(&path.display().to_string())
            ))
        })?;
    let plan = xbox_detect::memory::plan(&parsed)
        .map_err(|error| StartupError::Plan(error.to_string()))?;
    mapper::map_file(&file, &plan, options).map_err(StartupError::Map)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_pe() -> Vec<u8> {
        fn put(bytes: &mut [u8], offset: usize, value: &[u8]) {
            bytes[offset..offset + value.len()].copy_from_slice(value);
        }
        let mut bytes = vec![0u8; 0x400];
        put(&mut bytes, 0, b"MZ");
        put(&mut bytes, 0x3c, &0x80u32.to_le_bytes());
        let pe = 0x80;
        put(&mut bytes, pe, b"PE\0\0");
        put(&mut bytes, pe + 4, &0x8664u16.to_le_bytes());
        put(&mut bytes, pe + 6, &1u16.to_le_bytes());
        put(&mut bytes, pe + 20, &240u16.to_le_bytes());
        let optional = pe + 24;
        put(&mut bytes, optional, &0x20bu16.to_le_bytes());
        put(&mut bytes, optional + 16, &0x1000u32.to_le_bytes());
        put(&mut bytes, optional + 24, &0x1_4000_0000u64.to_le_bytes());
        put(&mut bytes, optional + 56, &0x2000u32.to_le_bytes());
        put(&mut bytes, optional + 60, &0x200u32.to_le_bytes());
        put(&mut bytes, optional + 68, &3u16.to_le_bytes());
        put(&mut bytes, optional + 108, &16u32.to_le_bytes());
        put(&mut bytes, optional + 120, &0x1100u32.to_le_bytes());
        put(&mut bytes, optional + 124, &0x28u32.to_le_bytes());
        let section = optional + 240;
        put(&mut bytes, section, b".text");
        put(&mut bytes, section + 8, &0x100u32.to_le_bytes());
        put(&mut bytes, section + 12, &0x1000u32.to_le_bytes());
        put(&mut bytes, section + 16, &0x200u32.to_le_bytes());
        put(&mut bytes, section + 20, &0x200u32.to_le_bytes());
        put(&mut bytes, section + 36, &0x6000_0020u32.to_le_bytes());
        // One import descriptor for xmem.dll; RVAs map to raw offsets 0x300 and above.
        put(&mut bytes, 0x300, &0x1140u32.to_le_bytes());
        put(&mut bytes, 0x30c, &0x1160u32.to_le_bytes());
        put(&mut bytes, 0x310, &0x1180u32.to_le_bytes());
        put(&mut bytes, 0x340, &0x1170u64.to_le_bytes());
        put(&mut bytes, 0x360, b"xmem.dll\0");
        put(&mut bytes, 0x370, b"\0\0Open\0");
        put(&mut bytes, 0x380, &0x1170u64.to_le_bytes());
        bytes
    }

    #[test]
    fn an_empty_folder_is_an_honest_empty_inspection() {
        let folder = std::env::temp_dir().join(format!("arcane-xbox-empty-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("fixture");
        let inspection = inspect(&folder).expect("inspect");
        assert!(inspection.report.title.is_none());
        assert!(inspection.render().contains("No Xbox Series executable"));
        std::fs::remove_dir_all(folder).expect("cleanup");
    }

    /// A minimal PE with one read-execute `.text` and no imports, so it can be
    /// patched without a support-DLL pass.
    fn patch_fixture() -> Vec<u8> {
        fn put(bytes: &mut [u8], offset: usize, value: &[u8]) {
            bytes[offset..offset + value.len()].copy_from_slice(value);
        }
        let mut bytes = vec![0_u8; 0x400];
        put(&mut bytes, 0, b"MZ");
        put(&mut bytes, 0x3c, &0x80_u32.to_le_bytes());
        let pe = 0x80;
        put(&mut bytes, pe, b"PE\0\0");
        put(&mut bytes, pe + 4, &0x8664_u16.to_le_bytes());
        put(&mut bytes, pe + 6, &1_u16.to_le_bytes());
        put(&mut bytes, pe + 20, &240_u16.to_le_bytes());
        let optional = pe + 24;
        put(&mut bytes, optional, &0x20b_u16.to_le_bytes());
        put(&mut bytes, optional + 16, &0x1000_u32.to_le_bytes());
        put(&mut bytes, optional + 24, &0x1_4000_0000_u64.to_le_bytes());
        put(&mut bytes, optional + 56, &0x2000_u32.to_le_bytes());
        put(&mut bytes, optional + 60, &0x200_u32.to_le_bytes());
        put(&mut bytes, optional + 68, &3_u16.to_le_bytes());
        let section = optional + 240;
        put(&mut bytes, section, b".text");
        put(&mut bytes, section + 8, &0x100_u32.to_le_bytes());
        put(&mut bytes, section + 12, &0x1000_u32.to_le_bytes());
        put(&mut bytes, section + 16, &0x200_u32.to_le_bytes());
        put(&mut bytes, section + 20, &0x200_u32.to_le_bytes());
        put(&mut bytes, section + 36, &0x6000_0020_u32.to_le_bytes());
        put(&mut bytes, 0x200, &[0xb8, 7, 0, 0, 0, 0xf4]);
        bytes
    }

    #[test]
    fn a_code_patch_crosses_read_execute_and_restores_it() {
        use crate::loader::{load_path, LoadOptions};

        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let folder =
            std::env::temp_dir().join(format!("arcane-xbox-patch-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("fixture");
        let path = folder.join("game_scarlett_master.exe");
        std::fs::write(&path, patch_fixture()).expect("PE");
        let loaded = load_path(&path, LoadOptions::default()).expect("load");
        let address = loaded.image_base + 0x1000;
        assert_eq!(
            loaded.read_guest(address, 6).expect("read entry"),
            [0xb8, 7, 0, 0, 0, 0xf4]
        );
        loaded
            .patch_guest(address, &[0xcc])
            .expect("patch through RX");
        assert_eq!(loaded.read_guest(address, 1).expect("read patch"), [0xcc]);
        // The section must be read-execute again, so a plain guest write fails.
        assert!(loaded.write_guest(address, &[0x90]).is_none());
        std::fs::remove_dir_all(folder).expect("cleanup");
    }

    #[test]
    fn the_engine_bridge_reports_a_title_memory_plan() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let folder =
            std::env::temp_dir().join(format!("arcane-xbox-title-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("fixture");
        std::fs::write(folder.join("game_scarlett_master.exe"), synthetic_pe()).expect("PE");
        let inspection = inspect(&folder).expect("inspect");
        let title = inspection.report.title.as_ref().expect("title");
        let memory = title.memory.as_ref().expect("memory plan");
        assert_eq!(memory.image_base, 0x1_4000_0000);
        assert_eq!(memory.entry, 0x1_4000_1000);
        assert_eq!(
            inspection
                .render()
                .matches("memory: base 0x140000000")
                .count(),
            1
        );
        std::fs::remove_dir_all(folder).expect("cleanup");
    }
}
