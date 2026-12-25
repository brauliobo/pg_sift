//! Safe AArch64 NEON load, store and mask helpers over fixed-size arrays.

use core::arch::aarch64::{
    uint8x16_t, uint64x2_t, vaddlvq_u16, vaddv_u8, vandq_u8, vdupq_n_u8, vdupq_n_u16, vget_high_u8,
    vget_low_u8, vld1q_u8, vld1q_u64, vpadalq_u8, vst1q_u8, vst1q_u64, vsubq_u8,
};

#[inline]
#[target_feature(enable = "neon")]
pub(crate) fn load_u8(src: &[u8; 16]) -> uint8x16_t {
    // SAFETY: `src` is 16 readable bytes.
    unsafe { vld1q_u8(src.as_ptr()) }
}

#[inline]
#[target_feature(enable = "neon")]
pub(crate) fn store_u8(dst: &mut [u8; 16], v: uint8x16_t) {
    // SAFETY: `dst` is 16 writable bytes.
    unsafe { vst1q_u8(dst.as_mut_ptr(), v) }
}

#[inline]
#[target_feature(enable = "neon")]
pub(crate) fn load_u64(src: &[u64; 2]) -> uint64x2_t {
    // SAFETY: `src` is two readable `u64`s.
    unsafe { vld1q_u64(src.as_ptr()) }
}

#[inline]
#[target_feature(enable = "neon")]
pub(crate) fn store_u64(dst: &mut [u64; 2], v: uint64x2_t) {
    // SAFETY: `dst` is two writable `u64`s.
    unsafe { vst1q_u64(dst.as_mut_ptr(), v) }
}

/// One bit per byte lane of a comparison result.
#[inline]
#[target_feature(enable = "neon")]
pub(crate) fn movemask(hits: uint8x16_t) -> u32 {
    const WEIGHTS: [u8; 16] = [1, 2, 4, 8, 16, 32, 64, 128, 1, 2, 4, 8, 16, 32, 64, 128];
    let t = vandq_u8(hits, load_u8(&WEIGHTS));
    u32::from(vaddv_u8(vget_low_u8(t))) | (u32::from(vaddv_u8(vget_high_u8(t))) << 8)
}

/// Counts the byte lanes `hit` sets to `0xFF`, folding the per-lane counts before they can overflow.
#[inline]
#[target_feature(enable = "neon")]
pub(crate) fn count_lanes(blocks: &[[u8; 16]], hit: impl Fn(uint8x16_t) -> uint8x16_t) -> u32 {
    let mut acc16 = vdupq_n_u16(0);
    for run in blocks.chunks(240) {
        let mut acc8 = vdupq_n_u8(0);
        for block in run {
            acc8 = vsubq_u8(acc8, hit(load_u8(block)));
        }
        acc16 = vpadalq_u8(acc16, acc8);
    }
    vaddlvq_u16(acc16)
}
