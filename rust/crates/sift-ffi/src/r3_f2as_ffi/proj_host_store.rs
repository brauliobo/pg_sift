//! C-ABI FFI cutover for:
//! - `src/col/f2/agg/proj/host.c` (326 LOC)
//! - `src/col/f2/store/scan_plan.c` (135 LOC)
//! - `src/col/f2/store/quals.c` (163 LOC)

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use crate::agg_exec_f2_ffi::f2_proj::{CSiftCell, SIFT_CELL_F8, SIFT_CELL_INT};
use crate::f2e_f2agg_ffi::pred::CColView;
use crate::r3_f2as_ffi::{err_failed, err_status, finish_out};
use sift_abi::{SiftErrBuf, SiftStatus};

// Verified offsets in `SiftAggProjHost` (sizeof == 96) and `SiftStoreScan` (sizeof == 4528).
const OFF_H_HEAP: usize = 48;
const OFF_SS_POSSIBLE: usize = 4444;

/// C-ABI mirror of `SiftStoreQuals` (`col/f2/store/scan.h`, 56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStoreQuals {
    pub keys: *mut c_void,
    pub nkeys: c_int,
    pub preds: *mut c_void,
    pub npreds: c_int,
    pub possible: bool,
    pub recheck: bool,
    pub cx: *mut c_void,
    pub nrt: c_int,
    pub rt: *mut c_void,
}

const _: () = {
    assert!(size_of::<CSiftStoreQuals>() == 56);
};

#[inline]
unsafe fn rd<T: Copy>(base: *const c_void, off: usize) -> T {
    // SAFETY: caller guarantees `base` is valid and `off` matches C layout.
    unsafe { ptr::read(base.cast::<u8>().add(off).cast::<T>()) }
}

use super::migrated_host_proj::{
    sift_r3_pg_host_assert_plan_hydrated, sift_r3_pg_host_base_build, sift_r3_pg_host_dv_dead,
    sift_r3_pg_host_scan_rest_col, sift_r3_pg_host_scan_rest_table, sift_r3_pg_store_bind_quals,
    sift_r3_pg_store_compile_quals, sift_r3_pg_store_key_preds, sift_r3_pg_store_par_plan,
    sift_r3_pg_store_par_stream,
};

/// Pure Rust extraction of `SiftCell` from `ColView` at row `r` (`proj/host.c:cell_of_view`).
///
/// # Safety
/// `v` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_cell_of_view(v: *const CColView, r: c_int) -> CSiftCell {
    // SAFETY: `v` is valid and properly aligned per caller contract.
    let view = unsafe { &*v };
    let idx = r as usize;
    // SAFETY: `view.isnull.add` is valid and within bounds per caller contract.
    let isnull = unsafe { *view.isnull.add(idx) };
    let tag = if view.tag.is_null() {
        0
    } else {
        // SAFETY: `view.tag.add` is valid and within bounds per caller contract.
        unsafe { *view.tag.add(idx) }
    };
    let (xp, xplen) = if view.xpay.is_null() {
        (ptr::null(), 0)
    } else {
        // SAFETY: `view.xpay.add` is valid and within bounds per caller contract.
        unsafe { (*view.xpay.add(idx), *view.xplen.add(idx)) }
    };
    let mut c = CSiftCell {
        isnull,
        tag,
        i: 0,
        f: 0.0,
        s: ptr::null(),
        slen: 0,
        xp,
        xplen,
    };
    if isnull {
        return c;
    }
    if view.kind == SIFT_CELL_INT {
        // SAFETY: `view.i.add` is valid and within bounds per caller contract.
        c.i = unsafe { *view.i.add(idx) };
    } else if view.kind == SIFT_CELL_F8 {
        // SAFETY: `view.f.add` is valid and within bounds per caller contract.
        c.f = unsafe { *view.f.add(idx) };
    } else {
        // SAFETY: `view.s.add` is valid and within bounds per caller contract.
        c.s = unsafe { *view.s.add(idx) };
        // SAFETY: `view.slen.add` is valid and within bounds per caller contract.
        c.slen = unsafe { *view.slen.add(idx) };
    }
    c
}

/// Rust cutover for `sift_agg_host_base`.
///
/// # Safety
/// `h`, `plan_p`, `out`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_agg_host_base(
    h: *const c_void,
    plan_p: *mut *const c_void,
    sort_kind: bool,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_pg_host_base_build`.
        unsafe { sift_r3_pg_host_base_build(h, plan_p, sort_kind, out, err) };
    };
    err_status(err)
}

/// Rust cutover for `sift_agg_host_dv_dead`.
///
/// # Safety
/// `h`, `b`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_agg_host_dv_dead(
    h: *const c_void,
    b: *const c_void,
    i: c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res: *mut c_void = {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_pg_host_dv_dead`.
        unsafe { sift_r3_pg_host_dv_dead(h, b, i, err) }
    };
    // SAFETY: caller provides a valid writable `out` pointer (or null).
    unsafe { finish_out(out, err, _res) }
}

/// Rust cutover for `sift_agg_host_scan_rest`.
///
/// # Safety
/// All pointer arguments must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_agg_host_scan_rest(
    h: *const c_void,
    plan: *const c_void,
    skip: *const u64,
    nskip: c_int,
    leaves: *const c_int,
    nleaves: c_int,
    fn_cb: *const c_void,
    arg: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res: bool = 'body: {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_pg_host_assert_plan_hydrated`.
        unsafe { sift_r3_pg_host_assert_plan_hydrated(plan, err) };
        if err_failed(err) {
            break 'body false;
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `rd`.
        let heap: *mut c_void = unsafe { rd(h, OFF_H_HEAP) };
        if !heap.is_null() {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_pg_host_scan_rest_col`.
            unsafe {
                sift_r3_pg_host_scan_rest_col(
                    h, plan, skip, nskip, leaves, nleaves, fn_cb, arg, err,
                )
            }
        } else {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_pg_host_scan_rest_table`.
            unsafe {
                sift_r3_pg_host_scan_rest_table(
                    h, plan, skip, nskip, leaves, nleaves, fn_cb, arg, err,
                )
            }
        }
    };
    // SAFETY: caller provides a valid writable `out` pointer (or null).
    unsafe { finish_out(out, err, _res) }
}

/// Rust cutover for `sift_f2_store_par_plan`.
///
/// # Safety
/// `s`, `out`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2_store_par_plan(
    s: *mut c_void,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_pg_store_par_plan`.
        unsafe { sift_r3_pg_store_par_plan(s, out, err) };
    };
    err_status(err)
}

/// Rust cutover for `sift_f2_store_par_stream`.
///
/// # Safety
/// `s`, `emit`, `arg`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2_store_par_stream(
    s: *mut c_void,
    bytes: usize,
    emit: *const c_void,
    arg: *mut c_void,
    out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res: usize = 'body: {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `rd`.
        let possible: bool = unsafe { rd(s, OFF_SS_POSSIBLE) };
        if !possible {
            break 'body 0;
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_pg_store_par_stream`.
        unsafe { sift_r3_pg_store_par_stream(s, bytes, emit, arg, err) }
    };
    // SAFETY: caller provides a valid writable `out` pointer (or null).
    unsafe { finish_out(out, err, _res) }
}

/// Rust cutover for `sift_f2_store_key_preds`.
///
/// # Safety
/// `rel`, `store`, `keys`, `cx`, `out`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2_store_key_preds(
    rel: *mut c_void,
    store: *const c_void,
    keys: *const c_void,
    nkeys: c_int,
    cx: *mut c_void,
    out: *mut CSiftStoreQuals,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_pg_store_key_preds`.
        unsafe { sift_r3_pg_store_key_preds(rel, store, keys, nkeys, cx, out, err) };
    };
    err_status(err)
}

/// Rust cutover for `sift_f2_store_compile_quals`.
///
/// # Safety
/// All pointer arguments must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2_store_compile_quals(
    rel: *mut c_void,
    store: *const c_void,
    quals: *const c_void,
    jsonqual: *mut c_void,
    cx: *mut c_void,
    out: *mut CSiftStoreQuals,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_pg_store_compile_quals`.
        unsafe { sift_r3_pg_store_compile_quals(rel, store, quals, jsonqual, cx, out, err) };
    };
    err_status(err)
}

/// Rust cutover for `sift_f2_store_bind_quals`.
///
/// # Safety
/// `rel`, `store`, `q`, `econtext`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2_store_bind_quals(
    rel: *mut c_void,
    store: *const c_void,
    q: *mut CSiftStoreQuals,
    econtext: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    'body: {
        // SAFETY: `q` is valid and non-null per caller contract.
        if unsafe { (*q).nrt } == 0 {
            break 'body;
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_pg_store_bind_quals`.
        unsafe { sift_r3_pg_store_bind_quals(rel, store, q, econtext, err) };
    };
    err_status(err)
}
