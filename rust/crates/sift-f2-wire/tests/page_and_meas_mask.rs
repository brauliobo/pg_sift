#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_abi::SiftStatus;
use sift_f2_wire::meas_mask::*;
use sift_f2_wire::page::*;

fn ref_crc32c(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if (crc & 1) != 0 {
                (crc >> 1) ^ 0x82F6_3B78
            } else {
                crc >> 1
            };
        }
    }
    crc ^ 0xFFFF_FFFF
}

#[test]
fn crc32c_matches_rfc3720_and_streaming() {
    // Standard Castagnoli CRC32C check value for ASCII "123456789".
    assert_eq!(crc32c(b"123456789"), 0xE306_9283);
    assert_eq!(crc32c(b""), 0);

    let mut h = Crc32cHasher::new();
    h.update(b"1234");
    h.update(b"56789");
    assert_eq!(h.finalize(), 0xE306_9283);

    // Exhaustive lengths 0..=4096 (with unaligned offsets) & incremental updates across SIMD modes
    let buf: Vec<u8> = (0usize..(4096 + 16))
        .map(|i| ((i.wrapping_mul(131) ^ (i >> 3)) & 0xFF) as u8)
        .collect();
    for mode in [
        sift_simd::SimdMode::Scalar,
        sift_simd::SimdMode::Sse42,
        sift_simd::SimdMode::Auto,
    ] {
        sift_simd::rebind_mode(mode);
        for len in 0..=4096usize {
            let off = len & 15;
            let data = &buf[off..off + len];
            let expected = ref_crc32c(data);
            assert_eq!(crc32c(data), expected, "mode={mode:?} len={len}");
            if len % 257 == 0 || len == 1536 || len == 4096 {
                let mut hasher = Crc32cHasher::new();
                let mid = len / 3;
                hasher.update(&data[..mid]);
                hasher.update(&data[mid..]);
                assert_eq!(hasher.finalize(), expected, "inc mode={mode:?} len={len}");
            }
        }
    }
    sift_simd::rebind_mode(sift_simd::SimdMode::Auto);
}
