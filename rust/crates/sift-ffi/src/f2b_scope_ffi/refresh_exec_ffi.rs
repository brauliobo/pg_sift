//! Thin C-ABI FFI adapter for `src/col/f2/scope/refresh.c` pure helpers.

use sift_f2_scope_store::refresh_exec::{
    compute_maint_lru_slots, compute_storage_refresh_cap, find_restamp_hdr_offset,
    parse_restamp_trailer, rebuild_smaller_precheck,
};

use crate::guard::opt_slice;

/// Validates trailer bytes for `refresh_restamp_only`.
///
/// # Safety
/// `trailer` covers 16 bytes; `nsec_out` and `dir_off_out` are writable.
pub(crate) unsafe fn sift_rs_f2b_restamp_parse_trailer(
    trailer: *const u8,
    nsec_out: *mut u32,
    dir_off_out: *mut u64,
) -> bool {
    // SAFETY: `trailer` covers 16 bytes.
    let raw = unsafe { opt_slice(trailer, 16) };
    let Some((nsec, dir_off)) = parse_restamp_trailer(raw) else {
        return false;
    };
    // SAFETY: output pointers are writable.
    unsafe {
        *nsec_out = nsec;
        *dir_off_out = dir_off;
    }
    true
}

/// Finds `SEC_SCOPE_HDR` offset in `dir_bytes` for `refresh_restamp_only`.
///
/// # Safety
/// `dir_bytes` covers `nsec * 24` bytes; `hdr_off_out` is writable.
pub(crate) unsafe fn sift_rs_f2b_restamp_find_hdr(
    dir_bytes: *const u8,
    nsec: u32,
    min_hdr_len: u64,
    hdr_off_out: *mut u64,
) -> bool {
    // SAFETY: `dir_bytes` covers `nsec * 24` bytes.
    let raw = unsafe { opt_slice(dir_bytes, (nsec as usize) * 24) };
    let Some(off) = find_restamp_hdr_offset(raw, nsec, min_hdr_len) else {
        return false;
    };
    // SAFETY: `hdr_off_out` is writable.
    unsafe { *hdr_off_out = off };
    true
}

/// Pure helpers for `refresh.c`.
pub(crate) fn sift_rs_f2b_storage_refresh_cap(cap: u64, pub_cost: u64) -> u64 {
    compute_storage_refresh_cap(cap, pub_cost)
}

pub(crate) fn sift_rs_f2b_maint_lru_slots(room: usize, chunk_bytes: usize, max_slots: u32) -> u32 {
    compute_maint_lru_slots(room, chunk_bytes, max_slots)
}

pub(crate) fn sift_rs_f2b_rebuild_smaller_precheck(reread: u64, live: u64) -> bool {
    rebuild_smaller_precheck(reread, live)
}
