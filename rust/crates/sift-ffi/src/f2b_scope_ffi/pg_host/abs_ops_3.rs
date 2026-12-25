//! Rust orchestration replacing the loops and multi-step sequences from
//! `f2_scope_pg_abs_leaf.c`, `f2_scope_pg_gran.c`, `f2_scope_pg_cfg_leaf.c`
//! (granule/skip/keyset), and `f2_scope_pg_w5a_leaf.c` (preagg/href/rowbuf).

#![allow(unused_imports)]
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_alloc, sift_host_free};
use crate::f2a_cube_ffi::abi::{SiftScopeAbsorbedCellC, SiftScopeLeafAggC, SiftScopeShapeC};
use crate::f2d_storage_ffi::abi::CColPred;
use crate::f2d_storage_ffi::abi_structs::{CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry};
use crate::f2d_storage_ffi::tid_ffi::CTidHashHit;
use crate::f2e_f2agg_ffi::pred::CColView;
use crate::r3_core_ffi::xid_cache::CXidHorizonCache;
use crate::r3_f2_gp_ffi::del_ops_ffi::delete::CTidHashHdr;

use super::super::INVALID_BLOCK_NUMBER;
use super::super::cfg_structs::{CChunkRef, CF2Store, CGranuleView, CPartDict, CRowBuf};
use super::super::map_cells::CSiftStrCell;
use super::super::members_scan_rt::CColVal;
use super::super::misc_utils::{sift_scope_xs, xs_on};
use super::super::over_core::CSiftF2ScopeCell;
use super::super::scope_structs::{CScopeDv, CScopeDvGran, CScopeParts, CScopeSlot};
use super::super::store_structs::CSiftPart;
use super::super::w5a_structs::CSiftZone;
use super::leaves_a::{
    sift_pg_f2_delta_attnum, sift_pg_manifest_read_parts, sift_pg_mcxt_switch,
    sift_pg_rowbuf_is_group, sift_pg_scope_njournals, sift_pg_scope_spec_at,
    sift_pg_store_is_table,
};
use super::leaves_b::{
    sift_pg_granule_f8, sift_pg_granule_ints, sift_pg_granule_strs, sift_pg_part_dict_load,
    sift_pg_w4_granule_open_part, sift_pg_w4_granule_tags, sift_pg_w4_preagg_gran_read,
    sift_pg_w5a_part_granule_dir, sift_pg_w5a_rowbuf_new,
};
use super::{F2ScopeArgs, host_try_copy, pg_a, pg_b, pg_q, sift_f2s_phase_visit};

#[allow(unused_imports)]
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
                *n_out = crate::f2d_storage_ffi::prune_ffi::sift_f2_granule_spans(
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
                let mut ps: crate::f2e_f2agg_ffi::pred::CSiftPredSet = core::mem::zeroed();
                ps.cx = ps_cx.cast();
                let sk = crate::f2d_storage_ffi::trampolines_api::sift_skip_open(rel, part.cast());
                *sk_out = sk.cast();
                *q_out = crate::f2d_storage_ffi::trampolines_api::sift_skip_query(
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
                *prune_out = crate::f2d_storage_ffi::trampolines_api::sift_skip_probe(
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
                let mut ps: crate::f2e_f2agg_ffi::pred::CSiftPredSet = core::mem::zeroed();
                ps.cx = ps_cx.cast();
                *none_out = matches!(
                    crate::f2_part_l0_ffi::zone_verdict::sift_f2_zone_verdict(
                        def.cast(),
                        (&raw const pr).cast(),
                        mz.cast(),
                        u32::from(nrows),
                        false,
                        (&raw mut ps).cast(),
                    ),
                    crate::f2_part_l0_ffi::zone_verdict::ZoneVerdict::ZNone
                );
            },
            err,
        )
    }
}
