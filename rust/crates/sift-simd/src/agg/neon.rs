//! AArch64 NEON and ARM CRC32 aggregation kernels.

use super::{crc32c_hw, ht_next_occupied_scalar};
use crate::vec_neon::{load_u8, movemask};

/// # Safety
/// Caller must ensure the required AArch64 NEON/CRC features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "crc")]
pub unsafe fn crc32c_update_neon(crc: u32, data: &[u8]) -> u32 {
    use core::arch::aarch64::{__crc32cb, __crc32cd, __crc32ch, __crc32cw};
    crc32c_hw(
        crc,
        data,
        |c| c,
        |c| c,
        |c, w| __crc32cd(c, w),
        |c, w| __crc32cw(c, w),
        |c, w| __crc32ch(c, w),
        |c, b| __crc32cb(c, b),
    )
}

/// # Safety
/// Caller must ensure the required AArch64 NEON/CRC features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "neon")]
pub unsafe fn ht_match16_neon(ctrl: &[u8; 16], byte: u8) -> u32 {
    use core::arch::aarch64::{vceqq_u8, vdupq_n_u8};
    movemask(vceqq_u8(load_u8(ctrl), vdupq_n_u8(byte)))
}

/// # Safety
/// Caller must ensure the required AArch64 NEON/CRC features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "neon")]
pub unsafe fn ht_next_occupied_neon(ctrl: &[u8], mut pos: usize) -> usize {
    use core::arch::aarch64::{vcltzq_s8, vreinterpretq_s8_u8};
    while let Some(block) = ctrl.get(pos..).and_then(<[u8]>::first_chunk::<16>) {
        let m = movemask(vcltzq_s8(vreinterpretq_s8_u8(load_u8(block))));
        if m != 0 {
            return pos + m.trailing_zeros() as usize;
        }
        pos += 16;
    }
    ht_next_occupied_scalar(ctrl, pos)
}

#[target_feature(enable = "crc")]
pub(super) unsafe fn key_lanes_neon(seeds: [u32; 3], first: u64, rest: &[u8]) -> [u32; 3] {
    super::key_lanes(seeds, first, rest, |c, w| {
        core::arch::aarch64::__crc32cd(c, w)
    })
}
