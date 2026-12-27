//! AArch64 NEON chunk-codec and columnar filter kernels.

use core::arch::aarch64::{
    uint64x2_t, vaddq_u64, vdupq_n_u64, vld1_u32, vmovl_u32, vreinterpretq_s64_u64, vst1q_s64,
};

use super::{alp_f8_from_keys_scalar, for_i64_u32_scalar, for_i64_u64_scalar, range_u8_scalar};
use crate::blocks::{lanes_word, map_chunks, word_blocks};
use crate::vec_neon::{load_u8, load_u64, movemask};

#[inline]
#[target_feature(enable = "neon")]
fn base_u64(base: i64) -> uint64x2_t {
    vdupq_n_u64(base as u64)
}

#[inline]
#[target_feature(enable = "neon")]
fn store_i64(dst: &mut [i64; 2], v: uint64x2_t) {
    // SAFETY: `dst` is two writable `i64`s.
    unsafe { vst1q_s64(dst.as_mut_ptr(), vreinterpretq_s64_u64(v)) }
}

#[inline]
#[target_feature(enable = "neon")]
fn widen_u32(s: &[u32; 2]) -> uint64x2_t {
    // SAFETY: `s` is two readable `u32`s.
    vmovl_u32(unsafe { vld1_u32(s.as_ptr()) })
}

for_i64_kernel!(
    for_i64_u32_neon,
    "neon",
    2,
    u32,
    base_u64,
    vaddq_u64,
    store_i64,
    widen_u32,
    for_i64_u32_scalar
);

for_i64_kernel!(
    for_i64_u64_neon,
    "neon",
    2,
    u64,
    base_u64,
    vaddq_u64,
    store_i64,
    load_u64,
    for_i64_u64_scalar
);

/// # Safety
/// Caller must ensure the required AArch64 NEON/CRC features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "neon")]
pub unsafe fn max32_neon(a: &[u32]) -> u32 {
    use core::arch::aarch64::{vdupq_n_u32, vld1q_u32, vmaxq_u32, vmaxvq_u32};
    let (blocks, rest) = a.as_chunks::<4>();
    // SAFETY: each block is 4 readable `u32`s.
    let vmax = blocks.iter().fold(vdupq_n_u32(0), |m, v| {
        vmaxq_u32(m, unsafe { vld1q_u32(v.as_ptr()) })
    });
    rest.iter().fold(vmaxvq_u32(vmax), |m, &x| m.max(x))
}

/// # Safety
/// Caller must ensure the required AArch64 NEON/CRC features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "neon")]
pub unsafe fn alp_f8_from_keys_neon(a: &mut [i64]) {
    use core::arch::aarch64::{
        vcltzq_s64, veorq_u64, vld1q_s64, vreinterpretq_u64_s64, vshrq_n_u64,
    };
    let (blocks, rest) = a.as_chunks_mut::<2>();
    for block in blocks {
        // SAFETY: `block` is two readable `i64`s.
        let k = unsafe { vld1q_s64(block.as_ptr()) };
        let xor_mask = vshrq_n_u64::<1>(vcltzq_s64(k));
        store_i64(block, veorq_u64(vreinterpretq_u64_s64(k), xor_mask));
    }
    alp_f8_from_keys_scalar(rest);
}

/// # Safety
/// Caller must ensure the required AArch64 NEON/CRC features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "neon")]
pub unsafe fn range_u8_neon(a: &[u8], lo: u8, span: u8, bits: &mut [u64]) {
    use core::arch::aarch64::{vcleq_u8, vdupq_n_u8, vsubq_u8};
    let vlo = vdupq_n_u8(lo);
    let vspan = vdupq_n_u8(span);
    let lane = |x: &[u8; 16]| u64::from(movemask(vcleq_u8(vsubq_u8(load_u8(x), vlo), vspan)));
    word_blocks(
        a,
        bits,
        |rows, slot| *slot = lanes_word(rows, lane),
        |a, bits| range_u8_scalar(a, lo, span, bits),
    );
}
