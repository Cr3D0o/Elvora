//! App-level Part 6 probe: extract one real GTA VI RDNA shader directly from the title's
//! `shaders.rpf`, translate the selected image-copy operation group to MSL, compile it with
//! Apple's Metal compiler, dispatch it on an ARCANE command queue, and read back the destination
//! texture. The running title stops before requesting shaders, so this is an actual asset shader
//! exercised by Elvora's app diagnostic and shared Metal backend, not a guest asset request or a
//! title-requested draw. No game file is written.

use crate::graphics::{translate_gta_image_copy, RdnaProgram, TranslateError};
use crate::shader::read_gta_shader;
use arcane_platform::gpu::{
    MetalBackend, MetalResourceStorage, MetalTextureSpec, MetalTextureType,
};
use arcane_platform::shader_cache::{ShaderDeviceIdentity, ShaderIdentity, ShaderStage};
use std::path::Path;

/// The MSL entry point emitted by [`translate_gta_image_copy`].
pub const ENTRY: &str = "arcane_gta_image_copy";
/// Identity of the translated-MSL artifact. Bump this when the emitted source contract changes.
const MSL_CACHE_CONFIG: &str = "metal:msl3.1:gta-image-copy-msl:v2";
const WIDTH: u32 = 16;
const HEIGHT: u32 = 16;
const TILE: u32 = 8;

/// Negative app diagnostic: mutate one real image-load word and prove the translator refuses it
/// before Metal sees any source. The archive is still the actual GTA VI shader page.
pub fn run_unsupported(archive: &Path) -> Result<String, String> {
    let shader = read_gta_shader(archive).map_err(|error| format!("shader asset: {error}"))?;
    let mut words = shader.words.clone();
    let index = 7_usize;
    let word = 0xDEAD_BEEF_u32;
    if let Some(slot) = words.get_mut(index) {
        *slot = word;
    } else {
        return Err("the real shader body has no image-load slot to mutate".to_owned());
    }
    let program = RdnaProgram::parse(&words).map_err(|error| format!("RDNA container: {error}"))?;
    match translate_gta_image_copy(&program) {
        Err(TranslateError::Unsupported { index, word }) => Ok(format!(
            "index={index} word=0x{word:08x} msl=NotCompiled pipeline=NotCreated"
        )),
        Err(error) => Err(format!("unexpected translator error: {error}")),
        Ok(_) => {
            Err("the mutated unsupported shader was translated instead of rejected".to_owned())
        }
    }
}

fn cache_identity(metal: &MetalBackend, words: &[u32]) -> Result<ShaderIdentity, String> {
    let info = metal.info();
    let mut source = Vec::with_capacity(words.len().saturating_mul(4));
    for word in words {
        source.extend_from_slice(&word.to_le_bytes());
    }
    ShaderIdentity::new(
        &source,
        ENTRY,
        ShaderStage::Compute,
        ShaderDeviceIdentity {
            registry_id: metal.device().registry_id(),
            name: info.name,
            unified_memory: info.unified_memory,
            max_buffer_length: info.max_buffer_length,
        },
        MSL_CACHE_CONFIG,
    )
    .map_err(|error| format!("shader cache identity: {error}"))
}

/// Runs the selected real GTA VI shader through ARCANE's existing Metal backend. Returns a
/// single-line report suitable for `S SHADER`; every failure is explicit and no fallback is used.
///
/// The persistent artifact is the translated MSL, not a compiled Metal pipeline. A cache hit skips
/// the RDNA translation step only; Apple's Metal compiler still runs for the returned source.
pub fn run(metal: &MetalBackend, archive: &Path) -> Result<String, String> {
    let shader = read_gta_shader(archive).map_err(|error| format!("shader asset: {error}"))?;
    let program =
        RdnaProgram::parse(&shader.words).map_err(|error| format!("RDNA container: {error}"))?;
    let cache = metal.persistent_shader_cache();
    let identity = cache.and_then(|_| cache_identity(metal, &shader.words).ok());
    let mut msl_cache_hit = false;
    let mut cache_bytes = 0_usize;
    let mut cache_store = "Skipped";
    let invalidate_cached_msl = || {
        if let (Some(cache), Some(identity)) = (cache, identity.as_ref()) {
            cache.invalidate(identity);
        }
    };

    let mut cached_msl = None;
    if let (Some(cache), Some(identity)) = (cache, identity.as_ref()) {
        if let Some(path) = cache.lookup(identity) {
            match std::fs::read(&path)
                .ok()
                .and_then(|bytes| String::from_utf8(bytes).ok())
            {
                Some(msl) => {
                    msl_cache_hit = true;
                    cache_bytes = msl.len();
                    cached_msl = Some(msl);
                }
                None => cache.invalidate(identity),
            }
        }
    }

    let pipeline = if let Some(cached) = cached_msl {
        match metal.compile_compute_pipeline(&cached, ENTRY) {
            Ok(pipeline) => pipeline,
            Err(_) => {
                // A stale or incompatible translated artifact must not fail the probe. Remove it
                // and rebuild from the real RDNA input.
                if let (Some(cache), Some(identity)) = (cache, identity.as_ref()) {
                    cache.invalidate(identity);
                }
                msl_cache_hit = false;
                let msl = translate_gta_image_copy(&program)
                    .map_err(|error| format!("translator: {error}"))?;
                let pipeline = metal
                    .compile_compute_pipeline(&msl, ENTRY)
                    .map_err(|error| format!("Metal compiler/pipeline: {error}"))?;
                if let (Some(cache), Some(identity)) = (cache, identity.as_ref()) {
                    cache_store = match cache.store(identity, msl.as_bytes()) {
                        Ok(_) => "Stored",
                        Err(_) => "Error",
                    };
                    cache_bytes = msl.len();
                }
                pipeline
            }
        }
    } else {
        let msl =
            translate_gta_image_copy(&program).map_err(|error| format!("translator: {error}"))?;
        let pipeline = metal
            .compile_compute_pipeline(&msl, ENTRY)
            .map_err(|error| format!("Metal compiler/pipeline: {error}"))?;
        // Store only source that Metal accepted. A failed compile never poisons the cache.
        if let (Some(cache), Some(identity)) = (cache, identity.as_ref()) {
            cache_store = match cache.store(identity, msl.as_bytes()) {
                Ok(_) => "Stored",
                Err(_) => "Error",
            };
            cache_bytes = msl.len();
        }
        pipeline
    };

    let spec = MetalTextureSpec {
        texture_type: MetalTextureType::D2,
        width: WIDTH,
        height: HEIGHT,
        depth: 1,
        mip_levels: 1,
        array_length: 1,
        sample_count: 1,
        pixel_format: metal::MTLPixelFormat::RGBA8Unorm,
        storage: MetalResourceStorage::Shared,
        render_target: false,
        shader_write: false,
    };
    let source = metal
        .allocate_texture(&spec)
        .map_err(|error| format!("source texture: {error}"))?;
    let mut destination_spec = spec;
    destination_spec.shader_write = true;
    let destination = metal
        .allocate_texture(&destination_spec)
        .map_err(|error| format!("destination texture: {error}"))?;

    // The real shader loads component 0 and replicates it into all four output components. Use a
    // deterministic red ramp so a wrong texture binding, channel, or scalar offset cannot pass.
    let mut pixels = vec![0_u8; (WIDTH * HEIGHT * 4) as usize];
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let at = ((y * WIDTH + x) * 4) as usize;
            let red = 1 + ((x + y * WIDTH) % 255) as u8;
            pixels[at..at + 4].copy_from_slice(&[red, 200, 100, 255]);
        }
    }
    source
        .upload_rgba8(&pixels)
        .map_err(|error| format!("source upload: {error}"))?;
    let queue = metal
        .create_command_queue()
        .map_err(|error| format!("command queue: {error}"))?;

    let first = metal
        .run_compute_image_copy_on(
            &queue,
            &pipeline,
            &source,
            &destination,
            (TILE, TILE),
            (0, 0),
        )
        .map_err(|error| format!("zero-offset dispatch: {error}"))?;
    let mut readback = vec![0_u8; (WIDTH * HEIGHT * 4) as usize];
    destination
        .read_rgba8(&mut readback)
        .map_err(|error| format!("zero-offset readback: {error}"))?;
    let expected = pixels[0];
    let expected = [expected, expected, expected, expected];
    if first.pixel != expected {
        invalidate_cached_msl();
        return Err(format!(
            "readback pixel {:?} does not equal the translated shader's expected {:?}",
            first.pixel, expected
        ));
    }
    let second_at = ((2 * WIDTH + 3) * 4) as usize;
    let second_expected = pixels[second_at];
    let second = [
        readback[second_at],
        readback[second_at + 1],
        readback[second_at + 2],
        readback[second_at + 3],
    ];
    if second != [second_expected; 4] {
        invalidate_cached_msl();
        return Err(format!(
            "second readback pixel {:?} does not equal the translated shader's expected {:?}",
            second, [second_expected; 4]
        ));
    }

    // `v_lshl_add_u32` shifts s5/s6 by three before adding the thread coordinate. Exercise that
    // expression with a synthetic nonzero tile offset; this proves the emitted coordinate path,
    // not an unknown value from the title's descriptor state.
    let offset_run = metal
        .run_compute_image_copy_on(
            &queue,
            &pipeline,
            &source,
            &destination,
            (TILE, TILE),
            (1, 1),
        )
        .map_err(|error| format!("offset dispatch: {error}"))?;
    destination
        .read_rgba8(&mut readback)
        .map_err(|error| format!("offset readback: {error}"))?;
    let offset_at = ((8 * WIDTH + 8) * 4) as usize;
    let offset_expected = pixels[offset_at];
    let offset = [
        readback[offset_at],
        readback[offset_at + 1],
        readback[offset_at + 2],
        readback[offset_at + 3],
    ];
    if offset != [offset_expected; 4] {
        invalidate_cached_msl();
        return Err(format!(
            "offset readback pixel {:?} does not equal the translated shader's expected {:?}",
            offset, [offset_expected; 4]
        ));
    }
    if readback[0..4] != expected {
        invalidate_cached_msl();
        return Err("the zero-offset result was overwritten by the offset dispatch".to_owned());
    }

    Ok(format!(
        "source={} shader={} hash=0x{:016x} stage=compute record=0x{:X} code=0x{:X} words={} msl=Compiled msl_cache={} cache_bytes={} cache_store={} pipeline=Created queue=Created dispatch={} pixel={:?} second={:?} offset={} offset_pixel={:?}",
        archive
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("shaders.rpf"),
        shader.identity,
        shader.hash,
        shader.record_offset,
        shader.code_offset,
        shader.words.len(),
        if msl_cache_hit { "Hit" } else { "Miss" },
        cache_bytes,
        cache_store,
        first.status.label(),
        first.pixel,
        second,
        offset_run.status.label(),
        offset,
    ))
}
