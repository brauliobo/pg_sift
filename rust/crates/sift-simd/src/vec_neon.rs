//! Safe AArch64 NEON load, store and mask helpers over fixed-size arrays.

use core::arch::aarch64::{
    float32x4_t, int64x2_t, uint8x8_t, uint8x16_t, uint16x8_t, uint32x2_t, uint32x4_t, uint64x2_t, vaddlvq_u16,
    vaddv_u8, vandq_u8, vdupq_n_u8, vdupq_n_u16, vget_high_u8, vget_low_u8, vld1_u8, vld1_u32, vld1q_f32, vld1q_s64,
    vld1q_u8, vld1q_u32, vld1q_u64, vpadalq_u8, vst1q_f32, vst1q_s64, vst1q_u8, vst1q_u16, vst1q_u32, vst1q_u64,
    vsubq_u8,
};

macro_rules! neon_io {
    (
        $(load $lname:ident([$lelem:ty; $ln:literal]) -> $lvec:ty = $linst:ident;)*
        $(store $sname:ident([$selem:ty; $sn:literal], $svec:ty) = $sinst:ident;)*
    ) => {
        $(
            #[inline]
            #[target_feature(enable = "neon")]
            pub(crate) fn $lname(src: &[$lelem; $ln]) -> $lvec {
                // SAFETY: `src` has the exact element count the NEON load reads.
                unsafe { $linst(src.as_ptr()) }
            }
        )*
        $(
            #[inline]
            #[target_feature(enable = "neon")]
            pub(crate) fn $sname(dst: &mut [$selem; $sn], v: $svec) {
                // SAFETY: `dst` has the exact element count the NEON store writes.
                unsafe { $sinst(dst.as_mut_ptr(), v) }
            }
        )*
    };
}

neon_io! {
    load load_u8x8([u8; 8]) -> uint8x8_t = vld1_u8;
    load load_u8([u8; 16]) -> uint8x16_t = vld1q_u8;
    load load_u32x2([u32; 2]) -> uint32x2_t = vld1_u32;
    load load_u32([u32; 4]) -> uint32x4_t = vld1q_u32;
    load load_u64([u64; 2]) -> uint64x2_t = vld1q_u64;
    load load_i64([i64; 2]) -> int64x2_t = vld1q_s64;
    load load_f32([f32; 4]) -> float32x4_t = vld1q_f32;
    store store_u8([u8; 16], uint8x16_t) = vst1q_u8;
    store store_u16([u16; 8], uint16x8_t) = vst1q_u16;
    store store_u32([u32; 4], uint32x4_t) = vst1q_u32;
    store store_u64([u64; 2], uint64x2_t) = vst1q_u64;
    store store_i64([i64; 2], int64x2_t) = vst1q_s64;
    store store_f32([f32; 4], float32x4_t) = vst1q_f32;
}

#[inline]
#[target_feature(enable = "neon")]
pub(crate) fn load_bmw128(src: &[crate::bm25::Bmw128; 4]) -> uint32x4_t {
    const { assert!(size_of::<[crate::bm25::Bmw128; 4]>() == 16) };
    // SAFETY: `Bmw128` is 4-byte `#[repr(C)]`, so 4 elements are 16 readable bytes.
    unsafe { vld1q_u32(src.as_ptr().cast()) }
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
