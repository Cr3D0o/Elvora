//! Command-line entry point for Elvora: Open Road.
//!
//! Run with no arguments to open the playable window. Use `--headless` for
//! deterministic automated renders and `--dump` for a PNG screenshot.

use elvora_openroad::render::Renderer;
use elvora_openroad::sim::Game;
use elvora_openroad::window::{run_window, WindowOptions};
use elvora_openroad::{TITLE, VERSION};
use std::path::PathBuf;
use std::process::ExitCode;

struct Options {
    seed: u64,
    width: u32,
    height: u32,
    headless: Option<u64>,
    dump: Option<PathBuf>,
    frames: Option<u64>,
}

fn usage() -> &'static str {
    "Elvora: Open Road — an original native Rust title by Elvora\n\nUSAGE:\n  elvora-openroad [OPTIONS]\n\nOPTIONS:\n  --seed <u64>        City seed (default 6)\n  --width <u32>       Window / render width (default 960)\n  --height <u32>      Window / render height (default 540)\n  --headless <frames> Simulate and render N frames without a window; prints one JSON line\n  --dump <path.png>   Write the last rendered frame as an RGBA PNG\n  --frames <n>        Windowed mode: close automatically after N presented frames\n  -h, --help          Show this help and exit\n\nCONTROLS:\n  W / Up              Accelerate\n  S / Down            Brake / reverse\n  A / Left, D / Right Steer\n  Space               Handbrake\n  R                   Restart the route\n  Esc / Cmd-Q         Quit\n\nGOAL:\n  Drive through all 12 glowing beacons in the neon city. Any route counts.\n"
}

fn parse_u64(value: &str, name: &str) -> Result<u64, String> {
    value
        .parse::<u64>()
        .map_err(|_| format!("{name} needs a non-negative integer, got '{value}'"))
}

fn parse_u32(value: &str, name: &str) -> Result<u32, String> {
    value
        .parse::<u32>()
        .map_err(|_| format!("{name} needs a non-negative integer, got '{value}'"))
}

fn parse_args() -> Result<Option<Options>, String> {
    let mut options = Options {
        seed: 6,
        width: 960,
        height: 540,
        headless: None,
        dump: None,
        frames: None,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print!("{}", usage());
                return Ok(None);
            }
            "--seed" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--seed needs a value".to_owned())?;
                options.seed = parse_u64(&value, "--seed")?;
            }
            "--width" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--width needs a value".to_owned())?;
                options.width = parse_u32(&value, "--width")?;
            }
            "--height" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--height needs a value".to_owned())?;
                options.height = parse_u32(&value, "--height")?;
            }
            "--headless" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--headless needs a frame count".to_owned())?;
                options.headless = Some(parse_u64(&value, "--headless")?);
            }
            "--dump" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--dump needs a PNG path".to_owned())?;
                options.dump = Some(PathBuf::from(value));
            }
            "--frames" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--frames needs a value".to_owned())?;
                options.frames = Some(parse_u64(&value, "--frames")?);
            }
            other => {
                return Err(format!("unknown option '{other}'"));
            }
        }
    }
    if options.width < 160 || options.width > 7680 || options.height < 90 || options.height > 4320 {
        return Err("width must be 160..=7680 and height must be 90..=4320".to_owned());
    }
    if let Some(frames) = options.frames {
        if frames == 0 {
            return Err("--frames must be at least 1".to_owned());
        }
    }
    Ok(Some(options))
}

fn frame_checksum(pixels: &[u8]) -> u64 {
    let mut hash = 0xCBF2_9CE4_8422_2325u64;
    for &byte in pixels {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    }
    hash
}

fn main() -> ExitCode {
    let options = match parse_args() {
        Ok(Some(options)) => options,
        Ok(None) => return ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("elvora-openroad: {error}\n\n{}", usage());
            return ExitCode::from(2);
        }
    };
    let view_w = options.width as f32;
    let view_h = options.height as f32;
    let mut game = Game::new(options.seed, view_w, view_h);

    if let Some(frames) = options.headless {
        let mut renderer = Renderer::new(options.width, options.height);
        if frames == 0 {
            renderer.render(&game);
        }
        for _ in 0..frames {
            let input = game.autopilot_input();
            game.step(input);
            renderer.render(&game);
        }
        if let Some(path) = &options.dump {
            let image = elvora_openroad::png::encode_rgba(
                renderer.width(),
                renderer.height(),
                renderer.pixels(),
            );
            if let Err(error) = std::fs::write(path, image) {
                eprintln!(
                    "elvora-openroad: could not write {}: {error}",
                    path.display()
                );
                return ExitCode::from(1);
            }
        }
        println!(
            "{{\"title\":\"{TITLE}\",\"version\":\"{VERSION}\",\"frames\":{frames},\"seed\":{},\"score\":{},\"collected\":{},\"ticks\":{},\"checksum\":\"{:016x}\",\"frame_checksum\":\"{:016x}\"}}",
            game.seed,
            game.score,
            game.collected,
            game.ticks,
            game.checksum(),
            frame_checksum(renderer.pixels())
        );
        return ExitCode::SUCCESS;
    }

    let window_options = WindowOptions {
        frames: options.frames,
        dump: options.dump.as_deref(),
    };
    if let Err(error) = run_window(game, window_options) {
        eprintln!("elvora-openroad: {error}");
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}
