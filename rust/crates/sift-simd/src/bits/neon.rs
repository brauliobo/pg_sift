//! AArch64 NEON bitset kernels.

use core::arch::aarch64::{uint8x16_t, uint64x2_t, vandq_u64, vbicq_u64, vorrq_u64};

use super::{
    bits_and_assign_scalar, bits_and_count_scalar, bits_and_scalar, bits_andnot_assign_scalar, bits_andnot_scalar,
    bits_count_bytes_scalar, bits_count_scalar, bits_or_assign_scalar, bits_or_scalar, bytes_to_bits_by,
    count_nonzero_u8_scalar, flags_by, masked_words, select_bits,
};
use crate::blocks::{map_chunks, zip_chunks};
use crate::vec_neon::{count_lanes, load_u8, load_u8x8, load_u64, movemask, store_u8, store_u16, store_u32, store_u64};

/// Adds the set bits of `bytes` to the two 64-bit counters.
#[inline]
#[target_feature(enable = "neon")]
fn popcount_add(acc: uint64x2_t, bytes: uint8x16_t) -> uint64x2_t {
    use core::arch::aarch64::{vcntq_u8, vdupq_n_u32, vpadalq_u16, vpadalq_u32, vpaddlq_u8};
    vpadalq_u32(acc, vpadalq_u16(vdupq_n_u32(0), vpaddlq_u8(vcntq_u8(bytes))))
}

bit_op_kernels! {
    "neon", 2, load_u64, store_u64;
    bits_and_neon, bits_and_assign_neon, vandq_u64, bits_and_scalar, bits_and_assign_scalar;
    bits_or_neon, bits_or_assign_neon, vorrq_u64, bits_or_scalar, bits_or_assign_scalar;
    bits_andnot_neon, bits_andnot_assign_neon, vbicq_u64, bits_andnot_scalar, bits_andnot_assign_scalar;
}

/// # Safety
/// Caller must ensure the required AArch64 NEON/CRC features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "neon")]
pub fn bits_count_neon(words: &[u64]) -> u64 {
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
pub fn bits_count_bytes_neon(bytes: &[u8]) -> u64 {
    use core::arch::aarch64::{
        vaddq_u8, vaddvq_u64, vcntq_u8, vdupq_n_u16, vdupq_n_u64, vpadalq_u8, vpadalq_u32, vpaddlq_u16,
    };
    let (blocks, rest) = bytes.as_chunks::<64>();
    if blocks.is_empty() {
        return bits_count_bytes_scalar(bytes);
    }
    let mut acc = vdupq_n_u64(0);
    for run in blocks.chunks(1000) {
        let mut a16 = vdupq_n_u16(0);
        for b in run {
            let (q, _) = b.as_chunks::<16>();
            let c = vaddq_u8(
                vaddq_u8(vcntq_u8(load_u8(&q[0])), vcntq_u8(load_u8(&q[1]))),
                vaddq_u8(vcntq_u8(load_u8(&q[2])), vcntq_u8(load_u8(&q[3]))),
            );
            a16 = vpadalq_u8(a16, c);
        }
        acc = vpadalq_u32(acc, vpaddlq_u16(a16));
    }
    vaddvq_u64(acc) + bits_count_bytes_scalar(rest)
}

/// # Safety
/// Caller must ensure the required AArch64 NEON/CRC features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "neon")]
pub fn bits_and_count_neon(a: &[u64], b: &[u64]) -> u64 {
    use core::arch::aarch64::{vaddvq_u64, vdupq_n_u64, vreinterpretq_u8_u64};
    let n = a.len().min(b.len());
    let ((a, a_rest), (b, b_rest)) = (a[..n].as_chunks::<2>(), b[..n].as_chunks::<2>());
    let mut acc = vdupq_n_u64(0);
    for (a, b) in a.iter().zip(b) {
        acc = popcount_add(acc, vreinterpretq_u8_u64(vandq_u64(load_u64(a), load_u64(b))));
    }
    vaddvq_u64(acc) + bits_and_count_scalar(a_rest, b_rest)
}

/// # Safety
/// Caller must ensure the required AArch64 NEON/CRC features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "neon")]
pub fn count_nonzero_u8_neon(a: &[u8]) -> u32 {
    use core::arch::aarch64::{vceqq_u8, vdupq_n_u8, vmvnq_u8};
    let zero = vdupq_n_u8(0);
    let (blocks, rest) = a.as_chunks::<16>();
    count_lanes(blocks, |v| vmvnq_u8(vceqq_u8(v, zero))) + count_nonzero_u8_scalar(rest)
}

/// # Safety
/// Caller must ensure the required AArch64 NEON/CRC features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "neon")]
pub fn bytes_to_bits_neon(flags: &[u8], invert: bool, out: &mut [u8]) {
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
pub fn bits_to_flags_neon(bits: &[u64], n: usize, flags: &mut [u8]) {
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
pub fn bits_to_idx_neon(bits: &[u64], base: u32, out: &mut [u32]) -> usize {
    use core::arch::aarch64::{vaddq_u32, vdupq_n_u32, vget_high_u16, vget_low_u16, vmovl_u8, vmovl_u16};
    select_bits(
        bits.iter().copied(),
        out,
        0,
        |w| base.wrapping_add((w as u32).wrapping_mul(64)),
        |first, bit| first.wrapping_add(bit),
        |slots, first, from, row| {
            let row = vmovl_u8(load_u8x8(row));
            let vb = vdupq_n_u32(first.wrapping_add(from));
            if let Some((lo_out, hi_rest)) = slots.split_first_chunk_mut::<4>()
                && let Some(hi_out) = hi_rest.first_chunk_mut::<4>()
            {
                store_u32(lo_out, vaddq_u32(vmovl_u16(vget_low_u16(row)), vb));
                store_u32(hi_out, vaddq_u32(vmovl_u16(vget_high_u16(row)), vb));
            }
        },
    )
}

/// # Safety
/// Caller must ensure the required AArch64 NEON/CRC features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "neon")]
pub fn mask_to_sel16_neon(sel: &mut [u16], mask: &[u64], n: u16) -> u16 {
    use core::arch::aarch64::{vaddq_u16, vdupq_n_u16, vmovl_u8};
    select_bits(
        masked_words(mask, usize::from(n)),
        sel,
        0,
        |w| (w * 64) as u16,
        |first, bit| first + bit as u16,
        |slots, first, from, row| {
            store_u16(slots, vaddq_u16(vmovl_u8(load_u8x8(row)), vdupq_n_u16(first + from as u16)));
        },
    ) as u16
}
