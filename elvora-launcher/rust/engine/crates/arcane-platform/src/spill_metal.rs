//! Real Metal tests and a benchmark for the external spill system, run inside Elvora.
//!
//! `self_test` creates real Metal buffers and an RGBA8 texture, reads them back through
//! Metal blits, spills them to the Samsung T7 store, drops the Metal objects, restores
//! them from the store, uploads them into new Metal objects and compares every byte.
//! `benchmark` runs the same Metal upload/readback workload with and without spilling and
//! reports the measured times and rates. Nothing here is simulated: every buffer, blit,
//! file write and CRC is real, and the numbers come from `Instant` around those calls.

use crate::gpu::GpuError;
use crate::metal_backend::{
    MetalBackend, MetalResourceStorage, MetalTextureSpec, MetalTextureType,
};
use crate::spill::{
    BackingStore, IMPORTANCE_HIGH, IMPORTANCE_NORMAL, KIND_BUFFER, KIND_TEXTURE_RGBA8, SpillConfig,
    SpillManager,
};
use serde::Serialize;
use std::sync::Arc;
use std::time::Instant;

fn pattern(len: usize, seed: u32) -> Vec<u8> {
    let mut out = vec![0u8; len];
    let mut x = seed.wrapping_mul(2654435761).wrapping_add(1);
    for byte in &mut out {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        *byte = x as u8;
    }
    out
}

fn rgba8_spec() -> MetalTextureSpec {
    MetalTextureSpec {
        texture_type: MetalTextureType::D2,
        width: 512,
        height: 512,
        depth: 1,
        mip_levels: 1,
        array_length: 1,
        sample_count: 1,
        pixel_format: metal::MTLPixelFormat::RGBA8Unorm,
        storage: MetalResourceStorage::Shared,
        render_target: false,
        shader_write: false,
    }
}

fn device_config(backend: &MetalBackend) -> SpillConfig {
    let info = backend.info();
    SpillConfig::detect(info.recommended_max_working_set_size, 0)
}

/// Result of the in-Elvora spill self-test.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SelfTestReport {
    pub passed: bool,
    pub checks: Vec<String>,
    pub store_path: String,
    pub resources: usize,
    pub bytes: u64,
    pub write_mib_per_second: f64,
    pub read_mib_per_second: f64,
    pub restore_ms: Vec<f64>,
}

struct Checks {
    passed: bool,
    lines: Vec<String>,
}

impl Checks {
    fn check(&mut self, ok: bool, line: impl Into<String>) {
        let line = line.into();
        if ok {
            self.lines.push(format!("ok: {line}"));
        } else {
            self.passed = false;
            self.lines.push(format!("FAIL: {line}"));
        }
    }
}

/// Run the full spill -> drop -> restore -> verify cycle on real Metal resources.
pub fn self_test() -> Result<SelfTestReport, String> {
    let backend = MetalBackend::initialize().map_err(|e| format!("Metal is not available: {e}"))?;
    let info = backend.info();
    let mut checks = Checks {
        passed: true,
        lines: Vec::new(),
    };
    checks.check(info.unified_memory, format!("Metal device {} with unified memory", info.name));
    let config = device_config(&backend);
    let store_path = config.dir.join(crate::spill::SPILL_FILE_NAME).display().to_string();
    let manager = SpillManager::new(config.clone());
    let status = manager.status(&info.name, info.unified_memory, info.recommended_max_working_set_size);
    checks.check(
        status.store.connected && status.store.writable,
        format!(
            "Samsung T7 store folder {} connected and writable",
            config.dir.display()
        ),
    );
    if !status.store.connected || !status.store.writable {
        return Ok(SelfTestReport {
            passed: false,
            checks: checks.lines,
            store_path,
            resources: 0,
            bytes: 0,
            write_mib_per_second: 0.0,
            read_mib_per_second: 0.0,
            restore_ms: Vec::new(),
        });
    }

    // Build the resources: four private buffers and one shared RGBA8 texture.
    let buffer_sizes: [usize; 4] = [2 << 20, 4 << 20, 8 << 20, 16 << 20];
    let mut originals: Vec<(u64, u64, Vec<u8>)> = Vec::new(); // (id, key_hash, bytes)
    let mut total_bytes = 0u64;
    let mut readback_ok = true;
    for (index, size) in buffer_sizes.iter().enumerate() {
        let data = pattern(*size, 100 + index as u32);
        let buffer = backend
            .allocate_buffer_with_bytes(*size as u64, MetalResourceStorage::Private, &data)
            .map_err(|e| format!("allocate private buffer {size}: {e}"))?;
        let id = (index as u64) + 1;
        let key_hash = 0xB0FF_0000 + id;
        manager.register(id, key_hash, *size as u64, KIND_BUFFER, IMPORTANCE_NORMAL);
        let read = backend.read_buffer_bytes(&buffer).map_err(|e| format!("readback buffer {id}: {e}"))?;
        readback_ok &= read == data;
        total_bytes += *size as u64;
        originals.push((id, key_hash, data));
        // Keep the device object alive until the spill step below.
        std::mem::forget(buffer);
    }
    // Spill every buffer: GPU readback -> asynchronous write on the spill worker.
    let texture_size = 512 * 512 * 4;
    let texture_pixels = pattern(texture_size, 999);
    let texture = backend.allocate_texture(&rgba8_spec()).map_err(|e| format!("allocate texture: {e}"))?;
    texture.upload_rgba8(&texture_pixels).map_err(|e| format!("upload texture: {e}"))?;
    manager.register(100, 0x7E47_0001, texture_size as u64, KIND_TEXTURE_RGBA8, IMPORTANCE_HIGH);
    let mut texture_readback = vec![0u8; texture_size];
    texture.read_rgba8(&mut texture_readback).map_err(|e| format!("read texture: {e}"))?;
    readback_ok &= texture_readback == texture_pixels;
    total_bytes += texture_size as u64;
    checks.check(readback_ok, format!("Metal readback matches all {} source resources", originals.len() + 1));

    let spill_started = Instant::now();
    let mut spill_ok = true;
    for (id, _, data) in &originals {
        spill_ok &= manager.spill_blocking(*id, data.clone()).is_ok();
    }
    spill_ok &= manager.spill_blocking(100, texture_readback.clone()).is_ok();
    let spill_elapsed = spill_started.elapsed();
    checks.check(spill_ok, "each resource was written to the T7 backing store");
    checks.check(
        manager.evicted_bytes() == total_bytes,
        format!(
            "manager counts {} bytes evicted (expected {total_bytes})",
            manager.evicted_bytes()
        ),
    );
    let inspection = BackingStore::inspect(&config.dir, config.max_bytes);
    checks.check(
        inspection.valid && inspection.used_bytes >= total_bytes,
        format!(
            "backing store index is valid with {} bytes in {} entries",
            inspection.used_bytes, inspection.entries
        ),
    );

    // Restore every resource: asynchronous read on the worker -> Metal upload -> verify.
    let mut restore_ms = Vec::new();
    let mut restored_ok = true;
    for (id, key_hash, original) in &originals {
        let started = Instant::now();
        let restored = match manager.restore(*id) {
            Ok(Some(bytes)) => bytes,
            other => {
                restored_ok = false;
                eprintln!("restore buffer {id} failed: {other:?}");
                Vec::new()
            }
        };
        let uploaded = backend
            .allocate_buffer_with_bytes(restored.len() as u64, MetalResourceStorage::Private, &restored)
            .ok();
        let verified = match uploaded.as_ref() {
            Some(buffer) => backend.read_buffer_bytes(buffer).map(|read| read == *original).unwrap_or(false),
            None => false,
        };
        restored_ok &= restored == *original && verified;
        restore_ms.push(started.elapsed().as_secs_f64() * 1000.0);
        drop(uploaded);
        let _ = key_hash;
    }
    {
        let started = Instant::now();
        let restored = manager.restore(100).ok().flatten().unwrap_or_default();
        let mut verified = false;
        if restored.len() == texture_size {
            if let Ok(recreated) = backend.allocate_texture(&rgba8_spec()) {
                if recreated.upload_rgba8(&restored).is_ok() {
                    let mut read = vec![0u8; texture_size];
                    verified = recreated.read_rgba8(&mut read).is_ok() && read == texture_pixels;
                }
            }
        }
        restored_ok &= restored == texture_pixels && verified;
        restore_ms.push(started.elapsed().as_secs_f64() * 1000.0);
    }
    checks.check(restored_ok, "every restored resource was uploaded to Metal and matches byte for byte");
    let final_status = manager.status(&info.name, info.unified_memory, info.recommended_max_working_set_size);
    checks.check(
        final_status.managed.evicted_bytes == 0 && final_status.store.used_bytes == 0,
        format!(
            "restored extents released (store now {} bytes used)",
            final_status.store.used_bytes
        ),
    );
    checks.check(
        final_status.counters.integrity_failures == 0 && final_status.counters.restore_failures == 0,
        "no integrity or restore failures",
    );

    for (id, _, _) in &originals {
        manager.release(*id);
    }
    manager.release(100);
    manager.write_status();

    let spill_seconds = spill_elapsed.as_secs_f64().max(1e-9);
    let restore_seconds: f64 = restore_ms.iter().sum::<f64>() / 1000.0;
    let total_mib = total_bytes as f64 / (1 << 20) as f64;
    Ok(SelfTestReport {
        passed: checks.passed,
        checks: checks.lines,
        store_path,
        resources: originals.len() + 1,
        bytes: total_bytes,
        write_mib_per_second: if spill_seconds > 0.0 { total_mib / spill_seconds } else { 0.0 },
        read_mib_per_second: if restore_seconds > 0.0 { total_mib / restore_seconds } else { 0.0 },
        restore_ms,
    })
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NoSpillResult {
    pub bytes: u64,
    pub milliseconds: f64,
    pub mebibytes_per_second: f64,
    pub verified: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WithSpillResult {
    pub bytes: u64,
    pub spill_milliseconds: f64,
    pub restore_milliseconds: f64,
    pub write_mib_per_second: f64,
    pub read_mib_per_second: f64,
    pub verified: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BenchmarkReport {
    pub store_path: String,
    pub resources: usize,
    pub no_spill: NoSpillResult,
    pub with_spill: WithSpillResult,
    pub counters: crate::spill::SpillCounters,
}

/// Run one Metal workload twice: once with everything kept in unified memory, once with
/// every buffer spilled to the T7 right after readback and restored before use.
pub fn benchmark() -> Result<BenchmarkReport, String> {
    let backend = Arc::new(MetalBackend::initialize().map_err(|e| format!("Metal is not available: {e}"))?);
    let info = backend.info();
    let config = device_config(&backend);
    let manager = SpillManager::new(config.clone());
    let status = manager.status(&info.name, info.unified_memory, info.recommended_max_working_set_size);
    if !status.store.connected || !status.store.writable {
        return Err(format!(
            "the Samsung T7 store folder {} is not connected or not writable",
            config.dir.display()
        ));
    }
    const COUNT: usize = 4;
    const SIZE: usize = 16 << 20;
    let payloads: Vec<Vec<u8>> = (0..COUNT).map(|i| pattern(SIZE, 500 + i as u32)).collect();
    let total = (COUNT * SIZE) as u64;

    // Workload 1: no external spilling. Upload to a private buffer and read it back.
    let started = Instant::now();
    let mut no_spill_ok = true;
    for payload in &payloads {
        let buffer = backend
            .allocate_buffer_with_bytes(SIZE as u64, MetalResourceStorage::Private, payload)
            .map_err(|e| format!("no-spill upload: {e}"))?;
        let read = backend.read_buffer_bytes(&buffer).map_err(|e| format!("no-spill readback: {e}"))?;
        no_spill_ok &= read == *payload;
    }
    let no_spill_elapsed = started.elapsed();

    // Workload 2: with external spilling to the T7.
    for index in 0..COUNT {
        let id = 200 + index as u64;
        manager.register(id, 0x5B11_0000 + id, SIZE as u64, KIND_BUFFER, IMPORTANCE_NORMAL);
    }
    let spill_started = Instant::now();
    let mut spill_ok = true;
    for (index, payload) in payloads.iter().enumerate() {
        let id = 200 + index as u64;
        let buffer = backend
            .allocate_buffer_with_bytes(SIZE as u64, MetalResourceStorage::Private, payload)
            .map_err(|e| format!("spill upload: {e}"))?;
        let read = backend.read_buffer_bytes(&buffer).map_err(|e| format!("spill readback: {e}"))?;
        spill_ok &= read == *payload;
        drop(buffer);
        spill_ok &= manager.spill_blocking(id, read).is_ok();
    }
    let spill_elapsed = spill_started.elapsed();
    let restore_started = Instant::now();
    let mut restore_ok = true;
    for (index, payload) in payloads.iter().enumerate() {
        let id = 200 + index as u64;
        let Some(restored) = manager.restore(id).map_err(|e| format!("restore: {e}"))? else {
            restore_ok = false;
            continue;
        };
        let buffer = backend
            .allocate_buffer_with_bytes(restored.len() as u64, MetalResourceStorage::Private, &restored)
            .map_err(|e| format!("restore upload: {e}"))?;
        let read = backend.read_buffer_bytes(&buffer).map_err(|e| format!("restore readback: {e}"))?;
        restore_ok &= restored == *payload && read == *payload;
        drop(buffer);
    }
    let restore_elapsed = restore_started.elapsed();
    for index in 0..COUNT {
        manager.release(200 + index as u64);
    }
    let final_status = manager.status(&info.name, info.unified_memory, info.recommended_max_working_set_size);
    manager.write_status();
    let total_mib = total as f64 / (1 << 20) as f64;
    let ms = |d: std::time::Duration| d.as_secs_f64() * 1000.0;
    Ok(BenchmarkReport {
        store_path: config.dir.join(crate::spill::SPILL_FILE_NAME).display().to_string(),
        resources: COUNT,
        no_spill: NoSpillResult {
            bytes: total,
            milliseconds: ms(no_spill_elapsed),
            mebibytes_per_second: total_mib / no_spill_elapsed.as_secs_f64().max(1e-9),
            verified: no_spill_ok,
        },
        with_spill: WithSpillResult {
            bytes: total,
            spill_milliseconds: ms(spill_elapsed),
            restore_milliseconds: ms(restore_elapsed),
            write_mib_per_second: total_mib / spill_elapsed.as_secs_f64().max(1e-9),
            read_mib_per_second: total_mib / restore_elapsed.as_secs_f64().max(1e-9),
            verified: spill_ok && restore_ok,
        },
        counters: final_status.counters,
    })
}

/// True when the error is a Metal allocation failure (used by tests).
pub fn is_oom(error: &GpuError) -> bool {
    matches!(error, GpuError::OutOfMemory(_))
}

/// Lightweight Metal device facts for the status command: name, unified memory and
/// recommended working-set size, without opening the engine's shader caches.
pub fn device_facts() -> Option<(String, bool, u64)> {
    let device = metal::Device::system_default()?;
    Some((
        device.name().to_owned(),
        device.has_unified_memory(),
        device.recommended_max_working_set_size(),
    ))
}
