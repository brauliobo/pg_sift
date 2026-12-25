//! Power-of-two rounding. `MAXALIGN` on supported targets is `align8`.

use alloc::vec::Vec;

/// Rounds `v` up to a multiple of the power of two `a`.
#[inline]
pub const fn align_up(v: usize, a: usize) -> usize {
    (v + (a - 1)) & !(a - 1)
}

#[inline]
pub const fn align4(n: usize) -> usize {
    align_up(n, 4)
}

#[inline]
pub const fn align8(n: usize) -> usize {
    align_up(n, 8)
}

#[inline]
pub const fn align8_u32(n: u32) -> u32 {
    (n + 7) & !7
}

/// `sift_align8` for wire offsets and lengths.
#[inline]
pub const fn align8_u64(n: u64) -> u64 {
    (n + 7) & !7
}

/// Appends zero bytes until `out.len()` is a multiple of 8.
#[inline]
pub fn pad8(out: &mut Vec<u8>) {
    out.resize(align8(out.len()), 0);
}
