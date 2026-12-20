//! App-level Part 6 probe: extract one real GTA VI RDNA shader directly from the title's
//! `shaders.rpf`, decode and optimize the selected image-copy operation group to MSL, compile it
//! with Apple's Metal compiler, dispatch it on an ARCANE command queue, and read back the
//! destination texture. The running title stops before requesting shaders, so this is an actual asset shader
//! exercised by Elvora's app diagnostic and shared Metal backend, not a guest asset request or a
//! title-requested draw. No game file is written.

use crate::graphics::{RdnaProgram, TranslateError};
use crate::rdna_opt::optimize_gta_image_copy;
use crate::shader::read_gta_shader;
use arcane_platform::gpu::{
    MetalBackend, MetalResourceStorage, MetalTextureSpec, MetalTextureType,
};
use arcane_platform::shader_cache::{ShaderDeviceIdentity, ShaderIdentity, ShaderStage};
use std::path::Path;

/// The MSL entry point emitted by [`optimize_gta_image_copy`].
pub const ENTRY: &str = "arcane_gta_image_copy";
/// Identity of the optimized-MSL artifact. Bump this when the emitted source contract changes.
const MSL_CACHE_CONFIG: &str = "metal:msl3.1:gta-image-copy-msl:v3";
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
    match optimize_gta_image_copy(&program) {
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
/// The persistent artifact is the optimized MSL, not a compiled Metal pipeline. The RDNA body is
/// decoded and optimized before the cache lookup for validation and metrics; a cache hit reuses
/// the stored source, and Apple's Metal compiler still has to accept it.
pub fn run(metal: &MetalBackend, archive: &Path) -> Result<String, String> {
    let shader = read_gta_shader(archive).map_err(|error| format!("shader asset: {error}"))?;
    let program =
        RdnaProgram::parse(&shader.words).map_err(|error| format!("RDNA container: {error}"))?;
    let optimized =
        optimize_gta_image_copy(&program).map_err(|error| format!("translator: {error}"))?;
    let stats = &optimized.stats;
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
                let pipeline = metal
                    .compile_compute_pipeline(&optimized.msl, ENTRY)
                    .map_err(|error| format!("Metal compiler/pipeline: {error}"))?;
                if let (Some(cache), Some(identity)) = (cache, identity.as_ref()) {
                    cache_store = match cache.store(identity, optimized.msl.as_bytes()) {
                        Ok(_) => "Stored",
                        Err(_) => "Error",
                    };
                    cache_bytes = optimized.msl.len();
                }
                pipeline
            }
        }
    } else {
        let pipeline = metal
            .compile_compute_pipeline(&optimized.msl, ENTRY)
            .map_err(|error| format!("Metal compiler/pipeline: {error}"))?;
        // Store only source that Metal accepted. A failed compile never poisons the cache.
        if let (Some(cache), Some(identity)) = (cache, identity.as_ref()) {
            cache_store = match cache.store(identity, optimized.msl.as_bytes()) {
                Ok(_) => "Stored",
                Err(_) => "Error",
            };
            cache_bytes = optimized.msl.len();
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
        "source={} shader={} hash=0x{:016x} stage=compute record=0x{:X} code=0x{:X} words={} rdna_optimizer=v1 decoded={} emitted={} moves_removed={} waits_folded={} instructions_removed={} coordinate_simplifications={} msl=Compiled msl_cache={} cache_bytes={} cache_store={} pipeline=Created queue=Created dispatch={} pixel={:?} second={:?} offset={} offset_pixel={:?}",
        archive
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("shaders.rpf"),
        shader.identity,
        shader.hash,
        shader.record_offset,
        shader.code_offset,
        shader.words.len(),
        stats.decoded_instructions,
        stats.emitted_instructions,
        stats.moves_removed,
        stats.waits_folded,
        stats.instructions_removed,
        stats.coordinate_simplifications,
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

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::graphics::GTA_IMAGE_COPY_WORDS;
    use arcane_platform::gpu::{MetalResourceStorage, MetalTextureSpec, MetalTextureType};

    #[test]
    fn optimized_msl_compiles_and_dispatches_on_metal() {
        let Ok(metal) = MetalBackend::initialize_in_memory() else {
            eprintln!("skipping optimized-MSL Metal test: this Mac has no Metal device");
            return;
        };
        let program = RdnaProgram::parse(&GTA_IMAGE_COPY_WORDS).expect("real image-copy words");
        let optimized = optimize_gta_image_copy(&program).expect("optimized image copy");
        assert!(
            !optimized.msl.contains("v5")
                && !optimized.msl.contains("v6")
                && !optimized.msl.contains("v7"),
            "optimized MSL must not keep dead vector moves"
        );
        let pipeline = metal
            .compile_compute_pipeline(&optimized.msl, ENTRY)
            .expect("Metal compiles optimized MSL");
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
        let source = metal.allocate_texture(&spec).expect("source texture");
        let mut destination_spec = spec;
        destination_spec.shader_write = true;
        let destination = metal
            .allocate_texture(&destination_spec)
            .expect("destination texture");
        let mut pixels = vec![0_u8; (WIDTH * HEIGHT * 4) as usize];
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                let at = ((y * WIDTH + x) * 4) as usize;
                let red = 1 + ((x + y * WIDTH) % 255) as u8;
                pixels[at..at + 4].copy_from_slice(&[red, 200, 100, 255]);
            }
        }
        source.upload_rgba8(&pixels).expect("source upload");
        let queue = metal.create_command_queue().expect("command queue");
        let first = metal
            .run_compute_image_copy_on(
                &queue,
                &pipeline,
                &source,
                &destination,
                (TILE, TILE),
                (0, 0),
            )
            .expect("zero-offset optimized dispatch");
        assert_eq!(first.pixel, [pixels[0]; 4]);
        let offset_run = metal
            .run_compute_image_copy_on(
                &queue,
                &pipeline,
                &source,
                &destination,
                (TILE, TILE),
                (1, 1),
            )
            .expect("offset optimized dispatch");
        assert!(offset_run.status.is_completed(), "offset dispatch status");
        let mut readback = vec![0_u8; (WIDTH * HEIGHT * 4) as usize];
        destination.read_rgba8(&mut readback).expect("readback");
        let at = ((8 * WIDTH + 8) * 4) as usize;
        let expected = pixels[at];
        assert_eq!(
            &readback[at..at + 4],
            &[expected, expected, expected, expected],
            "the optimized shader writes component 0 through the shifted coordinate"
        );
    }
}
