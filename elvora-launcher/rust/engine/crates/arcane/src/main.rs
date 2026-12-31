//! `ARCANE`: the native runtime executable.
//!
//! This binary is the process boundary the Swift launcher will use. It does not invoke a
//! downloaded C++ relinker, MoltenVK dylib, or toolkit. It can inspect an image, emit the
//! protocol hello, or run a self-contained guest fixture through the Rust runtime.

mod coverage;
mod metrics;
mod profile;

use arcane_cpu::{CpuError, GuestState, Interpreter};
use arcane_elf::ElfInfo;
use arcane_hle::Hle;
#[cfg(target_os = "macos")]
use arcane_platform::gpu::{
    MetalBackend, MetalComputePipeline, MetalFrameRenderer, MetalPresenter, MetalPresenterConfig,
    Rgba8,
};
#[cfg(target_os = "macos")]
use arcane_platform::shader_cache::{
    ShaderCacheConfig, ShaderCacheStats, ShaderDeviceIdentity, ShaderIdentity, ShaderStage,
};
use arcane_protocol::{
    decode_line, encode_line, EngineInfo, Fault, Finished, Hello, Initialize, LogLine, Progress,
    Session, MAX_LINE_BYTES,
};
use arcane_runtime::{Engine, EngineConfig};
use metrics::{format_run_metrics, RunMetrics};
use std::env;
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

const ENGINE_VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() -> ExitCode {
    let arguments: Vec<String> = env::args().skip(1).collect();
    match arguments.as_slice() {
        [command] if command == "hello" => hello(),
        [command] if command == "selftest" => selftest(),
        [command] if command == "gpu-info" => gpu_info(),
        [command] if command == "gpu-triangle" => gpu_triangle(),
        [command] if command == "gpu-commands" => gpu_commands(),
        [command, rest @ ..] if command == "gpu-present" => gpu_present(rest),
        [command, rest @ ..] if command == "gpu-bench" => gpu_bench(rest),
        [command, rest @ ..] if command == "gpu-shader-bench" => gpu_shader_bench(rest),
        [command, rest @ ..] if command == "profile" => profile::run(rest),
        [command, rest @ ..] if command == "cpu-coverage" => coverage::run(rest),
        [command, path] if command == "inspect" => inspect(Path::new(path)),
        [command, path] if command == "xbox" => xbox(Path::new(path)),
        [command, path, rest @ ..] if command == "xbox-map" => xbox_map(Path::new(path), rest),
        [command, path, rest @ ..] if command == "xbox-load" => xbox_load(Path::new(path), rest),
        [command, path, rest @ ..] if command == "xbox-start" => xbox_start(Path::new(path), rest),
        [command, path, rest @ ..] if command == "xbox-apis" => xbox_apis(Path::new(path), rest),
        [command, path, rest @ ..] if command == "xbox-stages" => {
            xbox_stages(Path::new(path), rest)
        }
        [command, path, rest @ ..] if command == "run" => run(Path::new(path), rest),
        [command, rest @ ..] if command == "session" => session(rest),
        _ => usage(),
    }
}

fn usage() -> ExitCode {
    eprintln!(
        "usage: arcane hello\n       \
         arcane selftest\n       \
         arcane gpu-info   (initialise ARCANE's Metal device and report it)\n       \
         arcane gpu-triangle   (render one offscreen triangle through Metal and read it back)\n       \
         arcane gpu-commands   (run translated clear/draw display lists on a two-target Metal ring)\n       \
         arcane gpu-present [--frames <n>] [--width <n>] [--height <n>] [--no-vsync] [--title <text>]\n       \
         (windowed Metal presenter with synthetic test frames; 0 frames runs until closed)\n       \
         arcane gpu-bench [--frames <n>] [--width <n>] [--height <n>] [--no-compare]\n       \
         (offscreen Metal frame-loop timing; optional unchanged one-shot baseline)\n       \
         arcane gpu-shader-bench [--iterations <n>] [--cache-dir <path>]\n       \
         (synthetic Metal shader compile/cache probe; not game FPS)\n       \
         arcane profile frames [--frames <n>] [--width <n>] [--height <n>] [--json] [--overhead] [--no-readback]\n       \
         arcane profile jit [--iterations <n>] [--optimization none|basic] [--json]\n       \
         arcane profile compare <before.json> <after.json> [--allow-config] [--json]\n       \
         (synthetic performance profiles and descriptive comparisons; not game FPS)\n       \
         arcane cpu-coverage [--json]   (family-level x86-64 coverage matrix)\n       \
         arcane inspect <elf>\n       \
         arcane xbox <dump-folder-or-image>\n       \
         arcane xbox-map <dump-folder-or-image> [--execute <n>] [--allow-shared-wx]\n       \
         arcane xbox-load <dump-folder-or-image> [--execute <n>] [--allow-unsupported-relocations]\n       \
         [--base <hex>] [--probe-unresolved] [--support-tls]\n       \
         arcane xbox-start <dump-folder-or-image> [--execute <n>] [--session] [--window]   (native start)\n       \
         arcane xbox-apis <dump-folder-or-image> [--probe-unresolved] [--support-dir <dir>]\n       \
         [--no-support-dlls]   (read-only TSV import inventory)\n       \
         arcane xbox-stages <dump-folder-or-image>\n       \
         arcane run <elf> [--root <game-root>] [--frames <n>] [--execute <n>] [--present]\n       \
         [--strict-imports]   (bring-up run; traps unnamed imports unless strict)\n       \
         arcane session   (reads Initialize from stdin; paths come from it)"
    );
    ExitCode::from(2)
}

fn engine_info() -> EngineInfo {
    EngineInfo {
        name: "ARCANE".to_owned(),
        version: ENGINE_VERSION.to_owned(),
        build_id: format!("{}-{}", env::consts::ARCH, env::consts::OS),
        arch: env::consts::ARCH.to_owned(),
    }
}

/// Create ARCANE's real Metal device and report what the driver says. This is the engine-side
/// entry point the launcher calls at startup; it never substitutes a software GPU.
#[cfg(target_os = "macos")]
fn gpu_info() -> ExitCode {
    match arcane_platform::gpu::MetalBackend::initialize() {
        Ok(backend) => {
            let info = backend.info();
            println!(
                "{}",
                serde_json::json!({
                    "available": true,
                    "backend": "metal",
                    "presenter": true,
                    "device": info.name,
                    "unified_memory": info.unified_memory,
                    "low_power": info.low_power,
                    "removable": info.removable,
                    "headless": info.headless,
                    "max_buffer_length": info.max_buffer_length,
                    "recommended_max_working_set_size": info.recommended_max_working_set_size,
                })
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            println!(
                "{}",
                serde_json::json!({
                    "available": false,
                    "backend": "metal",
                    "error": error.to_string(),
                })
            );
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn gpu_info() -> ExitCode {
    println!(
        "{}",
        serde_json::json!({
            "available": false,
            "backend": "metal",
            "error": "Metal is only available on macOS",
        })
    );
    ExitCode::FAILURE
}

/// Render ARCANE's own bring-up triangle through a real Metal render pass into an offscreen
/// texture and read the pixels back. This is one counted frame and no presenter: no window, no
/// drawable, no title content and no FPS claim.
#[cfg(target_os = "macos")]
fn gpu_triangle() -> ExitCode {
    use arcane_platform::gpu::Rgba8;
    match arcane_platform::gpu::MetalBackend::initialize() {
        Ok(backend) => {
            let device = backend.info().name.clone();
            match backend.render_triangle(
                64,
                64,
                Rgba8::BLACK,
                [[-0.5, -0.5], [0.5, -0.5], [0.0, 0.5]],
                Rgba8::RED,
            ) {
                Ok(frame) => {
                    let width = frame.width;
                    let height = frame.height;
                    let draws = frame.draws;
                    let status = frame.status.label();
                    let center = frame.pixel(32, 32).unwrap_or_default();
                    let triangle_pixels = frame.pixels_other_than(Rgba8::BLACK);
                    println!(
                        "{}",
                        serde_json::json!({
                            "available": true,
                            "backend": "metal",
                            "device": device,
                            "width": width,
                            "height": height,
                            "frames": 1,
                            "draws": draws,
                            "status": status,
                            "triangle_pixels": triangle_pixels,
                            "center": center,
                        })
                    );
                    // The 64x64 full-height NDC triangle covers exactly 1/8 of the target.
                    if triangle_pixels != 512 || center != [255, 0, 0, 255] {
                        eprintln!("the Metal render pass completed but the triangle is missing");
                        return ExitCode::FAILURE;
                    }
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    println!(
                        "{}",
                        serde_json::json!({
                            "available": true,
                            "backend": "metal",
                            "device": device,
                            "frames": 0,
                            "error": error.to_string(),
                        })
                    );
                    ExitCode::FAILURE
                }
            }
        }
        Err(error) => {
            println!(
                "{}",
                serde_json::json!({
                    "available": false,
                    "backend": "metal",
                    "frames": 0,
                    "error": error.to_string(),
                })
            );
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn gpu_triangle() -> ExitCode {
    println!(
        "{}",
        serde_json::json!({
            "available": false,
            "backend": "metal",
            "frames": 0,
            "error": "Metal is only available on macOS",
        })
    );
    ExitCode::FAILURE
}

/// Run two translated D3D12.X-shaped display lists through the real Metal display-list ring.
/// This is an offscreen two-target probe: no window, drawable, title content or FPS claim.
#[cfg(target_os = "macos")]
fn gpu_commands() -> ExitCode {
    use arcane_platform::gpu::Vec2;
    use arcane_xbox::graphics::{lower_metal, CommandList};
    let backend = match MetalBackend::initialize() {
        Ok(backend) => backend,
        Err(error) => {
            println!(
                "{}",
                serde_json::json!({
                    "available": false,
                    "backend": "metal",
                    "frames": 0,
                    "error": error.to_string(),
                })
            );
            return ExitCode::FAILURE;
        }
    };
    let device = backend.info().name.clone();
    let backend = Arc::new(backend);
    let outcome = (|| -> Result<_, arcane_platform::gpu::GpuError> {
        let mut renderer = MetalFrameRenderer::new_swapchain(backend, 32, 32, 2)?;
        let first_list = CommandList::new()
            .clear(Rgba8::BLACK)
            .draw(
                [
                    Vec2 { x: 2.0, y: 2.0 },
                    Vec2 { x: 28.0, y: 2.0 },
                    Vec2 { x: 2.0, y: 28.0 },
                ],
                Rgba8::RED,
            )
            .draw(
                [
                    Vec2 { x: 8.0, y: 8.0 },
                    Vec2 { x: 28.0, y: 8.0 },
                    Vec2 { x: 8.0, y: 28.0 },
                ],
                Rgba8::rgb(0, 0, 255),
            );
        let first = lower_metal(&mut renderer, &first_list)?;
        let second_list = CommandList::new().draw(
            [
                Vec2 { x: 12.0, y: 12.0 },
                Vec2 { x: 20.0, y: 12.0 },
                Vec2 { x: 12.0, y: 20.0 },
            ],
            Rgba8::rgb(0, 128, 0),
        );
        let second = lower_metal(&mut renderer, &second_list)?;
        Ok((
            first,
            second,
            first_list.len() + second_list.len(),
            renderer.stats(),
        ))
    })();
    match outcome {
        Ok((first, second, commands, stats)) => {
            let red = first.pixel(5, 5).unwrap_or_default();
            let blue = first.pixel(10, 10).unwrap_or_default();
            let outside = first.pixel(30, 30).unwrap_or_default();
            let green = second.pixel(14, 14).unwrap_or_default();
            let fresh_background = second.pixel(2, 2).unwrap_or_default();
            println!(
                "{}",
                serde_json::json!({
                    "available": true,
                    "backend": "metal",
                    "device": device,
                    "width": 32,
                    "height": 32,
                    "frames": 2,
                    "draws": first.draws + second.draws,
                    "commands": commands,
                    "ring_targets": stats.target_allocations,
                    "target_allocations": stats.target_allocations,
                    "buffer_allocations": stats.buffer_allocations,
                    "status": first.status.label(),
                    "samples": {
                        "red": red,
                        "blue_overlap": blue,
                        "outside": outside,
                        "green": green,
                        "fresh_background": fresh_background,
                    },
                })
            );
            let ok = red == [255, 0, 0, 255]
                && blue == [0, 0, 255, 255]
                && outside == [0, 0, 0, 255]
                && green == [0, 128, 0, 255]
                && fresh_background == [0, 0, 0, 255]
                && stats.target_allocations == 2;
            if !ok {
                eprintln!(
                    "the Metal display-list probe completed with unexpected pixels or targets"
                );
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            println!(
                "{}",
                serde_json::json!({
                    "available": true,
                    "backend": "metal",
                    "device": device,
                    "frames": 0,
                    "error": error.to_string(),
                })
            );
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn gpu_commands() -> ExitCode {
    println!(
        "{}",
        serde_json::json!({
            "available": false,
            "backend": "metal",
            "frames": 0,
            "error": "Metal is only available on macOS",
        })
    );
    ExitCode::FAILURE
}

#[cfg(target_os = "macos")]
#[derive(Clone, Debug, PartialEq, Eq)]
struct GpuPresentOptions {
    frames: u64,
    width: u32,
    height: u32,
    vsync: bool,
    title: String,
}

#[cfg(target_os = "macos")]
impl Default for GpuPresentOptions {
    fn default() -> Self {
        Self {
            frames: 0,
            width: 640,
            height: 360,
            vsync: true,
            title: "ARCANE - Metal Frame Presenter (synthetic test frames)".to_owned(),
        }
    }
}

#[cfg(target_os = "macos")]
fn parse_gpu_present_options(arguments: &[String]) -> Result<GpuPresentOptions, String> {
    let mut options = GpuPresentOptions::default();
    let mut index = 0;
    while index < arguments.len() {
        match arguments[index].as_str() {
            "--frames" => {
                index += 1;
                let Some(raw) = arguments.get(index) else {
                    return Err("--frames needs an integer in 0..=1000000".to_owned());
                };
                match raw.parse::<u64>() {
                    Ok(value) if value <= 1_000_000 => options.frames = value,
                    _ => return Err("--frames needs an integer in 0..=1000000".to_owned()),
                }
            }
            "--width" => {
                index += 1;
                let Some(raw) = arguments.get(index) else {
                    return Err("--width needs an integer in 1..=4096".to_owned());
                };
                match raw.parse::<u32>() {
                    Ok(value) if (1..=4096).contains(&value) => options.width = value,
                    _ => return Err("--width needs an integer in 1..=4096".to_owned()),
                }
            }
            "--height" => {
                index += 1;
                let Some(raw) = arguments.get(index) else {
                    return Err("--height needs an integer in 1..=4096".to_owned());
                };
                match raw.parse::<u32>() {
                    Ok(value) if (1..=4096).contains(&value) => options.height = value,
                    _ => return Err("--height needs an integer in 1..=4096".to_owned()),
                }
            }
            "--no-vsync" => options.vsync = false,
            "--title" => {
                index += 1;
                let Some(raw) = arguments.get(index) else {
                    return Err("--title needs text".to_owned());
                };
                if raw.is_empty() {
                    return Err("--title needs text".to_owned());
                }
                options.title = raw.clone();
            }
            other => return Err(format!("gpu-present does not take {other}")),
        }
        index += 1;
    }
    Ok(options)
}

/// Open a real AppKit window with a `CAMetalLayer` and present ARCANE's synthetic animated test
/// pattern through Metal. These are real presented test frames, not guest/game frames; the JSON
/// labels them synthetic and reports CPU timings plus GPU execution time when timestamps exist.
#[cfg(target_os = "macos")]
fn gpu_present(arguments: &[String]) -> ExitCode {
    let options = match parse_gpu_present_options(arguments) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("ARCANE: {message}");
            return ExitCode::from(2);
        }
    };
    let backend = match arcane_platform::gpu::MetalBackend::initialize() {
        Ok(backend) => Arc::new(backend),
        Err(error) => {
            println!(
                "{}",
                serde_json::json!({
                    "available": false,
                    "backend": "metal",
                    "mode": "synthetic-test-frames",
                    "game_frames": false,
                    "frames": 0,
                    "error": error.to_string(),
                })
            );
            return ExitCode::FAILURE;
        }
    };
    let device = backend.info().name.clone();
    match run_gpu_present(&backend, &options) {
        Ok(report) => {
            println!("{report}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            println!(
                "{}",
                serde_json::json!({
                    "available": true,
                    "backend": "metal",
                    "device": device,
                    "mode": "synthetic-test-frames",
                    "game_frames": false,
                    "width": options.width,
                    "height": options.height,
                    "error": error,
                })
            );
            ExitCode::FAILURE
        }
    }
}

#[cfg(target_os = "macos")]
fn run_gpu_present(
    backend: &Arc<arcane_platform::gpu::MetalBackend>,
    options: &GpuPresentOptions,
) -> Result<serde_json::Value, String> {
    use arcane_platform::gpu::{
        fill_synthetic_frame, rgba8_byte_len, MetalPresenter, MetalPresenterConfig,
    };

    let started = Instant::now();
    let config = MetalPresenterConfig {
        width: options.width,
        height: options.height,
        title: options.title.clone(),
        vsync: options.vsync,
        activate_application: true,
    };
    let mut presenter =
        MetalPresenter::new(Arc::clone(backend), &config).map_err(|error| error.to_string())?;
    let mut pixels = vec![
        0_u8;
        rgba8_byte_len(options.width, options.height)
            .map_err(|error| error.to_string())?
    ];
    let max_attempts = if options.frames == 0 {
        u64::MAX
    } else {
        options.frames.saturating_mul(20).max(60)
    };
    let mut attempts = 0_u64;
    let mut frame_index = 0_u64;
    let mut window_closed = false;
    let mut next_frame = Instant::now();
    let interval = std::time::Duration::from_micros(16_667);

    while options.frames == 0 || presenter.stats().presented < options.frames {
        if !presenter.pump_events() {
            window_closed = true;
            break;
        }
        if attempts >= max_attempts {
            break;
        }
        fill_synthetic_frame(&mut pixels, options.width, options.height, frame_index)
            .map_err(|error| error.to_string())?;
        frame_index = frame_index.wrapping_add(1);
        let outcome = presenter
            .present(&pixels)
            .map_err(|error| error.to_string())?;
        attempts = attempts.saturating_add(1);
        if !outcome.presented {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        next_frame += interval;
        let now = Instant::now();
        if next_frame > now {
            std::thread::sleep(next_frame - now);
        } else if now.duration_since(next_frame) > interval * 4 {
            next_frame = now;
        }
    }

    presenter.wait_all().map_err(|error| error.to_string())?;
    let stats = presenter.stats();
    let presented_enough = options.frames == 0 || stats.presented >= options.frames;
    let stopped_early = options.frames > 0 && !presented_enough && !window_closed;
    let total_ns = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
    let report = serde_json::json!({
        "available": true,
        "backend": "metal",
        "mode": "synthetic-test-frames",
        "game_frames": false,
        "synthetic_frames": true,
        "device": backend.info().name,
        "width": options.width,
        "height": options.height,
        "window_width": stats.window_width,
        "window_height": stats.window_height,
        "drawable_width": stats.drawable_width,
        "drawable_height": stats.drawable_height,
        "vsync": options.vsync,
        "target_frames": if options.frames == 0 {
            serde_json::Value::Null
        } else {
            serde_json::json!(options.frames)
        },
        "attempts": attempts,
        "submitted": stats.submitted,
        "presented": stats.presented,
        "dropped": stats.dropped,
        "drawable_misses": stats.drawable_misses,
        "resizes": stats.resizes,
        "waits": stats.waits,
        "texture_allocations": stats.texture_allocations,
        "pipeline_compiles": stats.pipeline_compiles,
        "render_pass_allocations": stats.render_pass_allocations,
        "frames_in_flight": presenter.frames_in_flight(),
        "upload_ns": stats.upload_ns,
        "encode_ns": stats.encode_ns,
        "wait_ns": stats.wait_ns,
        "gpu_time_ns": stats.gpu_time_ns,
        "gpu_timed_frames": stats.gpu_timed_frames,
        "gpu_execution_time_ns_mean": (stats.gpu_timed_frames > 0).then(|| {
            stats.gpu_time_ns as f64 / stats.gpu_timed_frames as f64
        }),
        "gpu_timestamps_available": stats.gpu_timed_frames > 0,
        "total_ns": total_ns,
        "window_closed": window_closed,
        "stopped_early": stopped_early,
    });
    if stopped_early {
        return Err(format!(
            "presented {} of {} requested frames",
            stats.presented, options.frames
        ));
    }
    Ok(report)
}

#[cfg(not(target_os = "macos"))]
fn gpu_present(_arguments: &[String]) -> ExitCode {
    println!(
        "{}",
        serde_json::json!({
            "available": false,
            "backend": "metal",
            "mode": "synthetic-test-frames",
            "game_frames": false,
            "frames": 0,
            "error": "Metal is only available on macOS",
        })
    );
    ExitCode::FAILURE
}

#[cfg(target_os = "macos")]
struct GpuBenchOptions {
    frames: usize,
    width: u32,
    height: u32,
    compare: bool,
}

#[cfg(target_os = "macos")]
struct GpuBenchTiming {
    p50_ns: u64,
    p95_ns: u64,
    p99_ns: u64,
    mean_ns: u64,
}

/// Time a reusable offscreen Metal frame loop and, unless disabled, the unchanged one-shot
/// `render_triangle` path. This is a diagnostic benchmark, not a game frame counter.
#[cfg(target_os = "macos")]
fn gpu_bench(arguments: &[String]) -> ExitCode {
    let mut options = GpuBenchOptions {
        frames: 100,
        width: 64,
        height: 64,
        compare: true,
    };
    let mut index = 0;
    while index < arguments.len() {
        match arguments[index].as_str() {
            "--frames" => {
                index += 1;
                let Some(raw) = arguments.get(index) else {
                    eprintln!("ARCANE: --frames needs an integer in 1..=10000");
                    return ExitCode::from(2);
                };
                match raw.parse::<usize>() {
                    Ok(value) if (1..=10_000).contains(&value) => options.frames = value,
                    _ => {
                        eprintln!("ARCANE: --frames needs an integer in 1..=10000");
                        return ExitCode::from(2);
                    }
                }
            }
            "--width" => {
                index += 1;
                let Some(raw) = arguments.get(index) else {
                    eprintln!("ARCANE: --width needs an integer in 1..=16384");
                    return ExitCode::from(2);
                };
                match raw.parse::<u32>() {
                    Ok(value) if (1..=16_384).contains(&value) => options.width = value,
                    _ => {
                        eprintln!("ARCANE: --width needs an integer in 1..=16384");
                        return ExitCode::from(2);
                    }
                }
            }
            "--height" => {
                index += 1;
                let Some(raw) = arguments.get(index) else {
                    eprintln!("ARCANE: --height needs an integer in 1..=16384");
                    return ExitCode::from(2);
                };
                match raw.parse::<u32>() {
                    Ok(value) if (1..=16_384).contains(&value) => options.height = value,
                    _ => {
                        eprintln!("ARCANE: --height needs an integer in 1..=16384");
                        return ExitCode::from(2);
                    }
                }
            }
            "--no-compare" => options.compare = false,
            other => {
                eprintln!("ARCANE: gpu-bench does not take {other}");
                return ExitCode::from(2);
            }
        }
        index += 1;
    }

    let backend = match arcane_platform::gpu::MetalBackend::initialize() {
        Ok(backend) => Arc::new(backend),
        Err(error) => {
            println!(
                "{}",
                serde_json::json!({
                    "available": false,
                    "backend": "metal",
                    "frames": 0,
                    "error": error.to_string(),
                })
            );
            return ExitCode::FAILURE;
        }
    };
    let device = backend.info().name.clone();
    match run_gpu_bench(&backend, &options) {
        Ok(report) => {
            println!("{report}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            println!(
                "{}",
                serde_json::json!({
                    "available": true,
                    "backend": "metal",
                    "device": device,
                    "frames": 0,
                    "error": error,
                })
            );
            ExitCode::FAILURE
        }
    }
}

#[cfg(target_os = "macos")]
fn run_gpu_bench(
    backend: &Arc<arcane_platform::gpu::MetalBackend>,
    options: &GpuBenchOptions,
) -> Result<serde_json::Value, String> {
    use arcane_platform::gpu::{MetalFrameRenderer, Rgba8};

    const WARMUP_FRAMES: usize = 3;
    const BACKGROUND: Rgba8 = Rgba8::BLACK;
    const COLOR: Rgba8 = Rgba8::RED;
    const VERTICES: [[f32; 2]; 3] = [[-0.5, -0.5], [0.5, -0.5], [0.0, 0.5]];

    let device = backend.info().name.clone();
    let mut renderer = MetalFrameRenderer::new(Arc::clone(backend), options.width, options.height)
        .map_err(|error| error.to_string())?;

    // Check correctness once against the unchanged one-shot path before any timed frame. This
    // one-shot frame is also the first one-shot warmup when comparison is enabled.
    let reference = backend
        .render_triangle(options.width, options.height, BACKGROUND, VERTICES, COLOR)
        .map_err(|error| error.to_string())?;
    let mut readback_buffer = Vec::new();
    let first = renderer
        .render_into(BACKGROUND, VERTICES, COLOR, &mut readback_buffer)
        .map_err(|error| error.to_string())?;
    if reference.width != first.width
        || reference.height != first.height
        || reference.pixels != readback_buffer
    {
        return Err(
            "the reusable Metal frame is not pixel-identical to the one-shot frame".to_owned(),
        );
    }
    let triangle_pixels = reference.pixels_other_than(BACKGROUND);
    if triangle_pixels == 0
        || reference.pixel(options.width / 2, options.height / 2) != Some([255, 0, 0, 255])
    {
        return Err("the Metal triangle is missing from the offscreen frame".to_owned());
    }
    if options.width == 64 && options.height == 64 && triangle_pixels != 512 {
        return Err(format!(
            "the 64x64 Metal triangle covers {triangle_pixels} pixels instead of 512"
        ));
    }

    for _ in 1..WARMUP_FRAMES {
        renderer
            .render_into(BACKGROUND, VERTICES, COLOR, &mut readback_buffer)
            .map_err(|error| error.to_string())?;
    }
    if options.compare {
        for _ in 1..WARMUP_FRAMES {
            backend
                .render_triangle(options.width, options.height, BACKGROUND, VERTICES, COLOR)
                .map_err(|error| error.to_string())?;
        }
    }

    let frames = options.frames as u64;
    let mut samples = Vec::with_capacity(options.frames);
    let mut one_shot_samples = Vec::with_capacity(options.frames);

    // Interleave the reusable and one-shot paths so each path sees both positions in the loop.
    // This reduces thermal, cache and order bias in the before/after comparison.
    let before = renderer.stats();
    for index in 0..options.frames {
        if index % 2 == 0 {
            time_reusable_frame(
                &mut renderer,
                BACKGROUND,
                VERTICES,
                COLOR,
                &mut readback_buffer,
                &mut samples,
            )?;
            if options.compare {
                time_one_shot_frame(
                    backend,
                    options.width,
                    options.height,
                    BACKGROUND,
                    VERTICES,
                    COLOR,
                    &mut one_shot_samples,
                )?;
            }
        } else {
            if options.compare {
                time_one_shot_frame(
                    backend,
                    options.width,
                    options.height,
                    BACKGROUND,
                    VERTICES,
                    COLOR,
                    &mut one_shot_samples,
                )?;
            }
            time_reusable_frame(
                &mut renderer,
                BACKGROUND,
                VERTICES,
                COLOR,
                &mut readback_buffer,
                &mut samples,
            )?;
        }
    }
    let after = renderer.stats();
    let timing = gpu_bench_timing(&mut samples);
    let submissions = after.submissions.saturating_sub(before.submissions);
    let waits = after.waits.saturating_sub(before.waits);
    let readbacks = after.readbacks.saturating_sub(before.readbacks);
    if submissions != frames || waits != frames || readbacks != frames {
        return Err(format!(
            "the reusable renderer recorded {submissions} submissions, {waits} waits and \
             {readbacks} readbacks for {frames} frames"
        ));
    }
    if after.target_allocations != 1
        || after.buffer_allocations != 2
        || after.queue_allocations != 1
        || after.render_pass_allocations != 1
    {
        return Err(format!(
            "the reusable renderer allocated {} target(s), {} buffer(s), {} queue(s) and {} render pass(es)",
            after.target_allocations,
            after.buffer_allocations,
            after.queue_allocations,
            after.render_pass_allocations
        ));
    }
    let readback_allocations = after
        .readback_allocations
        .saturating_sub(before.readback_allocations);
    let readback_reuses = after.readback_reuses.saturating_sub(before.readback_reuses);
    if readback_allocations != 0 || readback_reuses != frames {
        return Err(format!(
            "the reusable renderer allocated {readback_allocations} readback buffer(s) and reused {readback_reuses} times for {frames} frames"
        ));
    }
    let gpu_time_ns = after.gpu_time_ns.saturating_sub(before.gpu_time_ns);
    let gpu_timed_frames = after
        .gpu_timed_frames
        .saturating_sub(before.gpu_timed_frames);
    let gpu_mean_ns = (gpu_timed_frames > 0).then(|| gpu_time_ns as f64 / gpu_timed_frames as f64);

    let submit_ns = after.submit_ns.saturating_sub(before.submit_ns) / frames;
    let wait_ns = after.wait_ns.saturating_sub(before.wait_ns) / frames;
    let readback_ns = after.readback_ns.saturating_sub(before.readback_ns) / frames;

    // Compare the same submission/completion loop without the full RGBA8 readback. The target is
    // complete before the next submit, so this is safe; only the CPU pixel copy is omitted. The
    // one-shot baseline is measured in the same alternating loop for a fair comparison.
    let readback_free_before = renderer.stats();
    let mut readback_free_samples = Vec::with_capacity(options.frames);
    let mut readback_free_one_shot_samples = Vec::with_capacity(options.frames);
    for index in 0..options.frames {
        if index % 2 == 0 {
            time_readback_free_frame(
                &mut renderer,
                BACKGROUND,
                VERTICES,
                COLOR,
                &mut readback_free_samples,
            )?;
            if options.compare {
                time_one_shot_frame(
                    backend,
                    options.width,
                    options.height,
                    BACKGROUND,
                    VERTICES,
                    COLOR,
                    &mut readback_free_one_shot_samples,
                )?;
            }
        } else {
            if options.compare {
                time_one_shot_frame(
                    backend,
                    options.width,
                    options.height,
                    BACKGROUND,
                    VERTICES,
                    COLOR,
                    &mut readback_free_one_shot_samples,
                )?;
            }
            time_readback_free_frame(
                &mut renderer,
                BACKGROUND,
                VERTICES,
                COLOR,
                &mut readback_free_samples,
            )?;
        }
    }
    let readback_free_after = renderer.stats();
    let readback_free_timing = gpu_bench_timing(&mut readback_free_samples);
    let readback_free_submissions = readback_free_after
        .submissions
        .saturating_sub(readback_free_before.submissions);
    let readback_free_waits = readback_free_after
        .waits
        .saturating_sub(readback_free_before.waits);
    let readback_free_frames = readback_free_after
        .frames
        .saturating_sub(readback_free_before.frames);
    let readback_free_readbacks = readback_free_after
        .readbacks
        .saturating_sub(readback_free_before.readbacks);
    if readback_free_submissions != frames
        || readback_free_waits != frames
        || readback_free_frames != frames
    {
        return Err(format!(
            "the readback-free renderer recorded {readback_free_submissions} submissions, \
             {readback_free_waits} waits and {readback_free_frames} frames for {frames} frames"
        ));
    }
    if readback_free_readbacks != 0 {
        return Err(format!(
            "the readback-free renderer performed {readback_free_readbacks} readbacks"
        ));
    }
    if readback_free_after.target_allocations != 1
        || readback_free_after.buffer_allocations != 2
        || readback_free_after.queue_allocations != 1
    {
        return Err(format!(
            "the readback-free renderer allocated {} target(s), {} buffer(s) and {} queue(s)",
            readback_free_after.target_allocations,
            readback_free_after.buffer_allocations,
            readback_free_after.queue_allocations
        ));
    }
    let readback_free_submit_ns = readback_free_after
        .submit_ns
        .saturating_sub(readback_free_before.submit_ns)
        / frames;
    let readback_free_wait_ns = readback_free_after
        .wait_ns
        .saturating_sub(readback_free_before.wait_ns)
        / frames;
    let readback_free_gpu_time_ns = readback_free_after
        .gpu_time_ns
        .saturating_sub(readback_free_before.gpu_time_ns);
    let readback_free_gpu_timed_frames = readback_free_after
        .gpu_timed_frames
        .saturating_sub(readback_free_before.gpu_timed_frames);
    let readback_free_gpu_mean_ns = (readback_free_gpu_timed_frames > 0)
        .then(|| readback_free_gpu_time_ns as f64 / readback_free_gpu_timed_frames as f64);

    let one_shot = if options.compare {
        let one_shot = gpu_bench_timing(&mut one_shot_samples);
        Some(serde_json::json!({
            "p50_ns": one_shot.p50_ns,
            "p95_ns": one_shot.p95_ns,
            "p99_ns": one_shot.p99_ns,
            "mean_ns": one_shot.mean_ns,
        }))
    } else {
        None
    };
    let readback_free_one_shot = if options.compare {
        let one_shot = gpu_bench_timing(&mut readback_free_one_shot_samples);
        Some(serde_json::json!({
            "p50_ns": one_shot.p50_ns,
            "p95_ns": one_shot.p95_ns,
            "p99_ns": one_shot.p99_ns,
            "mean_ns": one_shot.mean_ns,
        }))
    } else {
        None
    };

    Ok(serde_json::json!({
        "available": true,
        "backend": "metal",
        "device": device,
        "width": options.width,
        "height": options.height,
        "frames": options.frames,
        "warmup_frames": WARMUP_FRAMES,
        "compare_one_shot": options.compare,
        "triangle_pixels": triangle_pixels,
        "reusable": {
            "p50_ns": timing.p50_ns,
            "p95_ns": timing.p95_ns,
            "p99_ns": timing.p99_ns,
            "mean_ns": timing.mean_ns,
            "submit_ns_mean": submit_ns,
            "wait_ns_mean": wait_ns,
            "readback_ns_mean": readback_ns,
            "gpu_time_ns": gpu_time_ns,
            "gpu_timed_frames": gpu_timed_frames,
            "gpu_execution_time_ns_mean": gpu_mean_ns,
            "gpu_timestamps_available": gpu_timed_frames > 0,
            "target_allocations": after.target_allocations,
            "buffer_allocations": after.buffer_allocations,
            "queue_allocations": after.queue_allocations,
            "render_pass_allocations": after.render_pass_allocations,
            "readback_allocations": readback_allocations,
            "readback_reuses": readback_reuses,
            "submissions": submissions,
            "waits": waits,
            "readbacks": readbacks,
        },
        "readback_free": {
            "p50_ns": readback_free_timing.p50_ns,
            "p95_ns": readback_free_timing.p95_ns,
            "p99_ns": readback_free_timing.p99_ns,
            "mean_ns": readback_free_timing.mean_ns,
            "submit_ns_mean": readback_free_submit_ns,
            "wait_ns_mean": readback_free_wait_ns,
            "target_allocations": readback_free_after.target_allocations,
            "buffer_allocations": readback_free_after.buffer_allocations,
            "queue_allocations": readback_free_after.queue_allocations,
            "render_pass_allocations": readback_free_after.render_pass_allocations,
            "gpu_time_ns": readback_free_gpu_time_ns,
            "gpu_timed_frames": readback_free_gpu_timed_frames,
            "gpu_execution_time_ns_mean": readback_free_gpu_mean_ns,
            "gpu_timestamps_available": readback_free_gpu_timed_frames > 0,
            "submissions": readback_free_submissions,
            "waits": readback_free_waits,
            "readbacks": readback_free_readbacks,
            "one_shot": readback_free_one_shot,
        },
        "one_shot": one_shot,
        "note": "Offscreen Metal probe over a reusable triangle pass; the readback-free path does not copy pixels and is only valid when the caller does not need CPU pixels; GPU execution time is from completed command-buffer timestamps when reported; not a presented game frame, game FPS, 1% low, GPU utilisation or compatibility result.",
    }))
}

#[cfg(target_os = "macos")]
fn time_reusable_frame(
    renderer: &mut MetalFrameRenderer,
    background: Rgba8,
    vertices: [[f32; 2]; 3],
    color: Rgba8,
    readback: &mut Vec<u8>,
    samples: &mut Vec<u64>,
) -> Result<(), String> {
    let started = Instant::now();
    let frame = renderer
        .render_into(background, vertices, color, readback)
        .map_err(|error| error.to_string())?;
    samples.push(elapsed_ns(started));
    if !frame.status.is_completed() {
        return Err(format!(
            "reusable Metal frame finished as {}",
            frame.status.label()
        ));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn time_readback_free_frame(
    renderer: &mut MetalFrameRenderer,
    background: Rgba8,
    vertices: [[f32; 2]; 3],
    color: Rgba8,
    samples: &mut Vec<u64>,
) -> Result<(), String> {
    let started = Instant::now();
    let status = renderer
        .render_without_readback(background, vertices, color)
        .map_err(|error| error.to_string())?;
    samples.push(elapsed_ns(started));
    if !status.is_completed() {
        return Err(format!(
            "readback-free Metal frame finished as {}",
            status.label()
        ));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn time_one_shot_frame(
    backend: &MetalBackend,
    width: u32,
    height: u32,
    background: Rgba8,
    vertices: [[f32; 2]; 3],
    color: Rgba8,
    samples: &mut Vec<u64>,
) -> Result<(), String> {
    let started = Instant::now();
    let frame = backend
        .render_triangle(width, height, background, vertices, color)
        .map_err(|error| error.to_string())?;
    samples.push(elapsed_ns(started));
    if !frame.status.is_completed() {
        return Err(format!(
            "one-shot Metal frame finished as {}",
            frame.status.label()
        ));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn gpu_bench_timing(samples: &mut [u64]) -> GpuBenchTiming {
    samples.sort_unstable();
    let len = samples.len();
    let p50_ns = samples[(len - 1) * 50 / 100];
    let p95_ns = samples[(len - 1) * 95 / 100];
    let p99_ns = samples[(len - 1) * 99 / 100];
    let total: u128 = samples.iter().map(|value| u128::from(*value)).sum();
    let mean_ns = u64::try_from(total / len as u128).unwrap_or(u64::MAX);
    GpuBenchTiming {
        p50_ns,
        p95_ns,
        p99_ns,
        mean_ns,
    }
}

#[cfg(target_os = "macos")]
fn elapsed_ns(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

#[cfg(not(target_os = "macos"))]
fn gpu_bench(_arguments: &[String]) -> ExitCode {
    println!(
        "{}",
        serde_json::json!({
            "available": false,
            "backend": "metal",
            "frames": 0,
            "error": "Metal is only available on macOS",
        })
    );
    ExitCode::FAILURE
}

#[cfg(target_os = "macos")]
struct GpuShaderBenchOptions {
    iterations: usize,
    cache_dir: Option<PathBuf>,
}

#[cfg(target_os = "macos")]
const SHADER_BENCH_ENTRY: &str = "arcane_copy";

#[cfg(target_os = "macos")]
const SHADER_BENCH_SOURCE: &str = r#"
#include <metal_stdlib>
using namespace metal;

kernel void arcane_copy(texture2d<float, access::read> src [[texture(0)]],
                        texture2d<float, access::write> dst [[texture(1)]],
                        uint2 gid [[thread_position_in_grid]]) {
    dst.write(src.read(gid), gid);
}
"#;

#[cfg(target_os = "macos")]
fn gpu_shader_bench(arguments: &[String]) -> ExitCode {
    let mut options = GpuShaderBenchOptions {
        iterations: 20,
        cache_dir: None,
    };
    let mut index = 0;
    while index < arguments.len() {
        match arguments[index].as_str() {
            "--iterations" => {
                index += 1;
                let Some(raw) = arguments.get(index) else {
                    eprintln!("ARCANE: --iterations needs an integer in 1..=100");
                    return ExitCode::from(2);
                };
                match raw.parse::<usize>() {
                    Ok(value) if (1..=100).contains(&value) => options.iterations = value,
                    _ => {
                        eprintln!("ARCANE: --iterations needs an integer in 1..=100");
                        return ExitCode::from(2);
                    }
                }
            }
            "--cache-dir" => {
                index += 1;
                let Some(path) = arguments.get(index) else {
                    eprintln!("ARCANE: --cache-dir needs a directory path");
                    return ExitCode::from(2);
                };
                options.cache_dir = Some(PathBuf::from(path));
            }
            other => {
                eprintln!("ARCANE: gpu-shader-bench does not take {other}");
                return ExitCode::from(2);
            }
        }
        index += 1;
    }

    let temporary = options.cache_dir.is_none();
    let cache_dir = options.cache_dir.clone().unwrap_or_else(|| {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default();
        std::env::temp_dir().join(format!(
            "elvora-shader-bench-{}-{stamp}",
            std::process::id()
        ))
    });

    let result = run_gpu_shader_bench(options.iterations, cache_dir.clone());
    if temporary {
        let _ = std::fs::remove_dir_all(&cache_dir);
    }
    match result {
        Ok(report) => {
            println!("{report}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            println!(
                "{}",
                serde_json::json!({
                    "available": false,
                    "backend": "metal",
                    "error": error,
                })
            );
            ExitCode::FAILURE
        }
    }
}

#[cfg(target_os = "macos")]
fn shader_cache_stats_json(stats: ShaderCacheStats) -> serde_json::Value {
    serde_json::json!({
        "lookups": stats.lookups,
        "archive_hits": stats.archive_hits,
        "archive_misses": stats.archive_misses,
        "stores": stats.stores,
        "evictions": stats.evictions,
        "invalid_files": stats.invalid_files,
        "store_errors": stats.store_errors,
        "entries": stats.entries,
        "disk_bytes": stats.disk_bytes,
    })
}

#[cfg(target_os = "macos")]
fn run_gpu_shader_bench(
    iterations: usize,
    cache_dir: PathBuf,
) -> Result<serde_json::Value, String> {
    use std::sync::Barrier;

    const COLD_SAMPLES: usize = 5;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let cache_config = ShaderCacheConfig::new(cache_dir, 64, 64 * 1024 * 1024);
    let backend = Arc::new(
        MetalBackend::initialize_with_shader_cache(cache_config)
            .map_err(|error| format!("Metal backend: {error}"))?,
    );
    let device = backend.info().name.clone();
    let device_identity = ShaderDeviceIdentity {
        registry_id: backend.device().registry_id(),
        name: device.clone(),
        unified_memory: backend.info().unified_memory,
        max_buffer_length: backend.info().max_buffer_length,
    };

    // Unique source comments make each cold request a real Metal compile instead of a driver-cache
    // hit. The final cold source becomes the hot source, so the hot phase starts from a known miss.
    let mut cold_samples = Vec::with_capacity(COLD_SAMPLES);
    let mut hot_source = String::new();
    for sample in 0..COLD_SAMPLES {
        let source = format!("{SHADER_BENCH_SOURCE}\n// cold {nonce}-{sample}\n");
        let started = Instant::now();
        backend
            .compile_compute_pipeline(&source, SHADER_BENCH_ENTRY)
            .map_err(|error| format!("cold compile: {error}"))?;
        cold_samples.push(elapsed_ns(started));
        if sample + 1 == COLD_SAMPLES {
            hot_source = source;
        }
    }
    let cold_timing = gpu_bench_timing(&mut cold_samples);
    let cold_ns = cold_timing.p50_ns;

    let hot_before = backend.shader_cache_stats();
    let mut hot_samples = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let started = Instant::now();
        backend
            .compile_compute_pipeline(&hot_source, SHADER_BENCH_ENTRY)
            .map_err(|error| format!("hot compile: {error}"))?;
        hot_samples.push(elapsed_ns(started));
    }
    let hot_after = backend.shader_cache_stats();
    let hot_timing = gpu_bench_timing(&mut hot_samples);
    let hot_compiles = hot_after
        .source_compiles
        .saturating_sub(hot_before.source_compiles);
    if hot_compiles != 0 {
        return Err(format!(
            "hot cache path compiled {hot_compiles} source shader(s)"
        ));
    }
    let hot_hits = hot_after.hot_hits.saturating_sub(hot_before.hot_hits);
    let hot_misses = hot_after.misses.saturating_sub(hot_before.misses);
    let hit_rate_percent = if hot_hits.saturating_add(hot_misses) == 0 {
        0
    } else {
        hot_hits.saturating_mul(100) / hot_hits.saturating_add(hot_misses)
    };

    let dedup_source = format!("{SHADER_BENCH_SOURCE}\n// dedup {nonce}\n");
    let dedup_before = backend.shader_cache_stats();
    let barrier = Arc::new(Barrier::new(8));
    let dedup_started = Instant::now();
    let mut handles = Vec::new();
    for _ in 0..8 {
        let backend = Arc::clone(&backend);
        let source = dedup_source.clone();
        let barrier = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            backend.compile_compute_pipeline(&source, SHADER_BENCH_ENTRY)
        }));
    }
    let mut pipelines: Vec<Arc<MetalComputePipeline>> = Vec::new();
    for handle in handles {
        pipelines.push(
            handle
                .join()
                .map_err(|_| "dedup compile thread panicked".to_owned())?
                .map_err(|error| error.to_string())?,
        );
    }
    let dedup_total_ns = elapsed_ns(dedup_started);
    let dedup_after = backend.shader_cache_stats();
    let dedup_compiles = dedup_after
        .source_compiles
        .saturating_sub(dedup_before.source_compiles);
    if dedup_compiles != 1 {
        return Err(format!(
            "eight duplicate requests caused {dedup_compiles} source compilations"
        ));
    }
    let all_same_pipeline = pipelines
        .iter()
        .all(|pipeline| Arc::ptr_eq(pipeline, &pipelines[0]));
    if !all_same_pipeline {
        return Err("duplicate requests did not share one pipeline".to_owned());
    }

    let async_source = format!("{SHADER_BENCH_SOURCE}\n// async {nonce}\n");
    let async_started = Instant::now();
    let handle = backend
        .compile_compute_pipeline_async(async_source, SHADER_BENCH_ENTRY.to_owned())
        .map_err(|error| format!("async compile request: {error}"))?;
    let async_return_ns = elapsed_ns(async_started);
    let wait_started = Instant::now();
    let async_pipeline = handle
        .wait()
        .map_err(|error| format!("async compile wait: {error}"))?;
    let async_wait_ns = elapsed_ns(wait_started);
    if async_pipeline.entry() != SHADER_BENCH_ENTRY {
        return Err(format!(
            "async pipeline entry is {}, expected {SHADER_BENCH_ENTRY}",
            async_pipeline.entry()
        ));
    }

    let mut artifact_cache = serde_json::Value::Null;
    if let Some(cache) = backend.persistent_shader_cache() {
        let identity = ShaderIdentity::new(
            b"elvora shader cache probe",
            "artifact",
            ShaderStage::Compute,
            device_identity,
            "metal:msl3.1:shader-cache-probe:v2",
        )
        .map_err(|error| format!("artifact identity: {error}"))?;
        let artifact = b"validated shader cache artifact probe";
        let hit_before_store = cache.lookup(&identity).is_some();
        let store_ns = if hit_before_store {
            0
        } else {
            let store_started = Instant::now();
            cache
                .store(&identity, artifact)
                .map_err(|error| format!("artifact store: {error}"))?;
            elapsed_ns(store_started)
        };
        let lookup_started = Instant::now();
        let path = cache
            .lookup(&identity)
            .ok_or_else(|| "artifact cache lookup missed after a successful store".to_owned())?;
        let lookup_ns = elapsed_ns(lookup_started);
        let read = std::fs::read(&path).map_err(|error| format!("artifact read: {error}"))?;
        if read != artifact {
            return Err("artifact cache returned different bytes".to_owned());
        }
        artifact_cache = serde_json::json!({
            "hit_before_store": hit_before_store,
            "stored": !hit_before_store,
            "store_ns": store_ns,
            "lookup_ns": lookup_ns,
            "artifact_bytes": read.len(),
            "stats": shader_cache_stats_json(cache.stats()),
        });
    }

    let stats = backend.shader_cache_stats();
    Ok(serde_json::json!({
        "available": true,
        "backend": "metal",
        "device": device,
        "iterations": iterations,
        "shader": "synthetic_compute_copy",
        "cold": {
            "samples": COLD_SAMPLES,
            "p50_ns": cold_timing.p50_ns,
            "p95_ns": cold_timing.p95_ns,
            "p99_ns": cold_timing.p99_ns,
            "mean_ns": cold_timing.mean_ns,
        },
        "cold_ns": cold_ns,
        "cold_note": "Median of five unique synthetic MSL sources compiled in one fresh backend. Unique comments bypass Metal's driver cache; this is still not game FPS or a before/after gameplay claim.",
        "hot": {
            "p50_ns": hot_timing.p50_ns,
            "p95_ns": hot_timing.p95_ns,
            "mean_ns": hot_timing.mean_ns,
            "hit_rate_percent": hit_rate_percent,
            "hot_hits": hot_hits,
            "misses": hot_misses,
            "source_compiles": hot_compiles,
        },
        "dedup": {
            "requests": 8,
            "total_ns": dedup_total_ns,
            "source_compiles": dedup_compiles,
            "all_same_pipeline": all_same_pipeline,
        },
        "async": {
            "return_ns": async_return_ns,
            "wait_ns": async_wait_ns,
            "entry": async_pipeline.entry(),
        },
        "compile_stats": {
            "hot_hits": stats.hot_hits,
            "misses": stats.misses,
            "source_compiles": stats.source_compiles,
            "source_compile_ns": stats.source_compile_ns,
            "pipeline_creates": stats.pipeline_creates,
            "pipeline_create_ns": stats.pipeline_create_ns,
            "hot_pipeline_entries": stats.hot_pipeline_entries,
            "hot_pipeline_bytes": stats.hot_pipeline_bytes,
            "hot_cache_evictions": stats.hot_cache_evictions,
            "archive_hits": stats.archive_hits,
            "archive_misses": stats.archive_misses,
            "archive_stores": stats.archive_stores,
            "archive_store_failures": stats.archive_store_failures,
            "archive_load_failures": stats.archive_load_failures,
            "compile_failures": stats.compile_failures,
            "async_jobs": stats.async_jobs,
            "persistent": shader_cache_stats_json(stats.persistent),
        },
        "artifact_cache": artifact_cache,
        "cache_error": backend.shader_cache_error(),
        "note": "Synthetic Metal compute-shader compile and cache probe. The Metal binary-archive writer is disabled because it crashes this host; artifact cache figures are the validated source-cache layer, not compiled-pipeline hits. Not game FPS, frame time, stutter or compatibility evidence.",
    }))
}

#[cfg(not(target_os = "macos"))]
fn gpu_shader_bench(_arguments: &[String]) -> ExitCode {
    println!(
        "{}",
        serde_json::json!({
            "available": false,
            "backend": "metal",
            "error": "Metal is only available on macOS",
        })
    );
    ExitCode::FAILURE
}

fn hello() -> ExitCode {
    match encode_line(&Hello::new(engine_info())) {
        Ok(line) => {
            print!("{line}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("ARCANE: {error}");
            ExitCode::FAILURE
        }
    }
}

fn xbox(path: &Path) -> ExitCode {
    match arcane_xbox::inspect(path) {
        Ok(inspection) => {
            print!("{}", inspection.render());
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!(
                "ARCANE: {}: {error}",
                arcane_xbox::clean(&path.display().to_string())
            );
            ExitCode::FAILURE
        }
    }
}

/// Maps the title image for real and, on request, executes guest instructions from its entry.
///
/// The mapping is a host operation and is reported exactly as applied. Execution stops at the
/// first instruction the interpreter does not implement; nothing is guessed.
fn xbox_map(path: &Path, options: &[String]) -> ExitCode {
    let mut limit = 0_u64;
    let mut map_options = arcane_xbox::mapper::MapOptions::default();
    let mut index = 0;
    while index < options.len() {
        match options[index].as_str() {
            "--execute" => {
                index += 1;
                let Some(value) = options.get(index).and_then(|value| value.parse().ok()) else {
                    eprintln!("ARCANE: --execute needs a positive instruction count");
                    return ExitCode::from(2);
                };
                limit = value;
            }
            "--allow-shared-wx" => map_options.allow_shared_wx = true,
            other => {
                eprintln!("ARCANE: unknown option {other}");
                return ExitCode::from(2);
            }
        }
        index += 1;
    }

    let image_path = match locate_title_image(path) {
        Ok(path) => path,
        Err(message) => {
            eprintln!("ARCANE: {message}");
            return ExitCode::FAILURE;
        }
    };
    println!(
        "image: {}",
        arcane_xbox::clean(&image_path.display().to_string())
    );
    let mut image = match arcane_xbox::map_image(&image_path, map_options) {
        Ok(image) => image,
        Err(error) => {
            eprintln!("ARCANE: {error}");
            return ExitCode::FAILURE;
        }
    };
    print!("{}", image.report());

    let mut gdk = arcane_xbox::gdk::Gdk::new(
        0,
        arcane_xbox::gdk::HEAP_GUEST_BASE,
        arcane_xbox::loader::DEFAULT_GDK_HEAP as usize,
    );
    let call = gdk.call(
        &mut image,
        "xgameruntime.dll",
        "XGameRuntimeInitialize",
        &[],
    );
    match call {
        Ok(call) => println!(
            "gdk: XGameRuntimeInitialize -> {} ({} unimplemented call(s))",
            call.status.label(),
            gdk.unsupported()
        ),
        Err(error) => println!("gdk: {error}"),
    }

    if limit == 0 {
        println!("execute: not requested (pass --execute <n> to run the interpreter)");
        return ExitCode::SUCCESS;
    }
    let entry = image.entry();
    if !image.entry_executable() {
        println!("execute: entry 0x{entry:x} is not in an executable guest region");
        return ExitCode::FAILURE;
    }
    let mut interpreter = Interpreter::new().with_instruction_limit(limit);
    match interpreter.execute(&mut image, entry) {
        Ok(run) => {
            println!(
                "execute: entry=0x{:x} rip=0x{:x} rax=0x{:x} instructions={}",
                entry,
                run.state.rip,
                run.state.rax(),
                run.instructions
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            println!(
                "execute: stopped at entry=0x{entry:x}: {error} (instructions={})",
                interpreter.last_instructions()
            );
            ExitCode::SUCCESS
        }
    }
}

fn parse_dump_spec(spec: &str) -> Result<(u64, usize), String> {
    let (address, length) = spec
        .split_once(':')
        .ok_or_else(|| format!("--dump expects ADDRESS:LENGTH, not {spec}"))?;
    let address = u64::from_str_radix(address.trim_start_matches("0x"), 16)
        .map_err(|_| format!("--dump address {address} is not hexadecimal"))?;
    let length = match length.strip_prefix("0x") {
        Some(hex) => usize::from_str_radix(hex, 16),
        None => length.parse(),
    }
    .map_err(|_| format!("--dump length {length} is not a number"))?;
    if length == 0 || length > 0x10000 {
        return Err("--dump length must be between 1 and 65536 bytes".to_owned());
    }
    Ok((address, length))
}

/// Prints a bounded guest range after a run. The dump is read-only and exists so a diagnostic
/// stop can be inspected without changing the guest or adding title-specific probes.
fn render_guest_dump(
    loaded: &arcane_xbox::loader::LoadedXbox,
    address: u64,
    length: usize,
) -> String {
    let mut out = format!(
        "dump: 0x{address:x} {length} byte(s) in {}\n",
        loaded.describe_guest_address(address)
    );
    let mut offset = 0_usize;
    while offset < length {
        let line = (length - offset).min(16);
        let at = address.wrapping_add(offset as u64);
        match loaded.read_guest(at, line) {
            Some(bytes) => {
                let hex = bytes
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                out.push_str(&format!("  0x{at:x}: {hex}\n"));
                offset += line;
            }
            None => {
                out.push_str(&format!("  0x{at:x}: unreadable; stopped\n"));
                break;
            }
        }
    }
    out
}

fn print_gdk_heap(dispatch: &arcane_xbox::dispatch::XboxDispatch) {
    if let Ok(gdk) = dispatch.gdk().lock() {
        let stats = gdk.heap_stats();
        println!(
            "gdk heap: used={} free={} largest_free={} fragments={} peak={} requests={} failures={}",
            stats.used,
            stats.free,
            stats.largest_free,
            stats.free_fragments,
            stats.peak_used,
            stats.allocation_requests,
            stats.allocation_failures
        );
    }
}

fn guest_heap_peak(dispatch: &arcane_xbox::dispatch::XboxDispatch) -> u64 {
    dispatch
        .gdk()
        .lock()
        .map(|gdk| gdk.heap_stats().peak_used)
        .unwrap_or(0)
}

/// Loads the title through the unified guest space: sections, relocations, imports and TLS.
///
/// This is the loader path the runtime uses; `xbox-map` remains the mapping-only view.
fn xbox_load(path: &Path, options: &[String]) -> ExitCode {
    let mut limit = 0_u64;
    let mut dumps: Vec<(u64, usize)> = Vec::new();
    let mut trace_range: Option<(u64, u64)> = None;
    let mut load_options = arcane_xbox::loader::LoadOptions::default();
    let mut support_dlls = true;
    let mut index = 0;
    while index < options.len() {
        match options[index].as_str() {
            "--execute" => {
                index += 1;
                let Some(value) = options.get(index).and_then(|value| value.parse().ok()) else {
                    eprintln!("ARCANE: --execute needs a positive instruction count");
                    return ExitCode::from(2);
                };
                limit = value;
            }
            "--allow-unsupported-relocations" => load_options.allow_unsupported_relocations = true,
            "--probe-unresolved" => load_options.probe_unresolved = true,
            "--support-dir" => {
                index += 1;
                let Some(directory) = options.get(index) else {
                    eprintln!("ARCANE: --support-dir needs a directory");
                    return ExitCode::from(2);
                };
                load_options.support_search.push(PathBuf::from(directory));
            }
            "--no-support-dlls" => support_dlls = false,
            "--support-tls" => load_options.support_tls = true,
            "--trace-range" => {
                index += 1;
                let Some(spec) = options.get(index) else {
                    eprintln!("ARCANE: --trace-range needs START:END");
                    return ExitCode::from(2);
                };
                let Some((start_text, end_text)) = spec.split_once(':') else {
                    eprintln!("ARCANE: --trace-range needs START:END");
                    return ExitCode::from(2);
                };
                let parse =
                    |value: &str| u64::from_str_radix(value.trim_start_matches("0x"), 16).ok();
                let (Some(start), Some(end)) = (parse(start_text), parse(end_text)) else {
                    eprintln!("ARCANE: --trace-range bounds are hexadecimal");
                    return ExitCode::from(2);
                };
                if start >= end {
                    eprintln!("ARCANE: --trace-range START must be below END");
                    return ExitCode::from(2);
                }
                trace_range = Some((start, end));
            }
            "--dump" => {
                index += 1;
                let Some(spec) = options.get(index) else {
                    eprintln!("ARCANE: --dump needs ADDRESS:LENGTH");
                    return ExitCode::from(2);
                };
                match parse_dump_spec(spec) {
                    Ok(dump) => dumps.push(dump),
                    Err(message) => {
                        eprintln!("ARCANE: {message}");
                        return ExitCode::from(2);
                    }
                }
            }
            "--base" => {
                index += 1;
                let Some(value) = options
                    .get(index)
                    .and_then(|value| u64::from_str_radix(value.trim_start_matches("0x"), 16).ok())
                else {
                    eprintln!("ARCANE: --base needs a hexadecimal guest base");
                    return ExitCode::from(2);
                };
                load_options.image_base = Some(value);
            }
            other => {
                eprintln!("ARCANE: unknown option {other}");
                return ExitCode::from(2);
            }
        }
        index += 1;
    }
    let image_path = match locate_title_image(path) {
        Ok(path) => path,
        Err(message) => {
            eprintln!("ARCANE: {message}");
            return ExitCode::FAILURE;
        }
    };
    println!(
        "image: {}",
        arcane_xbox::clean(&image_path.display().to_string())
    );
    // The executable's own directory and its `Game` folder are always searched first; an explicit
    // `--support-dir` adds to them rather than replacing them. `--no-support-dlls` is the way to
    // turn the pass off.
    if support_dlls {
        load_options.support_search = merge_support_dirs(
            &image_path,
            std::mem::take(&mut load_options.support_search),
        );
    }
    // `load_path` takes the options by value; the probe flag still gates the execution checks
    // below, so it is captured before the move.
    let probe_unresolved = load_options.probe_unresolved;
    let load_started = Instant::now();
    let mut loaded = match arcane_xbox::loader::load_path(&image_path, load_options) {
        Ok(loaded) => loaded,
        Err(error) => {
            println!("load failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    let load_time = load_started.elapsed();
    print!("{}", loaded.render());
    if let Some(line) = loaded.memory_line() {
        println!("{line}");
    }
    if limit == 0 {
        println!(
            "{}",
            format_run_metrics(&RunMetrics {
                probe: std::time::Duration::ZERO,
                metal: std::time::Duration::ZERO,
                load: load_time,
                install: std::time::Duration::ZERO,
                tls: std::time::Duration::ZERO,
                execute: std::time::Duration::ZERO,
                instructions: 0,
                heap_peak: 0,
            })
        );
        println!("execute: not requested (pass --execute <n> to run the interpreter)");
        return ExitCode::SUCCESS;
    }
    let entry = loaded.entry;
    let stack = match loaded.allocate_stack(16) {
        Ok(stack) => stack,
        Err(error) => {
            println!("execute: cannot allocate a guest stack: {error}");
            return ExitCode::FAILURE;
        }
    };
    // The heap is the one the loader reserved inside this image's guest space, not a second arena.
    let mut gdk = arcane_xbox::gdk::Gdk::new(
        0,
        loaded.heap.start,
        usize::try_from(loaded.heap.len).unwrap_or(usize::MAX),
    );
    gdk.set_command_line(image_path.display().to_string());
    gdk.set_image_path(image_path.display().to_string());
    if let Some(root) = locate_package_root(&image_path) {
        gdk.set_game_root(root);
    }
    let mut dispatch = arcane_xbox::dispatch::XboxDispatch::new(gdk);
    if let Some((start, end)) = trace_range {
        arcane_cpu::set_trace_range(start, end, 20_000);
    }
    let mut interpreter = Interpreter::new()
        .with_instruction_limit(limit)
        .with_stack_top(stack)
        .with_gs_base(loaded.teb);

    let install_started = Instant::now();
    let installed = dispatch.install(&loaded, &mut interpreter);
    let install_time = install_started.elapsed();
    print!("{}", installed.render());
    // These are static bind results, not runtime successes. D is READY only when every title and
    // support-image import resolved. G is PARTIAL until a real provider path is exercised, and is
    // BLOCKED when any import has no handler. This load command does not run the native-start
    // asset probe; its I ASSET line stays NOT TESTED.
    println!(
        "D IAT: {} — {} bound ({} to shipped-DLL exports), {} partial, {} unresolved across {} title module(s); support: {} image(s), {} bound, {} unresolved",
        if loaded.all_imports_resolved() { "READY" } else { "PARTIAL" },
        loaded.imports.bound,
        loaded.imports.guest_exports,
        loaded.imports.partial,
        loaded.imports.unresolved,
        loaded.imports.modules.len(),
        loaded.support.images.len(),
        loaded.support.bound(),
        loaded.support.unresolved()
    );
    println!(
        "G GDK: {} — {} host handler(s), {} guest export(s), {} import(s) without a provider; bind does not prove a runtime capability",
        if installed.skipped == 0 { "PARTIAL" } else { "BLOCKED" },
        installed.registered,
        installed.guest_exports,
        installed.skipped
    );
    println!("I ASSET: NOT TESTED — xbox-load does not decode package assets");
    if !loaded.startable() && !probe_unresolved {
        println!(
            "execute: image is not startable (entry_executable={}, imports_resolved={}, unresolved={} in the title and its support images)",
            loaded.entry_executable(),
            loaded.all_imports_resolved(),
            loaded.unresolved_imports()
        );
        return ExitCode::FAILURE;
    }
    if let Some(tls) = &loaded.tls {
        println!("tls: {} callback(s) installed", tls.callbacks.len());
    }
    let mut callback_failed = false;
    let tls_started = Instant::now();
    match loaded.run_tls_callbacks(&mut interpreter, stack) {
        Ok(runs) => {
            for run in runs {
                println!(
                    "tls callback: 0x{:x} rax=0x{:x} instructions={}",
                    run.address, run.rax, run.instructions
                );
            }
        }
        Err(error) => {
            println!("tls callbacks: {error}");
            callback_failed = true;
        }
    }
    let tls_time = tls_started.elapsed();
    if callback_failed && !probe_unresolved {
        return ExitCode::FAILURE;
    }
    let execute_started = Instant::now();
    let result = interpreter.execute(&mut loaded, entry);
    let execute_time = execute_started.elapsed();
    for (address, length) in &dumps {
        print!("{}", render_guest_dump(&loaded, *address, *length));
    }
    match result {
        Ok(run) => {
            println!(
                "execute: entry=0x{:x} rip=0x{:x} rax=0x{:x} instructions={}",
                entry,
                run.state.rip,
                run.state.rax(),
                run.instructions
            );
            for call in dispatch.calls() {
                let reason = call.status.reason().unwrap_or("");
                println!(
                    "gdk: {}!{} -> {}{}",
                    call.module,
                    call.function,
                    call.status.label(),
                    if reason.is_empty() {
                        String::new()
                    } else {
                        format!(" ({reason})")
                    }
                );
            }
            print_gdk_heap(&dispatch);
            println!(
                "{}",
                format_run_metrics(&RunMetrics {
                    probe: std::time::Duration::ZERO,
                    metal: std::time::Duration::ZERO,
                    load: load_time,
                    install: install_time,
                    tls: tls_time,
                    execute: execute_time,
                    instructions: run.instructions,
                    heap_peak: guest_heap_peak(&dispatch),
                })
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            if let CpuError::Breakpoint {
                rip,
                registers,
                context,
            } = &error
            {
                print!(
                    "{}",
                    loaded.render_breakpoint(
                        *rip,
                        registers.as_ref(),
                        "main",
                        context
                            .as_deref()
                            .unwrap_or("guest entry / CRT static initializers")
                    )
                );
            }
            println!(
                "execute: stopped at entry=0x{entry:x}: {error} (instructions={})",
                interpreter.last_instructions()
            );
            for call in dispatch.calls() {
                let reason = call.status.reason().unwrap_or("");
                println!(
                    "gdk: {}!{} -> {}{}",
                    call.module,
                    call.function,
                    call.status.label(),
                    if reason.is_empty() {
                        String::new()
                    } else {
                        format!(" ({reason})")
                    }
                );
            }
            print_gdk_heap(&dispatch);
            println!(
                "{}",
                format_run_metrics(&RunMetrics {
                    probe: std::time::Duration::ZERO,
                    metal: std::time::Duration::ZERO,
                    load: load_time,
                    install: install_time,
                    tls: tls_time,
                    execute: execute_time,
                    instructions: interpreter.last_instructions(),
                    heap_peak: guest_heap_peak(&dispatch),
                })
            );
            // Reaching the requested instruction budget is the run's intended stop, not a
            // failure: the trace deliberately spends a fixed number of guest instructions.
            if matches!(error, CpuError::InstructionLimit(_)) {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
    }
}

/// One native start. This is deliberately not a compatibility report: it maps the title,
/// installs the real host dispatch, runs the guest TLS callbacks and executes the guest entry for
/// `--execute` instructions (default 10,000,000). An unresolved import is a diagnostic trap at its
/// call site, never a provider. The command reports the first exact stop and always states that no
/// graphics device or frame exists.
///
/// With `--session`, the same engine stays alive and resumes guest state after each instruction
/// slice until it receives `stop` on standard input, a fatal guest stop occurs, or the entry
/// returns. With `--window`, a real Metal window shows each frame that the title presents
/// through `PresentX`; the window is driven on the main thread. The default remains headless.
fn xbox_start(path: &Path, options: &[String]) -> ExitCode {
    let mut limit = 10_000_000_u64;
    let mut session = false;
    let mut window = false;
    let mut trace_range: Option<(u64, u64)> = None;
    let mut index = 0;
    while index < options.len() {
        match options[index].as_str() {
            "--session" => session = true,
            "--window" => window = true,
            "--trace-range" => {
                index += 1;
                let Some(spec) = options.get(index) else {
                    eprintln!("ARCANE: --trace-range needs START:END");
                    return ExitCode::from(2);
                };
                let Some((start_text, end_text)) = spec.split_once(':') else {
                    eprintln!("ARCANE: --trace-range needs START:END");
                    return ExitCode::from(2);
                };
                let parse =
                    |value: &str| u64::from_str_radix(value.trim_start_matches("0x"), 16).ok();
                let (Some(start), Some(end)) = (parse(start_text), parse(end_text)) else {
                    eprintln!("ARCANE: --trace-range bounds are hexadecimal");
                    return ExitCode::from(2);
                };
                if start >= end {
                    eprintln!("ARCANE: --trace-range START must be below END");
                    return ExitCode::from(2);
                }
                trace_range = Some((start, end));
            }
            "--execute" => {
                index += 1;
                let Some(value) = options.get(index) else {
                    eprintln!("ARCANE: --execute needs a positive instruction count");
                    return ExitCode::from(2);
                };
                match value.parse::<u64>() {
                    Ok(parsed) if parsed > 0 => limit = parsed,
                    _ => {
                        eprintln!("ARCANE: --execute needs a positive instruction count");
                        return ExitCode::from(2);
                    }
                }
            }
            other => {
                eprintln!("ARCANE: xbox-start does not take {other}");
                return ExitCode::from(2);
            }
        }
        index += 1;
    }
    #[cfg(not(target_os = "macos"))]
    if window {
        eprintln!("ARCANE: xbox-start --window needs macOS Metal");
        return ExitCode::FAILURE;
    }

    let image_path = match locate_title_image(path) {
        Ok(path) => path,
        Err(message) => {
            eprintln!("ARCANE: {message}");
            return ExitCode::FAILURE;
        }
    };
    println!(
        "image: {}",
        arcane_xbox::clean(&image_path.display().to_string())
    );
    // Run this before loading the guest. The asset path is independent of guest execution, and a
    // bounded decode result must not disappear when the title stops before its first asset call.
    let probe_started = Instant::now();
    let asset_line = native_asset_line(&image_path);
    let probe_time = probe_started.elapsed();

    // The real Metal device is created here, once, and retained by the D3D12.X device object when
    // the title asks for one. There is never a second Metal device or GPU manager.
    let metal_started = Instant::now();
    let metal = arcane_platform::gpu::MetalBackend::initialize().map(Arc::new);
    let metal_info = match &metal {
        Ok(backend) => {
            let info = backend.info();
            println!(
                "metal: {} (unified_memory={}, low_power={}, max_buffer_length={}, recommended_max_working_set_size={})",
                info.name,
                info.unified_memory,
                info.low_power,
                info.max_buffer_length,
                info.recommended_max_working_set_size
            );
            Some(info)
        }
        Err(error) => {
            println!("metal: unavailable — {error}");
            None
        }
    };
    let metal_time = metal_started.elapsed();
    #[cfg(target_os = "macos")]
    let mut xbox_window = if window {
        let Ok(backend) = metal.as_ref() else {
            eprintln!("ARCANE: xbox-start --window needs a Metal device");
            return ExitCode::FAILURE;
        };
        let label = image_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("title");
        match XboxWindowPresenter::open(Arc::clone(backend), format!("ARCANE - Xbox - {label}")) {
            Ok(presenter) => {
                println!("window: opened — Metal presenter 1280x720; waiting for a PresentX frame");
                Some(presenter)
            }
            Err(error) => {
                eprintln!("ARCANE: cannot open the Xbox window: {error}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        None
    };
    let mut gfx_line = match &metal_info {
        Some(info) => format!(
            "H GFX: BLOCKED — Metal device \"{}\" initialized; the guest did not reach D3D12XboxCreateDevice; 0 frame(s)",
            info.name
        ),
        None => "H GFX: BLOCKED — Metal device unavailable; 0 frame(s)".to_owned(),
    };

    let load_options = arcane_xbox::loader::LoadOptions {
        support_search: default_support_dirs(&image_path),
        // An unresolved import gets a token that stops with its exact identity if the guest calls
        // it. It is a diagnostic trap, not a binding: `imports_resolved` stays false.
        probe_unresolved: true,
        ..Default::default()
    };
    let load_started = Instant::now();
    let mut loaded = match arcane_xbox::loader::load_path(&image_path, load_options) {
        Ok(loaded) => loaded,
        Err(error) => {
            println!("F ENTRY: BLOCKED — load failed: {error}");
            println!("{asset_line}");
            println!("{gfx_line}");
            println!("J RENDER: BLOCKED — no frame was presented");
            println!("K START: BLOCKED — load failed before guest execution");
            println!("verdict: native start did not run; no frame presented");
            return ExitCode::FAILURE;
        }
    };
    let load_time = load_started.elapsed();

    let stack = match loaded.allocate_stack(16) {
        Ok(stack) => stack,
        Err(error) => {
            println!("F ENTRY: BLOCKED — cannot allocate a guest stack: {error}");
            println!("{asset_line}");
            println!("{gfx_line}");
            println!("J RENDER: BLOCKED — no frame was presented");
            println!("K START: BLOCKED — cannot allocate a guest stack");
            println!("verdict: native start did not run; no frame presented");
            return ExitCode::FAILURE;
        }
    };

    let mut gdk = arcane_xbox::gdk::Gdk::new(
        0,
        loaded.heap.start,
        usize::try_from(loaded.heap.len).unwrap_or(usize::MAX),
    );
    gdk.set_command_line(image_path.display().to_string());
    gdk.set_image_path(image_path.display().to_string());
    if let Some(root) = locate_package_root(&image_path) {
        gdk.set_game_root(root);
    }
    if let Ok(backend) = &metal {
        gdk.set_metal_backend(Arc::clone(backend));
    }
    #[cfg(target_os = "macos")]
    if let Some(window) = xbox_window.as_ref() {
        gdk.set_frame_sink(Arc::clone(&window.sink));
    }
    if std::env::var_os("ELVORA_ARCANE_RESOURCE_PROBE").is_some() {
        match gdk.d3d12_resource_probe(&mut loaded) {
            Ok(report) => println!("R RESOURCE: READY — {report}"),
            Err(error) => println!("R RESOURCE: BLOCKED — {error}"),
        }
    }
    if std::env::var_os("ELVORA_ARCANE_QUEUE_PROBE").is_some() {
        match gdk.d3d12_queue_probe(&mut loaded) {
            Ok(report) => println!("Q QUEUE: READY — {report}"),
            Err(error) => println!("Q QUEUE: BLOCKED — {error}"),
        }
    }
    #[cfg(target_os = "macos")]
    if std::env::var_os("ELVORA_ARCANE_PRESENT_PROBE").is_some() {
        match gdk.d3d12_present_probe(&mut loaded) {
            Ok(report) => println!("P PRESENT: READY — {report}"),
            Err(error) => println!("P PRESENT: BLOCKED — {error}"),
        }
    }
    let mut dispatch = arcane_xbox::dispatch::XboxDispatch::new(gdk);
    let entry = loaded.entry;
    let window_chunked = window && !session && limit > 1_000_000;
    let initial_limit = if window_chunked { 1_000_000 } else { limit };
    if let Some((start, end)) = trace_range {
        arcane_cpu::set_trace_range(start, end, 20_000);
    }
    let mut interpreter = Interpreter::new()
        .with_instruction_limit(initial_limit)
        .with_stack_top(stack)
        .with_gs_base(loaded.teb);
    let install_started = Instant::now();
    let installed = dispatch.install(&loaded, &mut interpreter);
    let install_time = install_started.elapsed();
    println!(
        "start: entry 0x{:x}, {} bound, {} partial, {} unresolved ({} trap(s)); {} host handler(s); unresolved imports are traps, not providers",
        entry,
        loaded.imports.bound,
        loaded.imports.partial,
        loaded.unresolved_imports(),
        loaded.imports.probes
            + loaded
                .support
                .images
                .iter()
                .map(|image| image.imports.probes)
                .sum::<usize>(),
        installed.registered
    );

    if std::env::var_os("ELVORA_ARCANE_SHADER_PROBE").is_some() {
        let unsupported = std::env::var_os("ELVORA_ARCANE_SHADER_PROBE_UNSUPPORTED").is_some();
        let outcome = dispatch
            .gdk()
            .lock()
            .map_err(|_| "the GDK state is poisoned".to_owned())
            .and_then(|mut gdk| {
                if unsupported {
                    gdk.d3d12_shader_probe_unsupported()
                } else {
                    gdk.d3d12_shader_probe()
                }
            });
        match outcome {
            Ok(report) if unsupported => println!("S SHADER: REJECTED — {report}"),
            Ok(report) => println!("S SHADER: READY — {report}"),
            Err(error) => println!("S SHADER: BLOCKED — {error}"),
        }
    }

    if std::env::var_os("ELVORA_ARCANE_CUSTOM_RUNTIME_PROBE").is_some() {
        let outcome = dispatch
            .gdk()
            .lock()
            .map_err(|_| "the GDK state is poisoned".to_owned())
            .and_then(|gdk| gdk.custom_runtime_probe());
        match outcome {
            Ok(report) => println!("C RUNTIME: READY — {report}"),
            Err(error) => println!("C RUNTIME: BLOCKED — {error}"),
        }
    }

    if std::env::var_os("ELVORA_ARCANE_FENCE_PROBE").is_some() {
        if let Some(event) = dispatch.create_probe_event(true, false) {
            let outcome = dispatch
                .gdk()
                .lock()
                .map_err(|_| "the GDK state is poisoned".to_owned())
                .and_then(|mut gdk| gdk.d3d12_fence_probe(&mut loaded, event));
            match outcome {
                Ok(report) => {
                    let guest_event = dispatch.probe_event_signaled(event);
                    let guest_wait = dispatch.wait_probe_event(event, 1000);
                    let wait_label = match guest_wait {
                        Some(0) => "WAIT_OBJECT_0",
                        Some(0x102) => "WAIT_TIMEOUT",
                        Some(_) => "UNEXPECTED",
                        None => "ERROR",
                    };
                    if guest_event && guest_wait == Some(0) {
                        println!(
                            "S FENCE: READY — {report}; guest_event=Signaled; guest_wait={wait_label}"
                        );
                    } else {
                        println!(
                            "S FENCE: BLOCKED — {report}; guest_event={}; guest_wait={wait_label}",
                            if guest_event {
                                "Signaled"
                            } else {
                                "NotSignalled"
                            }
                        );
                    }
                }
                Err(error) => println!("S FENCE: BLOCKED — {error}"),
            }
        } else {
            println!("S FENCE: BLOCKED — the guest event table is unavailable");
        }
    }

    let mut tls_failure = None;
    if let Some(tls) = &loaded.tls {
        println!("tls: {} callback(s) installed", tls.callbacks.len());
    }
    let tls_started = Instant::now();
    match loaded.run_tls_callbacks(&mut interpreter, stack) {
        Ok(runs) => {
            for run in runs {
                println!(
                    "tls callback: 0x{:x} rax=0x{:x} instructions={}",
                    run.address, run.rax, run.instructions
                );
            }
        }
        Err(error) => {
            tls_failure = Some(error.to_string());
            println!("tls callbacks: {error}");
        }
    }
    let tls_time = tls_started.elapsed();

    let execute_started = Instant::now();
    let mut session_slices = 0_u64;
    let mut session_stopped = false;
    let mut window_stopped = false;
    let mut total_executed = 0_u64;
    let mut bounded_executed = None;
    let mut result = None;
    if tls_failure.is_some() {
        // The final match reports the TLS failure; the guest entry is not run.
    } else if session {
        let stop = Arc::new(AtomicBool::new(false));
        let reader_stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            let stdin = io::stdin();
            for line in stdin.lock().lines().map_while(Result::ok) {
                let command = line.trim();
                if command.eq_ignore_ascii_case("stop") || command.eq_ignore_ascii_case("quit") {
                    reader_stop.store(true, Ordering::SeqCst);
                    break;
                }
            }
            // EOF means the parent or terminal closed the control channel; do not run forever.
            reader_stop.store(true, Ordering::SeqCst);
        });
        println!(
            "session: ready — entry 0x{entry:x}, slice {limit} instruction(s); send stop on stdin to end"
        );
        let _ = io::stdout().flush();
        let mut first = true;
        loop {
            #[cfg(target_os = "macos")]
            if let Some(window) = xbox_window.as_mut() {
                match window.refresh() {
                    Ok(true) => {}
                    Ok(false) => {
                        window_stopped = true;
                        session_stopped = true;
                        break;
                    }
                    Err(error) => {
                        result = Some(Err(CpuError::Host(format!(
                            "Xbox window presenter failed: {error}"
                        ))));
                        break;
                    }
                }
            }
            if stop.load(Ordering::SeqCst) {
                session_stopped = true;
                break;
            }
            let step = if first {
                first = false;
                interpreter.execute(&mut loaded, entry)
            } else {
                match interpreter.last_state().cloned() {
                    Some(state) => interpreter.execute_state(&mut loaded, state),
                    None => {
                        result = Some(Err(CpuError::Host(
                            "native session lost guest state after an instruction slice".to_owned(),
                        )));
                        break;
                    }
                }
            };
            let slice_executed = interpreter.last_instructions();
            total_executed = total_executed.saturating_add(slice_executed);
            session_slices = session_slices.saturating_add(1);
            match step {
                Err(CpuError::InstructionLimit(_)) => {
                    if let Some(state) = interpreter.last_state() {
                        println!(
                            "session: slice {session_slices} instructions={slice_executed} total_instructions={total_executed} rip=0x{:x}",
                            state.rip
                        );
                        let _ = io::stdout().flush();
                    }
                    if stop.load(Ordering::SeqCst) {
                        session_stopped = true;
                        break;
                    }
                }
                other => {
                    result = Some(other);
                    break;
                }
            }
        }
    } else if window_chunked {
        let mut total = 0_u64;
        let mut first = true;
        loop {
            #[cfg(target_os = "macos")]
            if let Some(window) = xbox_window.as_mut() {
                match window.refresh() {
                    Ok(true) => {}
                    Ok(false) => {
                        window_stopped = true;
                        break;
                    }
                    Err(error) => {
                        result = Some(Err(CpuError::Host(format!(
                            "Xbox window presenter failed: {error}"
                        ))));
                        break;
                    }
                }
            }
            let remaining = limit.saturating_sub(total);
            if remaining == 0 {
                result = Some(Err(CpuError::InstructionLimit(limit)));
                break;
            }
            interpreter.set_instruction_limit(Some(remaining.min(1_000_000)));
            let step = if first {
                first = false;
                interpreter.execute(&mut loaded, entry)
            } else {
                match interpreter.last_state().cloned() {
                    Some(state) => interpreter.execute_state(&mut loaded, state),
                    None => {
                        result = Some(Err(CpuError::Host(
                            "windowed start lost guest state after an instruction slice".to_owned(),
                        )));
                        break;
                    }
                }
            };
            total = total.saturating_add(interpreter.last_instructions());
            match step {
                Err(CpuError::InstructionLimit(_)) if total >= limit => {
                    result = Some(Err(CpuError::InstructionLimit(limit)));
                    break;
                }
                Err(CpuError::InstructionLimit(_)) => continue,
                other => {
                    result = Some(other);
                    break;
                }
            }
        }
        bounded_executed = Some(total);
    } else {
        #[cfg(target_os = "macos")]
        if let Some(window) = xbox_window.as_mut() {
            match window.refresh() {
                Ok(true) => {}
                Ok(false) => window_stopped = true,
                Err(error) => {
                    result = Some(Err(CpuError::Host(format!(
                        "Xbox window presenter failed: {error}"
                    ))));
                }
            }
        }
        if !window_stopped && result.is_none() {
            result = Some(interpreter.execute(&mut loaded, entry));
        }
    }
    #[cfg(target_os = "macos")]
    if let Some(window) = xbox_window.as_mut() {
        if let Err(error) = window.refresh() {
            result = Some(Err(CpuError::Host(format!(
                "Xbox window presenter failed: {error}"
            ))));
        }
        if let Err(error) = window.wait_all() {
            result = Some(Err(CpuError::Host(format!(
                "Xbox window presenter failed: {error}"
            ))));
        }
    }
    let execute_time = execute_started.elapsed();
    let executed = if session {
        total_executed
    } else {
        bounded_executed.unwrap_or_else(|| interpreter.last_instructions())
    };
    let mut window_frames = 0_u64;
    let mut window_last_size: Option<(u32, u32)> = None;
    let mut window_closed = false;
    let mut window_dropped = 0_u64;
    #[cfg(target_os = "macos")]
    if let Some(window) = xbox_window.as_ref() {
        window_frames = window.presented;
        window_last_size = window.last_size;
        window_closed = window.closed;
        window_dropped = window
            .sink
            .dropped()
            .saturating_add(window.dropped)
            .saturating_add(u64::from(window.pending.is_some()));
    }
    let d3d12_status = dispatch.gdk().lock().ok().map(|gdk| gdk.d3d12_status());
    let window_first_present = d3d12_status
        .as_ref()
        .is_some_and(|status| status.first_present.is_some());
    if let Some(status) = &d3d12_status {
        let unsupported = if status.unsupported_slots.is_empty() {
            "none".to_owned()
        } else {
            format!("{:?}", status.unsupported_slots)
        };
        let resources = if status.resources_created == 0 {
            String::new()
        } else {
            format!(
                "; resources created={} live_buffers={} live_textures={} native_bytes_est={} failures={}",
                status.resources_created,
                status.buffers_live,
                status.textures_live,
                status.live_native_bytes,
                status.resource_failures
            )
        };
        let pipeline_states = if status.pipeline_states_created == 0 {
            String::new()
        } else {
            format!(
                "; pipeline states created={} compute={} live={} metal_lowered={} released={}",
                status.pipeline_states_created,
                status.compute_pipeline_states_created,
                status.pipeline_states_live,
                status.metal_lowered,
                status.pipeline_state_releases
            )
        };
        let residency = {
            let residency = &status.residency;
            if residency.budget_bytes == 0 {
                String::new()
            } else {
                format!(
                    "; residency budget={} headroom={} soft_limit={} reserve={} cache_limit={} tier={} recovering={} live_peak={} cached_resources={} cached_bytes={} reuse_hits={} evictions={} evicted_bytes={} overflow_events={} peak_overflow_bytes={} pressure_trims={} pressure_trimmed_bytes={} commit_refused={} commit_recovered={} commit_refused_again={} commit_reclaimed_bytes={}",
                    residency.budget_bytes,
                    residency.headroom_bytes,
                    residency.soft_limit_bytes,
                    residency.reserve_bytes,
                    residency.cache_limit_bytes,
                    residency.pressure_tier.name(),
                    residency.recovering,
                    residency.peak_live_bytes,
                    residency.cached_resources,
                    residency.cached_bytes,
                    residency.reuse_hits,
                    residency.evictions,
                    residency.evicted_bytes,
                    residency.overflow_events,
                    residency.peak_overflow_bytes,
                    residency.pressure_trims,
                    residency.pressure_trimmed_bytes,
                    residency.commit_refused,
                    residency.commit_recovered,
                    residency.commit_refused_again,
                    residency.commit_reclaimed_bytes
                )
            }
        };
        let pressure_error = match status.last_pressure_error.as_deref() {
            Some(error) => format!("; memory_pressure error={error}"),
            None => String::new(),
        };
        let fences = if status.fences_created == 0 {
            "; no fence was created".to_owned()
        } else {
            format!(
                "; fences created={} shared_created={} live={} shared_live={} cpu_signals={} queue_signals={} queue_waits={} event_registrations={} last_value={} error={}",
                status.fences_created,
                status.shared_fences_created,
                status.fences_live,
                status.shared_fences_live,
                status.fence_signals,
                status.fence_queue_signals,
                status.fence_queue_waits,
                status.fence_notifications,
                status.last_fence_value.map_or_else(|| "none".to_owned(), |value| value.to_string()),
                status.last_fence_error.as_deref().unwrap_or("none")
            )
        };
        let allocators = if status.allocators_created == 0 {
            "; no command allocator was created".to_owned()
        } else {
            format!(
                "; allocators created={} live={} resets={} release_calls={} destroyed={} error={}",
                status.allocators_created,
                status.allocators_live,
                status.allocator_resets,
                status.allocator_release_calls,
                status.allocator_releases,
                status.last_allocator_error.as_deref().unwrap_or("none")
            )
        };
        let command_lists = if status.command_lists_created == 0 {
            "; no command list was created".to_owned()
        } else {
            format!(
                "; command lists created={} live={} open={} closes={} resets={} command_calls={} unsupported_calls={} unsupported_records={} dropped_commands={} release_calls={} destroyed={} last_unsupported={} error={}",
                status.command_lists_created,
                status.command_lists_live,
                status.open_command_lists,
                status.command_list_closes,
                status.command_list_resets,
                status.command_list_calls,
                status.unsupported_command_calls,
                status.unsupported_command_records,
                status.dropped_commands,
                status.command_list_release_calls,
                status.command_list_releases,
                status.last_unsupported_command.as_deref().unwrap_or("none"),
                status.last_command_list_error.as_deref().unwrap_or("none")
            )
        };
        let frame_clock = status.frame_clock_h_gfx_text();
        let queues = if status.queues_created == 0 {
            "; no command queue was created".to_owned()
        } else {
            let queue_type = match status.last_queue_type {
                Some(0) => "DIRECT",
                Some(1) => "BUNDLE",
                Some(2) => "COMPUTE",
                Some(3) => "COPY",
                _ => "none",
            };
            format!(
                "; queues created={} live={} submissions={} last_type={} last_submission={} draw_commands_recorded={} draw_commands_executed={} draw_batches_submitted={} error={}",
                status.queues_created,
                status.queues_live,
                status.queue_submissions,
                queue_type,
                status.last_queue_submission.as_deref().unwrap_or("none"),
                status.draw_commands_recorded,
                status.draw_commands_executed,
                status.draw_batches_submitted,
                status.last_queue_error.as_deref().unwrap_or("none")
            )
        };
        let presenter_text = if window {
            match (&status.first_present, window_frames > 0) {
                (Some(trace), true) => format!(
                    "Metal window ({} presented frame(s)); first {}",
                    window_frames,
                    trace.summary()
                ),
                (Some(trace), false) => format!(
                    "Metal window open; PresentX frame produced, not yet presented; first {}",
                    trace.summary()
                ),
                (None, _) => "Metal window open; no PresentX frame yet".to_owned(),
            }
        } else {
            match &status.first_present {
                Some(trace) => format!("offscreen Metal drawable; first {}", trace.summary()),
                None => match &status.last_present_error {
                    Some(error) => format!("not presented (last error: {error})"),
                    None => "not presented".to_owned(),
                },
            }
        };
        gfx_line = match (status.create_calls, status.created, status.last_create_hresult) {
            (0, _, _) => match &metal_info {
                Some(info) => format!(
                    "H GFX: BLOCKED — Metal device \"{}\" initialized; guest did not reach D3D12XboxCreateDevice; 0 frame(s)",
                    info.name
                ),
                None => "H GFX: BLOCKED — Metal device unavailable; 0 frame(s)".to_owned(),
            },
            (_, true, Some(0)) => format!(
                "H GFX: PARTIAL — genuine Metal-backed D3D12.X device created ({} call(s), object 0x{:x}, device \"{}\"); last method {:?} hr=0x{:08x}; unsupported slots {unsupported}{resources}{pipeline_states}{residency}{pressure_error}{queues}{fences}{allocators}{command_lists}{frame_clock}; console PresentX plane attempts={} presented_frame(s)={} presenter={}",
                status.create_calls,
                status.object.unwrap_or(0),
                status.device.as_deref().unwrap_or("unknown"),
                status.last_method.as_deref().unwrap_or("none"),
                status.last_method_hresult.unwrap_or(0),
                status.present_attempts,
                status.presents,
                presenter_text
            ),
            (_, false, Some(0)) if status.created_any => format!(
                "H GFX: PARTIAL — genuine Metal-backed D3D12.X device was created and released after {} call(s); last method {:?} hr=0x{:08x}; unsupported slots {unsupported}{resources}{pipeline_states}{residency}{pressure_error}{queues}{fences}{allocators}{command_lists}{frame_clock}; console PresentX plane attempts={} presented_frame(s)={} presenter={}",
                status.create_calls,
                status.last_method.as_deref().unwrap_or("none"),
                status.last_method_hresult.unwrap_or(0),
                status.present_attempts,
                status.presents,
                presenter_text
            ),
            (_, _, Some(hresult)) => format!(
                "H GFX: BLOCKED — D3D12XboxCreateDevice failed with hr=0x{hresult:08x} after {} call(s); no device object was published; 0 frame(s)",
                status.create_calls
            ),
            _ => "H GFX: BLOCKED — D3D12.X device status is unavailable; 0 frame(s)".to_owned(),
        };
    }
    let mut stop_line = None;
    let (entry_state, start_state, detail) = if window_stopped {
        (
            "PARTIAL",
            "STOPPED",
            if session {
                format!(
                    "native session stopped by window close after {executed} instruction(s); no sustained startup"
                )
            } else {
                format!("window closed after {executed} instruction(s); no sustained startup")
            },
        )
    } else if session_stopped {
        (
            "PARTIAL",
            "STOPPED",
            format!(
                "native session stopped by request after {executed} instruction(s); no sustained startup"
            ),
        )
    } else {
        match result {
            None => {
                let failure = tls_failure.as_deref().unwrap_or("unknown TLS failure");
                stop_line = Some(format!("stop: kind=tls detail={failure}"));
                (
                    "BLOCKED",
                    "BLOCKED",
                    format!("TLS callback failed before the entry: {failure}"),
                )
            }
            Some(Ok(run)) => (
                if executed > 0 || run.instructions > 0 {
                    "PARTIAL"
                } else {
                    "BLOCKED"
                },
                "STOPPED",
                format!(
                    "entry returned after {executed} instruction(s); no completed game startup"
                ),
            ),
            Some(Err(CpuError::InstructionLimit(budget))) => (
                "PARTIAL",
                "STOPPED",
                format!(
                    "instruction budget {budget} reached after {executed} instruction(s); no sustained startup"
                ),
            ),
            Some(Err(error)) => {
                stop_line = Some(start_stop_line(&error));
                if matches!(&error, CpuError::Host(message) if message.contains("unresolved import"))
                {
                    (
                        "PARTIAL",
                        "BLOCKED",
                        format!("unresolved import trap: {error}"),
                    )
                } else {
                    ("BLOCKED", "BLOCKED", error.to_string())
                }
            }
        }
    };

    println!(
        "F ENTRY: {entry_state} — entry 0x{:x}, executed {executed} instruction(s), imports_resolved={}, unresolved={}; diagnostic traps are not providers",
        loaded.entry,
        loaded.all_imports_resolved(),
        loaded.unresolved_imports()
    );
    if let Some(line) = loaded.memory_line() {
        println!("{line}");
    }
    println!("{gfx_line}");
    println!("{asset_line}");
    if window_frames > 0 {
        let (width, height) = window_last_size.unwrap_or((0, 0));
        println!(
            "J RENDER: PARTIAL — presented {window_frames} frame(s) in the Metal window (last {width}x{height}); no frame FPS or full compatibility claim"
        );
    } else if window && window_first_present {
        println!(
            "J RENDER: BLOCKED — PresentX frame produced but not yet presented in the Metal window; 0 frame(s)"
        );
    } else if window {
        println!("J RENDER: BLOCKED — Metal window open; waiting for a PresentX frame; 0 frame(s)");
    } else {
        println!("J RENDER: BLOCKED — depends on H and a presented frame; 0 frame(s)");
    }
    println!(
        "{}",
        format_run_metrics(&RunMetrics {
            probe: probe_time,
            metal: metal_time,
            load: load_time,
            install: install_time,
            tls: tls_time,
            execute: execute_time,
            instructions: executed,
            heap_peak: guest_heap_peak(&dispatch),
        })
    );
    let frame_count = if window { window_frames } else { 0 };
    println!("K START: {start_state} — {detail}; {frame_count} frame(s)");
    if session && tls_failure.is_none() {
        println!(
            "session: ended — slices={session_slices} instructions={executed} stopped_by_request={session_stopped}"
        );
    }
    if window {
        println!(
            "window: presented {window_frames} frame(s), dropped {window_dropped}, closed={window_closed}"
        );
    }
    if let Some(stop) = stop_line {
        println!("{stop}");
        if let Some(state) = interpreter.last_state() {
            print_start_guest_state(state);
        }
    }
    if window_frames > 0 {
        let (width, height) = window_last_size.unwrap_or((0, 0));
        println!("frame: {width}x{height} — last frame presented in the Metal window");
    } else if window && window_first_present {
        println!("frame: none — PresentX frame produced but not yet presented in the Metal window");
    } else if window {
        println!("frame: none — Metal window open; no PresentX frame yet");
    } else {
        println!("frame: none — this start presented no frame");
    }
    let verdict_frames = if window_frames > 0 {
        format!("{window_frames} frame(s) presented in the Metal window")
    } else {
        "no frame presented".to_owned()
    };
    println!("verdict: native start attempted; {detail}; {verdict_frames}");

    let unsupported = dispatch
        .calls()
        .iter()
        .filter(|call| call.status.reason().is_some())
        .count();
    println!(
        "gdk dispatch: {} retained record(s), {} unsupported/not-implemented; {} dropped; unresolved imports are probe stops, not GDK records",
        dispatch.calls().len(),
        unsupported,
        dispatch
            .gdk()
            .lock()
            .map(|gdk| gdk.calls_dropped())
            .unwrap_or(0)
    );
    if let Ok(gdk) = dispatch.gdk().lock() {
        gdk.dump_native_programs_if_requested();
    }
    ExitCode::SUCCESS
}

/// The exact identity of a non-budget stop. An unresolved import keeps its `module!function`
/// symbol; every other failure keeps its CPU error text. This is diagnostic output, never a
/// provider or a success claim.
fn start_stop_line(error: &CpuError) -> String {
    let kind = match error {
        CpuError::Memory { .. } => "memory",
        CpuError::Unsupported { .. } => "unsupported-opcode",
        CpuError::Breakpoint { .. } => "breakpoint",
        CpuError::AddressOverflow { .. } => "address-overflow",
        CpuError::InstructionLimit(_) => "instruction-limit",
        CpuError::DivisionByZero { .. } => "division-by-zero",
        CpuError::DivisionOverflow { .. } => "division-overflow",
        CpuError::Misaligned { .. } => "misaligned",
        CpuError::Host(_) => "host",
    };
    if let CpuError::Host(message) = error {
        if let Some(rest) = message.strip_prefix("unresolved import ") {
            let symbol = rest.split(" (probe token").next().unwrap_or(rest);
            return format!("stop: kind=unresolved-import symbol={symbol} detail={message}");
        }
        return format!("stop: kind={kind} detail={message}");
    }
    format!("stop: kind={kind} detail={error}")
}

/// The actual register file at the stop, in one compact line. `last_state()` is only printed when
/// the interpreter captured a real guest stop; a budget stop never invents one.
fn print_start_guest_state(state: &GuestState) {
    let r = &state.registers;
    println!(
        "guest: post-return rip=0x{:x} rsp=0x{:x} rbp=0x{:x} rflags=0x{:x} rax=0x{:x} rbx=0x{:x} rcx=0x{:x} rdx=0x{:x} rsi=0x{:x} rdi=0x{:x} r8=0x{:x} r9=0x{:x} r10=0x{:x} r11=0x{:x} r12=0x{:x} r13=0x{:x} r14=0x{:x} r15=0x{:x}",
        state.rip,
        r[GuestState::RSP],
        r[GuestState::RBP],
        state.rflags,
        r[GuestState::RAX],
        r[GuestState::RBX],
        r[GuestState::RCX],
        r[GuestState::RDX],
        r[GuestState::RSI],
        r[GuestState::RDI],
        r[GuestState::R8],
        r[GuestState::R9],
        r[GuestState::R10],
        r[GuestState::R11],
        r[GuestState::R12],
        r[GuestState::R13],
        r[GuestState::R14],
        r[GuestState::R15],
    );
    println!(
        "guest note: RIP is the guest return address; RSP is after the host return-address pop; this is general-purpose state, not XMM/YMM or segment bases"
    );
}

fn locate_title_image(path: &Path) -> Result<PathBuf, String> {
    if path.is_file() {
        return Ok(path.to_path_buf());
    }
    if !path.is_dir() {
        return Err(format!("{} does not exist", path.display()));
    }
    let known = path.join("game_scarlett_master.exe");
    if known.is_file() {
        return Ok(known);
    }
    let mut fallback = None;
    let entries = std::fs::read_dir(path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    for entry in entries.flatten() {
        let candidate = entry.path();
        if candidate
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
        {
            fallback = Some(candidate);
        }
    }
    fallback.ok_or_else(|| {
        format!(
            "no Xbox Series executable in {}; the known title is game_scarlett_master.exe",
            arcane_xbox::clean(&path.display().to_string())
        )
    })
}

/// The default search directories plus any explicit `--support-dir`, de-duplicated. An explicit
/// directory adds to the defaults rather than replacing them.
fn merge_support_dirs(image: &Path, extra: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut search = default_support_dirs(image);
    for directory in extra {
        if !search.contains(&directory) {
            search.push(directory);
        }
    }
    search
}

/// The directories a title's shipped DLLs live in: beside the executable and in its `Game`
/// folder. Neither is invented: only directories that exist are returned.
fn default_support_dirs(image: &Path) -> Vec<PathBuf> {
    let mut directories = Vec::new();
    let Some(parent) = image.parent() else {
        return directories;
    };
    directories.push(parent.to_path_buf());
    let game = parent.join("Game");
    if game.is_dir() {
        directories.push(game);
    }
    directories
}

/// Finds the directory that the title sees as `G:`. The supplied dump has the executable at the
/// top level and the package payload in one versioned child; both layouts are accepted, but only
/// when a real package file is present. This never guesses a directory by name.
fn locate_package_root(image: &Path) -> Option<PathBuf> {
    let parent = image.parent()?;
    if parent.join("appdata0.rpf").is_file() {
        return Some(parent.to_path_buf());
    }
    let entries = std::fs::read_dir(parent).ok()?;
    for entry in entries.flatten() {
        let candidate = entry.path();
        if candidate.is_dir() && candidate.join("appdata0.rpf").is_file() {
            return Some(candidate);
        }
    }
    None
}

/// One bounded, read-only asset decode for the native-start I ASSET line.
///
/// The probe never writes and never claims that the whole package was extracted. One decoded
/// mesh, meta, PSIN or RBF0 resource is enough to prove this code path; a miss is reported as
/// BLOCKED with the scan bound. If the known `appdata0.rpf` marker is absent, the title's own
/// folder is still scanned, so an honest miss does not depend on that marker.
fn native_asset_line(image: &Path) -> String {
    let Some(root) = locate_package_root(image).or_else(|| image.parent().map(Path::to_path_buf))
    else {
        return "I ASSET: BLOCKED — the title has no parent folder to probe".to_owned();
    };
    match arcane_xbox::probe_package(&root) {
        Ok(probe) => format!(
            "I ASSET: {} — bounded read-only decode: {} from {} at 0x{:X}; {} inflated byte(s), {} chunk(s), scanned {} compressed byte(s) from {} stream(s){}; this is one decoded resource, not a full extraction",
            probe.label(),
            probe.kind,
            arcane_xbox::clean(&probe.archive.display().to_string()),
            probe.stream,
            probe.inflated,
            probe.chunks,
            probe.scanned,
            probe.streams,
            if probe.limit_reached {
                "; scan bound reached"
            } else {
                ""
            }
        ),
        Err(error) => format!(
            "I ASSET: BLOCKED — {}",
            arcane_xbox::clean(&error.to_string())
        ),
    }
}

/// Options accepted by the read-only inventory. It intentionally shares [`LoadOptions`] with the
/// loader so the inventory resolves imports through exactly the same pipeline.
#[derive(Debug)]
struct ApiInventoryOptions {
    load: arcane_xbox::loader::LoadOptions,
    support_dlls: bool,
}

fn parse_api_inventory_options(options: &[String]) -> Result<ApiInventoryOptions, u8> {
    let mut parsed = ApiInventoryOptions {
        load: arcane_xbox::loader::LoadOptions::default(),
        support_dlls: true,
    };
    let mut index = 0;
    while index < options.len() {
        match options[index].as_str() {
            "--probe-unresolved" => parsed.load.probe_unresolved = true,
            "--support-dir" => {
                index += 1;
                let Some(directory) = options.get(index) else {
                    eprintln!("ARCANE: --support-dir needs a directory");
                    return Err(2);
                };
                parsed.load.support_search.push(PathBuf::from(directory));
            }
            "--no-support-dlls" => parsed.support_dlls = false,
            other => {
                eprintln!("ARCANE: unknown option {other}");
                return Err(2);
            }
        }
        index += 1;
    }
    Ok(parsed)
}

/// One row of the compatibility inventory. The projection is deliberately independent of the
/// report renderers: a script gets stable machine-readable states, not prose.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ApiInventoryRow {
    module: String,
    function: String,
    ordinal: Option<u16>,
    slot: u64,
    binding: &'static str,
    state: &'static str,
    provider: String,
    /// What kind of provider backs a bound row: a shipped DLL export, a GDK HLE module, a Windows
    /// HLE module, or a host stub. Empty when nothing is bound.
    provider_class: &'static str,
    /// The image whose import table produced the row: `title` or the shipped module.
    image: String,
}

/// Classifies a bound host provider by the module whose API surface it implements. This is a
/// classification of the existing handler, not a claim that the whole module is covered.
fn provider_class(module: &str) -> &'static str {
    let module = module.to_ascii_lowercase();
    if module.starts_with("xgameruntime")
        || module.starts_with("xmem")
        || module.starts_with("d3d12_xs")
        || module.starts_with("xcrdapi")
        || module.starts_with("xgame")
    {
        "gdk-hle"
    } else if module.starts_with("kernel32")
        || module.starts_with("ntdll")
        || module.starts_with("api-ms-win")
        || module.starts_with("vcruntime")
        || module.starts_with("msvcp")
        || module.starts_with("ucrtbase")
        || module.starts_with("ws2_32")
        || module.starts_with("winhttp")
        || module.starts_with("bcrypt")
        || module.starts_with("combase")
        || module.starts_with("ole32")
    {
        "windows-hle"
    } else {
        "host-stub"
    }
}

fn api_inventory_row(symbol: &arcane_xbox::imports::ImportSymbol) -> ApiInventoryRow {
    use arcane_xbox::imports::{BindingKind, ImportStatus};
    let binding = match symbol.binding {
        BindingKind::GuestExport => "guest-export",
        BindingKind::HostStub => "host-stub",
        BindingKind::Unbound => "unbound",
    };
    // Provider is the *actual* resolution: a shipped DLL, a host module, or explicitly nothing.
    // A partial handler is never promoted to a provider: its contract is broader than the subset.
    let provider = match (&symbol.binding, &symbol.status) {
        (_, ImportStatus::Partial(_)) => "partial".to_owned(),
        (_, ImportStatus::Unresolved(_)) => "unsupported".to_owned(),
        (_, ImportStatus::MissingModule) => "missing".to_owned(),
        (_, ImportStatus::Invalid(_)) => "invalid".to_owned(),
        (BindingKind::GuestExport, ImportStatus::Bound) => "guest-dll".to_owned(),
        (BindingKind::HostStub, ImportStatus::Bound) => symbol.module.clone(),
        (BindingKind::Unbound, ImportStatus::Bound) => "unknown".to_owned(),
    };
    let function = match (&symbol.name, symbol.ordinal) {
        (Some(name), _) => name.clone(),
        (None, Some(ordinal)) => format!("<ordinal {ordinal}>"),
        (None, None) => "<unnamed>".to_owned(),
    };
    ApiInventoryRow {
        module: symbol.module.clone(),
        function,
        ordinal: symbol.ordinal,
        slot: symbol.slot,
        binding,
        state: symbol.status.label(),
        provider_class: match (&symbol.binding, &symbol.status) {
            (BindingKind::GuestExport, ImportStatus::Bound) => "guest-dll",
            (BindingKind::HostStub, ImportStatus::Bound) => provider_class(&symbol.module),
            _ => "",
        },
        provider,
        image: "title".to_owned(),
    }
}

/// Renders the inventory as TSV: 7-field table rows first, then every summary line prefixed with
/// `#`, so `grep -v '^#'` yields a strictly parseable table.
fn render_api_inventory(rows: &[ApiInventoryRow]) -> String {
    use std::collections::BTreeMap;
    use std::fmt::Write as _;
    let mut out = String::new();
    out.push_str("module\tfunction\tordinal\tslot\tbinding\tstate\tprovider\tclass\timage\n");
    for row in rows {
        let _ = writeln!(
            out,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            row.module,
            row.function,
            row.ordinal
                .map(|ordinal| ordinal.to_string())
                .unwrap_or_default(),
            if row.slot == 0 {
                String::new()
            } else {
                format!("0x{:x}", row.slot)
            },
            row.binding,
            row.state,
            row.provider,
            row.provider_class,
            row.image
        );
    }
    let _ = writeln!(out, "# summary");
    let _ = writeln!(out, "#state\tcount");
    let mut states: BTreeMap<&'static str, usize> = BTreeMap::new();
    for row in rows {
        *states.entry(row.state).or_default() += 1;
    }
    for state in [
        "bound",
        "partial",
        "unresolved",
        "missing-module",
        "invalid",
    ] {
        let _ = writeln!(out, "#{state}\t{}", states.get(state).copied().unwrap_or(0));
    }
    let _ = writeln!(out, "# unresolved-by-module");
    let _ = writeln!(out, "#module\tunresolved\tbound");
    let mut by_module: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    for row in rows {
        let entry = by_module.entry(row.module.as_str()).or_default();
        if row.state == "unresolved" {
            entry.0 += 1;
        } else if row.state == "bound" {
            entry.1 += 1;
        }
    }
    let mut worst: Vec<(&str, (usize, usize))> = by_module
        .into_iter()
        .filter(|(_, (unresolved, _))| *unresolved > 0)
        .collect();
    worst.sort_by(|left, right| {
        right.1 .0.cmp(&left.1 .0).then_with(|| {
            left.0
                .to_ascii_lowercase()
                .cmp(&right.0.to_ascii_lowercase())
        })
    });
    for (module, (unresolved, bound)) in worst.into_iter().take(15) {
        let _ = writeln!(out, "#{module}\t{unresolved}\t{bound}");
    }
    out
}

/// Read-only import inventory. It loads the title and its support images through the same
/// pipeline as `xbox-load` but never installs the dispatcher or executes an instruction.
fn xbox_apis(path: &Path, options: &[String]) -> ExitCode {
    let parsed = match parse_api_inventory_options(options) {
        Ok(parsed) => parsed,
        Err(code) => return ExitCode::from(code),
    };
    let image_path = match locate_title_image(path) {
        Ok(path) => path,
        Err(message) => {
            eprintln!("ARCANE: {message}");
            return ExitCode::FAILURE;
        }
    };
    let mut load = parsed.load;
    if parsed.support_dlls {
        load.support_search =
            merge_support_dirs(&image_path, std::mem::take(&mut load.support_search));
    }
    let loaded = match arcane_xbox::loader::load_path(&image_path, load) {
        Ok(loaded) => loaded,
        Err(error) => {
            eprintln!(
                "ARCANE: {}: load failed: {error}",
                arcane_xbox::clean(&image_path.display().to_string())
            );
            return ExitCode::FAILURE;
        }
    };
    let mut rows: Vec<ApiInventoryRow> = loaded
        .imports
        .symbols
        .iter()
        .map(api_inventory_row)
        .collect();
    // Shipped images are part of the same guest process; their unresolved imports are the ones a
    // support-DLL investigation needs, so the inventory carries them and names their origin.
    for image in &loaded.support.images {
        rows.extend(image.imports.symbols.iter().map(|symbol| {
            let mut row = api_inventory_row(symbol);
            row.image = image.module.clone();
            row
        }));
    }
    rows.sort_by(|left, right| {
        left.module
            .to_ascii_lowercase()
            .cmp(&right.module.to_ascii_lowercase())
            .then_with(|| {
                left.function
                    .to_ascii_lowercase()
                    .cmp(&right.function.to_ascii_lowercase())
            })
            .then_with(|| left.ordinal.cmp(&right.ordinal))
    });
    print!("{}", render_api_inventory(&rows));
    ExitCode::SUCCESS
}

/// A staged, read-only compatibility report. Each stage has its own result; a passing early stage
/// never implies a later one passed. No guest instructions run here.
fn xbox_stages(path: &Path, _options: &[String]) -> ExitCode {
    let image_path = match locate_title_image(path) {
        Ok(path) => path,
        Err(message) => {
            eprintln!("ARCANE: {message}");
            return ExitCode::FAILURE;
        }
    };
    println!(
        "image: {}",
        arcane_xbox::clean(&image_path.display().to_string())
    );
    let load_options = arcane_xbox::loader::LoadOptions {
        support_search: default_support_dirs(&image_path),
        ..Default::default()
    };
    let loaded = match arcane_xbox::loader::load_path(&image_path, load_options) {
        Ok(loaded) => loaded,
        Err(error) => {
            println!("A PARSE: BLOCKED — {error}");
            for stage in [
                "B MAP", "C RELOC", "D IAT", "E TLS", "F ENTRY", "G GDK", "H GFX", "I ASSET",
                "J RENDER",
            ] {
                println!("{stage}: NOT RUN — earlier stage failed");
            }
            return ExitCode::FAILURE;
        }
    };

    println!(
        "A PARSE: READY — PE32+ accepted, {} section(s)",
        loaded.sections.len()
    );
    println!(
        "B MAP: READY — base 0x{:x}, image 0x{:x}, {} mapped section byte(s)",
        loaded.image_base, loaded.image_size, loaded.mapped_bytes
    );
    let relocations = &loaded.relocations;
    println!(
        "C RELOC: {} — {} applied ({} HIGHLOW, {} DIR64), delta {:+}, {} unsupported",
        if relocations.all_supported() {
            "READY"
        } else {
            "PARTIAL"
        },
        relocations.applied(),
        relocations.highlow,
        relocations.dir64,
        relocations.delta,
        relocations.unsupported.len()
    );
    println!(
        "D IAT: {} — {} bound ({} to shipped-DLL exports), {} partial, {} unresolved across {} module(s); support: {} image(s), {} bound, {} unresolved",
        if loaded.all_imports_resolved() {
            "READY"
        } else {
            "PARTIAL"
        },
        loaded.imports.bound,
        loaded.imports.guest_exports,
        loaded.imports.partial,
        loaded.imports.unresolved,
        loaded.imports.modules.len(),
        loaded.support.images.len(),
        loaded.support.bound(),
        loaded.support.unresolved()
    );
    for skip in &loaded.support.skipped {
        println!("  support {} skipped: {}", skip.module, skip.reason);
    }
    if let Some(tls) = &loaded.tls {
        let slots = loaded.read_guest_u64(loaded.teb + 0x58).unwrap_or(0);
        let block = if slots == 0 {
            0
        } else {
            loaded
                .read_guest_u64(slots + u64::from(tls.index) * 8)
                .unwrap_or(0)
        };
        println!(
            "E TLS: {} — index {} at 0x{:x}, {} byte template, {} callback(s), TEB slot block 0x{:x}",
            if block != 0 { "PARTIAL" } else { "BLOCKED" },
            tls.index,
            tls.index_slot,
            tls.template_len,
            tls.callbacks.len(),
            block
        );
    } else {
        println!("E TLS: NOT PRESENT — the image has no TLS directory");
    }
    println!(
        "F ENTRY: {} — entry 0x{:x}, executable={}, imports_resolved={} (title and support), unresolved={}; this command does not execute",
        if loaded.startable() { "READY" } else { "BLOCKED" },
        loaded.entry,
        loaded.entry_executable(),
        loaded.all_imports_resolved(),
        loaded.unresolved_imports()
    );
    let gdk = arcane_xbox::gdk::Gdk::new(
        0,
        loaded.heap.start,
        usize::try_from(loaded.heap.len).unwrap_or(usize::MAX),
    );
    let mut dispatch = arcane_xbox::dispatch::XboxDispatch::new(gdk);
    let installed = dispatch.install(&loaded, &mut Interpreter::new());
    println!(
        "G GDK: {} — {} host handler(s), {} guest export(s), {} import(s) without a provider",
        if installed.skipped == 0 {
            "PARTIAL"
        } else {
            "BLOCKED"
        },
        installed.registered,
        installed.guest_exports,
        installed.skipped
    );
    // This command is intentionally static: it installs handlers but executes no guest code.
    // GameInput is therefore reported as implemented-but-not-exercised, never as a created
    // object. The real-title evidence is recorded in docs/gta6-runtime-status.md.
    let gameinput_symbols: Vec<_> = loaded
        .imports
        .symbols
        .iter()
        .filter(|symbol| arcane_xbox::gdk::normalize_module(&symbol.module) == "gameinput")
        .collect();
    let gameinput_bound = gameinput_symbols
        .iter()
        .filter(|symbol| symbol.status == arcane_xbox::imports::ImportStatus::Bound)
        .count();
    let gameinput_stage = if gameinput_symbols.is_empty() {
        "NOT PRESENT — the title imports no GameInput export"
    } else if gameinput_bound == gameinput_symbols.len() {
        "PARTIAL — legacy v0 empty-device provider bound; this static command executes no guest code"
    } else {
        "BLOCKED — one or more GameInput imports have no provider"
    };
    println!(
        "G-INPUT: {gameinput_stage} ({} import(s), {gameinput_bound} bound)",
        gameinput_symbols.len()
    );
    let d3d_symbols: Vec<_> = loaded
        .imports
        .symbols
        .iter()
        .filter(|symbol| arcane_xbox::gdk::normalize_module(&symbol.module) == "d3d12_xs")
        .collect();
    let d3d_bound = d3d_symbols
        .iter()
        .filter(|symbol| symbol.status == arcane_xbox::imports::ImportStatus::Bound)
        .count();
    println!(
        "H GFX: BLOCKED — {} d3d12_xs import(s), {d3d_bound} bound device/policy handler(s), {} unresolved; this static command executes no guest code, so this does not report device creation",
        d3d_symbols.len(),
        d3d_symbols.len().saturating_sub(d3d_bound)
    );
    let package = scan_package(image_path.parent().unwrap_or(Path::new(".")));
    println!(
        "I ASSET: PARTIAL — {} RPF package(s), {} PE file(s) discovered read-only{}; this static command opens no archive. Native start performs one bounded read-only decode (mesh, meta, PSIN or RBF0) and reports READY or BLOCKED",
        package.rpf,
        package.pe,
        if package.truncated {
            " (scan capped)"
        } else {
            ""
        }
    );
    println!("J RENDER: BLOCKED — depends on H (graphics device) and a sustained guest run");
    println!("K START: NOT RUN — static inspection does not execute guest code");
    // The gate is `all_imports_resolved`, which covers the title and every support image, so the
    // verdict must report the same totals rather than only the title's table.
    println!(
        "verdict: execution has not reached game startup; earliest full-boot blockers are D ({} unresolved + {} partial imports across the title and its support images) and G/H",
        loaded.unresolved_imports(),
        loaded.imports.partial + loaded.support.partial()
    );
    ExitCode::SUCCESS
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct PackageScan {
    rpf: usize,
    pe: usize,
    truncated: bool,
}

/// Counts package files without reading their contents. The walk is depth- and entry-bounded,
/// skips AppleDouble `._*` sidecars and symlinks, and never touches a file's payload. This keeps
/// the staged report honest about assets that live in the package's versioned subdirectory.
fn scan_package(root: &Path) -> PackageScan {
    const MAX_DEPTH: usize = 4;
    const MAX_ENTRIES: usize = 4096;
    let mut scan = PackageScan::default();
    let mut pending = vec![(root.to_path_buf(), 0_usize)];
    let mut seen = 0_usize;
    while let Some((folder, depth)) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            seen = seen.saturating_add(1);
            if seen > MAX_ENTRIES {
                scan.truncated = true;
                return scan;
            }
            let path = entry.path();
            if path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("._"))
            {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_symlink() {
                continue;
            }
            if kind.is_dir() {
                if depth < MAX_DEPTH {
                    pending.push((path, depth + 1));
                }
                continue;
            }
            let extension = path
                .extension()
                .and_then(|extension| extension.to_str())
                .unwrap_or_default();
            if extension.eq_ignore_ascii_case("rpf") {
                scan.rpf = scan.rpf.saturating_add(1);
            } else if extension.eq_ignore_ascii_case("exe") || extension.eq_ignore_ascii_case("dll")
            {
                scan.pe = scan.pe.saturating_add(1);
            }
        }
    }
    scan
}

fn inspect(path: &Path) -> ExitCode {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) => {
            eprintln!("ARCANE: cannot read {}: {error}", path.display());
            return ExitCode::FAILURE;
        }
    };
    let bytes = if elvora_self::is_container(&bytes) {
        match elvora_self::unwrap(&bytes) {
            Ok(bytes) => bytes,
            Err(error) => {
                eprintln!("ARCANE: {}: {error}", path.display());
                return ExitCode::FAILURE;
            }
        }
    } else {
        bytes
    };
    let info = match ElfInfo::parse(&bytes) {
        Ok(info) => info,
        Err(error) => {
            eprintln!("ARCANE: {}: {error}", path.display());
            return ExitCode::FAILURE;
        }
    };
    println!("file: {}", path.display());
    println!("entry: 0x{:x}", info.entry);
    println!("program headers: {}", info.program_headers.len());
    println!("dynamic entries: {}", info.dynamic.len());
    println!("relocations: {}", info.relocations.len());
    println!("sce import libraries: {}", info.sce_import_libraries.len());
    println!("sce import functions: {}", info.sce_imports.len());
    ExitCode::SUCCESS
}

/// A complete control-channel exercise: hello, initialize, ready, one job, finished. The
/// launcher will use this over an inherited fd; stdin/stdout here makes the state machine
/// executable and testable before the Swift transport lands.
fn session(options: &[String]) -> ExitCode {
    if !options.is_empty() {
        eprintln!("ARCANE: session takes no arguments; the launcher supplies paths");
        return ExitCode::from(2);
    }
    let info = engine_info();
    let hello = Hello::new(info.clone());
    if let Err(error) = write_message(&hello) {
        eprintln!("ARCANE: {error}");
        return ExitCode::FAILURE;
    }
    let mut line = String::new();
    let mut input = io::stdin().lock();
    // Bound the allocation before decode_line sees the line. A peer cannot make the engine
    // allocate an arbitrarily large string just by omitting a newline.
    if let Err(error) = input
        .by_ref()
        .take(MAX_LINE_BYTES as u64 + 2)
        .read_line(&mut line)
    {
        let _ = write_message(&Fault {
            code: "transport".to_owned(),
            message: format!("cannot read initialize: {error}"),
        });
        eprintln!("ARCANE: cannot read initialize: {error}");
        return ExitCode::FAILURE;
    }
    let initialize: Initialize = match decode_line(&line) {
        Ok(initialize) => initialize,
        Err(error) => {
            let _ = write_message(&Fault {
                code: "invalid_initialize".to_owned(),
                message: error.to_string(),
            });
            eprintln!("ARCANE: invalid initialize: {error}");
            return ExitCode::FAILURE;
        }
    };
    let mut state = Session::new();
    let ready = match state.initialize(&initialize, info, hello.capabilities) {
        Ok(ready) => ready,
        Err(error) => {
            let _ = write_message(&Fault {
                code: "invalid_initialize".to_owned(),
                message: error.to_string(),
            });
            eprintln!("ARCANE: {error}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(error) = write_message(&ready) {
        eprintln!("ARCANE: {error}");
        return ExitCode::FAILURE;
    }

    let job_id = format!("job-{}", initialize.session_id);
    let root = PathBuf::from(&initialize.game_root);
    let hinted_image = Path::new(&initialize.image);
    let image = if hinted_image.is_absolute() {
        hinted_image.to_path_buf()
    } else {
        root.join(hinted_image)
    };
    let config = EngineConfig {
        max_frames: initialize.max_frames,
        width: initialize.width,
        height: initialize.height,
        image_sha256: Some(initialize.image_sha256.clone()),
        ..EngineConfig::new(image, root)
    };
    let mut engine = match Engine::open(config) {
        Ok(engine) => engine,
        Err(error) => {
            return finished(&job_id, "failed", 0, &error.to_string());
        }
    };
    let log = LogLine {
        level: "info".to_owned(),
        target: "engine".to_owned(),
        message: "image verified and loaded".to_owned(),
    };
    if let Err(error) = write_message(&log) {
        eprintln!("ARCANE: {error}");
        return ExitCode::FAILURE;
    }
    let progress = Progress {
        job_id: job_id.clone(),
        sequence: 1,
        phase: "running".to_owned(),
        completed: 0,
        total: 1,
        message: "engine loaded".to_owned(),
    };
    if let Err(error) = write_message(&progress) {
        eprintln!("ARCANE: {error}");
        return ExitCode::FAILURE;
    }
    match engine.run(&mut Hle::new()) {
        Ok(run) => finished(
            &job_id,
            "succeeded",
            engine.frames(),
            &format!(
                "rip=0x{:x} rax=0x{:x} imports={}",
                run.result.state.rip,
                run.result.state.rax(),
                run.bound_imports
            ),
        ),
        Err(error) => finished(&job_id, "failed", 0, &error.to_string()),
    }
}

fn write_message<T: serde::Serialize>(message: &T) -> Result<(), String> {
    let line = encode_line(message).map_err(|error| error.to_string())?;
    let mut stdout = io::stdout().lock();
    stdout
        .write_all(line.as_bytes())
        .and_then(|_| stdout.flush())
        .map_err(|error| error.to_string())
}

fn finished(job_id: &str, outcome: &str, frames: u64, detail: &str) -> ExitCode {
    if let Err(error) = write_message(&Finished {
        job_id: job_id.to_owned(),
        outcome: outcome.to_owned(),
        frames,
        detail: detail.to_owned(),
    }) {
        eprintln!("ARCANE: {error}");
        return ExitCode::FAILURE;
    }
    if outcome == "succeeded" {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn run(path: &Path, options: &[String]) -> ExitCode {
    let mut root = path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let mut frames = 1_u32;
    let mut present = false;
    let mut execute: Option<u64> = None;
    let mut strict_imports = false;
    let mut index = 0;
    while index < options.len() {
        match options[index].as_str() {
            "--root" => {
                index += 1;
                let Some(value) = options.get(index) else {
                    eprintln!("ARCANE: --root needs a directory");
                    return ExitCode::from(2);
                };
                root = PathBuf::from(value);
            }
            "--frames" => {
                index += 1;
                let Some(value) = options.get(index).and_then(|value| value.parse().ok()) else {
                    eprintln!("ARCANE: --frames needs a number");
                    return ExitCode::from(2);
                };
                frames = value;
            }
            "--execute" => {
                index += 1;
                let Some(value) = options.get(index).and_then(|value| value.parse().ok()) else {
                    eprintln!("ARCANE: --execute needs a positive instruction count");
                    return ExitCode::from(2);
                };
                if value == 0 {
                    eprintln!("ARCANE: --execute needs a positive instruction count");
                    return ExitCode::from(2);
                }
                execute = Some(value);
            }
            "--present" => present = true,
            "--strict-imports" => strict_imports = true,
            other => {
                eprintln!("ARCANE: unknown option {other}");
                return ExitCode::from(2);
            }
        }
        index += 1;
    }

    let mut config = EngineConfig {
        max_frames: frames,
        ..EngineConfig::new(path, root)
    };
    if let Some(limit) = execute {
        config.max_instructions = limit;
    }
    let width = config.width;
    let height = config.height;
    let mut engine = match Engine::open(config) {
        Ok(engine) => engine,
        Err(error) => {
            eprintln!("ARCANE: {error}");
            return ExitCode::FAILURE;
        }
    };
    #[cfg(not(target_os = "macos"))]
    if present {
        eprintln!("ARCANE: --present needs macOS Metal");
        return ExitCode::FAILURE;
    }
    #[cfg(target_os = "macos")]
    let mut presenter = if present {
        match open_runtime_presenter(width, height) {
            Ok(presenter) => Some(presenter),
            Err(error) => {
                eprintln!("ARCANE: cannot open the presenter window: {error}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        None
    };
    let mut hle = Hle::new();
    let (builtin, data) = if strict_imports {
        (0, 0)
    } else {
        let handlers = arcane_hle::ps5::register_builtins(&mut hle);
        let canary = match engine.map_stack_chk_guard(arcane_hle::ps5::STACK_CHK_GUARD_VALUE) {
            Ok(address) => address,
            Err(error) => {
                eprintln!("ARCANE: cannot map the __stack_chk_guard object: {error}");
                return ExitCode::FAILURE;
            }
        };
        let data = arcane_hle::ps5::register_data_builtins(&mut hle, canary);
        (handlers, data)
    };
    if !strict_imports {
        let mut real = 0_usize;
        let mut traps = 0_usize;
        for entry in &engine.image().imports {
            let name = arcane_hle::ImportName::from_sce(&entry.import);
            if hle.has_provider(&name) {
                real += 1;
            } else {
                traps += 1;
            }
        }
        println!(
            "imports: {real} bound ({builtin} built-in handler(s), {data} data export(s)), {traps} diagnostic trap(s); traps are not providers"
        );
    }
    #[cfg(target_os = "macos")]
    let mut window_closed = false;
    #[cfg(target_os = "macos")]
    let run_result = match presenter.as_mut() {
        Some(presenter) => {
            let sink = |frame: &arcane_platform::gpu::Framebuffer| {
                if !presenter.pump_events() {
                    window_closed = true;
                    return Ok(());
                }
                presenter
                    .present(frame.pixels())
                    .map(|_| ())
                    .map_err(|error| error.to_string())
            };
            if strict_imports {
                engine.run_with_frame_sink(&mut hle, sink)
            } else {
                engine
                    .run_with_unresolved_traps_and_frame_sink(&mut hle, sink)
                    .map(|trap_run| trap_run.run)
            }
        }
        None => {
            if strict_imports {
                engine.run(&mut hle)
            } else {
                engine
                    .run_with_unresolved_traps(&mut hle)
                    .map(|trap_run| trap_run.run)
            }
        }
    };
    #[cfg(not(target_os = "macos"))]
    let run_result = if strict_imports {
        engine.run(&mut hle)
    } else {
        engine
            .run_with_unresolved_traps(&mut hle)
            .map(|trap_run| trap_run.run)
    };
    #[cfg(target_os = "macos")]
    if let Some(presenter) = presenter.as_mut() {
        if let Err(error) = presenter.wait_all() {
            eprintln!("ARCANE: presenter failed: {error}");
            return ExitCode::FAILURE;
        }
    }
    match run_result {
        Ok(run) => {
            let memory = engine.memory_stats();
            println!("entry: 0x{:x}", engine.image().entry);
            println!("rip: 0x{:x}", run.result.state.rip);
            println!(
                "rax: 0x{:x} ({})",
                run.result.state.rax(),
                run.result.state.rax()
            );
            println!("instructions: {}", run.result.instructions);
            println!("bound imports: {}", run.bound_imports);
            println!(
                "guest memory: reserved={} committed={} writable={} host_pages={}",
                memory.reserved_bytes,
                memory.committed_bytes,
                memory.writable_bytes,
                memory.committed_host_pages
            );
            println!("frame: {}x{}", run.frame.width(), run.frame.height());
            if strict_imports {
                println!("imports: {} bound, 0 diagnostic trap(s)", run.bound_imports);
            }
            #[cfg(target_os = "macos")]
            if let Some(presenter) = &presenter {
                let stats = presenter.stats();
                println!("presented frames: {}", stats.presented);
                println!("dropped frames: {}", stats.dropped);
                println!("window closed early: {window_closed}");
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("ARCANE: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(target_os = "macos")]
struct XboxWindowPresenter {
    presenter: MetalPresenter,
    sink: Arc<arcane_xbox::gdk::XboxFrameSink>,
    /// Latest frame not yet shown. It is kept across drawable misses and retried on the next
    /// refresh instead of being silently lost.
    pending: Option<arcane_xbox::gdk::XboxPresentedFrame>,
    presented: u64,
    /// Frames lost before display: a pending frame replaced by a newer one or failed to present.
    dropped: u64,
    last_size: Option<(u32, u32)>,
    closed: bool,
}

#[cfg(target_os = "macos")]
impl XboxWindowPresenter {
    fn open(backend: Arc<MetalBackend>, title: String) -> Result<Self, String> {
        let config = MetalPresenterConfig {
            width: 1280,
            height: 720,
            title,
            vsync: true,
            activate_application: true,
        };
        let presenter = MetalPresenter::new(backend, &config).map_err(|error| error.to_string())?;
        Ok(Self {
            presenter,
            sink: Arc::new(arcane_xbox::gdk::XboxFrameSink::new()),
            pending: None,
            presented: 0,
            dropped: 0,
            last_size: None,
            closed: false,
        })
    }

    /// Pump AppKit, then present the newest frame that `PresentX` delivered. Returns `Ok(false)`
    /// when the user closed the window. A frame that cannot be presented yet stays pending and
    /// is retried on the next refresh; only a replaced or failed pending frame counts as dropped.
    fn refresh(&mut self) -> Result<bool, String> {
        if self.closed {
            return Ok(false);
        }
        if !self.presenter.pump_events() {
            self.closed = true;
            return Ok(false);
        }
        if let Some(frame) = self.sink.take_latest() {
            if self.pending.is_some() {
                self.dropped = self.dropped.saturating_add(1);
            }
            self.pending = Some(frame);
        }
        if let Some(frame) = self.pending.take() {
            let outcome =
                match self
                    .presenter
                    .present_frame(frame.width, frame.height, &frame.pixels)
                {
                    Ok(outcome) => outcome,
                    Err(error) => {
                        self.dropped = self.dropped.saturating_add(1);
                        return Err(error.to_string());
                    }
                };
            if outcome.presented {
                self.presented = self.presented.saturating_add(1);
                self.last_size = Some((frame.width, frame.height));
            } else {
                self.pending = Some(frame);
            }
        }
        Ok(true)
    }

    fn wait_all(&mut self) -> Result<(), String> {
        self.presenter.wait_all().map_err(|error| error.to_string())
    }
}

#[cfg(target_os = "macos")]
fn open_runtime_presenter(width: u32, height: u32) -> Result<MetalPresenter, String> {
    let backend = MetalBackend::initialize().map_err(|error| error.to_string())?;
    let config = MetalPresenterConfig {
        width,
        height,
        title: "ARCANE - runtime software frame".to_owned(),
        vsync: true,
        activate_application: true,
    };
    MetalPresenter::new(Arc::new(backend), &config).map_err(|error| error.to_string())
}

/// Builds a tiny bare ELF in memory and runs it through the same runtime. This proves the
/// binary is useful without a game dump and gives the launcher a deterministic install check.
fn selftest() -> ExitCode {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let folder =
        std::env::temp_dir().join(format!("ARCANE-selftest-{}-{stamp}", std::process::id()));
    if let Err(error) = std::fs::create_dir_all(folder.join("game")) {
        eprintln!("ARCANE: cannot create selftest folder: {error}");
        return ExitCode::FAILURE;
    }
    let image = folder.join("game/eboot.elf");
    if let Err(error) = std::fs::write(&image, tiny_fixture()) {
        eprintln!("ARCANE: cannot write selftest image: {error}");
        let _ = std::fs::remove_dir_all(&folder);
        return ExitCode::FAILURE;
    }
    let result = run(
        &image,
        &[
            "--root".to_owned(),
            folder.join("game").display().to_string(),
        ],
    );
    let _ = std::fs::remove_dir_all(&folder);
    result
}

fn tiny_fixture() -> Vec<u8> {
    let mut bytes = vec![0_u8; 0x200];
    bytes[..4].copy_from_slice(b"\x7fELF");
    bytes[4] = 2;
    bytes[5] = 1;
    bytes[6] = 1;
    bytes[16..18].copy_from_slice(&0xfe10_u16.to_le_bytes());
    bytes[18..20].copy_from_slice(&0x3e_u16.to_le_bytes());
    bytes[20..24].copy_from_slice(&1_u32.to_le_bytes());
    bytes[24..32].copy_from_slice(&0x1000_u64.to_le_bytes());
    bytes[32..40].copy_from_slice(&0x40_u64.to_le_bytes());
    bytes[52..54].copy_from_slice(&64_u16.to_le_bytes());
    bytes[54..56].copy_from_slice(&56_u16.to_le_bytes());
    bytes[56..58].copy_from_slice(&1_u16.to_le_bytes());
    let header = 0x40;
    bytes[header..header + 4].copy_from_slice(&1_u32.to_le_bytes());
    bytes[header + 4..header + 8].copy_from_slice(&7_u32.to_le_bytes());
    bytes[header + 8..header + 16].copy_from_slice(&0x100_u64.to_le_bytes());
    bytes[header + 16..header + 24].copy_from_slice(&0x1000_u64.to_le_bytes());
    bytes[header + 32..header + 40].copy_from_slice(&6_u64.to_le_bytes());
    bytes[header + 40..header + 48].copy_from_slice(&6_u64.to_le_bytes());
    bytes[0x100..0x106].copy_from_slice(&[0xb8, 42, 0, 0, 0, 0xf4]);
    bytes
}

#[cfg(test)]
mod api_inventory_tests {
    use super::*;
    use arcane_xbox::imports::{BindingKind, ImportStatus, ImportSymbol};

    fn symbol(
        module: &str,
        name: Option<&str>,
        ordinal: Option<u16>,
        slot: u64,
        binding: BindingKind,
        status: ImportStatus,
    ) -> ImportSymbol {
        ImportSymbol {
            module: module.to_owned(),
            name: name.map(str::to_owned),
            ordinal,
            slot,
            token: None,
            probe: false,
            binding,
            status,
        }
    }

    #[test]
    fn a_guest_export_is_attributed_to_the_shipped_dll() {
        let row = api_inventory_row(&symbol(
            "msvcp140.dll",
            Some("exception_ctor"),
            None,
            0x1_4000_1234,
            BindingKind::GuestExport,
            ImportStatus::Bound,
        ));
        assert_eq!(row.binding, "guest-export");
        assert_eq!(row.state, "bound");
        assert_eq!(row.provider, "guest-dll");
        assert_eq!(row.function, "exception_ctor");
    }

    #[test]
    fn a_host_stub_is_attributed_to_its_provider_module() {
        let row = api_inventory_row(&symbol(
            "xgameruntime.dll",
            Some("XGameRuntimeInitialize"),
            None,
            0x1_5000_0000,
            BindingKind::HostStub,
            ImportStatus::Bound,
        ));
        assert_eq!(row.binding, "host-stub");
        assert_eq!(row.provider, "xgameruntime.dll");
    }

    #[test]
    fn a_partial_or_unresolved_import_is_never_promoted_to_a_provider() {
        let partial = api_inventory_row(&symbol(
            "xmem.dll",
            Some("XMemAlloc"),
            None,
            0x1_5000_0100,
            BindingKind::HostStub,
            ImportStatus::Partial("default attributes only".to_owned()),
        ));
        assert_eq!(partial.state, "partial");
        assert_eq!(partial.provider, "partial");
        let unresolved = api_inventory_row(&symbol(
            "xgameruntime.dll",
            Some("XGameSaveInitialize"),
            None,
            0,
            BindingKind::Unbound,
            ImportStatus::Unresolved("no handler".to_owned()),
        ));
        assert_eq!(unresolved.state, "unresolved");
        assert_eq!(unresolved.provider, "unsupported");
        assert_eq!(unresolved.binding, "unbound");
    }

    #[test]
    fn missing_and_invalid_modules_have_distinct_providers() {
        let missing = api_inventory_row(&symbol(
            "chad.dll",
            Some("ChadInit"),
            None,
            0,
            BindingKind::Unbound,
            ImportStatus::MissingModule,
        ));
        assert_eq!(missing.provider, "missing");
        assert_eq!(missing.state, "missing-module");
        let invalid = api_inventory_row(&symbol(
            "kernel32.dll",
            None,
            Some(9),
            0,
            BindingKind::Unbound,
            ImportStatus::Invalid("the thunk is unreadable".to_owned()),
        ));
        assert_eq!(invalid.provider, "invalid");
        assert_eq!(invalid.state, "invalid");
        assert_eq!(invalid.function, "<ordinal 9>");
        assert_eq!(invalid.ordinal, Some(9));
    }

    #[test]
    fn the_table_is_tsv_with_comment_delimited_summaries() {
        let rows: Vec<ApiInventoryRow> = vec![
            api_inventory_row(&symbol(
                "b.dll",
                Some("Missing"),
                None,
                0,
                BindingKind::Unbound,
                ImportStatus::Unresolved("no handler".to_owned()),
            )),
            api_inventory_row(&symbol(
                "a.dll",
                Some("Present"),
                None,
                0x1234,
                BindingKind::HostStub,
                ImportStatus::Bound,
            )),
        ];
        let text = render_api_inventory(&rows);
        let mut lines = text.lines();
        assert_eq!(
            lines.next(),
            Some("module\tfunction\tordinal\tslot\tbinding\tstate\tprovider\tclass\timage")
        );
        assert_eq!(
            lines.next(),
            Some("b.dll\tMissing\t\t\tunbound\tunresolved\tunsupported\t\ttitle")
        );
        assert_eq!(
            lines.next(),
            Some("a.dll\tPresent\t\t0x1234\thost-stub\tbound\ta.dll\thost-stub\ttitle")
        );
        assert!(text.contains("# summary\n#state\tcount\n"));
        assert!(text.contains("#bound\t1\n"));
        assert!(text.contains("#unresolved\t1\n"));
        assert!(text.contains("# unresolved-by-module\n#module\tunresolved\tbound\n"));
        assert!(text.contains("#b.dll\t1\t0\n"));
        // Every non-comment line must be the same 7-field table shape (9 columns).
        for line in text.lines().filter(|line| !line.starts_with('#')) {
            assert_eq!(line.split('\t').count(), 9, "ragged TSV row: {line}");
        }
    }

    #[test]
    fn provider_classes_follow_the_bound_provider_module() {
        let class = |module: &str, binding, status| {
            api_inventory_row(&symbol(module, Some("F"), None, 0, binding, status)).provider_class
        };
        use arcane_xbox::imports::{BindingKind, ImportStatus};
        let bound = ImportStatus::Bound;
        assert_eq!(
            class("xgameruntime.dll", BindingKind::HostStub, bound.clone()),
            "gdk-hle"
        );
        assert_eq!(
            class("kernel32.dll", BindingKind::HostStub, bound.clone()),
            "windows-hle"
        );
        assert_eq!(
            class("AcpHal.dll", BindingKind::HostStub, bound.clone()),
            "host-stub"
        );
        assert_eq!(
            class("other.dll", BindingKind::GuestExport, bound.clone()),
            "guest-dll"
        );
        assert_eq!(
            class(
                "kernel32.dll",
                BindingKind::Unbound,
                ImportStatus::Unresolved("no handler".to_owned())
            ),
            ""
        );
    }

    #[test]
    fn bad_options_are_rejected_with_exit_two() {
        let code = parse_api_inventory_options(&["--nonsense".to_owned()]).unwrap_err();
        assert_eq!(code, 2);
        let missing = parse_api_inventory_options(&["--support-dir".to_owned()]).unwrap_err();
        assert_eq!(missing, 2);
    }
}

#[cfg(test)]
mod package_scan_tests {
    use super::*;

    #[test]
    fn finds_assets_in_a_versioned_subdirectory_without_reading_payloads() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "elvora-package-scan-{}-{stamp}",
            std::process::id()
        ));
        let versioned = root.join("GTA6.Xbox.v1");
        std::fs::create_dir_all(versioned.join("nested")).expect("fixture dirs");
        std::fs::write(root.join("game_scarlett_master.exe"), b"PE").expect("exe");
        std::fs::write(versioned.join("data.rpf"), b"RPF").expect("rpf");
        std::fs::write(versioned.join("._data.rpf"), b"sidecar").expect("sidecar");
        std::fs::write(versioned.join("support.dll"), b"PE").expect("dll");
        std::fs::write(versioned.join("nested").join("extra.rpf"), b"RPF").expect("nested rpf");
        std::fs::write(versioned.join("notes.txt"), b"ignored").expect("text");

        let scan = scan_package(&root);
        assert_eq!(scan.rpf, 2);
        assert_eq!(scan.pe, 2);
        assert!(!scan.truncated);
        std::fs::remove_dir_all(&root).expect("cleanup");
    }
}

#[cfg(all(test, target_os = "macos"))]
mod gpu_present_tests {
    use super::*;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn presenter_options_parse_defaults_and_overrides() {
        let defaults = parse_gpu_present_options(&[]).expect("defaults");
        assert_eq!(defaults.frames, 0);
        assert_eq!(defaults.width, 640);
        assert_eq!(defaults.height, 360);
        assert!(defaults.vsync);

        let parsed = parse_gpu_present_options(&strings(&[
            "--frames",
            "5",
            "--width",
            "320",
            "--height",
            "180",
            "--no-vsync",
            "--title",
            "Test Window",
        ]))
        .expect("overrides");
        assert_eq!(parsed.frames, 5);
        assert_eq!(parsed.width, 320);
        assert_eq!(parsed.height, 180);
        assert!(!parsed.vsync);
        assert_eq!(parsed.title, "Test Window");
    }

    #[test]
    fn presenter_options_reject_bad_values() {
        for arguments in [
            strings(&["--frames"]),
            strings(&["--frames", "-1"]),
            strings(&["--frames", "1000001"]),
            strings(&["--width", "0"]),
            strings(&["--height", "4097"]),
            strings(&["--title"]),
            strings(&["--title", ""]),
            strings(&["--unknown"]),
        ] {
            assert!(
                parse_gpu_present_options(&arguments).is_err(),
                "{arguments:?} must be rejected"
            );
        }
    }
}
