//! The thin native window shell for Elvora: Open Road.
//!
//! On macOS the game opens a real AppKit window through the `objc` runtime,
//! paints the RGBA framebuffer through a `CALayer`/`CGImage`, and polls key
//! events on the main thread. Other platforms fall back to a headless run.

use crate::render::Renderer;
use crate::sim::Game;
use std::path::Path;

pub struct WindowOptions<'a> {
    pub frames: Option<u64>,
    pub dump: Option<&'a Path>,
}

#[cfg(not(target_os = "macos"))]
pub fn run_window(mut game: Game, options: WindowOptions<'_>) -> Result<(), String> {
    let frames = options.frames.unwrap_or(120);
    eprintln!(
        "Elvora: Open Road: windowed mode needs macOS; running {frames} headless frames instead"
    );
    let mut renderer = Renderer::new(game.view_w as u32, game.view_h as u32);
    for _ in 0..frames {
        let input = game.autopilot_input();
        game.step(input);
        renderer.render(&game);
    }
    if let Some(path) = options.dump {
        let png = crate::png::encode_rgba(renderer.width(), renderer.height(), renderer.pixels());
        std::fs::write(path, png)
            .map_err(|error| format!("could not write {}: {error}", path.display()))?;
    }
    print_summary(&game, frames);
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn print_summary(game: &Game, frames: u64) {
    println!(
        "{{\"title\":\"Elvora: Open Road\",\"version\":\"{}\",\"frames\":{},\"seed\":{},\"score\":{},\"collected\":{},\"ticks\":{},\"checksum\":\"{:016x}\"}}",
        crate::VERSION,
        frames,
        game.seed,
        game.score,
        game.collected,
        game.ticks,
        game.checksum()
    );
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use crate::sim::{Input, FIXED_DT};
    use objc::runtime::{Object, BOOL, NO, YES};
    use objc::{class, msg_send, sel, sel_impl};
    use std::ffi::{c_void, CString};
    use std::time::{Duration, Instant};

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGSize {
        width: f64,
        height: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGRect {
        origin: CGPoint,
        size: CGSize,
    }

    extern "C" {
        fn CFDataCreate(allocator: *const c_void, bytes: *const u8, length: isize)
            -> *const c_void;
        fn CFRelease(value: *const c_void);
        fn CGColorSpaceCreateDeviceRGB() -> *mut c_void;
        fn CGColorSpaceRelease(space: *mut c_void);
        fn CGDataProviderCreateWithCFData(data: *const c_void) -> *mut c_void;
        fn CGDataProviderRelease(provider: *mut c_void);
        fn CGImageCreate(
            width: usize,
            height: usize,
            bits_per_component: usize,
            bits_per_pixel: usize,
            bytes_per_row: usize,
            space: *mut c_void,
            bitmap_info: u32,
            provider: *mut c_void,
            decode: *const f64,
            should_interpolate: u8,
            intent: u32,
        ) -> *mut c_void;
        fn CGImageRelease(image: *mut c_void);
    }

    const NS_WINDOW_STYLE_TITLED: u64 = 1;
    const NS_WINDOW_STYLE_CLOSABLE: u64 = 2;
    const NS_WINDOW_STYLE_MINIATURIZABLE: u64 = 4;
    const NS_BACKING_STORE_BUFFERED: u64 = 2;
    const NS_APPLICATION_ACTIVATION_POLICY_REGULAR: i64 = 0;
    const NS_EVENT_TYPE_KEY_DOWN: u64 = 10;
    const NS_EVENT_TYPE_KEY_UP: u64 = 11;
    const NS_EVENT_MODIFIER_FLAG_COMMAND: u64 = 1 << 20;
    // kCGImageAlphaPremultipliedLast | kCGBitmapByteOrder32Big: RGBA8 bytes.
    const RGBA8_BITMAP_INFO: u32 = 1 | (4 << 12);

    fn nsstring(text: &str) -> Result<*mut Object, String> {
        let c_text =
            CString::new(text).map_err(|_| "window text contains a NUL byte".to_owned())?;
        unsafe {
            let allocated: *mut Object = msg_send![class!(NSString), alloc];
            let string: *mut Object = msg_send![allocated, initWithUTF8String: c_text.as_ptr()];
            if string.is_null() {
                Err("could not create an NSString".to_owned())
            } else {
                Ok(string)
            }
        }
    }

    unsafe fn present_frame(
        layer: *mut Object,
        space: *mut c_void,
        pixels: &[u8],
        width: u32,
        height: u32,
    ) -> Result<(), String> {
        let data = CFDataCreate(std::ptr::null(), pixels.as_ptr(), pixels.len() as isize);
        if data.is_null() {
            return Err("could not copy the frame into a CFData".to_owned());
        }
        let provider = CGDataProviderCreateWithCFData(data);
        CFRelease(data);
        if provider.is_null() {
            return Err("could not create the frame's data provider".to_owned());
        }
        let image = CGImageCreate(
            width as usize,
            height as usize,
            8,
            32,
            width as usize * 4,
            space,
            RGBA8_BITMAP_INFO,
            provider,
            std::ptr::null(),
            0,
            0,
        );
        CGDataProviderRelease(provider);
        if image.is_null() {
            return Err("could not create the frame's CGImage".to_owned());
        }
        let _: () = msg_send![layer, setContents: image as *mut Object];
        let _: () = msg_send![class!(CATransaction), flush];
        CGImageRelease(image);
        Ok(())
    }

    unsafe fn event_date() -> *mut Object {
        msg_send![class!(NSDate), dateWithTimeIntervalSinceNow: 0.0f64]
    }

    pub fn run_window(mut game: Game, options: WindowOptions<'_>) -> Result<(), String> {
        let width = game.view_w.round().max(1.0) as u32;
        let height = game.view_h.round().max(1.0) as u32;
        let mut renderer = Renderer::new(width, height);

        let setup = objc::rc::autoreleasepool(
            || -> Result<(usize, usize, usize, usize, usize), String> {
                unsafe {
                    let app: *mut Object = msg_send![class!(NSApplication), sharedApplication];
                    if app.is_null() {
                        return Err("AppKit returned no NSApplication".to_owned());
                    }
                    let _: () = msg_send![app, setActivationPolicy: NS_APPLICATION_ACTIVATION_POLICY_REGULAR];
                    let _: () = msg_send![app, finishLaunching];

                    let view_rect = CGRect {
                        origin: CGPoint { x: 0.0, y: 0.0 },
                        size: CGSize {
                            width: f64::from(width),
                            height: f64::from(height),
                        },
                    };
                    let window_alloc: *mut Object = msg_send![class!(NSWindow), alloc];
                    let style = NS_WINDOW_STYLE_TITLED
                        | NS_WINDOW_STYLE_CLOSABLE
                        | NS_WINDOW_STYLE_MINIATURIZABLE;
                    let window: *mut Object = msg_send![
                        window_alloc,
                        initWithContentRect: view_rect
                        styleMask: style
                        backing: NS_BACKING_STORE_BUFFERED
                        defer: NO
                    ];
                    if window.is_null() {
                        return Err("AppKit could not create the game window".to_owned());
                    }
                    let title = nsstring(crate::TITLE)?;
                    let _: () = msg_send![window, setTitle: title];
                    let _: () = msg_send![window, setReleasedWhenClosed: NO];

                    let view_alloc: *mut Object = msg_send![class!(NSView), alloc];
                    let view: *mut Object = msg_send![view_alloc, initWithFrame: view_rect];
                    let layer_alloc: *mut Object = msg_send![class!(CALayer), alloc];
                    let layer: *mut Object = msg_send![layer_alloc, init];
                    if view.is_null() || layer.is_null() {
                        return Err("AppKit could not create the game view".to_owned());
                    }
                    let _: () = msg_send![layer, setFrame: view_rect];
                    let _: () = msg_send![layer, setContentsGravity: nsstring("resize")?];
                    let _: () = msg_send![view, setLayer: layer];
                    let _: () = msg_send![view, setWantsLayer: YES];
                    let _: () = msg_send![window, setContentView: view];
                    let _: () = msg_send![window, center];
                    let _: () =
                        msg_send![window, makeKeyAndOrderFront: std::ptr::null_mut::<Object>()];
                    let _: () = msg_send![app, activateIgnoringOtherApps: YES];
                    let mode = nsstring("kCFRunLoopDefaultMode")?;
                    let color_space = CGColorSpaceCreateDeviceRGB();
                    if color_space.is_null() {
                        return Err("CoreGraphics could not create an RGB colour space".to_owned());
                    }
                    Ok((
                        app as usize,
                        window as usize,
                        layer as usize,
                        mode as usize,
                        color_space as usize,
                    ))
                }
            },
        )?;
        let (app, window, layer, mode, color_space) = (
            setup.0 as *mut Object,
            setup.1 as *mut Object,
            setup.2 as *mut Object,
            setup.3 as *mut Object,
            setup.4 as *mut c_void,
        );
        let mut keys = [false; 128];
        let mut accumulator = 0.0f32;
        let mut last_time = Instant::now();
        let mut next_frame = Instant::now();
        let mut frames_done = 0u64;
        let frame_interval = Duration::from_micros(16_667);

        renderer.render(&game);
        loop {
            let mut restart = false;
            let now = Instant::now();
            let elapsed = (now - last_time).as_secs_f32().clamp(0.0, 0.1);
            last_time = now;

            let should_quit = objc::rc::autoreleasepool(|| unsafe {
                for _ in 0..64 {
                    let date = event_date();
                    let event: *mut Object = msg_send![
                        app,
                        nextEventMatchingMask: u64::MAX
                        untilDate: date
                        inMode: mode
                        dequeue: YES
                    ];
                    if event.is_null() {
                        break;
                    }
                    let event_type: u64 = msg_send![event, type];
                    match event_type {
                        NS_EVENT_TYPE_KEY_DOWN => {
                            let code: u16 = msg_send![event, keyCode];
                            let flags: u64 = msg_send![event, modifierFlags];
                            if (code as usize) < keys.len() {
                                let was_down = keys[code as usize];
                                keys[code as usize] = true;
                                if !was_down {
                                    if code == 53
                                        || (code == 12
                                            && flags & NS_EVENT_MODIFIER_FLAG_COMMAND != 0)
                                    {
                                        return true;
                                    }
                                    if code == 15 {
                                        restart = true;
                                    }
                                }
                            }
                        }
                        NS_EVENT_TYPE_KEY_UP => {
                            let code: u16 = msg_send![event, keyCode];
                            if (code as usize) < keys.len() {
                                keys[code as usize] = false;
                            }
                        }
                        _ => {
                            let _: () = msg_send![app, sendEvent: event];
                        }
                    }
                }
                let visible: BOOL = msg_send![window, isVisible];
                visible == NO
            });
            if should_quit {
                break;
            }

            if restart {
                game.restart();
                accumulator = 0.0;
            }

            let forward = keys[13] || keys[126];
            let backward = keys[1] || keys[125];
            let left = keys[0] || keys[123];
            let right = keys[2] || keys[124];
            let input = Input {
                throttle: match (forward, backward) {
                    (true, false) => 1.0,
                    (false, true) => -1.0,
                    _ => 0.0,
                },
                steer: match (left, right) {
                    (true, false) => -1.0,
                    (false, true) => 1.0,
                    _ => 0.0,
                },
                handbrake: keys[49],
            };

            accumulator += elapsed;
            let mut steps = 0;
            while accumulator >= FIXED_DT && steps < 8 {
                game.step(input);
                accumulator -= FIXED_DT;
                steps += 1;
            }
            if steps == 8 {
                accumulator = 0.0;
            }

            renderer.render(&game);
            let presented = objc::rc::autoreleasepool(|| unsafe {
                present_frame(
                    layer,
                    color_space,
                    renderer.pixels(),
                    renderer.width(),
                    renderer.height(),
                )
            });
            if let Err(error) = presented {
                eprintln!("Elvora: Open Road: {error}");
                break;
            }
            frames_done += 1;
            if let Some(limit) = options.frames {
                if frames_done >= limit {
                    break;
                }
            }
            next_frame += frame_interval;
            let now = Instant::now();
            if next_frame > now {
                std::thread::sleep(next_frame - now);
            } else {
                next_frame = now;
            }
        }

        if let Some(path) = options.dump {
            let png =
                crate::png::encode_rgba(renderer.width(), renderer.height(), renderer.pixels());
            std::fs::write(path, png)
                .map_err(|error| format!("could not write {}: {error}", path.display()))?;
        }

        unsafe {
            let _: () = msg_send![window, orderOut: std::ptr::null_mut::<Object>()];
            CGColorSpaceRelease(color_space);
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
pub fn run_window(game: Game, options: WindowOptions<'_>) -> Result<(), String> {
    macos::run_window(game, options)
}
