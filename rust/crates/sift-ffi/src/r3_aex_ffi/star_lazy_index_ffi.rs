//! Thin C-ABI exports for lazy B-tree dimension index matching
//! (`src/agg/star/lazy_int.h`), backed by `sift_agg_exec::star_lazy_index`.

use core::ffi::{c_int, c_void};

use sift_agg_exec::star_lazy_index::{lazy_const_op_matches, match_index_keys_at};

use crate::guard::{opt_slice, opt_slice_mut};

/// Matches `nkeys` join keys against B-tree index columns starting at `offset`.
///
/// # Safety
/// Pointer arguments must satisfy their declared lengths; `resolve_eq_cb` must not longjmp.
pub unsafe extern "C" fn sift_rs_star_lazy_match_index_keys_at(
    indnkeyatts: c_int,
    offset: c_int,
    nkeys: c_int,
    indkey: *const i16,
    indcollation: *const u32,
    key_attnum: *const i16,
    key_typid: *const u32,
    key_coll: *const u32,
    idx_col_out: *mut i16,
    eq_proc_out: *mut u32,
    resolve_eq_cb: Option<unsafe extern "C" fn(*mut c_void, c_int, u32) -> u32>,
    cb_ctx: *mut c_void,
) -> bool {
    let Some(cb) = resolve_eq_cb else {
        return false;
    };
    if indnkeyatts < 0 || offset < 0 || nkeys < 0 {
        return false;
    }
    let na = indnkeyatts as usize;
    let off = offset as usize;
    let nk = nkeys as usize;
    // SAFETY: caller provides slices covering `na` (index) and `nk` (keys).
    unsafe {
        match_index_keys_at(
            na,
            off,
            opt_slice(indkey, na),
            opt_slice(indcollation, na),
            opt_slice(key_attnum, nk),
            opt_slice(key_typid, nk),
            opt_slice(key_coll, nk),
            opt_slice_mut(idx_col_out, nk),
            opt_slice_mut(eq_proc_out, nk),
            |ic, typid| cb(cb_ctx, ic as c_int, typid),
        )
    }
}

/// Validates whether a candidate const-prefix operator matches an index column.
pub extern "C" fn sift_rs_star_lazy_const_op_ok(
    opno: u32,
    strategy: c_int,
    bt_equal_strategy: c_int,
    indcollation: u32,
    op_inputcollid: u32,
    opcode: u32,
) -> bool {
    lazy_const_op_matches(
        opno,
        strategy,
        bt_equal_strategy,
        indcollation,
        op_inputcollid,
        opcode,
    )
}
