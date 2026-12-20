//! `xbox-assets <archive.rpf>`: demand-driven, asynchronous RPF9 asset loading from the command
//! line. It carves an index once, then loads only the requested resources through the shared
//! worker pool and bounded cache in `xbox_detect::streaming`.

use std::path::PathBuf;
use std::process::ExitCode;
use xbox_detect::extract::parse_bytes;
use xbox_detect::streaming::{AssetId, AssetStreamer, StreamOptions};

const USAGE: &str = "usage: xbox-assets <archive.rpf> [options]
  --asset INDEX          load resource INDEX (repeatable, archive order)
  --offset HEX           load the resource containing compressed stream at HEX (repeatable)
  --prefetch INDEX       queue a low-priority prefetch for resource INDEX (repeatable)
  --repeat N             request each loaded asset N times and check allocation sharing (default 1)
  --workers N            decompression workers, 1..=8 (default: available cores, at most 4)
  --cache-bytes N        decoded cache budget, e.g. 64MiB; 0 disables caching
  --max-resource-bytes N refuse resources whose indexed inflated size exceeds N
  --limit N              carve only N compressed payload bytes when building the index";

#[derive(Clone, Copy)]
enum Spec {
    Index(usize),
    Offset(u64),
}

struct Loaded {
    label: String,
    id: AssetId,
    tickets: Vec<xbox_detect::streaming::AssetTicket>,
}

fn parse_usize(text: &str) -> Option<usize> {
    text.trim().parse().ok()
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

fn resolve(streamer: &AssetStreamer, spec: Spec) -> Result<AssetId, String> {
    match spec {
        Spec::Index(index) => streamer
            .id_for_index(index)
            .ok_or_else(|| format!("resource index {index} is outside the index")),
        Spec::Offset(offset) => streamer
            .find_by_offset(offset)
            .ok_or_else(|| format!("no indexed stream starts at 0x{offset:X}")),
    }
}

fn usage() -> ExitCode {
    eprintln!("{USAGE}");
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let mut archive = None;
    let mut options = StreamOptions::default();
    let mut loads: Vec<Spec> = Vec::new();
    let mut prefetches: Vec<Spec> = Vec::new();
    let mut repeat = 1usize;
    let mut arguments = std::env::args_os().skip(1);
    while let Some(argument) = arguments.next() {
        let argument = argument.to_string_lossy().into_owned();
        let mut value = |name: &str| -> Option<String> {
            arguments
                .next()
                .map(|value| value.to_string_lossy().into_owned())
                .or_else(|| {
                    eprintln!("{name} needs a value");
                    None
                })
        };
        match argument.as_str() {
            "--asset" => {
                let Some(text) = value("--asset") else {
                    return usage();
                };
                let Some(index) = parse_usize(&text) else {
                    eprintln!("invalid resource index {text}");
                    return usage();
                };
                loads.push(Spec::Index(index));
            }
            "--offset" => {
                let Some(text) = value("--offset") else {
                    return usage();
                };
                let Some(offset) = parse_bytes(&text) else {
                    eprintln!("invalid offset {text}");
                    return usage();
                };
                loads.push(Spec::Offset(offset));
            }
            "--prefetch" => {
                let Some(text) = value("--prefetch") else {
                    return usage();
                };
                let Some(index) = parse_usize(&text) else {
                    eprintln!("invalid prefetch index {text}");
                    return usage();
                };
                prefetches.push(Spec::Index(index));
            }
            "--repeat" => {
                let Some(text) = value("--repeat") else {
                    return usage();
                };
                let Some(parsed) = parse_usize(&text).filter(|parsed| *parsed >= 1) else {
                    eprintln!("--repeat needs a positive integer");
                    return usage();
                };
                repeat = parsed;
            }
            "--workers" => {
                let Some(text) = value("--workers") else {
                    return usage();
                };
                let Some(parsed) = parse_usize(&text) else {
                    eprintln!("invalid worker count {text}");
                    return usage();
                };
                options.workers = parsed;
            }
            "--cache-bytes" => {
                let Some(text) = value("--cache-bytes") else {
                    return usage();
                };
                let Some(parsed) = parse_bytes(&text).and_then(|bytes| usize::try_from(bytes).ok())
                else {
                    eprintln!("invalid cache budget {text}");
                    return usage();
                };
                options.cache_bytes = parsed;
            }
            "--max-resource-bytes" => {
                let Some(text) = value("--max-resource-bytes") else {
                    return usage();
                };
                let Some(parsed) = parse_bytes(&text) else {
                    eprintln!("invalid resource limit {text}");
                    return usage();
                };
                options.max_resource_bytes = parsed;
            }
            "--limit" => {
                let Some(text) = value("--limit") else {
                    return usage();
                };
                let Some(parsed) = parse_bytes(&text) else {
                    eprintln!("invalid limit {text}");
                    return usage();
                };
                options.index_limit = parsed;
            }
            "--help" | "-h" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            _ if archive.is_none() && !argument.starts_with('-') => {
                archive = Some(PathBuf::from(argument));
            }
            _ => return usage(),
        }
    }
    let Some(archive) = archive else {
        return usage();
    };
    let streamer = match AssetStreamer::open(&archive, options) {
        Ok(streamer) => streamer,
        Err(error) => {
            eprintln!("{}: {error}", archive.display());
            return ExitCode::FAILURE;
        }
    };
    let mut prefetch_ids = Vec::with_capacity(prefetches.len());
    for spec in prefetches {
        match resolve(&streamer, spec) {
            Ok(id) => prefetch_ids.push(id),
            Err(error) => {
                eprintln!("{error}");
                return ExitCode::FAILURE;
            }
        }
    }
    let queued = streamer.prefetch(&prefetch_ids);
    println!(
        "{}: {} resources, {} prefetch job(s) queued",
        archive.display(),
        streamer.resources().len(),
        queued
    );

    let mut loaded = Vec::with_capacity(loads.len());
    for spec in loads {
        let id = match resolve(&streamer, spec) {
            Ok(id) => id,
            Err(error) => {
                eprintln!("{error}");
                return ExitCode::FAILURE;
            }
        };
        let label = match spec {
            Spec::Index(index) => format!("#{index}"),
            Spec::Offset(offset) => format!("0x{offset:X}"),
        };
        let mut tickets = Vec::with_capacity(repeat);
        for _ in 0..repeat {
            match streamer.request(id) {
                Ok(ticket) => tickets.push(ticket),
                Err(error) => {
                    eprintln!("{error}");
                    return ExitCode::FAILURE;
                }
            }
        }
        loaded.push(Loaded { label, id, tickets });
    }
    for item in loaded {
        let info = streamer
            .resource(item.id)
            .expect("resolved resource exists")
            .clone();
        let mut bytes = Vec::with_capacity(item.tickets.len());
        for ticket in item.tickets {
            match ticket.wait() {
                Ok(shared) => bytes.push(shared),
                Err(error) => {
                    eprintln!("asset {}: {error}", item.label);
                    return ExitCode::FAILURE;
                }
            }
        }
        let first = bytes.first().expect("repeat is positive");
        let shared = bytes
            .iter()
            .all(|other| std::sync::Arc::ptr_eq(first, other));
        println!(
            "asset {} id={} kind={} offset=0x{:X} stored={} indexed_inflated={} bytes={} fnv1a=0x{:016x} shared={}",
            item.label,
            item.id.index(),
            info.kind,
            info.offset,
            info.stored,
            info.inflated,
            first.len(),
            fnv1a64(first),
            shared
        );
    }
    let stats = streamer.stats();
    println!(
        "stats: workers={} loaded={} bytes_inflated={} cache_hits={} cache_misses={} coalesced={} evictions={} bypasses={} cached_assets={} cached_bytes={} prefetch_queued={} prefetch_skipped={}",
        stats.workers,
        stats.assets_loaded,
        stats.bytes_inflated,
        stats.cache_hits,
        stats.cache_misses,
        stats.coalesced_requests,
        stats.evictions,
        stats.cache_bypasses,
        stats.cached_assets,
        stats.cached_bytes,
        stats.prefetches_queued,
        stats.prefetches_skipped
    );
    ExitCode::SUCCESS
}
