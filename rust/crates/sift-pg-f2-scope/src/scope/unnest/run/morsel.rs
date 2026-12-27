//! Rust implementation of `sift_f2_unnest_par_ops` (`morsel.c`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::f2::scope::unnest::run::abi::*;
use crate::f2::scope::unnest::run::cols::{count_grans, sift_f2_unnest_close};
use crate::f2::scope::unnest::run::{unnest_batch_inner, unnest_open_run_inner};
use crate::host::sift_f2_pull_stats;
use crate::host::sift_f2_staged_index;
use crate::host::sift_r3_rs_pull_begin_units;
use crate::host::sift_r3_rs_pull_end;
use crate::host::sift_r3_rs_pull_next;
use crate::host::sift_r3_rs_pull_unit;
use crate::host::sift_rs_map_preagg_try_granule as sift_rs_mc_try_granule;
use crate::shared::CSiftAggScanStats;
use crate::shared::CSiftAggSpec;

#[repr(C, align(64))]
struct UMorselState {
    u: CUnRun,
    heap: *mut HostRel,
    index: *mut HostRel,
    map: *mut c_void,
    map_tried: bool,
    cx: *mut sift_abi::HostMemCtx,
    err: *mut SiftErrBuf,
}

unsafe extern "C" fn um_try_granule(arg: *mut c_void, offer: *const c_void) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let p = &mut *arg.cast::<UMorselState>();
        let mut eb = SiftErrBuf::uninit_header();
        let err = if p.err.is_null() {
            eb.as_mut_ptr()
        } else {
            p.err
        };
        if !p.map_tried {
            let old = u_pg_mcxt_ctx(p.cx, 2);
            p.map_tried = true;
            let st = u_pg_map_begin(&mut p.u, &mut p.map, err);
            u_pg_mcxt_ctx(old, 2);
            if st != SiftStatus::Ok {
                return false;
            }
        }
        if p.map.is_null() {
            return false;
        }
        let mut hit = false;
        let st = sift_rs_mc_try_granule(p.map.cast(), offer.cast(), &mut hit, err);
        st == SiftStatus::Ok && hit
    }
}

/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_unnest_morsel_begin(
    spec: *const CSiftAggSpec,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut c_void,
    nkeys: i32,
    snap: *mut sift_abi::HostSnap,
    stats: *mut CSiftAggScanStats,
    star: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let cx = sift_f2agg_mcxt_create(
            ptr::null_mut(),
            c"sift f2 unnest parallel scan".as_ptr(),
            err,
        );
        if cx.is_null() {
            return status_from_err(err);
        }
        let old = u_pg_mcxt_ctx(cx, 2);
        let p_raw = u_pg_alloc(
            cx,
            ptr::null_mut(),
            0,
            size_of::<UMorselState>(),
            64,
            true,
            err,
        );
        if p_raw.is_null() {
            u_pg_mcxt_ctx(old, 2);
            return status_from_err(err);
        }
        let p = &mut *p_raw.cast::<UMorselState>();
        p.cx = cx;
        p.heap = heap;
        p.index = index;
        p.err = ptr::null_mut();
        let st = unnest_open_run_inner(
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
        );
        u_pg_mcxt_ctx(old, 2);
        if st != SiftStatus::Ok {
            MemoryContextDelete(cx);
            return st;
        }
        p.u.star = ptr::null_mut();
        p.u.ps.gran_sink = Some(um_try_granule);
        p.u.ps.gran_arg = p_raw;
        *out = p_raw;
        SiftStatus::Ok
    }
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let p = &mut *scan.cast::<UMorselState>();
        if is_stream {
            u_pg_phase_visit(0);
        }
        if p.u.where_empty {
            if !out.is_null() {
                let rbuf = u_pg_alloc(ptr::null_mut(), ptr::null_mut(), 0, 456, 0, false, err);
                if rbuf.is_null() {
                    return status_from_err(err);
                }

                (*out).ref_bytes = 456;
                (*out).refs = rbuf;
            }
            return SiftStatus::Ok;
        }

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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let p = &mut *scan.cast::<UMorselState>();
        if is_stream {
            u_pg_phase_visit(1);
        }
        if p.u.where_empty {
            return SiftStatus::Ok;
        }
        let lk = if is_stream {
            let mut out = ptr::null();
            crate::try_status!(u_pg_pdel_lookup(
                lookup.unwrap_unchecked(),
                arg,
                &mut out,
                err
            ));
            out
        } else {
            sift_f2_staged_index(staged, nstaged as c_int).cast()
        };
        let old = u_pg_mcxt_ctx(p.cx, 2);
        let st = sift_r3_rs_pull_begin_units(p.index, p.u.snap, &p.u.ps, lk, &mut p.u.pull, err);
        u_pg_mcxt_ctx(old, 2);
        st
    }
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let p = &mut *scan.cast::<UMorselState>();
        if p.u.where_empty {
            return SiftStatus::Ok;
        }
        p.err = err;
        let since = *sift_f2_pull_stats(p.u.pull).cast::<CUnPullStats>();
        (*p.u.pipe).group = into;
        let mut st = sift_r3_rs_pull_unit(p.u.pull, hdr, first, n, err);
        if st == SiftStatus::Ok {
            loop {
                let mut b = ptr::null();
                st = sift_r3_rs_pull_next(p.u.pull, &mut b, err);
                if st != SiftStatus::Ok || b.is_null() {
                    break;
                }
                st = unnest_batch_inner(&mut p.u, &*b, err);
                if st != SiftStatus::Ok {
                    break;
                }
            }
        }
        p.err = ptr::null_mut();
        if st == SiftStatus::Ok {
            count_grans(&p.u, &since);
        }
        st
    }
}

/// # Safety
/// `scan` and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_unnest_morsel_end(
    scan: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let p = &mut *scan.cast::<UMorselState>();
        if !p.u.pull.is_null() {
            let _ = sift_r3_rs_pull_end(p.u.pull, err);
        }
        if !p.map.is_null() {
            let _ = u_pg_map_end(p.map, err);
        }
        let cx = p.cx;

        sift_f2_unnest_close((&raw mut p.u).cast());
        MemoryContextDelete(cx);

        let _ = c_int::default();
        SiftStatus::Ok
    }
}
