//! C-ABI FFI cutover for:
//! - `src/col/f2/agg/proj/sort_ios.c` (`col/f2/agg/proj/sort_ios.h`)
//! - `src/col/f2/agg/proj/sort_limit.c` (`col/f2/agg/proj/sort_limit.h`)

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::HostMemCtx;
use sift_f2_agg::proj::{SIFT_PROJ_VET_CACHE_SZ, limit_rows, sort_ios_type_ok, vet_cache_idx};

use crate::agg_exec_f2_ffi::f2_proj::CSiftCell;
use crate::f2e_f2agg_ffi::{host_alloc_in, host_free_ptr};
use crate::r3_f2as_ffi::{err_failed, err_status, finish_out};
use sift_abi::{SiftErrBuf, SiftStatus};

/// Maximum attributes in `SortIosCols` (`SORT_IOS_MAX` in `sort_ios.h`).
pub const SORT_IOS_MAX: usize = 8;

/// C-ABI mirror of `SortIosCols` (`src/col/f2/agg/proj/sort_ios.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSortIosCols {
    pub n: c_int,
    pub att: [i16; SORT_IOS_MAX],
    pub leaf: [i16; SORT_IOS_MAX],
}

/// C-ABI mirror of `SiftProjVetEnt` (`src/col/f2/agg/proj/sort_ios.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftProjVetEnt {
    pub tid: u64,
    pub tup: *mut c_void,
    pub valid: bool,
}

/// C-ABI mirror of `SiftProjVetCache` (`src/col/f2/agg/proj/sort_ios.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftProjVetCache {
    pub ents: *mut CSiftProjVetEnt,
    pub slot: *mut c_void,
}

const _: () = {
    assert!(size_of::<CSortIosCols>() == 36);
    assert!(size_of::<CSiftProjVetEnt>() == 24);
    assert!(size_of::<CSiftProjVetCache>() == 16);
};

use super::migrated_proj_sort::{
    sift_r3_pg_drop_slot, sift_r3_pg_sort_bound_fixed, sift_r3_pg_sort_exec_limit_vals,
    sift_r3_pg_sort_ios_answers, sift_r3_pg_sort_ios_fill_slot, sift_r3_pg_sort_plan_limit_vals,
    sift_r3_pg_vet_cache_copy_minimal, sift_r3_pg_vet_cache_copy_out,
    sift_r3_pg_vet_cache_make_slot,
};

/// Returns whether a column of PostgreSQL type OID `typid` can reconstruct its datum
/// from projection cells (`sift_agg_sort_ios_type`).
pub(crate) fn sift_agg_sort_ios_type(typid: u32) -> bool {
    sort_ios_type_ok(typid)
}

/// Rust worker behind `sift_agg_sort_ios_fill`.
///
/// # Safety
/// Pointers must be valid for the call duration.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_sort_ios_fill(
    slot: *mut c_void,
    cols: *const CSortIosCols,
    store: *const c_void,
    row: *const CSiftCell,
    cx: *mut HostMemCtx,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res: bool = (|| -> bool {
        if slot.is_null() || cols.is_null() || row.is_null() {
            return false;
        }
        // SAFETY: `cols` is valid; check exception tags before invoking PG slot fill.
        let c = unsafe { &*cols };
        for i in 0..c.n.max(0) as usize {
            let leaf = c.leaf[i] as usize;
            // SAFETY: `leaf` indexes `row`.
            let cell = unsafe { &*row.add(leaf) };
            if cell.tag != 0 {
                return false;
            }
        }
        // SAFETY: guarded PG slot fill hook.
        unsafe { sift_r3_pg_sort_ios_fill_slot(slot, cols, store, row, cx, err) }
    })();
    // SAFETY: caller provides a valid writable `out` pointer (or null).
    unsafe { finish_out(out, err, _res) }
}

/// Rust worker behind `sift_agg_sort_ios_answers`.
///
/// # Safety
/// Pointers must be valid for the call duration.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_sort_ios_answers(
    guard: *mut c_void,
    snap: *mut c_void,
    rel: *mut c_void,
    addr: u64,
    vmbuf: *mut c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res: bool = (|| -> bool {
        if guard.is_null() || snap.is_null() || rel.is_null() || vmbuf.is_null() {
            return false;
        }
        // SAFETY: guarded PG visibility-map + manifest check hook.
        unsafe { sift_r3_pg_sort_ios_answers(guard, snap, rel, addr, vmbuf, err) }
    })();
    // SAFETY: caller provides a valid writable `out` pointer (or null).
    unsafe { finish_out(out, err, _res) }
}

/// Rust worker behind `sift_proj_vet_cache_put`.
///
/// # Safety
/// `c`, `cx`, and `src` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_vet_cache_put(
    c: *mut CSiftProjVetCache,
    cx: *mut HostMemCtx,
    tid: u64,
    src: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    (|| {
        if c.is_null() || src.is_null() {
            return;
        }
        // SAFETY: `c` is valid.
        let cache = unsafe { &mut *c };
        if cache.ents.is_null() {
            let bytes = SIFT_PROJ_VET_CACHE_SZ * size_of::<CSiftProjVetEnt>();
            // SAFETY: allocates zeroed cache entries in `cx` via non-throwing host allocator.
            cache.ents = unsafe { host_alloc_in(cx, bytes, 8, true) }.cast::<CSiftProjVetEnt>();
            if cache.ents.is_null() {
                return;
            }
        }
        if cache.slot.is_null() {
            // SAFETY: guarded PG slot creation hook.
            cache.slot = unsafe { sift_r3_pg_vet_cache_make_slot(cx, src, err) };
            if err_failed(err) || cache.slot.is_null() {
                return;
            }
        }
        let idx = vet_cache_idx(tid);
        // SAFETY: `idx < SIFT_PROJ_VET_CACHE_SZ` within `cache.ents`.
        let ent = unsafe { &mut *cache.ents.add(idx) };
        if !ent.tup.is_null() {
            // SAFETY: frees prior minimal tuple allocated by PG in `cx`.
            unsafe { host_free_ptr(ent.tup) };
            ent.tup = ptr::null_mut();
            ent.valid = false;
        }
        // SAFETY: guarded PG minimal tuple copy hook.
        let tup = unsafe { sift_r3_pg_vet_cache_copy_minimal(cx, src, err) };
        if err_failed(err) {
            return;
        }
        ent.tid = tid;
        ent.tup = tup;
        ent.valid = true;
    })();
    err_status(err)
}

/// Rust worker behind `sift_proj_vet_cache_take`.
///
/// # Safety
/// `c` and `dst` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_vet_cache_take(
    c: *mut CSiftProjVetCache,
    tid: u64,
    dst: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res: bool = (|| -> bool {
        if c.is_null() || dst.is_null() {
            return false;
        }
        // SAFETY: `c` is valid.
        let cache = unsafe { &mut *c };
        if cache.ents.is_null() {
            return false;
        }
        let idx = vet_cache_idx(tid);
        // SAFETY: `idx < SIFT_PROJ_VET_CACHE_SZ` within `cache.ents`.
        let ent = unsafe { &mut *cache.ents.add(idx) };
        if !ent.valid || ent.tid != tid {
            return false;
        }
        let tup = ent.tup;
        ent.tup = ptr::null_mut();
        ent.valid = false;
        // SAFETY: guarded PG slot copy hook.
        unsafe { sift_r3_pg_vet_cache_copy_out(cache.slot, tup, dst, err) };
        // SAFETY: frees minimal tuple after copying into `dst`.
        unsafe { host_free_ptr(tup) };
        !err_failed(err)
    })();
    // SAFETY: caller provides a valid writable `out` pointer (or null).
    unsafe { finish_out(out, err, _res) }
}

/// Rust worker behind `sift_proj_vet_cache_end`.
///
/// # Safety
/// `c` must be null or a valid `SiftProjVetCache`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_vet_cache_end(
    c: *mut CSiftProjVetCache,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    (|| {
        if c.is_null() {
            return;
        }
        // SAFETY: `c` is valid.
        let cache = unsafe { &mut *c };
        if !cache.slot.is_null() {
            // SAFETY: guarded PG slot drop hook.
            unsafe { sift_r3_pg_drop_slot(cache.slot, err) };
        }
        cache.slot = ptr::null_mut();
        cache.ents = ptr::null_mut();
    })();
    err_status(err)
}

/// Rust worker behind `sift_agg_sort_bound_fixed`.
///
/// # Safety
/// `e` must be null or a valid PG `Node *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_sort_bound_fixed(
    e: *const c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res: bool = (|| -> bool {
        if e.is_null() {
            return true;
        }
        // SAFETY: guarded PG expression walk hook.
        unsafe { sift_r3_pg_sort_bound_fixed(e, err) }
    })();
    // SAFETY: caller provides a valid writable `out` pointer (or null).
    unsafe { finish_out(out, err, _res) }
}

/// Rust worker behind `sift_agg_sort_plan_limit`.
///
/// # Safety
/// `root` and `q` must be valid PG pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_sort_plan_limit(
    root: *mut c_void,
    q: *const c_void,
    guess: i64,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res: c_int = (|| -> c_int {
        let mut n = guess;
        let mut off = 0i64;
        // SAFETY: guarded PG expression estimator hook.
        unsafe { sift_r3_pg_sort_plan_limit_vals(root, q, guess, &mut n, &mut off, err) };
        if err_failed(err) {
            return -1;
        }
        limit_rows(n, off)
    })();
    // SAFETY: caller provides a valid writable `out` pointer (or null).
    unsafe { finish_out(out, err, _res) }
}

/// Rust worker behind `sift_agg_sort_exec_limit`.
///
/// # Safety
/// `limit_expr`, `offset_expr`, and `econtext` must be valid PG pointers (or null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_sort_exec_limit(
    limit_expr: *mut c_void,
    offset_expr: *mut c_void,
    econtext: *mut c_void,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res: c_int = (|| -> c_int {
        if limit_expr.is_null() {
            return -1;
        }
        let mut has_limit = false;
        let mut n = 0i64;
        let mut off = 0i64;
        // SAFETY: guarded PG expression evaluation hook.
        unsafe {
            sift_r3_pg_sort_exec_limit_vals(
                limit_expr,
                offset_expr,
                econtext,
                &mut has_limit,
                &mut n,
                &mut off,
                err,
            );
        }
        if err_failed(err) || !has_limit {
            return -1;
        }
        limit_rows(n, off)
    })();
    // SAFETY: caller provides a valid writable `out` pointer (or null).
    unsafe { finish_out(out, err, _res) }
}
