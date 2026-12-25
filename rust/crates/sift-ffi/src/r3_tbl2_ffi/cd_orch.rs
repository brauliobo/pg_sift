//! Rust orchestration for `col_delta` chain_out, latest_of, modify_verdict,
//! disk_abort/finish, and fold/trail helpers.

use core::ffi::{c_int, c_void};
use core::ptr;

use crate::flip4_table_f2::cd_epq::CSiftColDeltaLast;
use crate::r3_core_ffi::CFullTransactionId;
use crate::r3_f2_fm_ffi::col_delta_core::chain::sift_col_delta_batch_free;
use crate::r3_tbl2_ffi::cd_api::{sift_col_delta_carry_end, sift_col_delta_carry_feed};
use crate::r3_tbl2_ffi::cd_compact::{
    CSiftColDeltaBatch, CSiftColDeltaCompactPlan, CSiftColDeltaPageSource, CSiftColDeltaRemap,
    SiftColDeltaCarryRs, sift_col_delta_carry_begin, sift_col_delta_carry_free,
};
use crate::r3_tbl2_ffi::cd_xlog::CSiftColDeltaAnchor;

use crate::r3_tbl2_ffi::pg_leaf::cd_disk::cd_disk_release_and_free as sift_pg_cd_disk_release_and_free;
use crate::r3_tbl2_ffi::pg_leaf::cd_exec::{
    cd_chain_out_alloc as sift_pg_cd_chain_out_alloc,
    cd_chain_out_append_page as sift_pg_cd_chain_out_append_page,
    cd_chain_out_disk_ptr as sift_pg_cd_chain_out_disk_ptr, cd_chain_out_drop,
    cd_chain_out_prep_feed as sift_pg_cd_chain_out_prep_feed,
    cd_chain_out_take_carry as sift_pg_cd_chain_out_take_carry,
    cd_latest_of_into as sift_pg_cd_latest_of_into,
    cd_modify_verdict_into as sift_pg_cd_modify_verdict_into,
};

unsafe extern "C" fn chain_out_page_cb(ctx: *mut c_void, p: *mut CSiftColDeltaBatch) {
    // SAFETY: appends batch page via disk writer and frees batch.
    unsafe {
        sift_pg_cd_chain_out_append_page(ctx, p);
        sift_col_delta_batch_free(p.cast());
    }
}

/// Direct C-ABI entrypoint `sift_col_delta_chain_out_begin`.
///
/// # Safety
/// `r`, `e`, and `a` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_chain_out_begin(
    r: *mut c_void,
    e: *const c_void,
    a: *mut CSiftColDeltaAnchor,
) -> *mut c_void {
    let mut carry_slot = ptr::null_mut();
    // SAFETY: allocates `SiftColDeltaChainOut` in PG context and attaches Rust carry.
    unsafe {
        let o = sift_pg_cd_chain_out_alloc(r, e, a, chain_out_page_cb, &mut carry_slot);
        *carry_slot = sift_col_delta_carry_begin(chain_out_page_cb, o).cast();
        o
    }
}

/// Direct C-ABI entrypoint `sift_col_delta_chain_out_feed`.
///
/// # Safety
/// Pointers must match `sift_col_delta_chain_out_feed` C signature.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_chain_out_feed(
    o: *mut c_void,
    p: *const CSiftColDeltaCompactPlan,
    s: *const CSiftColDeltaPageSource,
    next: CFullTransactionId,
    rm: *const CSiftColDeltaRemap,
) {
    // SAFETY: reserves page generations and feeds carry.
    unsafe {
        let carry =
            sift_pg_cd_chain_out_prep_feed(o, (*s).npages, next).cast::<SiftColDeltaCarryRs>();
        sift_col_delta_carry_feed(carry, p, s, next, rm);
    }
}

/// Direct C-ABI entrypoint `sift_col_delta_chain_out_seal`.
///
/// # Safety
/// `o` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_chain_out_seal(o: *mut c_void) {
    // SAFETY: takes carry pointer and seals carry.
    unsafe {
        let carry = sift_pg_cd_chain_out_take_carry(o).cast::<SiftColDeltaCarryRs>();
        if !carry.is_null() {
            sift_col_delta_carry_end(carry);
        }
    }
}

/// Direct C-ABI entrypoint `sift_col_delta_chain_out_free`.
///
/// # Safety
/// `o` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_chain_out_free(o: *mut c_void) {
    // SAFETY: frees unsealed carry if present and frees `o`.
    unsafe {
        let carry = sift_pg_cd_chain_out_take_carry(o).cast::<SiftColDeltaCarryRs>();
        if !carry.is_null() {
            sift_col_delta_carry_free(carry);
        }
        cd_chain_out_drop(o);
    }
}

/// Direct C-ABI entrypoint `sift_col_delta_chain_out_disk`.
///
/// # Safety
/// `o` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_chain_out_disk(o: *mut c_void) -> *mut c_void {
    // SAFETY: returns `&o->d`.
    unsafe { sift_pg_cd_chain_out_disk_ptr(o) }
}

/// Direct C-ABI entrypoint `sift_col_delta_disk_abort`.
///
/// # Safety
/// `d` may be null or a valid `SiftColDeltaDiskChain *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_disk_abort(d: *mut c_void) {
    if !d.is_null() {
        // SAFETY: releases uncommitted allocated blocks quietly and frees tracked arrays.
        unsafe { sift_pg_cd_disk_release_and_free(d, true) };
    }
}

/// Direct C-ABI entrypoint `sift_col_delta_disk_finish`.
///
/// # Safety
/// `d` may be null or a valid `SiftColDeltaDiskChain *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_disk_finish(d: *mut c_void) {
    if !d.is_null() {
        // SAFETY: releases replaced blocks quietly and frees tracked arrays.
        unsafe { sift_pg_cd_disk_release_and_free(d, false) };
    }
}

/// Direct C-ABI entrypoint `sift_col_delta_latest_of`.
///
/// # Safety
/// `r` and `l` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_latest_of(
    r: *mut c_void,
    l: *const c_void,
    t: u64,
) -> CSiftColDeltaLast {
    let mut last = CSiftColDeltaLast {
        found: false,
        xid: 0,
        cid: 0,
    };
    // SAFETY: reads latest column-delta writer for `(r, l, t)`.
    unsafe { sift_pg_cd_latest_of_into(r, l, t, &mut last) };
    last
}

/// Helper for `sift_col_delta_modify_verdict` writing into caller's `SiftColDeltaVerdict *`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_cd_modify_verdict_into(
    r: *mut c_void,
    l: *const c_void,
    t: u64,
    c: u32,
    s: *mut c_void,
    out: *mut c_void,
) {
    // SAFETY: reads latest writer and judges modify verdict.
    unsafe {
        let last = sift_col_delta_latest_of(r, l, t);
        sift_pg_cd_modify_verdict_into(r, l, t, c, s, &last, out);
    }
}
