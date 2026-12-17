//! A tiny, dependency-free RGBA PNG encoder.
//!
//! The encoder writes uncompressed (stored) deflate blocks, which keeps the code
//! small and deterministic while producing a valid PNG that any image viewer
//! opens. It is used for screenshots and headless verification only.

/// Encodes tightly packed, non-premultiplied RGBA8 pixels as a PNG file.
///
/// # Panics
/// Panics if `pixels.len()` is not `width * height * 4`.
pub fn encode_rgba(width: u32, height: u32, pixels: &[u8]) -> Vec<u8> {
    let expected = width as usize * height as usize * 4;
    assert_eq!(
        pixels.len(),
        expected,
        "RGBA buffer size does not match dimensions"
    );
    let mut out = Vec::with_capacity(64 + expected + expected / 65535 * 5 + 6);
    out.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(6); // color type: RGBA
    ihdr.push(0); // compression
    ihdr.push(0); // filter
    ihdr.push(0); // interlace
    write_chunk(&mut out, b"IHDR", &ihdr);

    let stride = width as usize * 4;
    let raw_len = (stride + 1) * height as usize;
    let mut raw = Vec::with_capacity(raw_len);
    for row in 0..height as usize {
        raw.push(0); // filter type: None
        let start = row * stride;
        raw.extend_from_slice(&pixels[start..start + stride]);
    }

    let mut idat = Vec::with_capacity(raw_len + raw_len / 65535 * 5 + 16);
    idat.extend_from_slice(&[0x78, 0x01]); // zlib header: deflate, no preset dictionary
    let mut offset = 0usize;
    while offset < raw.len() {
        let remaining = raw.len() - offset;
        let chunk = remaining.min(65535);
        let final_block = offset + chunk == raw.len();
        idat.push(if final_block { 1 } else { 0 });
        let len = chunk as u16;
        idat.extend_from_slice(&len.to_le_bytes());
        idat.extend_from_slice(&(!len).to_le_bytes());
        idat.extend_from_slice(&raw[offset..offset + chunk]);
        offset += chunk;
    }
    idat.extend_from_slice(&adler32(&raw).to_be_bytes());
    write_chunk(&mut out, b"IDAT", &idat);
    write_chunk(&mut out, b"IEND", &[]);
    out
}

fn write_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let crc_start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32(&out[crc_start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn adler32(bytes: &[u8]) -> u32 {
    let mut a = 1u32;
    let mut b = 0u32;
    for &byte in bytes {
        a = (a + u32::from(byte)) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

#[cfg(test)]
mod tests {
    use super::*;

    fn be_u32(bytes: &[u8]) -> u32 {
        u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
    }

    #[test]
    fn writes_valid_signature_dimensions_and_crcs() {
        let pixels = vec![255u8; 3 * 2 * 4];
        let png = encode_rgba(3, 2, &pixels);
        assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        let mut offset = 8usize;
        let mut chunks = Vec::new();
        while offset < png.len() {
            let len = be_u32(&png[offset..offset + 4]) as usize;
            let kind = &png[offset + 4..offset + 8];
            let data = &png[offset + 8..offset + 8 + len];
            let stored_crc = be_u32(&png[offset + 8 + len..offset + 12 + len]);
            let mut crc_input = Vec::new();
            crc_input.extend_from_slice(kind);
            crc_input.extend_from_slice(data);
            assert_eq!(stored_crc, crc32(&crc_input), "chunk CRC mismatch");
            chunks.push((kind.to_vec(), data.to_vec()));
            offset += 12 + len;
        }
        assert_eq!(offset, png.len());
        assert_eq!(chunks[0].0, b"IHDR");
        assert_eq!(be_u32(&chunks[0].1[..4]), 3);
        assert_eq!(be_u32(&chunks[0].1[4..8]), 2);
        assert_eq!(chunks.last().unwrap().0, b"IEND");
    }

    #[test]
    fn adler_and_crc_match_known_values() {
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    #[should_panic]
    fn rejects_wrong_buffer_size() {
        let _ = encode_rgba(2, 2, &[0; 4]);
    }
}
