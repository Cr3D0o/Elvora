// Shared synthetic fixtures for KRYPTA's PS5 tests.
//
// This file is included by `krypta-ps5`'s unit tests and by `krypta-cli`'s integration test,
// so the container layout is defined once and cannot drift between them. It is never compiled
// into a production binary.

const FIXTURE_SELF_MAGIC: u32 = 0x1D3D_154F;

fn put(data: &mut [u8], at: usize, value: &[u8]) {
    data[at..at + value.len()].copy_from_slice(value);
}

fn put16(data: &mut [u8], at: usize, value: u16) {
    data[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn put32(data: &mut [u8], at: usize, value: u32) {
    data[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn put64(data: &mut [u8], at: usize, value: u64) {
    data[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

/// A synthetic SELF with the normal container magic.
pub fn synthetic_self() -> Vec<u8> {
    synthetic_self_with_magic(FIXTURE_SELF_MAGIC)
}

/// A synthetic SELF with a caller-supplied container magic.
pub fn synthetic_self_with_magic(magic: u32) -> Vec<u8> {
    let mut data = vec![0u8; 0x480];
    for (index, byte) in data.iter_mut().enumerate().skip(0x400) {
        *byte = (index % 32) as u8;
    }
    put32(&mut data, 0, magic);
    // One record: flags = HAS_SEGMENT, target segment 0, bytes at 0x400.
    put64(&mut data, 0x40, 0x800);
    put64(&mut data, 0x48, 0x400);
    put64(&mut data, 0x50, 0x50);
    put64(&mut data, 0x58, 0x50);

    let inner = 0x100;
    put(&mut data, inner, b"\x7fELF");
    data[inner + 4] = 2;
    data[inner + 5] = 1;
    data[inner + 6] = 1;
    put16(&mut data, inner + 16, 0xfe10);
    put16(&mut data, inner + 18, 0x3e);
    put32(&mut data, inner + 20, 1);
    put64(&mut data, inner + 24, 0x1000);
    put64(&mut data, inner + 32, 0x40);
    put16(&mut data, inner + 52, 64);
    put16(&mut data, inner + 54, 56);
    put16(&mut data, inner + 56, 1);
    let program = inner + 0x40;
    put32(&mut data, program, 1);
    put32(&mut data, program + 4, 4);
    put64(&mut data, program + 8, 0x400);
    put64(&mut data, program + 16, 0);
    put64(&mut data, program + 24, 0);
    put64(&mut data, program + 32, 0x50);
    put64(&mut data, program + 40, 0x50);
    put64(&mut data, program + 48, 0x10);
    data
}
