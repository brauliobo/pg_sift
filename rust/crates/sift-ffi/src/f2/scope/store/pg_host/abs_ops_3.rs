//! Rust orchestration replacing the loops and multi-step sequences from
//! `f2_scope_pg_abs_leaf.c`, `f2_scope_pg_gran.c`, `f2_scope_pg_cfg_leaf.c`
//! (granule/skip/keyset), and `f2_scope_pg_w5a_leaf.c` (preagg/href/rowbuf).

use core::ffi::c_void;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2::storage::abi::base::CColPred;

use super::super::cfg_structs::CPartDict;
use super::super::members_scan_rt::CColVal;
use super::super::w5a_structs::CSiftZone;
use super::leaves_b::sift_pg_part_dict_load;
use super::{F2ScopeArgs, host_try_copy, pg_b, pg_q};

use super::abs_ops::*;

pub(crate) unsafe fn sift_pg_mc_gran_spans(
    rel: *mut c_void,
    part: *mut c_void,
    f: *const c_void,
    keys: *const c_void,
    plan: *const c_void,
    sp_buf: *mut c_void,
    items_out: *mut *const [u32; 2],
    n_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut cur = F2ScopeArgs::default();
    cur.u[0] = 18;
    let mcxt = unsafe {
        pg_q(1, &mut cur);
        cur.p[0]
    };
    unsafe {
        host_try_copy(
            || {
                *n_out = crate::f2::storage::part::prune::sift_f2_granule_spans(
                    rel,
                    part.cast(),
                    f.cast(),
                    keys.cast(),
                    plan.cast(),
                    sp_buf.cast(),
                    mcxt.cast(),
                );
                // SiftF2Spans.items is first pointer field of SiftF2Spans
                *items_out = *(sp_buf.cast::<*const [u32; 2]>());
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_mc_skip_open(
    rel: *mut c_void,
    part: *mut c_void,
    def: *const c_void,
    has_mem: bool,
    lf: i32,
    vals: *const CColVal,
    n: u32,
    ps_cx: *mut c_void,
    sk_out: *mut *mut c_void,
    q_out: *mut *mut c_void,
    skip_all_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *sk_out = ptr::null_mut();
        *q_out = ptr::null_mut();
        *skip_all_out = false;
    }
    let mut pr: CColPred = unsafe { core::mem::zeroed() };
    pr.col = lf;
    pr.op = COLOP_IN;
    pr.nvals = n as i32;
    pr.vals = vals.cast();
    let mut dt: *const CPartDict = ptr::null();
    if has_mem {
        let st = unsafe { sift_pg_part_dict_load(rel, part, lf, &mut dt, err) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    let mut dc: *mut c_void = ptr::null_mut();
    if !dt.is_null() {
        let mut da = F2ScopeArgs::default();
        da.u[0] = 14;
        da.p[0] = (&raw const pr).cast_mut().cast();
        da.p[1] = dt.cast_mut().cast();
        let st = unsafe { pg_b(17, &mut da, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        dc = da.p[2];
        if !dc.is_null() && da.u[1] == 0 {
            unsafe { *skip_all_out = true };
            return SiftStatus::Ok;
        }
    }
    unsafe {
        host_try_copy(
            || {
                let mut ps: crate::f2::agg::source::pred::CSiftPredSet = core::mem::zeroed();
                ps.cx = ps_cx.cast();
                let sk = crate::f2::storage::root::trampolines::sift_skip_open(rel, part.cast());
                *sk_out = sk.cast();
                *q_out = crate::f2::storage::root::trampolines::sift_skip_query(
                    sk,
                    def.cast(),
                    &pr,
                    dc.cast(),
                    (&raw mut ps).cast(),
                )
                .cast();
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_mc_skip_probe(
    rel: *mut c_void,
    part: *mut c_void,
    sk: *mut c_void,
    q: *mut c_void,
    g: u32,
    prune_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *prune_out = crate::f2::storage::root::trampolines::sift_skip_probe(
                    rel,
                    part.cast(),
                    sk.cast(),
                    q.cast(),
                    g,
                    false,
                ) == 0; // SIFT_SKIP_PRUNE
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_mc_zone_verdict(
    def: *const c_void,
    lf: i32,
    vals: *const CColVal,
    n: u32,
    mz: *const CSiftZone,
    nrows: u16,
    ps_cx: *mut c_void,
    none_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut pr: CColPred = unsafe { core::mem::zeroed() };
    pr.col = lf;
    pr.op = COLOP_IN;
    pr.nvals = n as i32;
    pr.vals = vals.cast();
    unsafe {
        host_try_copy(
            || {
                let mut ps: crate::f2::agg::source::pred::CSiftPredSet = core::mem::zeroed();
                ps.cx = ps_cx.cast();
                *none_out = matches!(
                    crate::f2::storage::l0::zone_verdict::sift_f2_zone_verdict(
                        def.cast(),
                        (&raw const pr).cast(),
                        mz.cast(),
                        u32::from(nrows),
                        false,
                        (&raw mut ps).cast(),
                    ),
                    crate::f2::storage::l0::zone_verdict::ZoneVerdict::ZNone
                );
            },
            err,
        )
    }
}
