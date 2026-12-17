//! Human and JSON output for the reviewed x86-64 family matrix.

use arcane_cpu::coverage::{rows, CoverageLevel};
use serde_json::json;
use std::process::ExitCode;

const COVERAGE_SCHEMA_VERSION: u64 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Options {
    json: bool,
}

fn parse_options(arguments: &[String]) -> Result<Options, String> {
    let mut options = Options { json: false };
    for argument in arguments {
        match argument.as_str() {
            "--json" => options.json = true,
            "--help" | "-h" => {}
            other => return Err(format!("cpu-coverage does not take {other}")),
        }
    }
    Ok(options)
}

pub fn run(arguments: &[String]) -> ExitCode {
    let options = match parse_options(arguments) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("ARCANE: {error}");
            return ExitCode::from(2);
        }
    };
    let report = report_json();
    if options.json {
        println!("{report}");
    } else {
        print_human();
    }
    ExitCode::SUCCESS
}

fn report_json() -> serde_json::Value {
    let entries: Vec<_> = rows()
        .iter()
        .map(|row| {
            json!({
                "family": row.family,
                "decoder": row.decoder.as_str(),
                "interpreter": row.interpreter.as_str(),
                "translator": row.translator.as_str(),
                "hot_jit": row.hot_jit.as_str(),
                "tests": row.tests,
                "notes": row.notes,
            })
        })
        .collect();
    let count = |level: CoverageLevel| rows().iter().filter(|row| row.decoder == level).count();
    json!({
        "schema_version": COVERAGE_SCHEMA_VERSION,
        "kind": "elvora.x86-64-coverage",
        "scope": "family-level; decoder, interpreter, translator and hot-JIT fallback are separate",
        "presented_game_evidence": false,
        "source_note": "Reviewed manifest, not an opcode census or a game frequency trace",
        "rows": entries,
        "summary": {
            "families": rows().len(),
            "decoder_yes": count(CoverageLevel::Yes),
            "decoder_partial": count(CoverageLevel::Partial),
            "decoder_unsupported": count(CoverageLevel::No),
            "translator_full": rows().iter().filter(|row| row.translator == CoverageLevel::Yes).count(),
            "hot_jit_fallback": rows().iter().filter(|row| row.hot_jit == CoverageLevel::ViaFallback).count(),
        },
        "limitations": [
            "No game dump or VORTEX instruction trace is present in this workspace.",
            "AVX-512/EVEX and x87/MMX are not implemented.",
            "A partial family is not a claim that every form in the family is supported.",
            "The hot-JIT fallback changes performance, not instruction semantics.",
        ],
    })
}

fn print_human() {
    for row in rows() {
        println!(
            "{:<38} decoder={:<7} interp={:<7} arm64={:<7} hot={}",
            row.family,
            row.decoder.as_str(),
            row.interpreter.as_str(),
            row.translator.as_str(),
            row.hot_jit.as_str()
        );
    }
    println!();
    println!(
        "{} families; {} translated; {} use interpreter fallback; {} explicit unsupported families",
        rows().len(),
        rows()
            .iter()
            .filter(|row| row.translator == CoverageLevel::Yes)
            .count(),
        rows()
            .iter()
            .filter(|row| row.hot_jit == CoverageLevel::ViaFallback)
            .count(),
        rows()
            .iter()
            .filter(|row| row.decoder == CoverageLevel::No)
            .count(),
    );
    println!("Family-level manifest; not a game trace or complete x86-64 claim.");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_are_strict() {
        assert!(!parse_options(&[]).expect("defaults").json);
        assert!(parse_options(&["--json".to_owned()]).expect("json").json);
        assert!(parse_options(&["--wat".to_owned()]).is_err());
    }

    #[test]
    fn report_keeps_unsupported_families_explicit() {
        let report = report_json();
        assert_eq!(report["presented_game_evidence"], false);
        assert!(report["summary"]["families"].as_u64().unwrap_or(0) >= 20);
        assert!(report["rows"]
            .as_array()
            .expect("rows")
            .iter()
            .any(|row| row["family"] == "AVX-512 and EVEX"
                && row["decoder"] == "no"
                && row["hot_jit"] == "no"));
    }
}
