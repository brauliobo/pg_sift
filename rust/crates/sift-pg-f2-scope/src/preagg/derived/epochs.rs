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
pub use sift_pg_f2_storage::host::SiftDerivedEpoch;

const _: () = assert!(size_of::<SiftDerivedEpoch>() == 32);

pub use sift_pg_f2_storage::host::SiftDerivedWatermark;

const _: () = assert!(size_of::<SiftDerivedWatermark>() == 16);

/// Returns the number of legacy epoch chain pages required for `n` epochs.
pub(crate) fn sift_derived_epoch_pages(n: u32) -> c_int {
    n.div_ceil(EPOCH_CAP) as c_int
}

/// Computes the canonical 64-bit EpochTree digest over `count` epochs.
///
/// # Safety
/// `epochs` must hold `count` readable `SiftDerivedEpoch`s when `count > 0`.
pub(crate) unsafe fn sift_derived_epoch_digest(epochs: *const SiftDerivedEpoch, count: u32) -> u64 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if count == 0 || epochs.is_null() {
            return 0;
        }
        let n = count as usize;
        let raw = slice::from_raw_parts(epochs.cast::<u8>(), n * size_of::<SiftDerivedEpoch>());
        let lo = crc32c(raw);
        let mut h = (u64::from(count) << 32) ^ u64::from(lo) ^ 0x9e37_79b9_7f4a_7c15;
        let items = slice::from_raw_parts(epochs, n);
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
}
