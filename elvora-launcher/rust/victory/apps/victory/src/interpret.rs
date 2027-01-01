//! `victory interpret`: read a title executable outside the game process and
//! say what each Xbox function it imports becomes on this computer.
//!
//! The table is written under `<cache>/interpret/`, one line per imported
//! function:
//!
//! | handler | meaning |
//! |---------|---------|
//! | `runtime:<module>` | our own code for the console API (`victory-hle::modules`) |
//! | `wine:<dll>` | a Windows API the host runs (Wine, and D3DMetal for the GPU) |
//! | `title:<dll>` | the game's own DLL beside the executable (its imports are listed too) |
//! | `stub` | no handler yet: the call traps when the title makes it |
//!
//! It maps the functions; the binding itself stays in the runtime, in the
//! process of the title, where the loader calls it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use victory_hle::{HleResolver, HostPolicy, registry};
use victory_loader::Provenance;
use victory_pe::{ImageInfo, ImportSymbol};

/// Where a function goes.
#[derive(Clone, Copy, PartialEq)]
enum Class {
    Ours,
    Wine,
    Title,
    Stub,
}

/// Where `dll!symbol` goes, and the handler text of its table row.
fn place(
    resolver: &HleResolver,
    dll: &str,
    symbol: &ImportSymbol,
    shipped: &BTreeSet<String>,
) -> (Class, String) {
    match resolver.classify(dll, symbol) {
        Some(Provenance::Hle) => {
            let module = runtime_module(dll, &symbol.to_string()).unwrap_or("hle");
            (Class::Ours, format!("runtime:{module}"))
        }
        Some(Provenance::Host) => (Class::Wine, format!("wine:{}", dll.to_ascii_lowercase())),
        Some(Provenance::Title) => (Class::Title, format!("title:{}", dll.to_ascii_lowercase())),
        None => {
            let lower = dll.to_ascii_lowercase();
            if shipped.contains(&lower) {
                // The game's own DLL beside the executable: its code runs it.
                (Class::Title, format!("title:{lower}"))
            } else {
                (Class::Stub, "stub".to_owned())
            }
        }
    }
}

/// The module of our runtime that implements `dll!symbol`.
fn runtime_module(dll: &str, symbol: &str) -> Option<&'static str> {
    registry()
        .iter()
        .filter(|m| m.serves(dll))
        .find(|m| m.exports.iter().any(|e| e.name == symbol))
        .map(|m| m.name)
}

fn add_image(
    rows: &mut BTreeMap<String, String>,
    counts: &mut [usize; 3],
    resolver: &HleResolver,
    info: &ImageInfo,
    shipped: &BTreeSet<String>,
) {
    for module in info.imports.iter().chain(&info.delay_imports) {
        let dll = module.dll.to_ascii_lowercase();
        for entry in &module.entries {
            let key = format!("{dll}!{}", entry.symbol);
            if rows.contains_key(&key) {
                continue;
            }
            let (class, what) = place(resolver, &module.dll, &entry.symbol, shipped);
            let slot = match class {
                Class::Ours => Some(0),
                Class::Wine => Some(1),
                Class::Stub => Some(2),
                Class::Title => None,
            };
            if let Some(slot) = slot {
                counts[slot] += 1;
            }
            rows.insert(key, what);
        }
    }
}

pub fn run(exe: &Path, list: bool, out: Option<PathBuf>) -> Result<()> {
    let data = std::fs::read(exe).with_context(|| format!("reading {}", exe.display()))?;
    let info = ImageInfo::parse(&data).with_context(|| format!("parsing {}", exe.display()))?;
    let resolver = HleResolver::new(HostPolicy::default());
    let dir = exe.parent().unwrap_or(Path::new("."));
    // The DLLs that ship with the game: beside the executable, or in its
    // `Game` folder (the Xbox layout: exe at the root, `Game\` holds the rest).
    let mut shipped: BTreeSet<String> = BTreeSet::new();
    let mut titles: Vec<PathBuf> = Vec::new();
    for folder in [dir.to_path_buf(), dir.join("Game")] {
        let Ok(entries) = std::fs::read_dir(&folder) else { continue };
        for entry in entries.filter_map(Result::ok) {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if name.ends_with(".dll") && shipped.insert(name) {
                titles.push(entry.path());
            }
        }
    }
    titles.sort();
    let mut rows: BTreeMap<String, String> = BTreeMap::new();
    let mut counts = [0usize; 3];
    add_image(&mut rows, &mut counts, &resolver, &info, &shipped);
    let mut read = 1usize;
    let mut unreadable = 0usize;
    for path in &titles {
        let Ok(data) = std::fs::read(path) else {
            unreadable += 1;
            continue;
        };
        let Ok(info) = ImageInfo::parse(&data) else {
            unreadable += 1;
            continue;
        };
        read += 1;
        add_image(&mut rows, &mut counts, &resolver, &info, &shipped);
    }
    let title_rows = rows.values().filter(|what| what.starts_with("title:")).count();
    let mut table = String::new();
    let _ = writeln!(table, "# Xbox functions of {} and what runs them here", exe.display());
    let _ = writeln!(table, "# images read: {read} ({} unreadable), {title_rows} functions run by the game's own DLLs", unreadable);
    let _ = writeln!(table, "# function\thandler");
    for (function, what) in &rows {
        let _ = writeln!(table, "{function}\t{what}");
    }
    let path = match out {
        Some(path) => path,
        None => {
            let cfg = victory_core::Config::load()?;
            let stem: String = exe
                .file_stem()
                .map(|s| s.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_else(|| "title".into())
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                .collect();
            cfg.cache_subdir("interpret")?.join(format!("{stem}-functions.txt"))
        }
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    std::fs::write(&path, &table).with_context(|| format!("writing {}", path.display()))?;
    let [ours, wine, stub] = counts;
    println!(
        "{} functions mapped from {read} images: {ours} in our runtime, {title_rows} in the game's own DLLs, {wine} run by Wine (host), {stub} with no handler yet",
        rows.len()
    );
    println!("table: {}", path.display());
    if list {
        for (function, what) in &rows {
            println!("{function}\t{what}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(name: &str) -> ImportSymbol {
        ImportSymbol::Name {
            hint: 0,
            name: name.into(),
        }
    }

    #[test]
    fn console_functions_name_their_runtime_module() {
        let resolver = HleResolver::new(HostPolicy::none());
        let none = BTreeSet::new();
        let (class, what) = place(&resolver, "XGameRuntime.dll", &named("XGameRuntimeInitialize"), &none);
        assert!(class == Class::Ours);
        assert_eq!(what, "runtime:xgameruntime");
        assert_eq!(
            runtime_module("XGameRuntime.dll", "XGameRuntimeInitialize"),
            Some("xgameruntime")
        );
        assert_eq!(runtime_module("XGameRuntime.dll", "NotAFunction"), None);
    }

    #[test]
    fn a_function_nobody_implements_is_a_stub_unless_a_title_dll_ships_it() {
        let resolver = HleResolver::new(HostPolicy::none());
        let none = BTreeSet::new();
        let (class, what) = place(&resolver, "XGameRuntime.dll", &named("SyntheticMissingApi"), &none);
        assert!(class == Class::Stub);
        assert_eq!(what, "stub");
        let shipped: BTreeSet<String> = ["bink2scarlett.dll".to_owned()].into();
        let (class, what) = place(&resolver, "Bink2Scarlett.dll", &named("BinkDoFrame"), &shipped);
        assert!(class == Class::Title);
        assert_eq!(what, "title:bink2scarlett.dll");
    }
}
