//! The launcher's conversion and decoding backend.
//!
//! Swift owns the interface and app bundle; every byte-level conversion lives here: SELF
//! containers unwrapped, `.ffpfsc` PFS/PFSC images and zip dumps read and unpacked, and a
//! relinked Mach-O's patches and output resolution written. The command handlers are grouped
//! by domain in small modules; this file keeps only dispatch and usage.

mod archive;
mod cache_cmd;
mod common;
mod containers;
mod evidence_cmd;
mod gpu_spill_cmd;
mod launch_cmd;
mod logs_cmd;
mod macho;
mod manifest_cmd;
mod paths;
mod pfs;
mod prebuild_cmd;
mod runtime_cmd;
mod tuning_cmd;
mod zipfmt;

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

fn usage() -> ExitCode {
    eprintln!(
        "usage: elvora-backend unwrap-self <input.self> <output.elf>\n       \
         elvora-backend check-self <input.self>\n       \
         elvora-backend plan <archive> [icon-out]\n       \
         elvora-backend unpack <archive> <folder>\n       \
         elvora-backend apply-patches <patches.json> <eboot>\n       \
         elvora-backend resolution-offsets <patches.json> <eboot>\n       \
         elvora-backend write-resolution <patches.json> <eboot> <WIDTHxHEIGHT>\n       \
         elvora-backend pak-list <archive.pak>\n       \
         elvora-backend pak-read <archive.pak> --path <entry> | --suffix <suffix>\n       \
         elvora-backend vx-cache-identity <title> <build> <game> <runtime> <runtime-hash> <host> <d3d-metal> <profile> <executable>\n       \
         elvora-backend vx-cache-quarantine <home> <title> <identity> <short> <reason> <unix-seconds>\n       \
         elvora-backend vx-manifest-build < request.json\n       \
         elvora-backend vx-manifest-verify < request.json\n       \
         elvora-backend vx-evidence-serve\n       \
         elvora-backend vx-prebuild-backup <cache> <folder>\n       \
         elvora-backend vx-prebuild-library-verify <library>\n       \
         elvora-backend vx-prebuild-index <index> < request.json\n       \
         elvora-backend vx-prebuild-store-load < request.json\n       \
         elvora-backend vx-prebuild-store-record < request.json\n       \
         elvora-backend vx-prebuild-status < result.json\n       \
         elvora-backend vx-warm-ledger <done> <bad> <fingerprint>\n       \
         elvora-backend vx-cache-report <cache> <driver> <limit> <library-mapped> <fingerprint> <initially-cancelled> <log>\n       \
         elvora-backend vx-cache-report-prefix <prefix> <limit>\n       \
         elvora-backend vx-library-mapped <log>\n       \
         elvora-backend vx-prebuild-pack-root <source>\n       \
         elvora-backend vx-prebuild-validate < request.json\n       \
         elvora-backend vx-warm-validate < request.json\n       \
         elvora-backend vx-prebuild-parse <log>\n       \
         elvora-backend vx-prebuild-marker <read|write|clear> <cache> [fingerprint]\n       \
         elvora-backend vx-frame-log <parse|build|summary|read> ...\n       \
         elvora-backend vx-log-evidence [created-at-epoch-seconds] < log\n       \
         elvora-backend vx-run-signals < log"
    );
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let arguments: Vec<String> = env::args().skip(1).collect();
    let at = |index: usize| PathBuf::from(&arguments[index]);
    match arguments.as_slice() {
        [command, input, output] if command == "unwrap-self" => {
            containers::unwrap_self(input, output)
        }
        [command, input] if command == "check-self" => containers::check_self(input),
        [command, input] if command == "plan" => containers::plan(&at(1), None),
        [command, input, icon] if command == "plan" => containers::plan(&at(1), Some(&at(2))),
        [command, input, dest] if command == "unpack" => containers::unpack(&at(1), &at(2)),
        [command, title, build, game, runtime, runtime_hash, host, driver, profile, executable]
            if command == "vx-cache-identity" =>
        {
            cache_cmd::cache_identity(&[
                title,
                build,
                game,
                runtime,
                runtime_hash,
                host,
                driver,
                profile,
                executable,
            ])
        }
        [command, home, title, digest, short, reason, epoch]
            if command == "vx-cache-quarantine" =>
        {
            cache_cmd::cache_quarantine(&[home, title, digest, short, reason, epoch])
        }
        [command] if command == "vx-manifest-build" => {
            manifest_cmd::manifest_once("vx-manifest-build", "manifest build")
        }
        [command] if command == "vx-manifest-verify" => {
            manifest_cmd::manifest_once("vx-manifest-verify", "manifest verify")
        }
        [command] if command == "vx-evidence-serve" => manifest_cmd::manifest_serve(),
        [command, cache, folder] if command == "vx-prebuild-backup" => {
            prebuild_cmd::prebuild_backup(&[cache, folder])
        }
        [command, library] if command == "vx-prebuild-library-verify" => {
            prebuild_cmd::prebuild_library_verify(&[library])
        }
        [command, index] if command == "vx-prebuild-index" => {
            prebuild_cmd::prebuild_index(&[index])
        }
        [command] if command == "vx-prebuild-store-load" => {
            prebuild_cmd::prebuild_store_load_command()
        }
        [command] if command == "vx-prebuild-store-record" => {
            prebuild_cmd::prebuild_store_record_command()
        }
        [command] if command == "vx-prebuild-status" => prebuild_cmd::prebuild_status_command(),
        [command, done, bad, fingerprint] if command == "vx-warm-ledger" => {
            prebuild_cmd::warm_ledger(&[done, bad, fingerprint])
        }
        [command, cache, driver, limit, mapped, fingerprint, initially_cancelled, log]
            if command == "vx-cache-report" =>
        {
            cache_cmd::cache_report(&[
                cache,
                driver,
                limit,
                mapped,
                fingerprint,
                initially_cancelled,
                log,
            ])
        }
        [command, prefix, limit] if command == "vx-cache-report-prefix" => {
            cache_cmd::cache_report_prefix(&[prefix, limit])
        }
        [command, log] if command == "vx-library-mapped" => cache_cmd::library_mapped(&[log]),
        [command, source] if command == "vx-prebuild-pack-root" => {
            prebuild_cmd::prebuild_pack_root(&[source])
        }
        [command, log] if command == "vx-prebuild-parse" => prebuild_cmd::prebuild_parse(&[log]),
        [command, rest @ ..] if command == "vx-prebuild-marker" => {
            prebuild_cmd::prebuild_marker(rest)
        }
        [command, rest @ ..] if command == "vx-frame-log" => logs_cmd::frame_log_command(rest),
        [command, rest @ ..] if command == "vx-log-evidence" => {
            logs_cmd::log_evidence_command(rest)
        }
        [command, rest @ ..] if command == "vx-run-signals" => logs_cmd::run_signals_command(rest),
        [command] if command == "vx-prebuild-validate" => prebuild_cmd::prebuild_validate(),
        [command] if command == "vx-warm-validate" => prebuild_cmd::warm_validate(),
        [command, input] if command == "pak-list" => containers::pak_list(&at(1)),
        [command, input, flag, value] if command == "pak-read" && flag == "--path" => {
            containers::pak_read(&at(1), value, false)
        }
        [command, input, flag, value] if command == "pak-read" && flag == "--suffix" => {
            containers::pak_read(&at(1), value, true)
        }
        [command, patches, eboot] if command == "apply-patches" => {
            containers::apply_patches(patches, eboot)
        }
        [command, patches, eboot] if command == "resolution-offsets" => {
            containers::resolution_offsets(patches, eboot)
        }
        [command, patches, eboot, resolution] if command == "write-resolution" => {
            containers::write_resolution(patches, eboot, resolution)
        }
        [command] if command == "vx-runtime-recorded" => runtime_cmd::vx_runtime_recorded_command(),
        [command] if command == "vx-runtime-environment" => {
            runtime_cmd::vx_runtime_environment_command()
        }
        [command] if command == "vx-runtime-inspect" => runtime_cmd::vx_runtime_inspect_command(),
        [command] if command == "vx-cache-layout" => cache_cmd::vx_cache_layout_command(),
        [command] if command == "vx-cache-state" => cache_cmd::vx_cache_state_command(),
        [command] if command == "vx-environment-validate" => {
            launch_cmd::vx_environment_validate_command()
        }
        [command] if command == "vx-wide-list-count" => launch_cmd::vx_wide_list_count_command(),
        [command] if command == "vx-wide-lists-migrate" => {
            launch_cmd::vx_wide_lists_migrate_command()
        }
        [command] if command == "vx-pipeline-history-migrate" => {
            launch_cmd::vx_pipeline_history_migrate_command()
        }
        [command] if command == "vx-title-policy" => launch_cmd::vx_title_policy_command(),
        [command] if command == "vx-tuning-automatic" => tuning_cmd::vx_tuning_automatic_command(),
        [command] if command == "vx-tuning-environment" => {
            tuning_cmd::vx_tuning_environment_command()
        }
        [command] if command == "vx-resolution-governor" => {
            tuning_cmd::vx_resolution_governor_command()
        }
        [command] if command == "vx-gpu-budget-ladder" => {
            tuning_cmd::vx_gpu_budget_ladder_command()
        }
        [command] if command == "vx-tuning-record-run" => {
            tuning_cmd::vx_tuning_record_run_command()
        }
        [command] if command == "vx-tuning-record-pressure" => {
            tuning_cmd::vx_tuning_record_pressure_command()
        }
        [command] if command == "vx-tuning-settle-resolution" => {
            tuning_cmd::vx_tuning_settle_resolution_command()
        }
        [command] if command == "vx-tuning-record-report" => {
            tuning_cmd::vx_tuning_record_report_command()
        }
        [command] if command == "vx-warm-limit" => tuning_cmd::vx_warm_limit_command(),
        [command] if command == "vx-warm-workers" => tuning_cmd::vx_warm_workers_command(),
        [command] if command == "vx-warm-memory-limit" => {
            tuning_cmd::vx_warm_memory_limit_command()
        }
        [command] if command == "vx-warm-validate-selection" => {
            tuning_cmd::vx_warm_validate_selection_command()
        }
        [command] if command == "vx-setup-script" => launch_cmd::vx_setup_script_command(),
        [command] if command == "vx-readiness" => launch_cmd::vx_readiness_command(),
        [command] if command == "vx-launch-plan" => launch_cmd::vx_launch_plan_command(),
        [command] if command == "vx-pipeline-ahead-decide" => {
            launch_cmd::vx_pipeline_ahead_decide_command()
        }
        [command] if command == "vx-storage-report" => launch_cmd::vx_storage_report_command(),
        [command] if command == "vx-evidence-versions" => {
            evidence_cmd::vx_evidence_versions_command()
        }
        [command] if command == "vx-evidence-compare" => {
            evidence_cmd::vx_evidence_compare_command()
        }
        [command] if command == "vx-evidence-latest-pair" => {
            evidence_cmd::vx_evidence_latest_pair_command()
        }
        [command] if command == "gpu-spill" => gpu_spill_cmd::gpu_spill_command(),
        [command] if command == "vx-ab-evaluate" => evidence_cmd::vx_ab_evaluate_command(),
        [command] if command == "vx-ab-bootstrap" => evidence_cmd::vx_ab_bootstrap_command(),
        [command] if command == "vx-single-lever-evaluate" => {
            evidence_cmd::vx_single_lever_evaluate_command()
        }
        [command] if command == "vx-evidence-write" => evidence_cmd::vx_evidence_write_command(),
        [command] if command == "vx-evidence-archive-record" => {
            evidence_cmd::vx_evidence_archive_record_command()
        }
        [command] if command == "vx-evidence-archive-load" => {
            evidence_cmd::vx_evidence_archive_load_command()
        }
        [command] if command == "vx-evidence-archive-find" => {
            evidence_cmd::vx_evidence_archive_find_command()
        }
        [command] if command == "vx-evidence-archive-listing" => {
            evidence_cmd::vx_evidence_archive_listing_command()
        }
        [command] if command == "vx-evidence-archive-latest" => {
            evidence_cmd::vx_evidence_archive_latest_command()
        }
        _ => usage(),
    }
}
