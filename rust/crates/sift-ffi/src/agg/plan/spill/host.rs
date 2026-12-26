//! PG_TRY-protected spill-set (`SiftSpillSet`) and Grace-join bitset (`SiftGjBits`) host helpers
//! shared by `join_grace.rs` and `star_radix.rs` (zero `siglongjmp` across Rust frames).

use core::ffi::c_void;
pub use sift_pg_agg_exec::shared::plan_spill_host::SIFT_SPILL_MAX_PARTS;

use sift_abi::{SiftErrBuf, SiftStatus};

pub const SIFT_SPILL_MIN_PARTS: u32 = 16;
pub(crate) use crate::agg::plan::bridge::shells::{
    gj_bits_close as sift_agg2_gj_bits_close, gj_bits_get as sift_agg2_gj_bits_get,
    gj_bits_open as sift_agg2_gj_bits_open, gj_bits_set as sift_agg2_gj_bits_set,
    spill_create as sift_agg2_spill_create, spill_drop as sift_agg2_spill_drop,
    spill_free as sift_agg2_spill_free, spill_get as sift_agg2_spill_get,
    spill_put as sift_agg2_spill_put, spill_rewind as sift_agg2_spill_rewind,
};

#[inline]
pub unsafe fn sift_spill_nparts_of(s: *const c_void) -> u32 {
    unsafe { crate::r3_aex_ffi::handles::sift_spill_nparts_of(s.cast()) }
}

#[inline]
pub unsafe fn sift_spill_part_records(s: *const c_void, part: u32) -> u64 {
    unsafe { crate::r3_aex_ffi::handles::sift_spill_part_records(s.cast(), part) }
}

#[inline]
pub unsafe fn sift_spill_part_bytes(s: *const c_void, part: u32) -> u64 {
    unsafe { crate::r3_aex_ffi::handles::sift_spill_part_bytes(s.cast(), part) }
}

#[inline]
pub unsafe fn sift_spill_total_bytes(s: *const c_void) -> u64 {
    unsafe { crate::r3_aex_ffi::handles::sift_spill_total_bytes(s.cast()) }
}

#[inline]
pub const fn spill_part_of(hash: u64, nparts: u32) -> u32 {
    ((hash >> 32) as u32) & (nparts - 1)
}

#[inline]
pub const fn next_pow2_u64(v: u64) -> u64 {
    if v <= 1 { 1 } else { v.next_power_of_two() }
}

#[inline]
pub fn set_err(err: *mut SiftErrBuf, st: SiftStatus, msg: &str) {
    crate::agg_core::exec::write_err_buf(err, st, msg, None, None);
}
