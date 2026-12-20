//! Part 11: repeatable, evidence-labelled performance profiles.
//!
//! The two available workloads are deliberately synthetic:
//! - an offscreen Metal triangle frame loop with the real renderer;
//! - a small x86-64 block compiled and executed by the existing JIT.
//!
//! Neither is a presented game frame. A report keeps that fact, keeps unavailable GPU metrics
//! null, and refuses a Rosetta superiority claim. The same schema can carry future real runs.

use arcane_cpu::arm64::OptimizationLevel;
use arcane_cpu::jit::{
    AdaptiveConfig, CompilationLevel, JitConfig, JitEngine, JitTimings, MaintenanceBudget,
    MaintenanceReport,
};
use arcane_cpu::{CpuError, GuestState, Memory};
use arcane_runtime::performance::{
    BottleneckInputs, Diagnosis, FrameBasis, FrameStats, FrameTimeSeries, PhaseStats,
};
use serde_json::{json, Value};
use std::env;
use std::path::Path;
use std::process::{Command, ExitCode};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const PROFILE_SCHEMA_VERSION: u64 = 1;
const DEFAULT_FRAME_COUNT: usize = 300;
const DEFAULT_JIT_ITERATIONS: usize = 5_000;
const WARMUP_FRAMES: usize = 5;

#[cfg(target_os = "macos")]
use arcane_platform::gpu::{MetalBackend, MetalFrameRenderer, Rgba8};
#[cfg(target_os = "macos")]
use std::sync::Arc;

#[cfg(target_os = "macos")]
const TRIANGLE_BACKGROUND: [u8; 4] = [0, 0, 0, 255];
#[cfg(target_os = "macos")]
const TRIANGLE_COLOR: [u8; 4] = [255, 0, 0, 255];
#[cfg(target_os = "macos")]
const TRIANGLE_VERTICES: [[f32; 2]; 3] = [[-0.5, -0.5], [0.5, -0.5], [0.0, 0.5]];

/// Run `arcane profile ...`.
pub fn run(arguments: &[String]) -> ExitCode {
    let Some(command) = arguments.first().map(String::as_str) else {
        profile_usage();
        return ExitCode::from(2);
    };
    match command {
        "frames" => frames_command(&arguments[1..]),
        "jit" => jit_command(&arguments[1..]),
        "compare" => compare_command(&arguments[1..]),
        "--help" | "-h" | "help" => {
            profile_usage();
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("ARCANE: profile does not take {other}");
            profile_usage();
            ExitCode::from(2)
        }
    }
}

fn profile_usage() {
    eprintln!(
        "usage: arcane profile frames [--frames <n>] [--width <n>] [--height <n>] [--json] [--overhead] [--no-readback]\n       \
         arcane profile jit [--iterations <n>] [--optimization none|basic] [--adaptive] [--json]\n       \
         arcane profile compare <before.json> <after.json> [--allow-config] [--json]\n\
         \n\
         frames: real offscreen Metal triangle loop; synthetic, not game FPS\n\
         --no-readback: skip the per-frame CPU pixel copy; no pixel readback is timed\n\
         jit: synthetic x86-64 block through the existing JIT; not game CPU time\n\
         compare: descriptive comparison of two compatible profile reports; never a Rosetta claim"
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FrameOptions {
    frames: usize,
    width: u32,
    height: u32,
    json: bool,
    overhead: bool,
    no_readback: bool,
}

fn parse_frame_options(arguments: &[String]) -> Result<FrameOptions, String> {
    let mut options = FrameOptions {
        frames: DEFAULT_FRAME_COUNT,
        width: 64,
        height: 64,
        json: false,
        overhead: false,
        no_readback: false,
    };
    let mut index = 0;
    while index < arguments.len() {
        match arguments[index].as_str() {
            "--frames" => {
                index += 1;
                let raw = arguments
                    .get(index)
                    .ok_or_else(|| "--frames needs an integer in 1..=10000".to_owned())?;
                let value = raw
                    .parse::<usize>()
                    .map_err(|_| "--frames needs an integer in 1..=10000".to_owned())?;
                if !(1..=10_000).contains(&value) {
                    return Err("--frames needs an integer in 1..=10000".to_owned());
                }
                options.frames = value;
            }
            "--width" | "--height" => {
                let flag = arguments[index].clone();
                index += 1;
                let raw = arguments
                    .get(index)
                    .ok_or_else(|| format!("{flag} needs an integer in 1..=16384"))?;
                let value = raw
                    .parse::<u32>()
                    .map_err(|_| format!("{flag} needs an integer in 1..=16384"))?;
                if !(1..=16_384).contains(&value) {
                    return Err(format!("{flag} needs an integer in 1..=16384"));
                }
                if flag == "--width" {
                    options.width = value;
                } else {
                    options.height = value;
                }
            }
            "--json" => options.json = true,
            "--overhead" => options.overhead = true,
            "--no-readback" => options.no_readback = true,
            other => return Err(format!("frames does not take {other}")),
        }
        index += 1;
    }
    Ok(options)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct JitOptions {
    iterations: usize,
    optimization: OptimizationLevel,
    adaptive: bool,
    json: bool,
}

fn parse_jit_options(arguments: &[String]) -> Result<JitOptions, String> {
    let mut options = JitOptions {
        iterations: DEFAULT_JIT_ITERATIONS,
        optimization: OptimizationLevel::Basic,
        adaptive: false,
        json: false,
    };
    let mut index = 0;
    while index < arguments.len() {
        match arguments[index].as_str() {
            "--iterations" => {
                index += 1;
                let raw = arguments
                    .get(index)
                    .ok_or_else(|| "--iterations needs an integer in 1..=100000".to_owned())?;
                let value = raw
                    .parse::<usize>()
                    .map_err(|_| "--iterations needs an integer in 1..=100000".to_owned())?;
                if !(1..=100_000).contains(&value) {
                    return Err("--iterations needs an integer in 1..=100000".to_owned());
                }
                options.iterations = value;
            }
            "--optimization" => {
                index += 1;
                let raw = arguments
                    .get(index)
                    .ok_or_else(|| "--optimization needs none or basic".to_owned())?;
                options.optimization = match raw.as_str() {
                    "none" => OptimizationLevel::None,
                    "basic" => OptimizationLevel::Basic,
                    _ => return Err("--optimization needs none or basic".to_owned()),
                };
            }
            "--adaptive" => options.adaptive = true,
            "--json" => options.json = true,
            other => return Err(format!("jit does not take {other}")),
        }
        index += 1;
    }
    Ok(options)
}

#[cfg(target_os = "macos")]
fn frames_command(arguments: &[String]) -> ExitCode {
    let options = match parse_frame_options(arguments) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("ARCANE: {error}");
            return ExitCode::from(2);
        }
    };
    match run_frames(options) {
        Ok(report) => {
            if options.json {
                println!("{report}");
            } else {
                print_frame_summary(&report);
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            if options.json {
                println!("{}", json!({"available": false, "error": error}));
            } else {
                eprintln!("ARCANE: profile frames failed: {error}");
            }
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn frames_command(arguments: &[String]) -> ExitCode {
    emit_unavailable(
        arguments.contains(&"--json".to_owned()),
        "frames",
        "Metal is only available on macOS",
    )
}

#[cfg(target_os = "macos")]
fn run_frames(options: FrameOptions) -> Result<Value, String> {
    let backend =
        MetalBackend::initialize_in_memory().map_err(|error| format!("Metal backend: {error}"))?;
    let device = backend.info().name.clone();
    let unified_memory = backend.info().unified_memory;
    let reference = backend
        .render_triangle(
            options.width,
            options.height,
            Rgba8 {
                r: TRIANGLE_BACKGROUND[0],
                g: TRIANGLE_BACKGROUND[1],
                b: TRIANGLE_BACKGROUND[2],
                a: TRIANGLE_BACKGROUND[3],
            },
            TRIANGLE_VERTICES,
            Rgba8 {
                r: TRIANGLE_COLOR[0],
                g: TRIANGLE_COLOR[1],
                b: TRIANGLE_COLOR[2],
                a: TRIANGLE_COLOR[3],
            },
        )
        .map_err(|error| format!("reference render: {error}"))?;
    let centre = reference.pixel(options.width / 2, options.height / 2);
    if options.width >= 2 && options.height >= 2 && centre != Some(TRIANGLE_COLOR) {
        return Err(format!(
            "reference triangle centre is {centre:?}, expected {:?}",
            TRIANGLE_COLOR
        ));
    }
    let pipeline_compiles = backend.render_pipeline_compiles();
    let backend = Arc::new(backend);
    let mut renderer = MetalFrameRenderer::new(Arc::clone(&backend), options.width, options.height)
        .map_err(|error| format!("reusable renderer: {error}"))?;
    let background = rgba(TRIANGLE_BACKGROUND);
    let colour = rgba(TRIANGLE_COLOR);

    let mut readback: Vec<u8> = Vec::new();
    for _ in 0..WARMUP_FRAMES {
        if options.no_readback {
            renderer
                .render_without_readback(background, TRIANGLE_VERTICES, colour)
                .map_err(|error| format!("warm-up frame: {error}"))?;
        } else {
            renderer
                .render_into(background, TRIANGLE_VERTICES, colour, &mut readback)
                .map_err(|error| format!("warm-up frame: {error}"))?;
        }
    }

    let before = renderer.stats();
    let mut series = FrameTimeSeries::with_capacity(FrameBasis::SyntheticFrame, options.frames);
    let mut gpu_samples_ms: Vec<f64> = Vec::with_capacity(options.frames);
    let measured_started = Instant::now();
    for index in 0..options.frames {
        let before_frame = renderer.stats();
        let started = Instant::now();
        if options.no_readback {
            let status = renderer
                .render_without_readback(background, TRIANGLE_VERTICES, colour)
                .map_err(|error| format!("measured frame {index}: {error}"))?;
            if !status.is_completed() {
                return Err(format!(
                    "measured frame {index} finished as {}",
                    status.label()
                ));
            }
        } else {
            let info = renderer
                .render_into(background, TRIANGLE_VERTICES, colour, &mut readback)
                .map_err(|error| format!("measured frame {index}: {error}"))?;
            if !info.status.is_completed() {
                return Err(format!(
                    "measured frame {index} finished as {}",
                    info.status.label()
                ));
            }
            if index == 0 {
                let first_centre = pixel_at(
                    &readback,
                    info.width,
                    info.height,
                    options.width / 2,
                    options.height / 2,
                );
                if options.width >= 2 && options.height >= 2 && first_centre != centre {
                    return Err(format!(
                        "reusable renderer pixel {first_centre:?} differs from reference {centre:?}"
                    ));
                }
            }
        }
        let frame_ms = started.elapsed().as_secs_f64() * 1_000.0;
        let after_frame = renderer.stats();
        if after_frame.gpu_timed_frames > before_frame.gpu_timed_frames {
            let delta_ns = after_frame
                .gpu_time_ns
                .saturating_sub(before_frame.gpu_time_ns);
            gpu_samples_ms.push(delta_ns as f64 / 1_000_000.0);
        }
        series
            .push(frame_ms)
            .map_err(|error| format!("frame sample: {error}"))?;
    }
    let measured_wall_ns = u64::try_from(measured_started.elapsed().as_nanos()).unwrap_or(u64::MAX);
    let after = renderer.stats();
    let stats = series
        .summarize()
        .ok_or_else(|| "the measured frame series was empty".to_owned())?;
    let overhead = if options.overhead {
        Some(measure_overhead(
            &mut renderer,
            background,
            colour,
            options.frames,
            measured_wall_ns,
            options.no_readback,
        )?)
    } else {
        None
    };
    let frame_count = options.frames as u64;
    let submit_ns = after.submit_ns.saturating_sub(before.submit_ns) / frame_count;
    let wait_ns = after.wait_ns.saturating_sub(before.wait_ns) / frame_count;
    let readback_ns = after.readback_ns.saturating_sub(before.readback_ns) / frame_count;
    let cpu_execute_ms = (submit_ns.saturating_add(readback_ns)) as f64 / 1_000_000.0;
    let wait_share_of_frame = wait_ns as f64 / 1_000_000.0 / stats.mean_frame_ms;
    let gpu_timed_frames = after
        .gpu_timed_frames
        .saturating_sub(before.gpu_timed_frames);
    let gpu_total_ns = after.gpu_time_ns.saturating_sub(before.gpu_time_ns);
    let gpu_stats = PhaseStats::from_samples_ms(&gpu_samples_ms);
    let gpu_ms_per_frame =
        (gpu_timed_frames > 0).then(|| gpu_total_ns as f64 / gpu_timed_frames as f64 / 1_000_000.0);
    let derived_sync_wait_ms = if gpu_timed_frames == frame_count {
        gpu_ms_per_frame.map(|gpu_ms| (wait_ns as f64 / 1_000_000.0 - gpu_ms).max(0.0))
    } else {
        None
    };
    let diagnosis = BottleneckInputs {
        frame_ms: Some(stats.mean_frame_ms),
        cpu_translate_ms: None,
        cpu_execute_ms: Some(cpu_execute_ms),
        gpu_ms: gpu_ms_per_frame,
        shader_compile_ms: None,
        memory_pressure: None,
        // Only derived when every measured frame has a GPU timestamp: wait minus GPU time.
        sync_wait_ms: derived_sync_wait_ms,
        storage_wait_ms: None,
    }
    .diagnose();

    let mut notes = stats.reliability_notes.clone();
    if options.no_readback {
        notes.push(
            "the measured frame includes submit and synchronous GPU wait, without CPU readback; the separate one-shot reference render was checked, but the reusable renderer's pixels are not read back in this mode"
                .to_owned(),
        );
    } else {
        notes.push(
            "the measured frame includes synchronous GPU wait and CPU readback into a reusable buffer; this is an offscreen probe"
                .to_owned(),
        );
    }
    if gpu_stats.is_some() && gpu_timed_frames == frame_count {
        notes.push(format!(
            "completion wait is {:.1}% of the mean frame; GPU execution time comes from completed command-buffer GPUStartTime/GPUEndTime values",
            wait_share_of_frame * 100.0
        ));
        notes.push(
            "GPU execution time is measured; utilization counters, per-pass GPU breakdown and VRAM accounting are unavailable"
                .to_owned(),
        );
    } else if gpu_timed_frames > 0 {
        notes.push(format!(
            "{gpu_timed_frames} of {frame_count} measured frames reported valid GPU timestamps; CPU wait is not substituted for missing GPU time"
        ));
        notes.push(
            "GPU execution time is partial; utilization counters and VRAM accounting are unavailable"
                .to_owned(),
        );
    } else {
        notes.push(format!(
            "completion wait is {:.1}% of the mean frame; completed command buffers reported no valid GPUStartTime/GPUEndTime values, so GPU time stays null and is not inferred from CPU wait",
            wait_share_of_frame * 100.0
        ));
        notes.push(
            "no valid GPU execution timestamp, utilization counter or VRAM accounting is available"
                .to_owned(),
        );
    }
    notes.push("no presented game frame or game workload was measured".to_owned());
    if measured_wall_ns < 5_000_000_000 {
        notes.push(
            "the measured interval is shorter than five seconds; use more frames for pacing comparisons"
                .to_owned(),
        );
    }
    let gpu = match (&gpu_stats, gpu_ms_per_frame) {
        (Some(gpu), Some(_)) => gpu_measured_json(gpu, gpu_timed_frames, frame_count),
        _ => gpu_json("completed command buffers reported no valid GPUStartTime/GPUEndTime values"),
    };
    let frame_time_includes = if options.no_readback {
        "submit and GPU completion wait; no CPU readback"
    } else {
        "submit, GPU completion wait, and CPU readback"
    };

    Ok(json!({
        "schema_version": PROFILE_SCHEMA_VERSION,
        "kind": "elvora.performance-profile",
        "generated_unix_ms": unix_ms(),
        "engine_version": env!("CARGO_PKG_VERSION"),
        "host": host_json(Some(&device), Some(unified_memory)),
        "workload": {
            "id": "metal-offscreen-triangle",
            "source": "synthetic-offscreen",
            "presented_frame": false,
            "config": {
                "backend": "metal",
                "width": options.width,
                "height": options.height,
                "pixel_format": "RGBA8Unorm",
                "warmup_frames": WARMUP_FRAMES,
                "measured_frames": options.frames,
                "readback_included": !options.no_readback,
                "gpu_timestamps": "MTLCommandBuffer.GPUStartTime/GPUEndTime"
            }
        },
        "duration_ms": measured_wall_ns as f64 / 1_000_000.0,
        "sampling": {
            "basis": stats.basis.as_str(),
            "sample_count": stats.sample_count,
            "frame_time_includes": frame_time_includes,
        },
        "fps": {
            "mean": stats.mean_fps,
            "minimum": stats.minimum_fps,
            "one_percent_low": stats.one_percent_low_fps,
            "point_one_percent_low": stats.point_one_percent_low_fps,
        },
        "frame_time": frame_stats_json(&stats),
        "cpu": {
            "readback_enabled": !options.no_readback,
            "submit_ns_per_frame": submit_ns,
            "wait_ns_per_frame": wait_ns,
            "readback_ns_per_frame": readback_ns,
            "wait_share_of_mean_frame": wait_share_of_frame,
            "process_rss_mb": process_rss_mb(),
            "submit_readback_ms_per_frame": cpu_execute_ms,
        },
        "gpu": gpu,
        "cache": {
            "render_pipeline_compiles": pipeline_compiles,
            "target_allocations": after.target_allocations,
            "buffer_allocations": after.buffer_allocations,
            "queue_allocations": after.queue_allocations,
            "render_pass_allocations": after.render_pass_allocations,
            "submissions": after.submissions,
            "waits": after.waits,
            "readbacks": after.readbacks,
            "readback_allocations": after.readback_allocations,
            "readback_reuses": after.readback_reuses,
        },
        "diagnosis": diagnosis_json(&diagnosis),
        "reliability": {
            "claimable": false,
            "notes": notes,
        },
        "overhead": overhead,
        "rosetta": rosetta_json(),
    }))
}

#[cfg(target_os = "macos")]
fn measure_overhead(
    renderer: &mut MetalFrameRenderer,
    background: Rgba8,
    colour: Rgba8,
    frames: usize,
    profiled_total_ns: u64,
    no_readback: bool,
) -> Result<Value, String> {
    let mut readback: Vec<u8> = Vec::new();
    let started = Instant::now();
    for index in 0..frames {
        let result = if no_readback {
            renderer.render_without_readback(background, TRIANGLE_VERTICES, colour)
        } else {
            renderer
                .render_into(background, TRIANGLE_VERTICES, colour, &mut readback)
                .map(|info| info.status)
        };
        result.map_err(|error| format!("unprofiled frame {index}: {error}"))?;
    }
    let unprofiled_total_ns = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
    let delta = ((profiled_total_ns as i128 - unprofiled_total_ns as i128) / frames as i128)
        .clamp(i64::MIN as i128, i64::MAX as i128) as i64;
    Ok(json!({
        "method": "same frame count with and without per-frame Instant/series capture",
        "profiled_total_ns": profiled_total_ns,
        "unprofiled_total_ns": unprofiled_total_ns,
        "signed_delta_ns_per_frame": delta,
        "note": "one paired synthetic run; timer cost can be hidden by frame-time noise"
    }))
}

#[cfg(target_os = "macos")]
fn pixel_at(pixels: &[u8], width: u32, height: u32, x: u32, y: u32) -> Option<[u8; 4]> {
    if x >= width || y >= height {
        return None;
    }
    let index = usize::try_from(y.checked_mul(width)?.checked_add(x)?).ok()? * 4;
    let bytes = pixels.get(index..index + 4)?;
    bytes.try_into().ok()
}

#[cfg(target_os = "macos")]
fn rgba(value: [u8; 4]) -> Rgba8 {
    Rgba8 {
        r: value[0],
        g: value[1],
        b: value[2],
        a: value[3],
    }
}

#[cfg(target_os = "macos")]
fn print_frame_summary(report: &Value) {
    let fps = &report["fps"];
    let frame = &report["frame_time"];
    println!(
        "profile frames: device={} samples={} mean_fps={:.2} p50_ms={:.3} one_percent_low_fps={:.2}",
        report["host"]["device"].as_str().unwrap_or("unknown"),
        report["sampling"]["sample_count"].as_u64().unwrap_or(0),
        fps["mean"].as_f64().unwrap_or(0.0),
        frame["p50_ms"].as_f64().unwrap_or(0.0),
        fps["one_percent_low"].as_f64().unwrap_or(0.0),
    );
    println!(
        "  basis=synthetic-frame presented_frame=false diagnosis={} overhead={}",
        report["diagnosis"]["kind"].as_str().unwrap_or("unknown"),
        if report["overhead"].is_null() {
            "not-requested"
        } else {
            "measured"
        },
    );
    println!(
        "  gpu_execution_ns={} gpu_timed_frames={} cpu_submit_ns={} cpu_wait_ns={} cpu_readback_ns={}",
        report["gpu"]["execution_time_ns"]
            .as_f64()
            .map(|value| format!("{value:.0}"))
            .unwrap_or_else(|| "unavailable".to_owned()),
        report["gpu"]["gpu_timed_frames"].as_u64().unwrap_or(0),
        report["cpu"]["submit_ns_per_frame"].as_u64().unwrap_or(0),
        report["cpu"]["wait_ns_per_frame"].as_u64().unwrap_or(0),
        report["cpu"]["readback_ns_per_frame"].as_u64().unwrap_or(0),
    );
    println!("  not game FPS; no utilization counter or Rosetta comparison was measured");
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn jit_command(arguments: &[String]) -> ExitCode {
    let options = match parse_jit_options(arguments) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("ARCANE: {error}");
            return ExitCode::from(2);
        }
    };
    match run_jit(options) {
        Ok(report) => {
            if options.json {
                println!("{report}");
            } else {
                print_jit_summary(&report);
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            if options.json {
                println!("{}", json!({"available": false, "error": error}));
            } else {
                eprintln!("ARCANE: profile jit failed: {error}");
            }
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
fn jit_command(arguments: &[String]) -> ExitCode {
    emit_unavailable(
        arguments.contains(&"--json".to_owned()),
        "jit",
        "the JIT profile is only available on Apple silicon macOS",
    )
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn run_jit(options: JitOptions) -> Result<Value, String> {
    let suite_started = Instant::now();
    let adaptive = if options.adaptive {
        AdaptiveConfig {
            enabled: true,
            initial_level: match options.optimization {
                OptimizationLevel::None => CompilationLevel::Direct,
                OptimizationLevel::Basic => CompilationLevel::Optimized,
            },
            level2_after: 8,
            level3_after: 16,
            min_level3_instructions: 8,
            max_level3_instructions: 64,
            max_level3_bytes: 512,
            max_level3_blocks: 16,
            max_profile_blocks: 256,
            cooldown_runs: 8,
            max_recompiles_per_pass: 1,
            auto_maintain: false,
        }
    } else {
        AdaptiveConfig::default()
    };
    let config = JitConfig {
        hot_threshold: 1,
        optimization: options.optimization,
        adaptive,
        ..JitConfig::default()
    };
    let mut timed_fixture = JitFixture::new();
    let mut timed = JitEngine::new(config).with_timing();
    let cold = run_jit_once(&mut timed, &mut timed_fixture)?;
    let hot = run_jit_once(&mut timed, &mut timed_fixture)?;
    if cold.state.rax() != 8 || hot.state.rax() != 8 {
        return Err(format!(
            "JIT fixture returned rax={} cold and {} hot, expected 8",
            cold.state.rax(),
            hot.state.rax()
        ));
    }
    let compile_timings = timed.timings();
    timed.reset_timings();
    let timed_started = Instant::now();
    for _ in 0..options.iterations {
        let run = run_jit_once(&mut timed, &mut timed_fixture)?;
        if run.state.rax() != 8 {
            return Err("JIT hot execution returned the wrong result".to_owned());
        }
    }
    let timed_total_ns = u64::try_from(timed_started.elapsed().as_nanos()).unwrap_or(u64::MAX);
    let hot_timings = timed.timings();
    let timed_stats = timed.stats();
    let maintenance = if options.adaptive {
        Some(timed.maintain(&timed_fixture, MaintenanceBudget::default()))
    } else {
        None
    };

    let mut untimed_fixture = JitFixture::new();
    let mut untimed = JitEngine::new(config);
    run_jit_once(&mut untimed, &mut untimed_fixture)?;
    run_jit_once(&mut untimed, &mut untimed_fixture)?;
    let untimed_started = Instant::now();
    for _ in 0..options.iterations {
        let run = run_jit_once(&mut untimed, &mut untimed_fixture)?;
        if run.state.rax() != 8 {
            return Err("untimed JIT execution returned the wrong result".to_owned());
        }
    }
    let untimed_total_ns = u64::try_from(untimed_started.elapsed().as_nanos()).unwrap_or(u64::MAX);
    let iteration_count = options.iterations as u64;
    let timed_per_ns = timed_total_ns as f64 / iteration_count as f64;
    let untimed_per_ns = untimed_total_ns as f64 / iteration_count as f64;
    let overhead_delta = ((timed_total_ns as i128 - untimed_total_ns as i128)
        / options.iterations as i128)
        .clamp(i64::MIN as i128, i64::MAX as i128) as i64;
    let compile_timings_json = timings_json(&compile_timings, 2, false);
    let hot_timings_json = timings_json(&hot_timings, iteration_count, true);
    let diagnosis = BottleneckInputs::default().diagnose();
    let mut notes = vec![
        "synthetic x86-64 block, not a game workload or a presented frame".to_owned(),
        "JIT timing is opt-in; register allocation is included in translation time".to_owned(),
        "execution timing is the whole timed JIT run, not isolated generated-code cycles"
            .to_owned(),
        "cache hit/miss is absent because this fixture has no persistent cache".to_owned(),
    ];
    if options.iterations < 1_000 {
        notes.push("small JIT loop: timer noise can exceed the measured overhead".to_owned());
    }

    Ok(json!({
        "schema_version": PROFILE_SCHEMA_VERSION,
        "kind": "elvora.performance-profile",
        "generated_unix_ms": unix_ms(),
        "engine_version": env!("CARGO_PKG_VERSION"),
        "host": host_json(None, None),
        "workload": {
            "id": "jit-synthetic-block",
            "source": "synthetic-x86-64-block",
            "presented_frame": false,
            "config": {
                "engine": "arcane-jit",
                "hot_threshold": config.hot_threshold,
                "max_block_instructions": config.max_block_instructions,
                "max_block_bytes": config.max_block_bytes,
                "optimization": format!("{:?}", config.optimization),
                "interpreter_fallback": config.interpreter_fallback,
                "adaptive": config.adaptive.enabled,
                "timing": "opt-in"
            }
        },
        "duration_ms": suite_started.elapsed().as_secs_f64() * 1_000.0,
        "sampling": {
            "basis": "jit-run",
            "sample_count": options.iterations,
            "iterations": options.iterations,
            "timing_runs": iteration_count,
        },
        "fps": null,
        "frame_time": null,
        "cpu": {
            "iterations": options.iterations,
            "result_rax": 8,
            "process_rss_mb": process_rss_mb(),
            "compile_timings_ns": compile_timings_json,
            "hot_timings_ns": hot_timings_json,
            "jit_stats": {
                "translations": timed_stats.translations,
                "compilations": timed_stats.compilations,
                "cold_blocks": timed_stats.cold_blocks,
                "hot_blocks": timed_stats.hot_blocks,
                "cache_hits": timed_stats.cache_hits,
                "cache_misses": timed_stats.cache_misses,
                "cache_attached": false,
                "fallback_blocks": timed_stats.fallback_blocks,
                "executable_pages": timed_stats.executable_pages,
                "executable_bytes": timed_stats.executable_bytes,
                "reserved_bytes": timed_stats.reserved_bytes,
                "metadata_bytes": timed.metadata_bytes(),
            },
            "wall": {
                "timed_total_ns": timed_total_ns,
                "untimed_total_ns": untimed_total_ns,
                "timed_per_execution_ns": timed_per_ns,
                "untimed_per_execution_ns": untimed_per_ns,
                "signed_delta_ns_per_execution": overhead_delta,
                "note": "one paired synthetic run; the signed delta is profiler overhead plus noise"
            },
        },
        "gpu": gpu_json("no GPU workload exists in this CPU-only profile"),
        "cache": {
            "attached": false,
            "hits": timed_stats.cache_hits,
            "misses": timed_stats.cache_misses,
            "reason": "the synthetic JIT fixture has no persistent translation cache"
        },
        "adaptive": adaptive_json(&timed, maintenance.as_ref()),
        "diagnosis": diagnosis_json(&diagnosis),
        "reliability": {
            "claimable": false,
            "notes": notes,
        },
        "overhead": null,
        "rosetta": rosetta_json(),
    }))
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn adaptive_json(engine: &JitEngine, maintenance: Option<&MaintenanceReport>) -> Value {
    let stats = engine.adaptive_stats();
    let profiles: Vec<_> = engine
        .profile_snapshot()
        .into_iter()
        .map(|profile| {
            json!({
                "address": profile.address,
                "executions": profile.executions,
                "guest_instructions": profile.guest_instructions,
                "fallthroughs": profile.fallthroughs,
                "taken_branches": profile.taken_branches,
                "calls": profile.calls,
                "returns": profile.returns,
                "fallthrough_target": profile.fallthrough_target,
                "last_successor": profile.last_successor,
                "level": profile.level.as_str(),
                "recompile_attempts": profile.recompile_attempts,
                "failures": profile.failures,
                "last_failure": profile.last_failure,
            })
        })
        .collect();
    json!({
        "enabled": engine.config().adaptive.enabled,
        "stats": {
            "profile_blocks": stats.profile_blocks,
            "executions": stats.executions,
            "promotions": stats.promotions,
            "recompiles": stats.recompiles,
            "failures": stats.failures,
            "level3_blocks": stats.level3_blocks,
            "cooldown_skips": stats.cooldown_skips,
            "budget_skips": stats.budget_skips,
        },
        "profiles": profiles,
        "maintenance": maintenance.map(|report| json!({
            "examined": report.examined,
            "recompiled": report.recompiled,
            "failures": report.failures,
            "skipped_cooldown": report.skipped_cooldown,
            "skipped_budget": report.skipped_budget,
            "outcomes": report.outcomes.iter().map(|outcome| json!({
                "address": outcome.address,
                "from": outcome.from.as_str(),
                "to": outcome.to.as_str(),
                "generated_bytes": outcome.generated_bytes,
                "guest_instructions": outcome.guest_instructions,
            })).collect::<Vec<_>>(),
        })),
        "note": "adaptive counts are synthetic JIT diagnostics; they are not game FPS or a compatibility claim",
    })
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn print_jit_summary(report: &Value) {
    println!(
        "profile jit: iterations={} result_rax={} timed_ns={} untimed_ns={} delta_ns_per_exec={}",
        report["cpu"]["iterations"].as_u64().unwrap_or(0),
        report["cpu"]["result_rax"].as_i64().unwrap_or(-1),
        report["cpu"]["wall"]["timed_total_ns"]
            .as_u64()
            .unwrap_or(0),
        report["cpu"]["wall"]["untimed_total_ns"]
            .as_u64()
            .unwrap_or(0),
        report["cpu"]["wall"]["signed_delta_ns_per_execution"]
            .as_i64()
            .unwrap_or(0),
    );
    if report["adaptive"]["enabled"] == true {
        println!(
            "  adaptive: profiles={} recompiles={} level3_blocks={} failures={}",
            report["adaptive"]["stats"]["profile_blocks"]
                .as_u64()
                .unwrap_or(0),
            report["adaptive"]["stats"]["recompiles"]
                .as_u64()
                .unwrap_or(0),
            report["adaptive"]["stats"]["level3_blocks"]
                .as_u64()
                .unwrap_or(0),
            report["adaptive"]["stats"]["failures"]
                .as_u64()
                .unwrap_or(0),
        );
    }
    println!("  synthetic JIT block; presented_frame=false; no Rosetta comparison");
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const JIT_CODE_ADDRESS: u64 = 0x1000;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const JIT_STACK_TOP: u64 = 0x3000;

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
struct JitFixture {
    bytes: Vec<u8>,
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
impl JitFixture {
    fn new() -> Self {
        let mut bytes = vec![0_u8; 0x4000];
        // mov rax, 5; add rax, 3; ret
        let code = [
            0x48, 0xb8, 5, 0, 0, 0, 0, 0, 0, 0, 0x48, 0x83, 0xc0, 3, 0xc3,
        ];
        let start = JIT_CODE_ADDRESS as usize;
        bytes[start..start + code.len()].copy_from_slice(&code);
        Self { bytes }
    }

    fn base(&self) -> u64 {
        self.bytes.as_ptr() as u64
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
impl Memory for JitFixture {
    fn read(&self, address: u64, out: &mut [u8]) -> Result<(), CpuError> {
        let start = usize::try_from(address).map_err(|_| CpuError::Memory {
            rip: address,
            length: out.len(),
        })?;
        let end = start.checked_add(out.len()).ok_or(CpuError::Memory {
            rip: address,
            length: out.len(),
        })?;
        if end > self.bytes.len() {
            return Err(CpuError::Memory {
                rip: address,
                length: out.len(),
            });
        }
        out.copy_from_slice(&self.bytes[start..end]);
        Ok(())
    }

    fn write(&mut self, address: u64, bytes: &[u8]) -> Result<(), CpuError> {
        let start = usize::try_from(address).map_err(|_| CpuError::Memory {
            rip: address,
            length: bytes.len(),
        })?;
        let end = start.checked_add(bytes.len()).ok_or(CpuError::Memory {
            rip: address,
            length: bytes.len(),
        })?;
        if end > self.bytes.len() {
            return Err(CpuError::Memory {
                rip: address,
                length: bytes.len(),
            });
        }
        self.bytes[start..end].copy_from_slice(bytes);
        Ok(())
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn jit_state() -> GuestState {
    let mut state = GuestState::at(JIT_CODE_ADDRESS);
    state.registers[GuestState::RSP] = JIT_STACK_TOP;
    state
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn run_jit_once(engine: &mut JitEngine, fixture: &mut JitFixture) -> Result<JitRunResult, String> {
    let base = fixture.base();
    let state = jit_state();
    engine
        .run(fixture, state, base)
        .map_err(|error| format!("JIT run: {error}"))
}

// A local alias keeps the helper signature readable without exporting an extra CPU type.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
type JitRunResult = arcane_cpu::jit::JitRun;

fn compare_command(arguments: &[String]) -> ExitCode {
    let mut paths = Vec::new();
    let mut json = false;
    let mut allow_config = false;
    for argument in arguments {
        if argument == "--json" {
            json = true;
        } else if argument == "--allow-config" {
            allow_config = true;
        } else if argument.starts_with('-') {
            eprintln!("ARCANE: compare does not take {argument}");
            return ExitCode::from(2);
        } else {
            paths.push(argument.as_str());
        }
    }
    if paths.len() != 2 {
        eprintln!("ARCANE: profile compare needs <before.json> <after.json>");
        return ExitCode::from(2);
    }
    let before = read_report(Path::new(paths[0]));
    let after = read_report(Path::new(paths[1]));
    let (before, after) = match (before, after) {
        (Ok(before), Ok(after)) => (before, after),
        (Err(error), _) | (_, Err(error)) => {
            if json {
                println!("{}", json!({"available": false, "error": error}));
            } else {
                eprintln!("ARCANE: profile compare failed: {error}");
            }
            return ExitCode::FAILURE;
        }
    };
    match compare_reports(&before, &after, allow_config) {
        Ok(report) => {
            if json {
                println!("{report}");
            } else {
                println!("profile compare: compatible=true claimable=false");
                println!(
                    "  mean_fps delta={}% p50_ms delta={}%",
                    report["deltas"]["mean_fps"]["delta_percent"]
                        .as_f64()
                        .map(|value| format!("{value:.2}"))
                        .unwrap_or_else(|| "unknown".to_owned()),
                    report["deltas"]["p50_frame_ms"]["delta_percent"]
                        .as_f64()
                        .map(|value| format!("{value:.2}"))
                        .unwrap_or_else(|| "unknown".to_owned()),
                );
                if report["config_changed"].as_bool() == Some(true) {
                    println!("  explicit configuration variant; deltas are descriptive only");
                }
                println!("  descriptive only; no Rosetta comparison was measured");
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            if json {
                println!("{}", json!({"comparable": false, "error": error}));
            } else {
                eprintln!("ARCANE: reports are not comparable: {error}");
            }
            ExitCode::FAILURE
        }
    }
}

fn read_report(path: &Path) -> Result<Value, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("read {}: {error}", path.display()))?;
    let report: Value = serde_json::from_str(&text)
        .map_err(|error| format!("parse {}: {error}", path.display()))?;
    if report["schema_version"].as_u64() != Some(PROFILE_SCHEMA_VERSION) {
        return Err(format!(
            "{} is not schema version {PROFILE_SCHEMA_VERSION}",
            path.display()
        ));
    }
    Ok(report)
}

fn compare_reports(
    before: &Value,
    after: &Value,
    allow_config_difference: bool,
) -> Result<Value, String> {
    let before_workload = before["workload"]["id"].as_str();
    let after_workload = after["workload"]["id"].as_str();
    if before_workload.is_none() || before_workload != after_workload {
        return Err(format!(
            "workload id differs: {:?} vs {:?}",
            before_workload, after_workload
        ));
    }
    let before_source = before["workload"]["source"].as_str();
    let after_source = after["workload"]["source"].as_str();
    if before_source.is_none() || before_source != after_source {
        return Err(format!(
            "workload source differs: {:?} vs {:?}",
            before_source, after_source
        ));
    }
    let before_presented = before["workload"]["presented_frame"].as_bool();
    let after_presented = after["workload"]["presented_frame"].as_bool();
    if before_presented.is_none() || before_presented != after_presented {
        return Err(format!(
            "presented-frame flag differs: {:?} vs {:?}",
            before_presented, after_presented
        ));
    }
    let before_device = before["host"]["device"].as_str();
    let after_device = after["host"]["device"].as_str();
    // CPU-only reports carry a null device. Two nulls are compatible; a populated value must match.
    if before_device != after_device {
        return Err(format!(
            "device differs: {:?} vs {:?}",
            before_device, after_device
        ));
    }
    let before_cpu = before["host"]["cpu_brand"].as_str();
    let after_cpu = after["host"]["cpu_brand"].as_str();
    if before_cpu.is_none() || before_cpu != after_cpu {
        return Err(format!(
            "CPU brand differs or is missing: {:?} vs {:?}",
            before_cpu, after_cpu
        ));
    }
    let before_arch = before["host"]["architecture"].as_str();
    let after_arch = after["host"]["architecture"].as_str();
    if before_arch.is_none() || before_arch != after_arch {
        return Err(format!(
            "CPU architecture differs or is missing: {:?} vs {:?}",
            before_arch, after_arch
        ));
    }
    let before_macos = before["host"]["macos_version"].as_str();
    let after_macos = after["host"]["macos_version"].as_str();
    if before_macos.is_none() || before_macos != after_macos {
        return Err(format!(
            "macOS version differs: {:?} vs {:?}",
            before_macos, after_macos
        ));
    }
    let before_engine = before["engine_version"].as_str();
    let after_engine = after["engine_version"].as_str();
    if before_engine.is_none() || before_engine != after_engine {
        return Err(format!(
            "engine version differs or is missing: {:?} vs {:?}",
            before_engine, after_engine
        ));
    }
    let before_basis = before["sampling"]["basis"].as_str();
    let after_basis = after["sampling"]["basis"].as_str();
    if before_basis.is_none() || before_basis != after_basis {
        return Err(format!(
            "sampling basis differs or is missing: {:?} vs {:?}",
            before_basis, after_basis
        ));
    }
    let before_samples = before["sampling"]["sample_count"].as_u64();
    let after_samples = after["sampling"]["sample_count"].as_u64();
    if before_samples.is_none() || before_samples != after_samples {
        return Err(format!(
            "sample count differs or is missing: {:?} vs {:?}",
            before_samples, after_samples
        ));
    }
    let before_iterations = before["sampling"]["iterations"].as_u64();
    let after_iterations = after["sampling"]["iterations"].as_u64();
    if before_iterations != after_iterations {
        return Err(format!(
            "iteration count differs: {:?} vs {:?}",
            before_iterations, after_iterations
        ));
    }
    if !before["workload"]["config"].is_object() || !after["workload"]["config"].is_object() {
        return Err("workload configuration is missing".to_owned());
    }
    let before_config = before["workload"]["config"].to_string();
    let after_config = after["workload"]["config"].to_string();
    let config_changed = before_config != after_config;
    if config_changed && !allow_config_difference {
        return Err("workload configuration differs; pass --allow-config for a descriptive variant comparison".to_owned());
    }

    Ok(json!({
        "schema_version": PROFILE_SCHEMA_VERSION,
        "kind": "elvora.performance-comparison",
        "comparable": true,
        "claimable": false,
        "verdict": "descriptive",
        "config_changed": config_changed,
        "reason": "both reports are synthetic or not equivalent real-game runs; this is not a superiority claim",
        "engine_version": before_engine,
        "workload": before_workload,
        "source": before_source,
        "presented_frame": before_presented,
        "host": {
            "device": before_device,
            "cpu_brand": before_cpu,
            "architecture": before_arch,
            "macos_version": before_macos,
        },
        "sampling": {
            "basis": before_basis,
            "sample_count": before_samples,
            "iterations": before_iterations,
        },
        "deltas": {
            "mean_fps": metric_delta(before, after, "/fps/mean"),
            "p50_frame_ms": metric_delta(before, after, "/frame_time/p50_ms"),
            "one_percent_low_fps": metric_delta(before, after, "/fps/one_percent_low"),
            "cpu_hot_execution_ns_per_run": metric_delta(before, after, "/cpu/hot_timings_ns/per_execution_ns/execution"),
            "jit_timed_ns_per_execution": metric_delta(before, after, "/cpu/wall/timed_per_execution_ns"),
            "jit_timing_delta_ns_per_execution": metric_delta(before, after, "/cpu/wall/signed_delta_ns_per_execution"),
        },
        "rosetta": rosetta_json(),
        "reliability": {
            "claimable": false,
            "notes": [
                "synthetic reports never establish game FPS or stutter",
                "no valid Rosetta-equivalent x86-64 workload was measured",
                "descriptive deltas do not include a statistical interval"
            ],
        },
    }))
}

fn metric_delta(before: &Value, after: &Value, pointer: &str) -> Value {
    let before_value = before.pointer(pointer).and_then(Value::as_f64);
    let after_value = after.pointer(pointer).and_then(Value::as_f64);
    let percent = match (before_value, after_value) {
        // A negative baseline has no meaningful percentage change; for example, a signed timing
        // overhead can cross zero because of run noise.
        (Some(before), Some(after)) if before > 0.0 => Some((after - before) / before * 100.0),
        _ => None,
    };
    json!({
        "before": before_value,
        "after": after_value,
        "delta_percent": percent,
    })
}

fn frame_stats_json(stats: &FrameStats) -> Value {
    json!({
        "basis": stats.basis.as_str(),
        "sample_count": stats.sample_count,
        "mean_ms": stats.mean_frame_ms,
        "p50_ms": stats.p50_frame_ms,
        "p95_ms": stats.p95_frame_ms,
        "p99_ms": stats.p99_frame_ms,
        "variance_ms2": stats.variance_ms2,
        "stddev_ms": stats.stddev_ms,
        "coefficient_of_variation": stats.coefficient_of_variation,
        "spike_threshold_ms": stats.spike_threshold_ms,
        "spike_count": stats.spike_count,
        "spike_percent": stats.spike_percent,
        "pacing_mean_abs_delta_ms": stats.pacing_mean_abs_delta_ms,
        "pacing_jitter_ratio": stats.pacing_jitter_ratio,
        "reliability_notes": stats.reliability_notes,
    })
}

fn diagnosis_json(diagnosis: &Diagnosis) -> Value {
    json!({
        "kind": diagnosis.kind.as_str(),
        "confidence": diagnosis.confidence,
        "evidence": diagnosis.evidence,
        "missing_metrics": diagnosis.missing_metrics,
    })
}

fn timings_json(timings: &JitTimings, iterations: u64, per_execution: bool) -> Value {
    let mut value = json!({
        "decode_ns": timings.decode_ns,
        "translation_ns": timings.translation_ns,
        "cache_lookup_ns": timings.cache_lookup_ns,
        "cache_load_ns": timings.cache_load_ns,
        "publish_ns": timings.publish_ns,
        "execution_ns": timings.execution_ns,
        "timed_blocks": timings.timed_blocks,
        "timed_runs": timings.timed_runs,
    });
    if per_execution {
        let per = |value: u64| value as f64 / iterations as f64;
        value["per_execution_ns"] = json!({
            "decode": per(timings.decode_ns),
            "translation": per(timings.translation_ns),
            "cache_lookup": per(timings.cache_lookup_ns),
            "cache_load": per(timings.cache_load_ns),
            "publish": per(timings.publish_ns),
            "execution": per(timings.execution_ns),
        });
    }
    value
}

fn host_json(device: Option<&str>, unified_memory: Option<bool>) -> Value {
    json!({
        "device": device,
        "architecture": env::consts::ARCH,
        "macos_version": macos_version(),
        "cpu_brand": cpu_brand(),
        "unified_memory": unified_memory,
        "elvora_version": env!("CARGO_PKG_VERSION"),
    })
}

fn gpu_json(unavailable_reason: &str) -> Value {
    json!({
        "available": false,
        "execution_time_ns": null,
        "gpu_timed_frames": 0,
        "utilization_percent": null,
        "memory_bytes": null,
        "unavailable_reason": unavailable_reason,
        "timestamps_available": false,
    })
}

fn gpu_measured_json(stats: &PhaseStats, timed_frames: u64, sample_count: u64) -> Value {
    let mean_ns = stats.mean_ms * 1_000_000.0;
    json!({
        "available": true,
        "source": "MTLCommandBuffer.GPUStartTime/GPUEndTime via Objective-C selectors",
        "execution_time_ns": mean_ns,
        "mean_ns": mean_ns,
        "mean_ms": stats.mean_ms,
        "min_ms": stats.min_ms,
        "p50_ms": stats.p50_ms,
        "p95_ms": stats.p95_ms,
        "p99_ms": stats.p99_ms,
        "max_ms": stats.max_ms,
        "sample_count": stats.sample_count,
        "gpu_timed_frames": timed_frames,
        "measured_frames": sample_count,
        "utilization_percent": null,
        "memory_bytes": null,
        "timestamps_available": true,
        "unavailable_reason": null,
        "note": "command-buffer GPU execution time only; no utilization, per-pass breakdown or VRAM accounting",
    })
}

fn rosetta_json() -> Value {
    json!({
        "available": false,
        "reason": "no equivalent x86-64 workload under Rosetta was measured",
        "claim": "none",
    })
}

fn macos_version() -> Option<String> {
    command_stdout("sw_vers", &["-productVersion"])
}

fn cpu_brand() -> Option<String> {
    command_stdout("sysctl", &["-n", "machdep.cpu.brand_string"])
}

fn command_stdout(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn process_rss_mb() -> Option<f64> {
    let output = command_stdout("ps", &["-o", "rss=", "-p", &std::process::id().to_string()])?;
    output
        .split_whitespace()
        .next()?
        .parse::<f64>()
        .ok()
        .map(|kib| kib / 1024.0)
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().try_into().unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[allow(dead_code)]
fn emit_unavailable(json: bool, suite: &str, reason: &str) -> ExitCode {
    if json {
        println!(
            "{}",
            json!({
                "available": false,
                "suite": suite,
                "error": reason,
                "presented_frame": false,
                "rosetta": rosetta_json(),
            })
        );
    } else {
        eprintln!("ARCANE: profile {suite} is unavailable: {reason}");
    }
    ExitCode::FAILURE
}

#[allow(dead_code)]
#[cfg(test)]
mod tests {
    use super::*;

    fn sample_stats() -> FrameStats {
        let mut series = FrameTimeSeries::new(FrameBasis::SyntheticFrame);
        series.push(16.0).expect("sample");
        series.summarize().expect("stats")
    }

    #[test]
    fn frame_options_are_bounded_and_defaulted() {
        let defaults = parse_frame_options(&[]).expect("defaults");
        assert_eq!(defaults.frames, 300);
        assert_eq!(defaults.width, 64);
        assert_eq!(defaults.height, 64);
        assert!(!defaults.json);
        assert!(!defaults.overhead);
        assert!(!defaults.no_readback);
        let parsed = parse_frame_options(&[
            "--frames".to_owned(),
            "20".to_owned(),
            "--width".to_owned(),
            "128".to_owned(),
            "--height".to_owned(),
            "72".to_owned(),
            "--json".to_owned(),
            "--overhead".to_owned(),
            "--no-readback".to_owned(),
        ])
        .expect("parsed");
        assert_eq!(parsed.frames, 20);
        assert_eq!(parsed.width, 128);
        assert_eq!(parsed.height, 72);
        assert!(parsed.json);
        assert!(parsed.overhead);
        assert!(parsed.no_readback);
        assert!(parse_frame_options(&["--frames".to_owned(), "0".to_owned()]).is_err());
        assert!(parse_frame_options(&["--height".to_owned(), "16385".to_owned()]).is_err());
        assert!(parse_frame_options(&["--wat".to_owned()]).is_err());
    }

    #[test]
    fn jit_options_are_bounded() {
        let defaults = parse_jit_options(&[]).expect("defaults");
        assert_eq!(defaults.iterations, 5_000);
        assert_eq!(defaults.optimization, OptimizationLevel::Basic);
        assert!(!defaults.adaptive);
        assert!(!defaults.json);
        assert!(
            parse_jit_options(&["--adaptive".to_owned()])
                .expect("adaptive")
                .adaptive
        );
        assert_eq!(
            parse_jit_options(&["--optimization".to_owned(), "none".to_owned()])
                .expect("optimization")
                .optimization,
            OptimizationLevel::None
        );
        assert!(parse_jit_options(&["--optimization".to_owned(), "fast".to_owned()]).is_err());
        assert_eq!(
            parse_jit_options(&["--iterations".to_owned(), "1000".to_owned()])
                .expect("parsed")
                .iterations,
            1_000
        );
        assert!(parse_jit_options(&["--iterations".to_owned(), "0".to_owned()]).is_err());
        assert!(parse_jit_options(&["--iterations".to_owned(), "100001".to_owned()]).is_err());
    }

    #[test]
    fn missing_gpu_metrics_stay_null() {
        let gpu = gpu_json("test reason");
        assert!(gpu["execution_time_ns"].is_null());
        assert!(gpu["utilization_percent"].is_null());
        assert!(gpu["memory_bytes"].is_null());
        assert_eq!(gpu["timestamps_available"], false);
        assert_eq!(gpu["gpu_timed_frames"], 0);
        assert!(gpu["unavailable_reason"].as_str().is_some());
    }

    #[test]
    fn measured_gpu_timing_reports_separate_execution_stats() {
        let stats = PhaseStats::from_samples_ms(&[0.2, 0.4, 0.6]).expect("phase stats");
        let gpu = gpu_measured_json(&stats, 3, 3);
        assert_eq!(gpu["available"], true);
        assert_eq!(gpu["timestamps_available"], true);
        assert_eq!(gpu["gpu_timed_frames"], 3);
        assert_eq!(gpu["sample_count"], 3);
        let close = |key: &str, expected: f64| {
            let value = gpu[key].as_f64().expect("numeric GPU field");
            assert!(
                (value - expected).abs() < 1e-12,
                "{key}: {value} != {expected}"
            );
        };
        close("mean_ms", 0.4);
        close("p50_ms", 0.4);
        close("p95_ms", 0.6);
        close("max_ms", 0.6);
        assert!(gpu["execution_time_ns"]
            .as_f64()
            .is_some_and(|ns| (ns - 400_000.0).abs() < 0.5));
        assert!(gpu["unavailable_reason"].is_null());
        assert!(gpu["utilization_percent"].is_null());
    }

    #[test]
    fn short_frame_stats_leave_point_one_low_null() {
        let json = frame_stats_json(&sample_stats());
        assert_eq!(json["basis"], "synthetic-frame");
        assert!(json["pacing_mean_abs_delta_ms"].is_null());
        let fps = json!({
            "point_one_percent_low": sample_stats().point_one_percent_low_fps,
        });
        assert!(fps["point_one_percent_low"].is_null());
    }

    fn frame_report(mean_fps: f64, sample_count: u64) -> Value {
        json!({
            "schema_version": 1,
            "engine_version": "test",
            "host": {
                "device": "Apple M3",
                "cpu_brand": "Apple M3",
                "architecture": "aarch64",
                "macos_version": "15.0"
            },
            "workload": {
                "id": "metal-offscreen-triangle",
                "source": "synthetic-offscreen",
                "presented_frame": false,
                "config": {"width": 64}
            },
            "sampling": {"basis": "synthetic-frame", "sample_count": sample_count},
            "fps": {"mean": mean_fps, "one_percent_low": mean_fps - 10.0},
            "frame_time": {"p50_ms": 1000.0 / mean_fps},
        })
    }

    #[test]
    fn comparison_refuses_different_workloads_and_reports_deltas() {
        let before = frame_report(60.0, 300);
        let after = frame_report(75.0, 300);
        let comparison = compare_reports(&before, &after, false).expect("compatible");
        assert_eq!(comparison["comparable"], true);
        assert_eq!(comparison["claimable"], false);
        assert_eq!(comparison["deltas"]["mean_fps"]["delta_percent"], 25.0);
        let different = json!({
            "schema_version": 1,
            "host": {"device": "Apple M3", "macos_version": "15.0"},
            "workload": {"id": "jit-synthetic-block", "config": {"width": 64}},
        });
        assert!(compare_reports(&before, &different, false).is_err());
        let mut other_config = frame_report(60.0, 300);
        other_config["workload"]["config"]["width"] = json!(128);
        assert!(compare_reports(&before, &other_config, false).is_err());
        assert!(compare_reports(&before, &other_config, true).is_ok());
    }

    #[test]
    fn comparison_refuses_non_equivalent_sampling_and_hosts() {
        let before = frame_report(60.0, 300);
        let mut fewer_samples = frame_report(60.0, 200);
        fewer_samples["sampling"]["iterations"] = json!(2000);
        let mut more_iterations = frame_report(60.0, 300);
        more_iterations["sampling"]["iterations"] = json!(5000);
        assert!(compare_reports(&before, &fewer_samples, false).is_err());
        assert!(compare_reports(&before, &more_iterations, false).is_err());
        let mut before_iterations = frame_report(60.0, 300);
        before_iterations["sampling"]["iterations"] = json!(5000);
        let mut after_iterations = frame_report(60.0, 300);
        after_iterations["sampling"]["iterations"] = json!(2000);
        assert!(compare_reports(&before_iterations, &after_iterations, false).is_err());

        let mut other_cpu = frame_report(60.0, 300);
        other_cpu["host"]["cpu_brand"] = json!("Apple M2");
        assert!(compare_reports(&before, &other_cpu, false).is_err());

        let mut other_engine = frame_report(60.0, 300);
        other_engine["engine_version"] = json!("other");
        assert!(compare_reports(&before, &other_engine, false).is_err());

        let mut presented = frame_report(60.0, 300);
        presented["workload"]["presented_frame"] = json!(true);
        assert!(compare_reports(&before, &presented, false).is_err());
    }

    #[test]
    fn metric_delta_leaves_missing_values_null() {
        let before = json!({"value": 10.0});
        let after = json!({});
        let delta = metric_delta(&before, &after, "/value");
        assert_eq!(delta["before"], 10.0);
        assert!(delta["after"].is_null());
        assert!(delta["delta_percent"].is_null());
        let negative = metric_delta(&json!({"value": -1.0}), &json!({"value": 2.0}), "/value");
        assert!(negative["delta_percent"].is_null());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn jit_fixture_runs_the_expected_block() {
        let config = JitConfig {
            hot_threshold: 1,
            ..JitConfig::default()
        };
        let mut fixture = JitFixture::new();
        let mut engine = JitEngine::new(config);
        let cold = run_jit_once(&mut engine, &mut fixture).expect("cold run");
        let hot = run_jit_once(&mut engine, &mut fixture).expect("hot run");
        assert_eq!(cold.state.rax(), 8);
        assert_eq!(hot.state.rax(), 8);
        assert_eq!(engine.stats().compilations, 1);
    }
}
