//! A read-only macOS compatibility report for an Xbox Series / GTA VI dump.
//!
//! This is a preflight, not a runtime: it reads the game executable's import table and the RPF9
//! headers, then states which parts of the dump a Mac can already inspect and which host services
//! a native runtime would still have to supply. It never maps, relocates or executes the title.

use crate::{memory, pe, rpf, runtime, scan, Format};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// The known GTA VI Xbox Series title executable. Other console-importing DLLs are support files.
const TITLE_EXECUTABLE: &str = "game_scarlett_master.exe";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Readiness {
    /// Already implemented by the safe reader on macOS.
    Ready,
    /// Some useful read-only work is implemented; decoding is incomplete.
    Partial,
    /// Not implemented in this workspace and required to run the title.
    Missing,
}

impl Readiness {
    pub fn label(self) -> &'static str {
        match self {
            Readiness::Ready => "READY",
            Readiness::Partial => "PARTIAL",
            Readiness::Missing => "MISSING",
        }
    }
}

/// The four outcomes an overall compatibility report may state. This preflight never executes a
/// console program, so it cannot earn `FullySupported` or `PartiallySupported` by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompatibilityStatus {
    FullySupported,
    PartiallySupported,
    Unsupported,
    NotTested,
}

impl CompatibilityStatus {
    pub fn label(self) -> &'static str {
        match self {
            CompatibilityStatus::FullySupported => "Fully supported",
            CompatibilityStatus::PartiallySupported => "Partially supported",
            CompatibilityStatus::Unsupported => "Unsupported",
            CompatibilityStatus::NotTested => "Not tested",
        }
    }

    fn reason(self) -> &'static str {
        match self {
            CompatibilityStatus::FullySupported => {
                "all required capabilities passed a runtime test"
            }
            CompatibilityStatus::PartiallySupported => {
                "some required capabilities passed a runtime test"
            }
            CompatibilityStatus::Unsupported => {
                "a required provider or runtime capability is missing"
            }
            CompatibilityStatus::NotTested => "this static preflight executed no console program",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Component {
    pub name: &'static str,
    pub readiness: Readiness,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Archive {
    pub path: PathBuf,
    pub header: Option<rpf::Header>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleNeed {
    pub module: String,
    /// `None` means the import table exists but was truncated or unreadable; zero is not a claim.
    pub functions: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub path: PathBuf,
    pub assessment: runtime::Assessment,
    pub missing: Vec<ModuleNeed>,
    /// The guest memory plan derived from the PE header; `None` when the image cannot be planned.
    pub memory: Option<memory::MemoryPlan>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompatibilityReport {
    pub root: PathBuf,
    pub files: usize,
    pub bytes: u64,
    pub formats: BTreeMap<&'static str, (usize, u64)>,
    pub archives: Vec<Archive>,
    /// The known title executable, when present.
    pub title: Option<Program>,
    /// Console-importing support DLLs or other console PEs, separate from the title.
    pub support: Vec<Program>,
    pub other_executables: usize,
    pub components: Vec<Component>,
    pub warnings: Vec<String>,
}

impl CompatibilityReport {
    /// True when a console executable was found. It does not mean the title can run.
    pub fn has_console_program(&self) -> bool {
        self.title.is_some() || !self.support.is_empty()
    }

    /// Console PEs in display order: the title first, then support files.
    fn console_programs(&self) -> impl Iterator<Item = &Program> {
        self.title.iter().chain(&self.support)
    }

    /// How many distinct console modules have no provider on macOS. A module needed by the title
    /// and a support DLL counts once, matching the provider that would be needed.
    pub fn modules_needing_provider(&self) -> usize {
        self.console_programs()
            .flat_map(|program| program.missing.iter())
            .map(|need| need.module.to_ascii_lowercase())
            .collect::<BTreeSet<_>>()
            .len()
    }

    /// The report is intentionally conservative: the native runtime layers do not exist yet.
    pub fn runtime_ready(&self) -> bool {
        false
    }

    /// Overall outcome. A static scan can prove a missing provider, but it cannot prove support.
    /// `FullySupported` requires `runtime_ready`, which this preflight never sets.
    pub fn compatibility_status(&self) -> CompatibilityStatus {
        if self.runtime_ready() {
            return CompatibilityStatus::FullySupported;
        }
        if self.has_console_program() && self.modules_needing_provider() > 0 {
            return CompatibilityStatus::Unsupported;
        }
        CompatibilityStatus::NotTested
    }

    pub fn verdict(&self) -> String {
        if !self.has_console_program() {
            if self.archives.is_empty() {
                return "No Xbox Series executable or RPF9 archive was found. The files can be identified, but this is not a console title dump.".into();
            }
            return format!(
                "{} RPF9 archive(s) are readable on this Mac, but no Xbox Series executable was found. Asset extraction can proceed; there is no title to run.",
                self.archives.len()
            );
        }
        let programs = self.title.is_some() as usize + self.support.len();
        let missing = self.modules_needing_provider();
        let module_noun = if missing == 1 { "module" } else { "modules" };
        let subject = match &self.title {
            Some(program) => {
                let name = program
                    .path
                    .file_name()
                    .map(|name| clean(&name.to_string_lossy()))
                    .unwrap_or_else(|| "the title executable".to_string());
                if self.support.is_empty() {
                    format!("the title {name}")
                } else {
                    format!(
                        "the title {name} and {} support console PE{}",
                        self.support.len(),
                        if self.support.len() == 1 { "" } else { "s" }
                    )
                }
            }
            Option::None => format!(
                "{programs} console PE{}",
                if programs == 1 { "" } else { "s" }
            ),
        };
        let verb = if self.support.is_empty() && self.title.is_some() {
            "imports"
        } else {
            "import"
        };
        format!(
            "The dump is readable, but this Mac cannot launch the title yet: {subject} {verb} {missing} distinct console {module_noun} with no macOS provider. PE32+ mapping, DIR64/HIGHLOW relocations, a provider-backed IAT, TLS/TEB initialisation and a documented x86-64 interpreter subset exist; most Windows CRT/GDK coverage, a D3D12.X device, Metal presentation and an RDNA decoder do not. The real title reaches CRT startup and then stops in a guest lock/event wait with no producer thread; guest static initialisation has not been established by the current trace. The read-only asset path is usable now."
        )
    }

    pub fn render(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "Elvora macOS compatibility report");
        let _ = writeln!(out, "Root: {}", clean(&self.root.display().to_string()));
        let _ = writeln!(
            out,
            "Files: {} in the scan, {} total",
            self.files,
            bytes(self.bytes)
        );
        let status = self.compatibility_status();
        let _ = writeln!(
            out,
            "Compatibility: {} — {}",
            status.label(),
            status.reason()
        );
        let _ = writeln!(out, "\nFiles by format:");
        if self.formats.is_empty() {
            let _ = writeln!(out, "  none identified");
        }
        for (format, (files, size)) in &self.formats {
            let _ = writeln!(
                out,
                "  {format}: {files} file{}, {}",
                if *files == 1 { "" } else { "s" },
                bytes(*size)
            );
        }

        let _ = writeln!(out, "\nRPF9 archives:");
        if self.archives.is_empty() {
            let _ = writeln!(out, "  none found");
        }
        for archive in &self.archives {
            let path = clean(&archive.path.display().to_string());
            match (&archive.header, &archive.error) {
                (Some(header), _) => {
                    let passed = header.checks().iter().filter(|(_, ok)| *ok).count();
                    let total = header.checks().len();
                    let _ = writeln!(
                        out,
                        "  {path}: generation {}, version {}.{}, payload {}, header checks {passed}/{total}",
                        header.generation(),
                        header.version_high(),
                        header.version_low(),
                        bytes(header.payload_length())
                    );
                }
                (None, Some(error)) => {
                    let _ = writeln!(out, "  {path}: unreadable ({})", clean(error));
                }
                (None, None) => {
                    let _ = writeln!(out, "  {path}: not an RPF9 header");
                }
            }
        }

        let _ = writeln!(out, "\nXbox Series programs:");
        if let Some(title) = &self.title {
            let label = if is_title(&title.path) {
                "title"
            } else {
                "title (fallback; known game_scarlett_master.exe not found)"
            };
            write_program(&mut out, label, title);
        }
        if !self.support.is_empty() {
            let _ = writeln!(out, "  support console PEs (not the title):");
            for program in &self.support {
                write_program(&mut out, "support", program);
            }
        }
        if !self.has_console_program() {
            let _ = writeln!(out, "  no console executable found");
        }
        if self.other_executables > 0 {
            let console = self.title.is_some() as usize + self.support.len();
            let _ = writeln!(
                out,
                "  {other} PE file{} {} read; {console} console PE{} {} listed above",
                if self.other_executables == 1 { "" } else { "s" },
                if self.other_executables == 1 {
                    "was"
                } else {
                    "were"
                },
                if console == 1 { "" } else { "s" },
                if console == 1 { "is" } else { "are" },
                other = self.other_executables
            );
        }

        let _ = writeln!(
            out,
            "\nRuntime ready on macOS: {}",
            if self.runtime_ready() { "yes" } else { "no" }
        );

        let _ = writeln!(out, "\nRead-only file support:");
        for component in &self.components {
            let _ = writeln!(
                out,
                "  [{}] {} — {}",
                component.readiness.label(),
                component.name,
                component.detail
            );
        }

        let _ = writeln!(out, "\nRuntime support on macOS:");
        let _ = writeln!(
            out,
            "  (static capability coverage; this preflight executed no console program)"
        );
        let has_console = self.has_console_program();
        for (readiness, name, detail) in runtime_layers() {
            let _ = writeln!(out, "  [{}] {name} — {detail}", readiness.label());
        }
        if !has_console {
            let _ = writeln!(
                out,
                "  (runtime rows are listed for the format; no console executable was found)"
            );
        }

        let _ = writeln!(out, "\nVerdict: {}", self.verdict());
        if !self.warnings.is_empty() {
            let _ = writeln!(out, "\nWarnings:");
            for warning in &self.warnings {
                let _ = writeln!(out, "  {}", clean(warning));
            }
        }
        out
    }
}

fn write_program(out: &mut String, label: &str, program: &Program) {
    let assessment = &program.assessment;
    let family = if !assessment.series.is_empty() {
        "Xbox Series X|S"
    } else if !assessment.one.is_empty() {
        "Xbox One"
    } else {
        "GDK"
    };
    let _ = writeln!(
        out,
        "  {label}: {}: {family}; {} imported modules, {} console, {} game-local (present, not load-tested), {} need a provider",
        clean(&program.path.display().to_string()),
        assessment.imported(),
        assessment.console_modules(),
        assessment.shipped.len(),
        assessment.needs_provider()
    );
    if let Some(plan) = &program.memory {
        let _ = writeln!(
            out,
            "    memory: base 0x{:x}, entry 0x{:x}, image 0x{:x}, reserve 0x{:x}, {} region(s), TLS {}, relocations {}",
            plan.image_base,
            plan.entry,
            plan.image_size,
            plan.reservation_size,
            plan.regions.len(),
            if plan.tls_directory.is_some() { "present" } else { "absent" },
            if plan.relocation_directory.is_some() { "present" } else { "absent" }
        );
        let regions: Vec<String> = plan
            .regions
            .iter()
            .take(6)
            .map(|region| {
                format!(
                    "{} 0x{:x}-0x{:x} {}",
                    clean(&region.name),
                    region.start,
                    region.end,
                    region.protection.label()
                )
            })
            .collect();
        let suffix = if plan.regions.len() > regions.len() {
            format!(", +{} more", plan.regions.len() - regions.len())
        } else {
            String::new()
        };
        if !regions.is_empty() {
            let _ = writeln!(out, "      regions: {}{suffix}", regions.join(", "));
        }
    } else {
        let _ = writeln!(out, "    memory: no valid guest plan (see warnings)");
    }
    if !program.missing.is_empty() {
        let shown: Vec<String> = program
            .missing
            .iter()
            .take(12)
            .map(|need| {
                format!(
                    "{} ({})",
                    clean(&need.module),
                    match need.functions {
                        Some(1) => "1 function".to_string(),
                        Some(count) => format!("{count} functions"),
                        Option::None => "function count unknown".to_string(),
                    }
                )
            })
            .collect();
        let suffix = if program.missing.len() > shown.len() {
            format!(", +{} more", program.missing.len() - shown.len())
        } else {
            String::new()
        };
        let _ = writeln!(out, "    needs: {}{suffix}", shown.join(", "));
    }
}

fn bytes(value: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = value as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{} B", value as u64)
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Names and values come from untrusted files: control characters must not reach the terminal.
pub fn clean(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { '\u{FFFD}' } else { c })
        .collect()
}

fn runtime_layers() -> [(Readiness, &'static str, &'static str); 4] {
    [
        (
            Readiness::Partial,
            "PE32+ mapper / x86-64 guest execution",
            "the host mapper reserves, loads and protects the image; relocations and a \
             provider-backed IAT bind, TLS/TEB slots are installed, and the interpreter covers a \
             documented x86-64/SSE/AVX-128 subset. Remaining gaps are listed per import",
        ),
        (
            Readiness::Partial,
            "Xbox GDK HLE (xgameruntime, xmem, d3d12_xs, ...)",
            "xgameruntime state and an xmem-hosted heap exist; Windows CRT/API-set providers cover \
             only the exports named in docs/xbox-import-dispatch.md. d3d12_xs refuses device \
             creation with a structured reason instead of faking one",
        ),
        (
            Readiness::Partial,
            "D3D12.X → Metal and RDNA2 shader translation",
            "command lists lower onto the engine's GPU backend and a scalar IR emits Metal source; \
             RDNA decoding and any Metal device are not implemented",
        ),
        (
            Readiness::Partial,
            "GameInput / CoreAudio",
            "file-backed pad and WAV backends exist; GameController and CoreAudio device backends \
             are future work",
        ),
    ]
}

fn components() -> Vec<Component> {
    vec![
        Component {
            name: "RPF9 header, payload carving and zlib streams",
            readiness: Readiness::Ready,
            detail: "read-only; encrypted table of contents is not touched".into(),
        },
        Component {
            name: "Mesh, PSIN, RBF0, PRD0 and XML extraction",
            readiness: Readiness::Ready,
            detail: "decoded with the existing checked decoders".into(),
        },
        Component {
            name: "PE32+ import census",
            readiness: Readiness::Ready,
            detail: "read-only; no mapping or execution".into(),
        },
        Component {
            name: "TTDB/RDS5 texture-pool identification",
            readiness: Readiness::Partial,
            detail: "the RDS5 header is identified; there is no BCn/BCPack texture decoder and no \
                     TTPF, ADAT or AWC decoder in this reader"
                .into(),
        },
    ]
}

fn is_title(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case(TITLE_EXECUTABLE))
}

fn is_console_executable(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
}

/// Reads a dump or one file and builds the compatibility report. No game data is written.
pub fn analyze(root: &Path) -> std::io::Result<CompatibilityReport> {
    let scanned = scan::scan(root)?;
    let mut archives = Vec::new();
    let mut title = None;
    let mut support = Vec::new();
    let mut other_executables = 0usize;
    let mut warnings = scanned.problems.clone();

    for entry in &scanned.entries {
        match entry.format {
            Some(Format::Rpf9) => match rpf::header_path(&entry.path) {
                Ok(header) => archives.push(Archive {
                    path: entry.path.clone(),
                    header,
                    error: None,
                }),
                Err(error) => {
                    warnings.push(format!("{}: {error}", entry.path.display()));
                    archives.push(Archive {
                        path: entry.path.clone(),
                        header: None,
                        error: Some(error.to_string()),
                    });
                }
            },
            Some(Format::WindowsExecutable) => {
                other_executables += 1;
                let image = match pe::read_path(&entry.path) {
                    Ok(Some(image)) => image,
                    Ok(None) => continue,
                    Err(error) => {
                        warnings.push(format!("{}: {error}", entry.path.display()));
                        continue;
                    }
                };
                if !image.is_x86_64() {
                    warnings.push(format!(
                        "{}: PE is not x86-64; it cannot be an Xbox Series title image",
                        entry.path.display()
                    ));
                    continue;
                }
                let assessment = runtime::assess_in(&image, &runtime::nearby_files(&entry.path));
                if !assessment.is_console_build() {
                    continue;
                }
                let modules = match pe::functions_path(&entry.path) {
                    Ok(Some(modules)) => Some(modules),
                    Ok(None) => None,
                    Err(error) => {
                        warnings.push(format!("{}: {error}", entry.path.display()));
                        None
                    }
                };
                let missing: Vec<ModuleNeed> = assessment
                    .missing()
                    .map(|module| ModuleNeed {
                        module: module.clone(),
                        functions: modules
                            .as_deref()
                            .and_then(|modules| runtime::functions_for(modules, module)),
                    })
                    .collect();
                let memory = match memory::plan(&image) {
                    Ok(plan) => Some(plan),
                    Err(error) => {
                        warnings.push(format!("{}: {error}", entry.path.display()));
                        None
                    }
                };
                let program = Program {
                    path: entry.path.clone(),
                    assessment,
                    missing,
                    memory,
                };
                if is_title(&entry.path) {
                    // The known title always wins, even if a differently named console executable
                    // was encountered first in the walk. Keep the fallback as a support PE.
                    if let Some(existing) = title.take() {
                        support.push(existing);
                    }
                    title = Some(program);
                } else if title.is_none() && is_console_executable(&entry.path) {
                    title = Some(program);
                } else {
                    support.push(program);
                }
            }
            _ => {}
        }
        if let Some(error) = &entry.error {
            warnings.push(format!("{}: {error}", entry.path.display()));
        }
    }

    let files = scanned.entries.len();
    let bytes = scanned.bytes();

    Ok(CompatibilityReport {
        root: scanned.root,
        files,
        bytes,
        formats: scanned.totals,
        archives,
        title,
        support,
        other_executables,
        components: components(),
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pe::Image;
    use crate::runtime;

    fn image(imports: &[&str]) -> Image {
        Image {
            machine: 0x8664,
            is_64_bit: true,
            image_base: 0x1_4000_0000,
            entry_rva: 0x1000,
            size_of_image: 0x2000,
            size_of_headers: 0x200,
            subsystem: 3,
            dll_characteristics: 0,
            tls_directory: None,
            relocation_directory: None,
            sections: Vec::new(),
            imports: imports.iter().map(|name| name.to_string()).collect(),
            unreadable_imports: 0,
            truncated_imports: false,
        }
    }

    fn program(path: &str, imports: &[&str]) -> Program {
        let assessment = runtime::assess(&image(imports));
        let missing = assessment
            .missing()
            .map(|module| ModuleNeed {
                module: module.clone(),
                functions: Some(1),
            })
            .collect();
        Program {
            path: PathBuf::from(path),
            assessment,
            missing,
            memory: None,
        }
    }

    fn report(imports: &[&str]) -> CompatibilityReport {
        let assessment = runtime::assess(&image(imports));
        let title = if assessment.is_console_build() {
            Some(program("/games/example/game_scarlett_master.exe", imports))
        } else {
            None
        };
        CompatibilityReport {
            root: PathBuf::from("/games/example"),
            files: 2,
            bytes: 4096,
            formats: BTreeMap::new(),
            archives: Vec::new(),
            title,
            support: Vec::new(),
            other_executables: 1,
            components: components(),
            warnings: Vec::new(),
        }
    }

    #[test]
    fn a_console_build_is_reported_as_unavailable_on_macos() {
        let report = report(&["d3d12_xs.dll", "KERNEL32.dll"]);
        assert!(report.has_console_program());
        assert_eq!(report.modules_needing_provider(), 1);
        assert!(!report.runtime_ready());
        assert_eq!(
            report.compatibility_status(),
            CompatibilityStatus::Unsupported
        );
        let text = report.render();
        assert!(text.contains("title:"), "{text}");
        assert!(text.contains("Xbox Series X|S"), "{text}");
        assert!(text.contains("d3d12_xs.dll"), "{text}");
        assert!(text.contains("D3D12.X → Metal"), "{text}");
        assert!(text.contains("Compatibility: Unsupported"), "{text}");
        assert!(text.contains("Runtime ready on macOS: no"), "{text}");
        assert!(text.contains("cannot launch the title yet"), "{text}");
        assert!(!text.contains("Compatibility: Fully supported"), "{text}");
    }

    #[test]
    fn the_four_compatibility_labels_are_stable() {
        assert_eq!(
            CompatibilityStatus::FullySupported.label(),
            "Fully supported"
        );
        assert_eq!(
            CompatibilityStatus::PartiallySupported.label(),
            "Partially supported"
        );
        assert_eq!(CompatibilityStatus::Unsupported.label(), "Unsupported");
        assert_eq!(CompatibilityStatus::NotTested.label(), "Not tested");
    }

    #[test]
    fn a_static_report_never_becomes_fully_or_partially_supported() {
        let mut report = report(&["d3d12_xs.dll"]);
        report.title.as_mut().unwrap().missing.clear();
        assert_eq!(
            report.compatibility_status(),
            CompatibilityStatus::NotTested
        );
        let text = report.render();
        assert!(text.contains("Compatibility: Not tested"), "{text}");
        assert!(!text.contains("Fully supported"), "{text}");
        assert!(!text.contains("Partially supported"), "{text}");
    }

    #[test]
    fn a_windows_build_is_not_called_an_xbox_title() {
        let report = report(&["KERNEL32.dll", "user32.dll"]);
        assert!(!report.has_console_program());
        assert_eq!(
            report.compatibility_status(),
            CompatibilityStatus::NotTested
        );
        let text = report.render();
        assert!(text.contains("no console executable found"), "{text}");
        assert!(text.contains("Compatibility: Not tested"), "{text}");
        assert!(!text.contains("Xbox Series X|S"), "{text}");
    }

    #[test]
    fn support_dlls_are_listed_separately_and_missing_modules_are_deduplicated() {
        let mut report = report(&["d3d12_xs.dll", "xmem.dll"]);
        report.support.push(program(
            "/games/example/Bink2Scarlett.dll",
            &["d3d12_xs.dll", "xmem.dll"],
        ));
        assert!(report.title.is_some());
        assert_eq!(report.modules_needing_provider(), 2);
        let text = report.render();
        assert!(text.contains("support console PEs"), "{text}");
        assert!(text.contains("Bink2Scarlett.dll"), "{text}");
        assert!(text.matches("d3d12_xs.dll (").count() >= 2, "{text}");
    }

    #[test]
    fn unknown_function_counts_are_not_reported_as_zero() {
        let mut need = program("/games/example/game_scarlett_master.exe", &["d3d12_xs.dll"]);
        need.missing[0].functions = None;
        let report = CompatibilityReport {
            root: PathBuf::from("/games/example"),
            files: 1,
            bytes: 1,
            formats: BTreeMap::new(),
            archives: Vec::new(),
            title: Some(need),
            support: Vec::new(),
            other_executables: 1,
            components: components(),
            warnings: Vec::new(),
        };
        let text = report.render();
        assert!(text.contains("function count unknown"), "{text}");
        assert!(!text.contains("0 functions"), "{text}");
    }

    #[test]
    fn untrusted_names_cannot_inject_terminal_controls() {
        let mut report = report(&["d3d12_xs.dll"]);
        report.title.as_mut().unwrap().path = PathBuf::from("/games/bad\u{7}name.exe");
        report.title.as_mut().unwrap().missing[0].module = "d3d12_xs.dll\u{1b}[31m".into();
        let text = report.render();
        assert!(!text.contains('\u{7}'), "{text}");
        assert!(!text.contains('\u{1b}'), "{text}");
        assert!(text.contains('\u{FFFD}'), "{text}");
    }

    #[test]
    fn empty_dump_has_a_clear_verdict() {
        let report = CompatibilityReport {
            root: PathBuf::from("/empty"),
            files: 0,
            bytes: 0,
            formats: BTreeMap::new(),
            archives: Vec::new(),
            title: None,
            support: Vec::new(),
            other_executables: 0,
            components: components(),
            warnings: Vec::new(),
        };
        assert!(report.verdict().contains("No Xbox Series executable"));
        assert!(!report.runtime_ready());
        assert_eq!(
            report.compatibility_status(),
            CompatibilityStatus::NotTested
        );
    }
}
