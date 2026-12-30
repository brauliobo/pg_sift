use crate::f2::scope::unnest::run::abi::*;
use crate::f2::scope::unnest::run::cols::{count_grans, sift_f2_unnest_close};
use crate::f2::scope::unnest::run::{unnest_batch_inner, unnest_open_run_inner};
use crate::host::sift_rs_map_preagg_try_granule as sift_rs_mc_try_granule;
use crate::host::{
    sift_f2_pull_stats, sift_f2_staged_index, sift_r3_rs_pull_begin_units, sift_r3_rs_pull_end,
    sift_r3_rs_pull_next, sift_r3_rs_pull_unit,
};
use crate::shared::{CSiftAggScanStats, CSiftAggSpec};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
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
unsafe extern "C" fn um_try_granule(
    arg: *mut c_void,
    offer: *const sift_abi::handles::SiftF2GranOffer,
) -> bool {
    unsafe {
        let p = &mut *arg.cast::<UMorselState>();
        let mut eb = SiftErrBuf::uninit_header();
        let err = if p.err.is_null() {
            eb.as_mut_ptr()
        } else {
            p.err
        };
        if !p.map_tried {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(p.cx);
            p.map_tried = true;
            let st = sift_pg_base::guard::run_ffi(err, || u_pg_map_begin(&mut p.u, &mut p.map));
            drop(_mcxt);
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
pub unsafe extern "C" fn sift_rs_unnest_morsel_begin(
    spec: *const CSiftAggSpec,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut sift_abi::handles::ScanKeyData,
    nkeys: i32,
    snap: *mut sift_abi::HostSnap,
    stats: *mut CSiftAggScanStats,
    star: *mut sift_abi::handles::SiftAggStarRun,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let cx = sift_f2agg_mcxt_create(
            ptr::null_mut(),
            c"sift f2 unnest parallel scan".as_ptr(),
            err,
        );
        if cx.is_null() {
            return status_from_err(err);
        }
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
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
            return status_from_err(err);
        }
        let p = &mut *p_raw.cast::<UMorselState>();
        p.cx = cx;
        p.heap = heap;
        p.index = index;
        p.err = ptr::null_mut();
        let st = sift_pg_base::guard::run_ffi(err, || {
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
                star.cast(),
            )
        });
        drop(_mcxt);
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
pub unsafe extern "C" fn sift_rs_unnest_morsel_plan(
    scan: *mut sift_abi::handles::SiftAggScan,
    router: *const sift_abi::handles::SiftScopeRouter,
    bytes: usize,
    emit: *const c_void,
    arg: *mut c_void,
    out: *mut CSiftParPlan,
    is_stream: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let p = &mut *scan.cast::<UMorselState>();
        if is_stream {
            u_pg_phase_visit(0);
        }
        if p.u.where_empty {
            if let Some(o) = out.as_mut() {
                let rbuf = u_pg_alloc(ptr::null_mut(), ptr::null_mut(), 0, 456, 0, false, err);
                if rbuf.is_null() {
                    return status_from_err(err);
                }
                o.ref_bytes = 456;
                o.refs = rbuf;
            }
            return SiftStatus::Ok;
        }
        sift_pg_base::guard::run_ffi(err, || {
            u_pg_par_plan_scan(
                p.heap,
                p.index,
                p.u.snap,
                router.cast(),
                bytes,
                emit,
                arg,
                out,
            )
        })
    }
}
pub unsafe extern "C" fn sift_rs_unnest_morsel_start(
    scan: *mut c_void,
    lookup: Option<unsafe extern "C" fn(*mut c_void, u64) -> bool>,
    arg: *mut c_void,
    staged: *const u64,
    nstaged: u32,
    is_stream: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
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
            let st = sift_pg_base::guard::run_ffi(err, || {
                u_pg_pdel_lookup(lookup.unwrap_unchecked(), arg, &mut out)
            });
            if st != SiftStatus::Ok {
                return st;
            }
            out
        } else {
            sift_f2_staged_index(staged, nstaged as c_int).cast()
        };
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(p.cx);
        let st = sift_r3_rs_pull_begin_units(p.index, p.u.snap, &p.u.ps, lk, &mut p.u.pull, err);
        drop(_mcxt);
        st
    }
}
pub unsafe extern "C" fn sift_rs_unnest_morsel_run(
    scan: *mut sift_abi::handles::SiftAggScan,
    into: *mut sift_abi::handles::SiftAggGroup,
    hdr: *const sift_abi::handles::SiftParPartHdr,
    first: u32,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let p = &mut *scan.cast::<UMorselState>();
        if p.u.where_empty {
            return SiftStatus::Ok;
        }
        p.err = err;
        let since = *sift_f2_pull_stats(p.u.pull).cast::<CUnPullStats>();
        (&mut *p.u.pipe).group = into.cast();
        let mut st = sift_r3_rs_pull_unit(p.u.pull, hdr.cast(), first, n, err);
        if st == SiftStatus::Ok {
            loop {
                let mut b = ptr::null();
                st = sift_r3_rs_pull_next(p.u.pull, &mut b, err);
                if st != SiftStatus::Ok || b.is_null() {
                    break;
                }
                st = sift_pg_base::guard::run_ffi(err, || unnest_batch_inner(&mut p.u, &*b));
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
pub unsafe extern "C" fn sift_rs_unnest_morsel_end(
    scan: *mut sift_abi::handles::SiftAggScan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let p = &mut *scan.cast::<UMorselState>();
        if !p.u.pull.is_null() {
            let _ = sift_r3_rs_pull_end(p.u.pull, err);
        }
        if !p.map.is_null() {
            let _ = u_pg_map_end(p.map);
        }
        let cx = p.cx;
        sift_f2_unnest_close((&raw mut p.u).cast());
        MemoryContextDelete(cx);
        let _ = c_int::default();
        SiftStatus::Ok
    }
}
