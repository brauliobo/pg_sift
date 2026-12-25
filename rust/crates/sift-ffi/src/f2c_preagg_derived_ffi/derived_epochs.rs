//! Live C-ABI FFI exports replacing pure epoch math & digest helpers in
//! `src/col/f2/derived/ledger_epochs.c`, backed by `sift-f2-wire::page::crc32c`.

use core::ffi::c_int;
use core::mem::size_of;
use core::slice;
use sift_abi::format::SIFT_PAGE_PAYLOAD;

use sift_f2_wire::page::crc32c;

// BLCKSZ - PageHeaderData(24) - SiftPageOpaqueData(16)
const EPOCH_PAGE_HDR: u64 = 16;
const EPOCH_CAP: u32 = (((SIFT_PAGE_PAYLOAD as u64) - EPOCH_PAGE_HDR) / 32) as u32;
/// C-ABI mirror of `SiftDerivedEpoch` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDerivedEpoch {
    pub src_gen: u64,
    pub dv_gen: u64,
    pub ndead: u64,
    pub part_id: u32,
    pub settled: u32,
}

const _: () = assert!(size_of::<SiftDerivedEpoch>() == 32);

/// C-ABI mirror of `SiftDerivedWatermark` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftDerivedWatermark {
    pub part_gen: u64,
    pub head: u32,
    pub count: u32,
}

const _: () = assert!(size_of::<SiftDerivedWatermark>() == 16);

/// Returns the number of legacy epoch chain pages required for `n` epochs.
#[unsafe(no_mangle)]
pub extern "C" fn sift_derived_epoch_pages(n: u32) -> c_int {
    n.div_ceil(EPOCH_CAP) as c_int
}

/// Computes the canonical 64-bit EpochTree digest over `count` epochs.
///
/// # Safety
/// `epochs` must hold `count` readable `SiftDerivedEpoch`s when `count > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_epoch_digest(
    epochs: *const SiftDerivedEpoch,
    count: u32,
) -> u64 {
    if count == 0 || epochs.is_null() {
        return 0;
    }
    let n = count as usize;
    // SAFETY: `epochs` holds `n * 32` readable bytes.
    let raw =
        unsafe { slice::from_raw_parts(epochs.cast::<u8>(), n * size_of::<SiftDerivedEpoch>()) };
    let lo = crc32c(raw);
    let mut h = (u64::from(count) << 32) ^ u64::from(lo) ^ 0x9e37_79b9_7f4a_7c15;
    // SAFETY: `epochs` holds `n` `SiftDerivedEpoch` entries.
    let items = unsafe { slice::from_raw_parts(epochs, n) };
    for e in items {
        let x = e.src_gen
            ^ e.dv_gen.wrapping_mul(0xbf58_476d_1ce4_e5b9)
            ^ e.ndead.wrapping_mul(0x94d0_49bb_1331_11eb)
            ^ ((u64::from(e.part_id) << 32) | u64::from(e.settled));
        h ^= x
            .wrapping_add(0x9e37_79b9_7f4a_7c15)
            .wrapping_add(h << 6)
            .wrapping_add(h >> 2);
    }
    if h != 0 { h } else { 1 }
}
