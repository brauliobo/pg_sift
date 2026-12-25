//! Rust implementation of `sift_f2_unnest_par_ops` (`morsel.c`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2d_storage_ffi::f2_root_ffi::sift_f2_staged_index;
use crate::f2e_f2agg_ffi::map_cover_ffi::sift_rs_mc_try_granule;
use crate::r3_aex_ffi::agg_abi::{CSiftAggScanStats, CSiftAggSpec};
use crate::r3_f2as_ffi::agg_small::CSiftF2ExtBatch;
use crate::r3_f2as_ffi::sink_ext_core::{
    sift_f2_pull_stats, sift_r3_rs_pull_begin_units, sift_r3_rs_pull_end, sift_r3_rs_pull_unit,
};
use crate::r3_f2as_ffi::sink_ext_granule::sift_r3_rs_pull_next;
use crate::r3_f2su_ffi::unnest_run::abi::*;
use crate::r3_f2su_ffi::unnest_run::cols::{count_grans, sift_f2_unnest_close};
use crate::r3_f2su_ffi::unnest_run::{unnest_batch_inner, unnest_open_run_inner};

#[repr(C, align(64))]
struct UMorselState {
    u: CUnRun,
    heap: *mut c_void,
    index: *mut c_void,
    map: *mut c_void,
    map_tried: bool,
    cx: *mut c_void,
    err: *mut SiftErrBuf,
}

unsafe extern "C" fn um_try_granule(arg: *mut c_void, offer: *const c_void) -> bool {
    // SAFETY: `arg` points to a live `UMorselState`.
    let p = unsafe { &mut *arg.cast::<UMorselState>() };
    let mut eb = SiftErrBuf::uninit_header();
    let err = if p.err.is_null() {
        eb.as_mut_ptr()
    } else {
        p.err
    };
    if !p.map_tried {
        // SAFETY: switches to `p.cx`, begins map preagg under `SIFT_HOST_TRY`, restores old cx.
        let old = unsafe { u_pg_mcxt_ctx(p.cx, 2) };
        p.map_tried = true;
        let st = unsafe { u_pg_map_begin(&mut p.u, &mut p.map, err) };
        unsafe { u_pg_mcxt_ctx(old, 2) };
        if st != SiftStatus::Ok {
            return false;
        }
    }
    if p.map.is_null() {
        return false;
    }
    let mut hit = false;
    // SAFETY: direct Rust `sift_rs_mc_try_granule`.
    let st = unsafe { sift_rs_mc_try_granule(p.map.cast(), offer.cast(), &mut hit, err) };
    st == SiftStatus::Ok && hit
}

/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_unnest_morsel_begin(
    spec: *const CSiftAggSpec,
    heap: *mut c_void,
    index: *mut c_void,
    keys: *mut c_void,
    nkeys: i32,
    snap: *mut c_void,
    stats: *mut CSiftAggScanStats,
    star: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: creates dedicated mcxt for morsel scan.
    let cx = unsafe {
        sift_f2agg_mcxt_create(
            ptr::null_mut(),
            c"sift f2 unnest parallel scan".as_ptr(),
            err,
        )
    };
    if cx.is_null() {
        return status_from_err(err);
    }
    // SAFETY: switches into `cx`.
    let old = unsafe { u_pg_mcxt_ctx(cx, 2) };
    let p_raw = unsafe {
        u_pg_alloc(
            cx,
            ptr::null_mut(),
            0,
            size_of::<UMorselState>(),
            64,
            true,
            err,
        )
    };
    if p_raw.is_null() {
        unsafe { u_pg_mcxt_ctx(old, 2) };
        return status_from_err(err);
    }
    // SAFETY: `p_raw` is freshly zeroed and aligned to 64.
    let p = unsafe { &mut *p_raw.cast::<UMorselState>() };
    p.cx = cx;
    p.heap = heap;
    p.index = index;
    p.err = ptr::null_mut();
    // SAFETY: opens `p.u`.
    let st = unsafe {
        unnest_open_run_inner(
            &mut p.u,
            spec,
            ptr::null_mut(),
            ptr::null_mut(),
            heap,
            index,
            keys,
            nkeys,
            snap,
            stats,
            star,
            err,
        )
    };
    // SAFETY: restores old memory context.
    unsafe { u_pg_mcxt_ctx(old, 2) };
    if st != SiftStatus::Ok {
        unsafe { MemoryContextDelete(cx) };
        return st;
    }
    p.u.star = ptr::null_mut();
    p.u.ps.gran_sink = Some(um_try_granule);
    p.u.ps.gran_arg = p_raw;
    // SAFETY: `out` is writable.
    unsafe { *out = p_raw };
    SiftStatus::Ok
}

/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_unnest_morsel_plan(
    scan: *mut c_void,
    router: *const c_void,
    bytes: usize,
    emit: *const c_void,
    arg: *mut c_void,
    out: *mut CSiftParPlan,
    is_stream: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `scan` points to `UMorselState`.
    let p = unsafe { &mut *scan.cast::<UMorselState>() };
    if is_stream {
        // SAFETY: records `par_plan_stream_visits` phase visit.
        unsafe { u_pg_phase_visit(0) };
    }
    if p.u.where_empty {
        if !out.is_null() {
            let rbuf =
                unsafe { u_pg_alloc(ptr::null_mut(), ptr::null_mut(), 0, 456, 0, false, err) };
            if rbuf.is_null() {
                return status_from_err(err);
            }
            // SAFETY: `out` is writable.
            unsafe {
                (*out).ref_bytes = 456;
                (*out).refs = rbuf;
            }
        }
        return SiftStatus::Ok;
    }
    // SAFETY: scans index plan under `SIFT_HOST_TRY`.
    unsafe {
        u_pg_par_plan_scan(
            p.heap, p.index, p.u.snap, router, bytes, emit, arg, out, err,
        )
    }
}

/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_unnest_morsel_start(
    scan: *mut c_void,
    lookup: Option<unsafe extern "C" fn(*mut c_void, u64) -> bool>,
    arg: *mut c_void,
    staged: *const u64,
    nstaged: u32,
    is_stream: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `scan` points to `UMorselState`.
    let p = unsafe { &mut *scan.cast::<UMorselState>() };
    if is_stream {
        // SAFETY: records `par_morsel_stream_visits` phase visit.
        unsafe { u_pg_phase_visit(1) };
    }
    if p.u.where_empty {
        return SiftStatus::Ok;
    }
    let lk = if is_stream {
        let mut out: *const c_void = ptr::null();
        // SAFETY: builds `SiftPdelLookup` under `F2AGG_TRY`.
        crate::try_status!(unsafe {
            u_pg_pdel_lookup(lookup.unwrap_unchecked(), arg, &mut out, err)
        });
        out
    } else {
        // SAFETY: direct Rust `sift_f2_staged_index`.
        unsafe { sift_f2_staged_index(staged, nstaged as c_int) }.cast()
    };
    let old = unsafe { u_pg_mcxt_ctx(p.cx, 2) };
    // SAFETY: direct Rust `sift_r3_rs_pull_begin_units`.
    let st =
        unsafe { sift_r3_rs_pull_begin_units(p.index, p.u.snap, &p.u.ps, lk, &mut p.u.pull, err) };
    unsafe { u_pg_mcxt_ctx(old, 2) };
    st
}

/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_unnest_morsel_run(
    scan: *mut c_void,
    into: *mut c_void,
    hdr: *const c_void,
    first: u32,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `scan` points to `UMorselState`.
    let p = unsafe { &mut *scan.cast::<UMorselState>() };
    if p.u.where_empty {
        return SiftStatus::Ok;
    }
    p.err = err;
    // SAFETY: `p.u.pull` and `p.u.pipe` are valid.
    let since = unsafe { *sift_f2_pull_stats(p.u.pull).cast::<CUnPullStats>() };
    unsafe { (*p.u.pipe).group = into };
    // SAFETY: direct Rust `sift_r3_rs_pull_unit`.
    let mut st = unsafe { sift_r3_rs_pull_unit(p.u.pull, hdr, first, n, err) };
    if st == SiftStatus::Ok {
        loop {
            let mut b: *const CSiftF2ExtBatch = ptr::null();
            // SAFETY: direct Rust `sift_r3_rs_pull_next`.
            st = unsafe { sift_r3_rs_pull_next(p.u.pull, &mut b, err) };
            if st != SiftStatus::Ok || b.is_null() {
                break;
            }
            // SAFETY: runs batch directly in Rust.
            st = unsafe { unnest_batch_inner(&mut p.u, &*b, err) };
            if st != SiftStatus::Ok {
                break;
            }
        }
    }
    p.err = ptr::null_mut();
    if st == SiftStatus::Ok {
        // SAFETY: updates granule stats.
        unsafe { count_grans(&p.u, &since) };
    }
    st
}

/// # Safety
/// `scan` and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_unnest_morsel_end(
    scan: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `scan` points to `UMorselState`.
    let p = unsafe { &mut *scan.cast::<UMorselState>() };
    if !p.u.pull.is_null() {
        // SAFETY: direct Rust `sift_r3_rs_pull_end`.
        let _ = unsafe { sift_r3_rs_pull_end(p.u.pull, err) };
    }
    if !p.map.is_null() {
        // SAFETY: ends map preagg under `SIFT_HOST_TRY`.
        let _ = unsafe { u_pg_map_end(p.map, err) };
    }
    let cx = p.cx;
    // SAFETY: closes `p.u` and deletes `cx`.
    unsafe {
        sift_f2_unnest_close((&raw mut p.u).cast());
        MemoryContextDelete(cx);
    }
    let _ = c_int::default();
    SiftStatus::Ok
}
