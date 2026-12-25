//! AArch64 NEON bitset kernels.

use core::arch::aarch64::{uint8x16_t, uint64x2_t, vandq_u64, vbicq_u64, vorrq_u64};

use super::{
    bits_and_count_scalar, bits_and_scalar, bits_andnot_scalar, bits_count_scalar, bits_or_scalar,
    bytes_to_bits_by, count_nonzero_u8_scalar, flags_by, masked_words, select_bits,
};
use crate::blocks::zip_chunks;
use crate::vec_neon::{count_lanes, load_u8, load_u64, movemask, store_u8, store_u64};

/// Adds the set bits of `bytes` to the two 64-bit counters.
#[inline]
#[target_feature(enable = "neon")]
fn popcount_add(acc: uint64x2_t, bytes: uint8x16_t) -> uint64x2_t {
    use core::arch::aarch64::{vcntq_u8, vdupq_n_u32, vpadalq_u16, vpadalq_u32, vpaddlq_u8};
    vpadalq_u32(
        acc,
        vpadalq_u16(vdupq_n_u32(0), vpaddlq_u8(vcntq_u8(bytes))),
    )
}

binary_kernel!(
    bits_and_neon,
    "neon",
    2,
    load_u64,
    store_u64,
    vandq_u64,
    bits_and_scalar
);
binary_kernel!(
    bits_or_neon,
    "neon",
    2,
    load_u64,
    store_u64,
    vorrq_u64,
    bits_or_scalar
);
binary_kernel!(
    bits_andnot_neon,
    "neon",
    2,
    load_u64,
    store_u64,
    vbicq_u64,
    bits_andnot_scalar
);

/// # Safety
/// Caller must ensure the required AArch64 NEON/CRC features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "neon")]
pub unsafe fn bits_count_neon(words: &[u64]) -> u64 {
    use core::arch::aarch64::{vaddvq_u64, vdupq_n_u64, vreinterpretq_u8_u64};
    let (blocks, rest) = words.as_chunks::<2>();
    let mut acc = vdupq_n_u64(0);
    for v in blocks {
        acc = popcount_add(acc, vreinterpretq_u8_u64(load_u64(v)));
    }
    vaddvq_u64(acc) + bits_count_scalar(rest)
}

/// # Safety
/// Caller must ensure the required AArch64 NEON/CRC features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "neon")]
pub unsafe fn bits_and_count_neon(a: &[u64], b: &[u64]) -> u64 {
    use core::arch::aarch64::{vaddvq_u64, vdupq_n_u64, vreinterpretq_u8_u64};
    let n = a.len().min(b.len());
    let ((a, a_rest), (b, b_rest)) = (a[..n].as_chunks::<2>(), b[..n].as_chunks::<2>());
    let mut acc = vdupq_n_u64(0);
    for (a, b) in a.iter().zip(b) {
        acc = popcount_add(
            acc,
            vreinterpretq_u8_u64(vandq_u64(load_u64(a), load_u64(b))),
        );
    }
    vaddvq_u64(acc) + bits_and_count_scalar(a_rest, b_rest)
}

/// # Safety
/// Caller must ensure the required AArch64 NEON/CRC features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "neon")]
pub unsafe fn count_nonzero_u8_neon(a: &[u8]) -> u32 {
    use core::arch::aarch64::{vceqq_u8, vdupq_n_u8, vmvnq_u8};
    let zero = vdupq_n_u8(0);
    let (blocks, rest) = a.as_chunks::<16>();
    count_lanes(blocks, |v| vmvnq_u8(vceqq_u8(v, zero))) + count_nonzero_u8_scalar(rest)
}

/// # Safety
/// Caller must ensure the required AArch64 NEON/CRC features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "neon")]
pub unsafe fn bytes_to_bits_neon(flags: &[u8], invert: bool, out: &mut [u8]) {
    use core::arch::aarch64::{vceqq_u8, vdupq_n_u8, vmvnq_u8};
    let zero = vdupq_n_u8(0);
    bytes_to_bits_by(flags, invert, out, |f: &[u8; 16]| {
        let eq = vceqq_u8(load_u8(f), zero);
        (movemask(if invert { eq } else { vmvnq_u8(eq) }) as u16).to_le_bytes()
    });
}

/// # Safety
/// Caller must ensure the required AArch64 NEON/CRC features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "neon")]
pub unsafe fn bits_to_flags_neon(bits: &[u64], n: usize, flags: &mut [u8]) {
    use core::arch::aarch64::{vandq_u8, vceqq_u8, vdupq_n_u8, vqtbl1q_u8};
    const SHUF: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1];
    const BMASK: [u8; 16] = [1, 2, 4, 8, 16, 32, 64, 128, 1, 2, 4, 8, 16, 32, 64, 128];
    let shuf = load_u8(&SHUF);
    let bmask = load_u8(&BMASK);
    let ones = vdupq_n_u8(1);
    flags_by(bits, n, flags, |word, out: &mut [u8; 16]| {
        let mut raw = [0u8; 16];
        raw[..2].copy_from_slice(&(word as u16).to_le_bytes());
        let bcast = vqtbl1q_u8(load_u8(&raw), shuf);
        store_u8(out, vandq_u8(vceqq_u8(vandq_u8(bcast, bmask), bmask), ones));
    });
}

/// # Safety
/// Caller must ensure the required AArch64 NEON/CRC features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "neon")]
pub unsafe fn bits_to_idx_neon(bits: &[u64], base: u32, out: &mut [u32]) -> usize {
    use core::arch::aarch64::{
        vaddq_u32, vdupq_n_u32, vget_high_u16, vget_low_u16, vld1_u8, vmovl_u8, vmovl_u16,
        vst1q_u32,
    };
    select_bits(
        bits.iter().copied(),
        out,
        0,
        |w| base.wrapping_add((w as u32).wrapping_mul(64)),
        |first, bit| first.wrapping_add(bit),
        |slots, first, from, row| {
            // SAFETY: `row` is 8 readable bytes.
            let row = vmovl_u8(unsafe { vld1_u8(row.as_ptr()) });
            let vb = vdupq_n_u32(first.wrapping_add(from));
            let [lo, hi] = [vmovl_u16(vget_low_u16(row)), vmovl_u16(vget_high_u16(row))];
            // SAFETY: `slots` is 8 writable `u32`s.
            unsafe {
                vst1q_u32(slots.as_mut_ptr(), vaddq_u32(lo, vb));
                vst1q_u32(slots.as_mut_ptr().add(4), vaddq_u32(hi, vb));
            }
        },
    )
}

/// # Safety
/// Caller must ensure the required AArch64 NEON/CRC features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "neon")]
pub unsafe fn mask_to_sel16_neon(sel: &mut [u16], mask: &[u64], n: u16) -> u16 {
    use core::arch::aarch64::{vaddq_u16, vdupq_n_u16, vld1_u8, vmovl_u8, vst1q_u16};
    select_bits(
        masked_words(mask, usize::from(n)),
        sel,
        0,
        |w| (w * 64) as u16,
        |first, bit| first + bit as u16,
        |slots, first, from, row| {
            // SAFETY: `row` is 8 readable bytes and `slots` 8 writable `u16`s.
            unsafe {
                let idx = vaddq_u16(
                    vmovl_u8(vld1_u8(row.as_ptr())),
                    vdupq_n_u16(first + from as u16),
                );
                vst1q_u16(slots.as_mut_ptr(), idx);
            }
        },
    ) as u16
}
