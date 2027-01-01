//! Device tests of the ambient stand-in: the passes run on the host's
//! D3D12 device (D3DMetal under Wine) through lists the host waits for
//! (`Host::execute`), and their output is compared with a CPU reference.
//! Formats are the ones the stand-in uses in the title: R11G11B10_FLOAT
//! for the light of visible surfaces and the air, R16G16B16A16_FLOAT for
//! the marched in-scatter, R32_UINT for the packed light and the skin
//! fill, and R32_FLOAT for depth.

use super::*;
use windows::Win32::Graphics::Dxgi::Common::*;

fn finish(host: &'static crate::host::Host, list: crate::host::HostList) {
    list.close();
    host.execute(&[&list]);
}

fn new_list(host: &'static crate::host::Host) -> crate::host::HostList {
    host.new_list().expect("a host command list")
}

fn upload(host: &'static crate::host::Host, data: &[u8]) -> ID3D12Resource {
    let (buffer, mapped) = host.upload_buffer(data.len().max(4) as u64).expect("an upload buffer");
    // SAFETY: the upload buffer is mapped for its size; `data` fits.
    if !data.is_empty() {
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), mapped, data.len()) };
    }
    buffer
}

fn readback_buffer(host: &'static crate::host::Host, bytes: u64) -> ID3D12Resource {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes.max(4),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_NONE,
        ..Default::default()
    };
    let mut buffer: Option<ID3D12Resource> = None;
    // SAFETY: plain readback buffer creation.
    unsafe {
        host.device
            .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut buffer)
            .expect("a readback buffer");
    }
    buffer.expect("a readback buffer")
}

fn map_bytes(buffer: &ID3D12Resource, len: usize) -> Vec<u8> {
    let mut mapped = std::ptr::null_mut();
    // SAFETY: the list ran and was waited for; `len` bytes were requested.
    unsafe {
        buffer
            .Map(0, Some(&D3D12_RANGE { Begin: 0, End: len }), Some(&mut mapped))
            .expect("map the readback buffer");
        let bytes = std::slice::from_raw_parts(mapped.cast::<u8>(), len).to_vec();
        buffer.Unmap(0, None);
        bytes
    }
}

/// A device-local UAV buffer holding `data`, left in UNORDERED_ACCESS.
fn uav_with(host: &'static crate::host::Host, data: &[u8]) -> ID3D12Resource {
    let buffer = host.uav_buffer(data.len() as u64).expect("a UAV buffer");
    let staging = upload(host, data);
    let list = new_list(host);
    // SAFETY: an open list; live buffers; the sizes are multiples of 4.
    unsafe {
        list.list.ResourceBarrier(&[crate::host::transition(
            &buffer,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )]);
        list.list.CopyBufferRegion(&buffer, 0, &staging, 0, data.len() as u64);
        list.list.ResourceBarrier(&[crate::host::transition(
            &buffer,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )]);
    }
    finish(host, list);
    buffer
}

fn read_buffer(host: &'static crate::host::Host, buffer: &ID3D12Resource, len: u64) -> Vec<u8> {
    let back = readback_buffer(host, len);
    let list = new_list(host);
    // SAFETY: an open list; live buffers; the source is in UNORDERED_ACCESS.
    unsafe {
        list.list.ResourceBarrier(&[crate::host::transition(
            buffer,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
        list.list.CopyBufferRegion(&back, 0, buffer, 0, len);
        list.list.ResourceBarrier(&[crate::host::transition(
            buffer,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )]);
    }
    finish(host, list);
    map_bytes(&back, len as usize)
}

fn tex_desc(
    dim: D3D12_RESOURCE_DIMENSION,
    width: u64,
    height: u32,
    depth: u16,
    format: DXGI_FORMAT,
) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: dim,
        Alignment: 0,
        Width: width,
        Height: height,
        DepthOrArraySize: depth,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    }
}

/// A texture with unordered access, left in UNORDERED_ACCESS.
fn texture_uav(host: &'static crate::host::Host, desc: &D3D12_RESOURCE_DESC) -> ID3D12Resource {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut texture: Option<ID3D12Resource> = None;
    // SAFETY: plain texture creation on the default heap.
    unsafe {
        host.device
            .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, D3D12_RESOURCE_STATE_COMMON, None, &mut texture)
            .expect("a texture");
    }
    let texture = texture.expect("a texture");
    let list = new_list(host);
    // SAFETY: an open list; a live texture.
    unsafe {
        list.list.ResourceBarrier(&[crate::host::transition(
            &texture,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )]);
    }
    finish(host, list);
    texture
}

fn row_pitch(width: u32, bytes_per_texel: u32) -> u32 {
    (width * bytes_per_texel).div_ceil(256) * 256
}

/// Writes `pixels` (all slices, rows in order, no padding) into `texture`,
/// left in UNORDERED_ACCESS.
fn write_texture(
    host: &'static crate::host::Host,
    texture: &ID3D12Resource,
    desc: &D3D12_RESOURCE_DESC,
    bytes_per_texel: u32,
    pixels: &[u8],
) {
    let w = desc.Width as u32;
    let h = desc.Height;
    let volume = desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    let depth = if volume { u32::from(desc.DepthOrArraySize) } else { 1 };
    let slices = if volume { 1 } else { u32::from(desc.DepthOrArraySize) };
    let layers = if volume { depth } else { slices };
    let pitch = row_pitch(w, bytes_per_texel);
    let layer_bytes = pitch * h;
    let layer_stride = if volume { layer_bytes } else { layer_bytes.next_multiple_of(512) };
    let total = layer_stride as usize * layers as usize;
    let mut staged = vec![0u8; total];
    for layer in 0..layers {
        for y in 0..h {
            let src = ((layer * h + y) * w * bytes_per_texel) as usize;
            let dst = (layer * layer_stride + y * pitch) as usize;
            staged[dst..dst + (w * bytes_per_texel) as usize]
                .copy_from_slice(&pixels[src..src + (w * bytes_per_texel) as usize]);
        }
    }
    let staging = upload(host, &staged);
    let list = new_list(host);
    // SAFETY: an open list; live resources; footprints within the staging buffer.
    unsafe {
        list.list.ResourceBarrier(&[crate::host::transition(
            texture,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )]);
        let copies = if volume { 1 } else { slices };
        for i in 0..copies {
            let src = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&staging),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: u64::from(i * layer_stride),
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: desc.Format,
                            Width: w,
                            Height: h,
                            Depth: if volume { depth } else { 1 },
                            RowPitch: pitch,
                        },
                    },
                },
            };
            let dst = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: i },
            };
            list.list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
        }
        list.list.ResourceBarrier(&[crate::host::transition(
            texture,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )]);
    }
    finish(host, list);
}

/// Reads `pixels` (all slices, rows in order, no padding) from `texture`,
/// left in UNORDERED_ACCESS.
fn read_texture(
    host: &'static crate::host::Host,
    texture: &ID3D12Resource,
    desc: &D3D12_RESOURCE_DESC,
    bytes_per_texel: u32,
    pixels: &mut [u8],
) {
    let w = desc.Width as u32;
    let h = desc.Height;
    let volume = desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    let depth = if volume { u32::from(desc.DepthOrArraySize) } else { 1 };
    let slices = if volume { 1 } else { u32::from(desc.DepthOrArraySize) };
    let layers = if volume { depth } else { slices };
    let pitch = row_pitch(w, bytes_per_texel);
    let layer_bytes = pitch * h;
    let layer_stride = if volume { layer_bytes } else { layer_bytes.next_multiple_of(512) };
    let total = layer_stride as usize * layers as usize;
    let back = readback_buffer(host, total as u64);
    let list = new_list(host);
    // SAFETY: an open list; live resources; footprints within the readback buffer.
    unsafe {
        list.list.ResourceBarrier(&[crate::host::transition(
            texture,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
        let copies = if volume { 1 } else { slices };
        for i in 0..copies {
            let src = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: i },
            };
            let dst = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&back),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: u64::from(i * layer_stride),
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: desc.Format,
                            Width: w,
                            Height: h,
                            Depth: if volume { depth } else { 1 },
                            RowPitch: pitch,
                        },
                    },
                },
            };
            list.list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
        }
        list.list.ResourceBarrier(&[crate::host::transition(
            texture,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )]);
    }
    finish(host, list);
    let bytes = map_bytes(&back, total);
    for layer in 0..layers {
        for y in 0..h {
            let src = (layer * layer_stride + y * pitch) as usize;
            let dst = ((layer * h + y) * w * bytes_per_texel) as usize;
            pixels[dst..dst + (w * bytes_per_texel) as usize]
                .copy_from_slice(&bytes[src..src + (w * bytes_per_texel) as usize]);
        }
    }
}

struct Heap {
    heap: ID3D12DescriptorHeap,
    step: u32,
    next: u32,
}

impl Heap {
    fn new(host: &'static crate::host::Host, count: u32) -> Self {
        // SAFETY: plain heap creation.
        let heap = unsafe {
            host.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: count,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
        }
        .expect("a descriptor heap");
        // SAFETY: a plain query.
        let step = unsafe { host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
        Self { heap, step, next: 0 }
    }

    fn slot(&mut self) -> (D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_GPU_DESCRIPTOR_HANDLE) {
        let i = self.next;
        self.next += 1;
        // SAFETY: within the heap's count.
        unsafe {
            (
                D3D12_CPU_DESCRIPTOR_HANDLE {
                    ptr: self.heap.GetCPUDescriptorHandleForHeapStart().ptr + (i * self.step) as usize,
                },
                D3D12_GPU_DESCRIPTOR_HANDLE {
                    ptr: self.heap.GetGPUDescriptorHandleForHeapStart().ptr + u64::from(i * self.step),
                },
            )
        }
    }
}

fn uav_view(
    host: &'static crate::host::Host,
    texture: &ID3D12Resource,
    desc: &D3D12_RESOURCE_DESC,
    cpu: D3D12_CPU_DESCRIPTOR_HANDLE,
) {
    let volume = desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    let layers = u32::from(desc.DepthOrArraySize);
    let view = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: desc.Format,
        ViewDimension: if volume { D3D12_UAV_DIMENSION_TEXTURE3D } else { D3D12_UAV_DIMENSION_TEXTURE2DARRAY },
        Anonymous: if volume {
            D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Texture3D: D3D12_TEX3D_UAV { MipSlice: 0, FirstWSlice: 0, WSize: layers },
            }
        } else {
            D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Texture2DArray: D3D12_TEX2D_ARRAY_UAV {
                    MipSlice: 0,
                    FirstArraySlice: 0,
                    ArraySize: layers,
                    PlaneSlice: 0,
                },
            }
        },
    };
    // SAFETY: a live texture and a slot of a shader-visible heap.
    unsafe { host.device.CreateUnorderedAccessView(texture, None::<&ID3D12Resource>, Some(&view), cpu) };
}

fn srv_view(
    host: &'static crate::host::Host,
    texture: &ID3D12Resource,
    format: DXGI_FORMAT,
    cpu: D3D12_CPU_DESCRIPTOR_HANDLE,
) {
    let view = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, PlaneSlice: 0, ResourceMinLODClamp: 0.0 },
        },
    };
    // SAFETY: a live texture and a slot of a shader-visible heap.
    unsafe { host.device.CreateShaderResourceView(texture, Some(&view), cpu) };
}

struct Fixture {
    host: &'static crate::host::Host,
    pass: Pass,
}

impl Fixture {
    fn new() -> Option<Self> {
        let host = crate::host::host()?;
        let pass = make(&host.device, |b| host.uav_buffer(b)).ok()?;
        Some(Self { host, pass })
    }

    fn build(&self, part: &str, entry: &str) -> ID3D12PipelineState {
        build(&self.host.device, &self.pass.root, part, entry).expect("a pass's pipeline")
    }

    fn list(&self) -> crate::host::HostList {
        new_list(self.host)
    }

    fn constants(
        &self,
        list: &crate::host::HostList,
        heap: &Heap,
        words: &[u32; SET_WORDS as usize],
        cells: &ID3D12Resource,
        points: &ID3D12Resource,
    ) {
        // SAFETY: an open list; our root signature; live heap and buffers.
        unsafe {
            list.list.SetDescriptorHeaps(&[Some(heap.heap.clone())]);
            list.list.SetComputeRootSignature(&self.pass.root);
            list.list.SetComputeRoot32BitConstants(0, SET_WORDS, words.as_ptr().cast(), 0);
            list.list.SetComputeRootUnorderedAccessView(3, cells.GetGPUVirtualAddress());
            list.list.SetComputeRootUnorderedAccessView(4, points.GetGPUVirtualAddress());
            // (The byte-address views of the same buffers: `put_cell`, `put_point`.)
            list.list.SetComputeRootUnorderedAccessView(5, cells.GetGPUVirtualAddress());
            list.list.SetComputeRootUnorderedAccessView(6, points.GetGPUVirtualAddress());
        }
    }
}

const NEAR: f32 = 0.1;
const TAN_Y: f32 = 0.45;
const CX: usize = 64;
const CY: usize = 36;
const CELLS: usize = CX * CY;
const PX: usize = 160;
const PY: usize = 90;

fn base_words(width: u32, height: u32) -> [u32; SET_WORDS as usize] {
    let mut words = [0u32; SET_WORDS as usize];
    for (to, v) in words.iter_mut().zip([1.0f32, 0.0, 0.0, 0.6, NEAR, TAN_Y]) {
        *to = v.to_bits();
    }
    words[SET_WIDTH] = width;
    words[SET_HEIGHT] = height;
    words[SET_SLICES] = 1;
    words[SET_MOST] = 4.0f32.to_bits();
    words
}

fn luma(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn normalize(v: [f32; 3]) -> [f32; 3] {
    let l = dot(v, v).sqrt();
    [v[0] / l, v[1] / l, v[2] / l]
}

fn frac(v: f32) -> f32 {
    v - v.floor()
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn unpack(v: u32) -> [f32; 3] {
    let scale = 2f32.powi(((v >> 27) & 31) as i32 - 24);
    [
        (v & 511) as f32 * scale,
        ((v >> 9) & 511) as f32 * scale,
        ((v >> 18) & 511) as f32 * scale,
    ]
}

fn pack(c: [f32; 3]) -> u32 {
    let c = [c[0].clamp(0.0, 65408.0), c[1].clamp(0.0, 65408.0), c[2].clamp(0.0, 65408.0)];
    let top = c[0].max(c[1]).max(c[2]);
    let mut e = ((top.max(1e-9).log2().floor() as i32) + 16).clamp(0, 31);
    let mut scale = 2f32.powi(24 - e);
    if top * scale >= 511.5 {
        e = (e + 1).min(31);
        scale = 2f32.powi(24 - e);
    }
    let m = |v: f32| (v * scale + 0.5).min(511.0) as u32;
    m(c[0]) | (m(c[1]) << 9) | (m(c[2]) << 18) | ((e as u32) << 27)
}

fn close(a: [f32; 3], b: [f32; 3], tol: f32) -> bool {
    (0..3).all(|k| (a[k] - b[k]).abs() <= tol * (1.0 + b[k].abs()))
}

fn r11g11b10_part(v: f32, mant: u32) -> u32 {
    if v.is_nan() {
        return (31 << mant) | (1 << (mant - 1));
    }
    if v.is_infinite() {
        return 31 << mant;
    }
    if !(v > 0.0) {
        return 0;
    }
    let mut e = (v.log2().floor() as i32 + 15).clamp(0, 31);
    if e == 0 {
        return 0;
    }
    let max = (1u32 << mant) - 1;
    let scale = 2f32.powi(15 - e);
    let mut m = ((v * scale - 1.0) * (1u32 << mant) as f32 + 0.5).floor() as i32;
    if m < 0 {
        m = 0;
    }
    if m as u32 > max {
        e = (e + 1).min(31);
        m = 0;
    }
    ((e as u32) << mant) | (m as u32)
}

fn pack_r11g11b10(c: [f32; 3]) -> u32 {
    r11g11b10_part(c[0], 6) | (r11g11b10_part(c[1], 6) << 11) | (r11g11b10_part(c[2], 5) << 22)
}

/// One unit in the last place of each channel of a packed R11G11B10 value
/// (zero for zero and special values).
fn r11g11b10_step(bits: u32) -> [f32; 3] {
    let part = |b: u32, mant: u32| -> f32 {
        let e = b >> mant;
        if e == 0 || e == 31 { 0.0 } else { 2f32.powi(e as i32 - 15 - mant as i32) }
    };
    [part(bits & 0x7ff, 6), part((bits >> 11) & 0x7ff, 6), part((bits >> 22) & 0x3ff, 5)]
}

fn unpack_r11g11b10(u: u32) -> [f32; 3] {
    let part = |bits: u32, mant: u32| -> f32 {
        let e = bits >> mant;
        let m = bits & ((1 << mant) - 1);
        if e == 0 {
            return 0.0;
        }
        if e == 31 {
            return if m != 0 { f32::NAN } else { f32::INFINITY };
        }
        (1.0 + m as f32 / (1u32 << mant) as f32) * 2f32.powi(e as i32 - 15)
    };
    [part(u & 0x7ff, 6), part((u >> 11) & 0x7ff, 6), part((u >> 22) & 0x3ff, 5)]
}

fn f16_bits(v: f32) -> u16 {
    if v.is_nan() {
        return 0x7e00;
    }
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    if v.is_infinite() {
        return sign | 0x7c00;
    }
    if v == 0.0 {
        return sign;
    }
    let exp = ((bits >> 23) & 0xff) as i32 - 127;
    let mant = bits & 0x7fffff;
    let e = exp + 15;
    if e >= 31 {
        return sign | 0x7c00;
    }
    if e <= 0 {
        let m = ((mant | 0x800000) as f64 / 2f64.powi(24 - e) + 0.5) as u16;
        return sign | m.min(0x3ff);
    }
    let m = (mant + (1 << 12)) >> 13;
    let (e, m) = if m >= 1024 { (e + 1, 0) } else { (e, m) };
    if e >= 31 {
        sign | 0x7c00
    } else {
        sign | ((e as u16) << 10) | (m as u16)
    }
}

fn from_f16(b: u16) -> f32 {
    let sign = if b & 0x8000 != 0 { -1.0 } else { 1.0 };
    let e = (b >> 10) & 31;
    let m = (b & 0x3ff) as f32;
    match e {
        0 => sign * m * 2f32.powi(-24),
        31 => {
            if m == 0.0 {
                sign * f32::INFINITY
            } else {
                f32::NAN
            }
        }
        _ => sign * (1.0 + m / 1024.0) * 2f32.powi(e as i32 - 15),
    }
}

fn words(vals: &[f32]) -> Vec<u8> {
    vals.iter().flat_map(|v| v.to_bits().to_le_bytes()).collect()
}

/// The failure Part 3 recovers from: Wine's compiler (vkd3d-shader 1.18)
/// has no `GetDimensions` on a typed `RWTexture2D<float3>` (E5005), and it
/// rejects stores to a structured buffer. Microsoft's compiler accepts the
/// old shader. The current pass compiles under the same call either way.
#[test]
fn old_getdimensions_shader_is_refused_by_the_wine_compiler() {
    let old = r#"
RWStructuredBuffer<float4> cells : register(u1);
RWTexture2D<float3> radiance : register(u0);
[numthreads(8, 4, 1)]
void keep(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    radiance.GetDimensions(w, h);
    float3 sum = 0;
    for (uint y = 0; y < 5; y++) for (uint x = 0; x < 5; x++) {
        uint2 p = uint2((float2(at.xy) + (float2(x, y) + 0.5) / 5.0) * float2(w, h) / float2(64, 36));
        sum += max(radiance[p], 0.0);
    }
    cells[at.y * 64 + at.x] = float4(sum / 25.0, 1.0);
}
"#;
    let (result, text) = crate::host::compile_log(old, s!("keep"), s!("cs_5_1"));
    if result.is_err() {
        let text = text.expect("the compiler's message");
        assert!(text.contains("E5005"), "the old shader fails with E5005: {text}");
        assert!(text.contains("GetDimensions"), "the message names GetDimensions: {text}");
    }
    let (result, text) = crate::host::compile_log(&format!("#define KEEP\n{SOURCE}"), s!("keep"), s!("cs_5_1"));
    assert!(result.is_ok(), "the KEEP pass compiles: {text:?}");
}

fn fill_run(
    fx: &Fixture,
    texture: &ID3D12Resource,
    desc: &D3D12_RESOURCE_DESC,
    volume: bool,
    cells: &ID3D12Resource,
    points: &ID3D12Resource,
    words: &[u32; SET_WORDS as usize],
) {
    let pso = if volume {
        fx.build("FILL\n#define VOLUME", "fill")
    } else {
        fx.build("FILL", "fill")
    };
    let mut heap = Heap::new(fx.host, 1);
    let (cpu, gpu) = heap.slot();
    uav_view(fx.host, texture, desc, cpu);
    let list = fx.list();
    fx.constants(&list, &heap, words, cells, points);
    // SAFETY: an open list; live heap, texture, and buffers; the heap has the texture's UAV.
    unsafe {
        list.list.SetComputeRootDescriptorTable(2, gpu);
        list.list.SetPipelineState(&pso);
        let (w, h, n) = (desc.Width as u32, desc.Height, u32::from(desc.DepthOrArraySize));
        list.list.Dispatch(w.div_ceil(8), h.div_ceil(8), n);
    }
    finish(fx.host, list);
}

#[test]
fn fill_writes_reference_values_for_small_large_and_non_square_textures() {
    let Some(fx) = Fixture::new() else { return };
    let host = fx.host;
    let zero_cells = uav_with(host, &vec![0u8; CELL_BYTES as usize]);
    let zero_points = uav_with(host, &vec![0u8; POINT_BYTES as usize]);
    // (a) A 7 x 5 2D array of three layers, non-multiple of 8 in both sides:
    // the constant, in the first layer only.
    let desc = tex_desc(D3D12_RESOURCE_DIMENSION_TEXTURE2D, 7, 5, 3, DXGI_FORMAT_R32_UINT);
    let tex = texture_uav(host, &desc);
    let mut words = base_words(7, 5);
    words[1] = 1.25f32.to_bits();
    words[SET_FIRST_ONLY] = 1.0f32.to_bits();
    words[SET_SLICES] = 3;
    fill_run(&fx, &tex, &desc, false, &zero_cells, &zero_points, &words);
    let mut bytes = vec![0u8; 7 * 5 * 3 * 4];
    read_texture(host, &tex, &desc, 4, &mut bytes);
    let expected = pack([1.25, 1.225, 1.175]);
    for layer in 0..3 {
        for y in 0..5 {
            for x in 0..7 {
                let at = ((layer * 5 + y) * 7 + x) * 4;
                let got = u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
                let want = if layer == 0 { expected } else { 0 };
                assert!(got == want || close(unpack(got), unpack(want), 2e-3), "layer {layer} at {x},{y}: {got:#x} != {want:#x}");
            }
        }
    }
    // (b) The same texture: the slow mean times the level, in every layer.
    let mut cell_bytes = vec![0u8; CELL_BYTES as usize];
    for (k, v) in [0.5f32, 0.25, 0.125, 1.0].into_iter().enumerate() {
        let at = (CELLS * 4 + k) * 4;
        cell_bytes[at..at + 4].copy_from_slice(&v.to_bits().to_le_bytes());
    }
    let cells = uav_with(host, &cell_bytes);
    let mut words = base_words(7, 5);
    words[0] = 1.0f32.to_bits();
    words[SET_SLICES] = 3;
    fill_run(&fx, &tex, &desc, false, &cells, &zero_points, &words);
    read_texture(host, &tex, &desc, 4, &mut bytes);
    let want = pack([0.5, 0.25, 0.125]);
    for layer in 0..3 {
        for y in 0..5 {
            for x in 0..7 {
                let at = ((layer * 5 + y) * 7 + x) * 4;
                let got = u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
                assert!(close(unpack(got), unpack(want), 2e-3), "layer {layer} at {x},{y}: {got:#x} != {want:#x}");
            }
        }
    }
    // (c) A 9 x 9 x 3 volume, non-multiple of 8 in x and y: the constant in
    // the first slice only.
    let vdesc = tex_desc(D3D12_RESOURCE_DIMENSION_TEXTURE3D, 9, 9, 3, DXGI_FORMAT_R32_UINT);
    let vtex = texture_uav(host, &vdesc);
    let mut words = base_words(9, 9);
    words[1] = 0.5f32.to_bits();
    words[SET_FIRST_ONLY] = 1.0f32.to_bits();
    words[SET_SLICES] = 3;
    fill_run(&fx, &vtex, &vdesc, true, &zero_cells, &zero_points, &words);
    let mut vbytes = vec![0u8; 9 * 9 * 3 * 4];
    read_texture(host, &vtex, &vdesc, 4, &mut vbytes);
    let expected = pack([0.5, 0.49, 0.47]);
    for z in 0..3 {
        for y in 0..9 {
            for x in 0..9 {
                let at = ((z * 9 + y) * 9 + x) * 4;
                let got = u32::from_le_bytes(vbytes[at..at + 4].try_into().unwrap());
                let want = if z == 0 { expected } else { 0 };
                assert!(got == want || close(unpack(got), unpack(want), 2e-3), "z {z} at {x},{y}: {got:#x} != {want:#x}");
            }
        }
    }
    // (d) A large 1920 x 1080 image: every texel written.
    let ldesc = tex_desc(D3D12_RESOURCE_DIMENSION_TEXTURE2D, 1920, 1080, 1, DXGI_FORMAT_R32_UINT);
    let ltex = texture_uav(host, &ldesc);
    let mut words = base_words(1920, 1080);
    words[1] = 1.0f32.to_bits();
    words[SET_FIRST_ONLY] = 1.0f32.to_bits();
    fill_run(&fx, &ltex, &ldesc, false, &zero_cells, &zero_points, &words);
    let mut bytes = vec![0u8; 1920 * 1080 * 4];
    read_texture(host, &ltex, &ldesc, 4, &mut bytes);
    let want = pack([1.0, 0.98, 0.94]);
    for (i, chunk) in bytes.chunks_exact(4).enumerate() {
        let got = u32::from_le_bytes(chunk.try_into().unwrap());
        if got != want && !close(unpack(got), unpack(want), 2e-3) {
            panic!("texel {i}: {got:#x} != {want:#x}");
        }
    }
}

#[test]
fn keep_and_mean_follow_the_cpu_reference() {
    let Some(fx) = Fixture::new() else { return };
    let host = fx.host;
    let (w, h) = (128u32, 72u32);
    let desc = tex_desc(D3D12_RESOURCE_DIMENSION_TEXTURE2D, u64::from(w), h, 1, DXGI_FORMAT_R11G11B10_FLOAT);
    let tex = texture_uav(host, &desc);
    // A pattern of positive values quantized to the texture's format, so the
    // reference reads exactly what the GPU reads.
    let mut pixels = Vec::new();
    let mut values = Vec::with_capacity((w * h) as usize);
    for y in 0..h {
        for x in 0..w {
            let f = ((x * 7 + y * 13) % 89) as f32 / 88.0;
            let c = [
                0.05 + 0.9 * f,
                0.02 + 0.5 * ((x + 2 * y) % 53) as f32 / 52.0,
                0.03 + 0.4 * ((3 * x + y) % 41) as f32 / 40.0,
            ];
            let packed = pack_r11g11b10(c);
            pixels.extend_from_slice(&packed.to_le_bytes());
            values.push(unpack_r11g11b10(packed));
        }
    }
    write_texture(host, &tex, &desc, 4, &pixels);
    let zero_points = uav_with(host, &vec![0u8; POINT_BYTES as usize]);
    // The slow mean cell holds an earlier estimate: `mean` reads it and
    // writes it back through the two views of the buffer.
    let was = [0.02f32, 0.01, 0.03];
    let mut cell_bytes = vec![0u8; CELL_BYTES as usize];
    for (k, v) in [was[0], was[1], was[2], 1.0].into_iter().enumerate() {
        let at = (CELLS * 4 + k) * 4;
        cell_bytes[at..at + 4].copy_from_slice(&v.to_bits().to_le_bytes());
    }
    let cells = uav_with(host, &cell_bytes);
    let mut heap = Heap::new(host, 1);
    let (cpu, gpu) = heap.slot();
    uav_view(host, &tex, &desc, cpu);
    let mut words = base_words(w, h);
    words[SET_FOLLOW] = 0.5f32.to_bits();
    words[SET_JUMP] = 0;
    let list = fx.list();
    fx.constants(&list, &heap, &words, &cells, &zero_points);
    // SAFETY: an open list; live heap, texture, buffers; the heap has radiance's UAV.
    unsafe {
        list.list.SetComputeRootDescriptorTable(2, gpu);
        list.list.SetPipelineState(&fx.pass.keep);
        list.list.Dispatch(8, 9, 1);
        list.list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() }]);
        list.list.SetPipelineState(&fx.pass.mean);
        list.list.Dispatch(1, 1, 1);
        list.list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() }]);
    }
    finish(host, list);
    let bytes = read_buffer(host, &cells, CELL_BYTES);
    let mut ref_cells = vec![[0.0f32; 3]; CELLS];
    for cy in 0..CY {
        for cx in 0..CX {
            let mut sum = [0.0f32; 3];
            for sy in 0..5 {
                for sx in 0..5 {
                    let px = ((cx as f32 + (sx as f32 + 0.5) / 5.0) * w as f32 / CX as f32) as usize;
                    let py = ((cy as f32 + (sy as f32 + 0.5) / 5.0) * h as f32 / CY as f32) as usize;
                    let c = values[py * w as usize + px];
                    let denom = (luma(c) / 20.0).max(1.0);
                    for k in 0..3 {
                        sum[k] += c[k] / denom;
                    }
                }
            }
            ref_cells[cy * CX + cx] = [sum[0] / 25.0, sum[1] / 25.0, sum[2] / 25.0];
        }
    }
    let mut mean = [0.0f32; 3];
    for c in &ref_cells {
        for k in 0..3 {
            mean[k] += c[k];
        }
    }
    for k in 0..3 {
        mean[k] /= CELLS as f32;
    }
    let gpu: Vec<[f32; 4]> = bytes
        .chunks_exact(16)
        .map(|b| {
            [
                f32::from_le_bytes(b[0..4].try_into().unwrap()),
                f32::from_le_bytes(b[4..8].try_into().unwrap()),
                f32::from_le_bytes(b[8..12].try_into().unwrap()),
                f32::from_le_bytes(b[12..16].try_into().unwrap()),
            ]
        })
        .collect();
    assert_eq!(gpu.len(), 2 * CELLS + 1);
    for i in 0..CELLS {
        let got = [gpu[i][0], gpu[i][1], gpu[i][2]];
        assert!(close(got, ref_cells[i], 1e-3), "cell {i}: {got:?} vs {:?}", ref_cells[i]);
        assert_eq!(gpu[i][3], 1.0, "cell {i} weight");
    }
    let got_mean = [gpu[CELLS][0], gpu[CELLS][1], gpu[CELLS][2]];
    let want_mean = [0, 1, 2].map(|k| lerp(was[k], mean[k], 0.5));
    assert!(close(got_mean, want_mean, 1e-3), "mean: {got_mean:?} vs {want_mean:?}");
    assert_eq!(gpu[CELLS][3], 1.0);
}

struct Scene {
    size: (i32, i32),
    depth: Vec<f32>,
}

impl Scene {
    fn new(width: u32, height: u32) -> Self {
        let mut depth = Vec::with_capacity((width * height) as usize);
        for y in 0..height {
            for x in 0..width {
                depth.push(2.0 + 0.25 * ((x + y) % 3) as f32);
            }
        }
        Self { size: (width as i32, height as i32), depth }
    }

    fn depth_at(&self, x: i32, y: i32) -> f32 {
        let (w, h) = self.size;
        self.depth[(y.clamp(0, h - 1) * w + x.clamp(0, w - 1)) as usize]
    }

    /// The point seen at `p`, as `seen` in the shader.
    fn seen(&self, p: (i32, i32)) -> [f32; 3] {
        let (w, h) = (self.size.0 as f32, self.size.1 as f32);
        let d = self.depth_at(p.0, p.1);
        let z = (NEAR / d.max(1e-7)).min(1000.0);
        let nx = ((p.0 as f32 + 0.5) / w) * 2.0 - 1.0;
        let ny = ((p.1 as f32 + 0.5) / h) * 2.0 - 1.0;
        [nx * TAN_Y * w / h * z, -ny * TAN_Y * z, z]
    }
}

/// The light cell `i` sends out in the `place`/`gather`/`raise` test.
fn light_cell(i: usize) -> [f32; 4] {
    [
        0.1 + 0.4 * ((i * 7 % 11) as f32 / 10.0),
        0.15 + 0.3 * ((i * 5 % 7) as f32 / 6.0),
        0.2 + 0.2 * ((i * 3 % 5) as f32 / 4.0),
        1.0,
    ]
}

/// The reference of `place`, `gather` and `raise` (strength 0, constant 0,
/// level 1, most 4, cells mean 0, the light cells from [`light_cell`]):
/// returns the packed light of every texel, row by row.
fn work_reference(scene: &Scene) -> Vec<u32> {
    let (width, height) = (scene.size.0 as f32, scene.size.1 as f32);
    let mut cells = vec![[0.0f32; 4]; 2 * CELLS + 1];
    for (i, cell) in cells.iter_mut().take(CELLS).enumerate() {
        *cell = light_cell(i);
    }
    for cy in 0..CY {
        for cx in 0..CX {
            let px = ((cx as f32 + 0.5) * width / CX as f32) as i32;
            let py = ((cy as f32 + 0.5) * height / CY as f32) as i32;
            let p = scene.seen((px, py));
            cells[CELLS + 1 + cy * CX + cx] = [p[0], p[1], p[2], p[2] * p[2]];
        }
    }
    let mut points = vec![[0.0f32; 4]; PX * PY * 3];
    for ay in 0..PY {
        for ax in 0..PX {
            let px = ((ax as f32 + 0.5) * width / PX as f32) as i32;
            let py = ((ay as f32 + 0.5) * height / PY as f32) as i32;
            let p = scene.seen((px, py));
            let r2 = 0.25 + 0.0025 * p[2] * p[2];
            let mut whole = 0.0f32;
            let mut toward = [0.0f32; 3];
            let mut light = [0.0f32; 3];
            let mut red = [0.0f32; 3];
            let mut green = [0.0f32; 3];
            let mut blue = [0.0f32; 3];
            for i in 0..CELLS {
                let c = cells[CELLS + 1 + i];
                let l = cells[i];
                let d = sub([c[0], c[1], c[2]], p);
                let dd = dot(d, d);
                let wgt = c[3] / (dd + r2);
                let len = (dd + 0.25 * r2).sqrt();
                let dir = [d[0] / len, d[1] / len, d[2] / len];
                whole += wgt;
                for k in 0..3 {
                    toward[k] += wgt * dir[k];
                    light[k] += wgt * l[k];
                    red[k] += wgt * l[0] * dir[k];
                    green[k] += wgt * l[1] * dir[k];
                    blue[k] += wgt * l[2] * dir[k];
                }
            }
            let whole = whole.max(1e-6);
            let light = light.map(|v| v / whole);
            let toward = toward.map(|v| v / whole);
            let point = |acc: [f32; 3], comp: f32| -> [f32; 4] {
                [
                    acc[0] / whole - comp * toward[0],
                    acc[1] / whole - comp * toward[1],
                    acc[2] / whole - comp * toward[2],
                    comp,
                ]
            };
            let at0 = (ay * PX + ax) * 3;
            points[at0] = point(red, light[0]);
            points[at0 + 1] = point(green, light[1]);
            points[at0 + 2] = point(blue, light[2]);
        }
    }
    let mean = [0.0f32; 3];
    let mut out = Vec::with_capacity(scene.depth.len());
    for y in 0..scene.size.1 {
        for x in 0..scene.size.0 {
            let c = scene.seen((x, y));
            let l = scene.seen((x - 1, y));
            let r = scene.seen((x + 1, y));
            let u = scene.seen((x, y - 1));
            let d = scene.seen((x, y + 1));
            let dx = if (l[2] - c[2]).abs() < (r[2] - c[2]).abs() { sub(c, l) } else { sub(r, c) };
            let dy = if (u[2] - c[2]).abs() < (d[2] - c[2]).abs() { sub(c, u) } else { sub(d, c) };
            let cr = cross(dy, dx);
            let mut n = normalize([cr[0], cr[1], cr[2] - 1e-9]);
            if dot(n, c) > 0.0 {
                n = [-n[0], -n[1], -n[2]];
            }
            let noise = frac(52.9829189 * frac(x as f32 * 0.06711056 + y as f32 * 0.00583715));
            let gx = ((x as f32 + 0.5) / width * PX as f32) - 0.5 + (noise - 0.5) * 0.5;
            let gy = ((y as f32 + 0.5) / height * PY as f32) - 0.5 + (noise - 0.5) * 0.5;
            let (g0x, g0y) = (gx.floor(), gy.floor());
            let (fx, fy) = (gx - g0x, gy - g0y);
            let (mut sr, mut sg, mut sb) = ([0.0f32; 4], [0.0f32; 4], [0.0f32; 4]);
            let mut sum = 0.0f32;
            for k in 0..4 {
                let qx = (g0x as i32 + (k & 1)).clamp(0, PX as i32 - 1);
                let qy = (g0y as i32 + (k >> 1)).clamp(0, PY as i32 - 1);
                let qx_s = ((qx as f32 + 0.5) * width / PX as f32) as i32;
                let qy_s = ((qy as f32 + 0.5) * height / PY as f32) as i32;
                let z = scene.seen((qx_s, qy_s))[2];
                let bx = if k & 1 == 1 { fx } else { 1.0 - fx };
                let by = if k >> 1 == 1 { fy } else { 1.0 - fy };
                let wgt = (bx * by + 1e-3) / (0.02 + (z - c[2]).abs() / c[2]);
                let at0 = (qy as usize * PX + qx as usize) * 3;
                for j in 0..4 {
                    sr[j] += wgt * points[at0][j];
                    sg[j] += wgt * points[at0 + 1][j];
                    sb[j] += wgt * points[at0 + 2][j];
                }
                sum += wgt;
            }
            let all = [sr[3] / sum, sg[3] / sum, sb[3] / sum];
            let along = |v: [f32; 4]| dot([v[0], v[1], v[2]], n);
            let found0 = [
                all[0] + 1.2 * along(sr) / sum,
                all[1] + 1.2 * along(sg) / sum,
                all[2] + 1.2 * along(sb) / sum,
            ];
            let found1 = [
                found0[0].clamp(0.2 * all[0], 2.5 * all[0]),
                found0[1].clamp(0.2 * all[1], 2.5 * all[1]),
                found0[2].clamp(0.2 * all[2], 2.5 * all[2]),
            ];
            let found = [
                lerp(found1[0], mean[0], 0.2),
                lerp(found1[1], mean[1], 0.2),
                lerp(found1[2], mean[2], 0.2),
            ];
            out.push(pack(found));
        }
    }
    out
}

#[test]
fn place_gather_raise_match_the_cpu_reference() {
    let Some(fx) = Fixture::new() else { return };
    let host = fx.host;
    for (width, height) in [(1u32, 1u32), (7, 5), (13, 9), (160, 90)] {
        let scene = Scene::new(width, height);
        let ddesc = tex_desc(D3D12_RESOURCE_DIMENSION_TEXTURE2D, u64::from(width), height, 1, DXGI_FORMAT_R32_FLOAT);
        let depth = texture_uav(host, &ddesc);
        write_texture(host, &depth, &ddesc, 4, &words(&scene.depth));
        let desc = tex_desc(D3D12_RESOURCE_DIMENSION_TEXTURE2D, u64::from(width), height, 1, DXGI_FORMAT_R32_UINT);
        let light = texture_uav(host, &desc);
        // The raise pass reads the light it replaces: start from zero.
        write_texture(host, &light, &desc, 4, &vec![0u8; (width * height * 4) as usize]);
        let mut cell_bytes = vec![0u8; CELL_BYTES as usize];
        for i in 0..CELLS {
            let c = light_cell(i);
            for k in 0..4 {
                let at = (i * 4 + k) * 4;
                cell_bytes[at..at + 4].copy_from_slice(&c[k].to_bits().to_le_bytes());
            }
        }
        let cells = uav_with(host, &cell_bytes);
        let points = uav_with(host, &vec![0u8; POINT_BYTES as usize]);
        let mut heap = Heap::new(host, 2);
        let (depth_cpu, depth_gpu) = heap.slot();
        let (light_cpu, light_gpu) = heap.slot();
        srv_view(host, &depth, DXGI_FORMAT_R32_FLOAT, depth_cpu);
        uav_view(host, &light, &desc, light_cpu);
        let mut words = base_words(width, height);
        words[2] = 0.0f32.to_bits();
        let list = fx.list();
        fx.constants(&list, &heap, &words, &cells, &points);
        // SAFETY: an open list; live heap, textures, buffers; the heap has
        // the depth SRV then the light UAV.
        unsafe {
            list.list.SetComputeRootDescriptorTable(1, depth_gpu);
            list.list.SetComputeRootDescriptorTable(2, light_gpu);
            list.list.SetPipelineState(&fx.pass.place);
            list.list.Dispatch(8, 9, 1);
            list.list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() }]);
            list.list.SetPipelineState(&fx.pass.gather);
            list.list.Dispatch(20, 45, 1);
            list.list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() }]);
            list.list.SetPipelineState(&fx.pass.raise);
            list.list.Dispatch(width.div_ceil(8), height.div_ceil(8), 1);
            list.list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() }]);
        }
        finish(host, list);
        let want = work_reference(&scene);
        let mut got = vec![0u8; (width * height * 4) as usize];
        read_texture(host, &light, &desc, 4, &mut got);
        for i in 0..(width * height) as usize {
            let w32 = u32::from_le_bytes(got[i * 4..i * 4 + 4].try_into().unwrap());
            assert!(
                close(unpack(w32), unpack(want[i]), 2e-2),
                "{width}x{height} texel {i}: {:#x} vs {:#x}",
                w32,
                want[i]
            );
        }
    }
}

#[test]
fn clear_air_and_clear_march_match_the_cpu_reference() {
    let Some(fx) = Fixture::new() else { return };
    let host = fx.host;
    let mean = [0.4f32, 0.3, 0.2];
    let mut cell_bytes = vec![0u8; CELL_BYTES as usize];
    for (k, v) in [mean[0], mean[1], mean[2], 1.0].into_iter().enumerate() {
        let at = (CELLS * 4 + k) * 4;
        cell_bytes[at..at + 4].copy_from_slice(&v.to_bits().to_le_bytes());
    }
    let cells = uav_with(host, &cell_bytes);
    let seen_light = [0.05f32, 0.06, 0.07];
    let mut point_bytes = vec![0u8; POINT_BYTES as usize];
    for p in 0..PX * PY {
        for k in 0..3 {
            let at = (p * 3 + k) * 16 + 12;
            point_bytes[at..at + 4].copy_from_slice(&seen_light[k].to_bits().to_le_bytes());
        }
    }
    let points = uav_with(host, &point_bytes);
    // ---- clear_air: a 5 x 3 x 4 volume, R11G11B10_FLOAT. ----
    let (w, h, d) = (5u32, 3u32, 4u32);
    let vdesc = tex_desc(D3D12_RESOURCE_DIMENSION_TEXTURE3D, u64::from(w), h, d as u16, DXGI_FORMAT_R11G11B10_FLOAT);
    let vtex = texture_uav(host, &vdesc);
    let mut input_bytes = Vec::new();
    let mut input_values = Vec::new();
    for i in 0..(w * h * d) as usize {
        let v = match i % 5 {
            0 => 0.05,
            1 => 0.3,
            2 => 0.6,
            3 => 1.5,
            _ => 0.9,
        };
        let c = match i {
            0 => [f32::NAN, 1.0, 1.0],
            1 => [f32::INFINITY, 1.0, 1.0],
            _ => [v, v * 0.8, v * 0.6],
        };
        let packed = pack_r11g11b10(c);
        input_bytes.extend_from_slice(&packed.to_le_bytes());
        input_values.push(unpack_r11g11b10(packed));
    }
    write_texture(host, &vtex, &vdesc, 4, &input_bytes);
    let pso = fx.build("AIR", "clear_air");
    let mut heap = Heap::new(host, 1);
    let (cpu, gpu) = heap.slot();
    uav_view(host, &vtex, &vdesc, cpu);
    let mut words = base_words(w, h);
    words[SET_AIR] = 2.0f32.to_bits();
    words[SET_SLICES] = d;
    let list = fx.list();
    fx.constants(&list, &heap, &words, &cells, &points);
    // SAFETY: an open list; live heap, volume texture and buffers.
    unsafe {
        list.list.SetComputeRootDescriptorTable(2, gpu);
        list.list.SetPipelineState(&pso);
        list.list.Dispatch(w.div_ceil(8), h.div_ceil(8), d.div_ceil(2));
    }
    finish(host, list);
    let mut out = vec![0u8; (w * h * d * 4) as usize];
    read_texture(host, &vtex, &vdesc, 4, &mut out);
    let mean_l = luma(mean);
    let seen_l = luma(seen_light);
    for i in 0..(w * h * d) as usize {
        let z = i / (w * h) as usize;
        let far = z as f32 / d as f32;
        let cap = 2.0 * lerp(mean_l, seen_l, far);
        let c = input_values[i];
        let want = if c.iter().any(|v| !v.is_finite()) {
            [0.0, 0.0, 0.0]
        } else {
            let has = luma(c);
            if has > cap {
                [c[0] * cap / has, c[1] * cap / has, c[2] * cap / has]
            } else {
                c
            }
        };
        let got = unpack_r11g11b10(u32::from_le_bytes(out[i * 4..i * 4 + 4].try_into().unwrap()));
        // (The store rounds to nearest, or truncates as D3DMetal's does: one
        // step of the format around `want` is all the difference allowed.)
        let step = r11g11b10_step(pack_r11g11b10(want));
        assert!(
            (0..3).all(|k| (got[k] - want[k]).abs() <= 1.1 * step[k] + 1e-5),
            "air texel {i}: {got:?} vs {want:?}"
        );
    }
    // ---- clear_march: a 6 x 4 image, R16G16B16A16_FLOAT. ----
    let (mw, mh) = (6u32, 4u32);
    let mdesc = tex_desc(D3D12_RESOURCE_DIMENSION_TEXTURE2D, u64::from(mw), mh, 1, DXGI_FORMAT_R16G16B16A16_FLOAT);
    let mtex = texture_uav(host, &mdesc);
    let mut min_bytes = Vec::new();
    let mut min_vals: Vec<[f32; 4]> = Vec::with_capacity((mw * mh) as usize);
    for i in 0..(mw * mh) as usize {
        let base = match i % 4 {
            0 => 0.25,
            1 => 1.5,
            2 => 4.0,
            _ => 0.75,
        };
        let bits = [f16_bits(base), f16_bits(base * 0.5), f16_bits(base * 0.25), f16_bits(0.5)];
        for b in bits {
            min_bytes.extend_from_slice(&b.to_le_bytes());
        }
        min_vals.push(bits.map(from_f16));
    }
    let nan_bits = [0x7e00u16, f16_bits(1.0), f16_bits(1.0), f16_bits(0.5)];
    let inf_bits = [f16_bits(2.0), 0x7c00u16, f16_bits(1.0), f16_bits(0.25)];
    for (texel, bits) in [(5usize, nan_bits), (17, inf_bits)] {
        for (k, b) in bits.iter().enumerate() {
            let at = texel * 8 + k * 2;
            min_bytes[at..at + 2].copy_from_slice(&b.to_le_bytes());
        }
        min_vals[texel] = bits.map(from_f16);
    }
    write_texture(host, &mtex, &mdesc, 8, &min_bytes);
    let clamp = fx.build("MARCH", "clear_march");
    let mut heap = Heap::new(host, 1);
    let (cpu, gpu) = heap.slot();
    uav_view(host, &mtex, &mdesc, cpu);
    let mut words = base_words(mw, mh);
    words[SET_AIR] = 1.5f32.to_bits();
    let list = fx.list();
    fx.constants(&list, &heap, &words, &cells, &points);
    // SAFETY: an open list; live heap, texture and buffers.
    unsafe {
        list.list.SetComputeRootDescriptorTable(2, gpu);
        list.list.SetPipelineState(&clamp);
        list.list.Dispatch(mw.div_ceil(8), mh.div_ceil(8), 1);
    }
    finish(host, list);
    let mut mout = vec![0u8; (mw * mh * 8) as usize];
    read_texture(host, &mtex, &mdesc, 8, &mut mout);
    let cap = 1.5 * mean_l;
    for i in 0..(mw * mh) as usize {
        let src = min_vals[i];
        let rgb = [src[0], src[1], src[2]];
        let want = if rgb.iter().any(|v| !v.is_finite()) {
            [0.0f32, 0.0, 0.0]
        } else {
            let has = luma(rgb);
            if has > cap {
                [rgb[0] * cap / has, rgb[1] * cap / has, rgb[2] * cap / has]
            } else {
                rgb
            }
        };
        let got: Vec<f32> = (0..4)
            .map(|k| from_f16(u16::from_le_bytes(mout[i * 8 + k * 2..i * 8 + k * 2 + 2].try_into().unwrap())))
            .collect();
        let want = [from_f16(f16_bits(want[0])), from_f16(f16_bits(want[1])), from_f16(f16_bits(want[2]))];
        assert!(close([got[0], got[1], got[2]], want, 3e-3), "march texel {i}: {got:?} vs {want:?}");
        assert_eq!(got[3], src[3], "march texel {i} alpha");
    }
}

#[test]
fn ambient_stats_tell_stages_apart_and_never_count_completion() {
    let sample = stats::Stats {
        compile_attempts: 2,
        compiled: 1,
        compile_failed: 1,
        pipelines: 1,
        pipeline_failed: 1,
        dispatches: 1,
        rejected: [1, 1, 0, 1],
    };
    assert_eq!(sample.of(stats::Reason::Allocation), 1);
    assert_eq!(sample.of(stats::Reason::Missing), 1);
    assert_eq!(sample.of(stats::Reason::Dimensions), 0);
    assert_eq!(sample.of(stats::Reason::Format), 1);
    assert_eq!(sample.dropped(), 3);
    let line = sample.line();
    assert!(line.contains("2 compile attempts (1 shaders compiled, 1 failed)"), "{line}");
    assert!(line.contains("1 pipelines created (1 failed)"), "{line}");
    assert!(line.contains("1 dispatches recorded in lists (not GPU completions)"), "{line}");
    assert!(line.contains("3 rejected (allocation 1, missing view 1, format 1)"), "{line}");
    assert!(!stats::Stats::default().any());
    assert!(sample.any());
    let _ = stats::take();
    stats::dispatched();
    let taken = stats::take();
    assert!(taken.dispatches >= 1, "a recorded dispatch is counted");
    assert_eq!(taken.rejected.iter().sum::<u64>(), 0);
}

#[test]
fn invalid_and_oversized_images_are_refused() {
    let fill = || tex_desc(D3D12_RESOURCE_DIMENSION_TEXTURE2D, 64, 36, 1, DXGI_FORMAT_R32_UINT);
    assert!(fill_ok(&fill()) && dims_ok(&fill(), 1));
    assert!(views_ok(Role::Resolve, [64, 36], 1));
    let mut d = fill();
    d.Width = 0;
    assert!(!fill_ok(&d) && !dims_ok(&d, 1));
    let mut d = fill();
    d.Height = 0;
    assert!(!fill_ok(&d));
    let mut d = fill();
    d.DepthOrArraySize = 0;
    assert!(!fill_ok(&d));
    assert!(!views_ok(Role::Resolve, [0, 36], 1));
    assert!(!views_ok(Role::Resolve, [64, 0], 1));
    assert!(!views_ok(Role::Resolve, [64, 36], 0));
    let mut d = fill();
    d.Flags = D3D12_RESOURCE_FLAG_NONE;
    assert!(!fill_ok(&d));
    let mut d = fill();
    d.Format = DXGI_FORMAT_R11G11B10_FLOAT;
    assert!(!fill_ok(&d) && !march_ok(&d));
    let march = |w, h| tex_desc(D3D12_RESOURCE_DIMENSION_TEXTURE2D, w, h, 1, DXGI_FORMAT_R16G16B16A16_FLOAT);
    assert!(march_ok(&march(160, 90)) && dims_ok(&march(160, 90), 1));
    let mut d = march(160, 90);
    d.Format = DXGI_FORMAT_R32_UINT;
    assert!(!march_ok(&d));
    let mut d = march(160, 90);
    d.Flags = D3D12_RESOURCE_FLAG_NONE;
    assert!(!march_ok(&d));
    let d = tex_desc(D3D12_RESOURCE_DIMENSION_TEXTURE1D, 64, 1, 1, DXGI_FORMAT_R32_UINT);
    assert!(!fill_ok(&d));
    let d = tex_desc(D3D12_RESOURCE_DIMENSION_TEXTURE3D, 64, 36, 2, DXGI_FORMAT_R32_UINT);
    assert!(fill_ok(&d) && !march_ok(&d));
    let max = 65_535 * 8;
    let mut d = fill();
    d.Width = max;
    assert!(fill_ok(&d));
    d.Width = max + 1;
    assert!(!fill_ok(&d));
    let mut d = fill();
    d.Height = max as u32;
    assert!(fill_ok(&d));
    d.Height = max as u32 + 1;
    assert!(!fill_ok(&d));
    let mut d = fill();
    d.Width = u64::from(u32::MAX) + 1;
    assert!(!dims_ok(&d, 1));
    assert!(views_ok(Role::Air, [8, 8], 131_070));
    assert!(!views_ok(Role::Air, [8, 8], 131_071));
    assert!(views_ok(Role::Resolve, [8, 8], 65_535));
    assert!(!views_ok(Role::Resolve, [8, 8], 65_536));
}

#[test]
fn broken_shaders_and_failed_allocations_are_counted_and_named() {
    let Some(host) = crate::host::host() else { return };
    let _ = stats::take();
    let root = crate::rootsig::make(
        &host.device,
        &[crate::rootsig::Param::Constants { register: 0, count: SET_WORDS }],
        "test",
    )
    .expect("a root signature");
    assert!(build(&host.device, &root, "BROKEN", "no_such_entry").is_err());
    let failed = stats::take();
    assert!(failed.compile_failed >= 1);
    assert_eq!(failed.dropped(), 0, "a compile failure is not also a refused request: {}", failed.line());
    assert_eq!(failed.compiled, 0);
    assert_eq!(failed.pipelines, 0);
    assert!(failed.line().contains("rejected (none)"), "{}", failed.line());
    let _ = stats::take();
    assert!(make(&host.device, |_: u64| None).is_err());
    let made = stats::take();
    assert!(made.compile_attempts >= 6, "{made:?}");
    assert!(made.compiled >= 6, "{made:?}");
    assert!(made.pipelines >= 6, "{made:?}");
    assert_eq!(made.dropped(), 0, "an allocation failure is not also a refused request: {}", made.line());
    assert!(made.line().contains("rejected (none)"), "{}", made.line());
    assert!(made.line().contains("not GPU completions"), "{}", made.line());
    let _ = stats::take();
}

/// Optional passes that were not built (the skin fill and the march clamp
/// are off here) make their calls record nothing, without counting a
/// rejected request on every call.
#[test]
fn absent_optional_passes_are_not_counted_as_rejected_requests() {
    let Some(host) = crate::host::host() else { return };
    if skin_fill() || march() > 0.0 {
        return;
    }
    let Some(pass) = pass() else { return };
    assert!(pass.fill.is_none(), "the skin fill is off for this test");
    assert!(pass.march.is_none(), "the march clamp is off for this test");
    let _ = stats::take();
    let list = host.new_list().expect("a host command list");
    assert!(!fill(&list, 0 as This, true));
    assert!(!clear_march(&list, 0 as This));
    list.close();
    let taken = stats::take();
    assert_eq!(taken.dropped(), 0, "{}", taken.line());
}

/// Run with `--ignored --nocapture` to read the numbers. Everything runs on
/// the host's D3D12 device (D3DMetal under Wine on this machine).
#[test]
#[ignore = "a measurement on the device: run it by name with --ignored --nocapture"]
fn measure_ambient_costs() {
    use std::time::Instant;

    let Some(host) = crate::host::host() else { return };
    let _ = stats::take();
    let micros = |t: Instant| t.elapsed().as_secs_f64() * 1e6;
    let source = format!("#define RAISE\n{SOURCE}");
    let entry = std::ffi::CString::new("raise").unwrap();
    let entry = windows::core::PCSTR(entry.as_ptr().cast());

    let mut compile = Vec::new();
    let mut code = Vec::new();
    for _ in 0..5 {
        let t = Instant::now();
        code = crate::host::compile(&source, entry, s!("cs_5_1")).expect("the RAISE shader");
        compile.push(micros(t));
    }

    let mut root_time = Vec::new();
    let mut root = None;
    for _ in 0..10 {
        let t = Instant::now();
        root = Some(
            crate::rootsig::make(
                &host.device,
                &[
                    crate::rootsig::Param::Constants { register: 0, count: SET_WORDS },
                    crate::rootsig::Param::SrvTable {
                        register: 0,
                        count: 1,
                        visibility: D3D12_SHADER_VISIBILITY_ALL,
                    },
                    crate::rootsig::Param::UavTable { register: 0, count: 1 },
                    crate::rootsig::Param::Uav(1),
                    crate::rootsig::Param::Uav(2),
                    crate::rootsig::Param::Uav(3),
                    crate::rootsig::Param::Uav(4),
                ],
                "measure",
            )
            .expect("a root signature"),
        );
        root_time.push(micros(t));
    }
    let root = root.unwrap();

    let mut pso_time = Vec::new();
    for _ in 0..10 {
        let t = Instant::now();
        // SAFETY: the root signature is live; the bytecode is read during creation.
        let pso: windows::core::Result<ID3D12PipelineState> = unsafe {
            host.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            })
        };
        pso.expect("a pipeline state");
        pso_time.push(micros(t));
    }

    let mut make_time = Vec::new();
    for _ in 0..3 {
        let t = Instant::now();
        let pass = make(&host.device, |b| host.uav_buffer(b)).expect("the stand-in's passes");
        make_time.push(micros(t));
        drop(pass);
    }

    let mut alloc_time = Vec::new();
    for _ in 0..50 {
        let t = Instant::now();
        let buffer = host.uav_buffer(CELL_BYTES).expect("a UAV buffer");
        alloc_time.push(micros(t));
        drop(buffer);
    }

    // One FILL dispatch of a 640 x 360 image (80 x 45 groups of 8 x 8).
    let (w, h) = (640u32, 360u32);
    let desc = tex_desc(D3D12_RESOURCE_DIMENSION_TEXTURE2D, u64::from(w), h, 1, DXGI_FORMAT_R32_UINT);
    let texture = texture_uav(host, &desc);
    let pass = make(&host.device, |b| host.uav_buffer(b)).expect("the stand-in's passes");
    let fill = build(&host.device, &pass.root, "FILL", "fill").expect("the FILL pipeline");
    let mut heap = Heap::new(host, 1);
    let (cpu, gpu) = heap.slot();
    uav_view(host, &texture, &desc, cpu);
    let mut words = base_words(w, h);
    words[1] = 1.0f32.to_bits();
    words[SET_FIRST_ONLY] = 1.0f32.to_bits();
    let mut record_time = Vec::new();
    for _ in 0..20 {
        let t = Instant::now();
        let list = host.new_list().expect("a host command list");
        // SAFETY: an open list; live heap, texture, buffers, root signature and pipeline.
        unsafe {
            list.list.SetDescriptorHeaps(&[Some(heap.heap.clone())]);
            list.list.SetComputeRootSignature(&pass.root);
            list.list.SetComputeRoot32BitConstants(0, SET_WORDS, words.as_ptr().cast(), 0);
            list.list.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
            list.list.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
            list.list.SetComputeRootUnorderedAccessView(5, pass.cells.GetGPUVirtualAddress());
            list.list.SetComputeRootUnorderedAccessView(6, pass.points.GetGPUVirtualAddress());
            list.list.SetComputeRootDescriptorTable(2, gpu);
            list.list.SetPipelineState(&fill);
            list.list.Dispatch(w.div_ceil(8), h.div_ceil(8), 1);
            list.list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                ..Default::default()
            }]);
        }
        list.close();
        record_time.push(micros(t));
    }
    let mut execute_time = Vec::new();
    for _ in 0..20 {
        let list = host.new_list().expect("a host command list");
        // SAFETY: as above.
        unsafe {
            list.list.SetDescriptorHeaps(&[Some(heap.heap.clone())]);
            list.list.SetComputeRootSignature(&pass.root);
            list.list.SetComputeRoot32BitConstants(0, SET_WORDS, words.as_ptr().cast(), 0);
            list.list.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
            list.list.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
            list.list.SetComputeRootUnorderedAccessView(5, pass.cells.GetGPUVirtualAddress());
            list.list.SetComputeRootUnorderedAccessView(6, pass.points.GetGPUVirtualAddress());
            list.list.SetComputeRootDescriptorTable(2, gpu);
            list.list.SetPipelineState(&fill);
            list.list.Dispatch(w.div_ceil(8), h.div_ceil(8), 1);
            list.list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                ..Default::default()
            }]);
        }
        list.close();
        let t = Instant::now();
        host.execute(&[&list]);
        execute_time.push(micros(t));
    }
    let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
    println!("ambient costs, microseconds (mean over the runs):");
    println!("  compile RAISE (cs_5_1): {:.0} ({} bytes)", mean(&compile), code.len());
    println!("  root signature: {:.0}", mean(&root_time));
    println!("  CreateComputePipelineState: {:.0}", mean(&pso_time));
    println!("  make, all passes and buffers: {:.0}", mean(&make_time));
    println!("  uav_buffer(CELL_BYTES = {CELL_BYTES}): {:.0}", mean(&alloc_time));
    println!("  FILL 640x360 recorded in a list (CPU): {:.0}", mean(&record_time));
    println!("  FILL 640x360 submitted and waited for: {:.0}", mean(&execute_time));
    println!(
        "  GPU memory of the stand-in: cells {CELL_BYTES} B, points {POINT_BYTES} B, {FILL_VIEWS} descriptors (step {} B)",
        pass.step
    );
    let taken = stats::take();
    println!("  counted: {}", taken.line());
}
