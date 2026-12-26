//! Rust handlers for slimmed `agg_plan_pg_e.c` op `408 sub 4` (`ApHybShell` exec leaves).
#![cfg(feature = "host-pg")]

mod tail;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use super::{p2u, u2p};
use crate::agg_plan_ffi::ap_fds::*;
use crate::agg_plan_ffi::ap_host::{
    SiftApArgs, ap_op, ap_op_raw, ap_q, arr_rw, fd_addr, fd_batch, fd_get, fd_set, fd_set_batch,
    list_op, make_node_op, mem_op, struct_size, tfn,
};

use crate::agg_core::plan::pg_shells::sift_hybrid_agg_b;
use crate::agg_core::plan::pg_shells::sift_hybrid_agg_b_pages;
use crate::agg_pwt_ffi::par_exec::sift_agg_par_run_end;
use crate::agg_pwt_ffi::par_exec::sift_agg_par_run_new;
use crate::agg_pwt_ffi::par_fold_merge::sift_agg_par_engine_end;
use crate::agg_pwt_ffi::par_fold_merge::sift_agg_par_engine_make;
use crate::agg_pwt_ffi::par_node::sift_agg_par_shape_fill;
use crate::agg_pwt_ffi::par_node_exec::sift_agg_par_launched;
use crate::agg_pwt_ffi::par_radix::sift_par_worker_attach_custom;
use crate::agg1_exec_ffi::par_dsm::sift_agg_par_dsm_block;
use crate::agg1_exec_ffi::par_dsm::sift_agg_par_dsm_size;
use crate::agg1_exec_ffi::par_dsm::sift_agg_par_radix_parts;
use crate::bm25::eval::sift_state_close;
use crate::bm25::eval_api::sift_dir_export;
use crate::bm25::eval_api::sift_index_dir_export;
use crate::bm25::eval_api::sift_iter_begin;
use crate::bm25::eval_api::sift_state_open;
use crate::bm25::eval_api::sift_state_open_dir;
use crate::bm25::eval_api::sift_state_open_shared;
use crate::bm25::iter::sift_iter_ranges;
use crate::bm25::par_api::sift_par_get_bind;
use crate::bm25::par_api::sift_par_init;
use crate::bm25::par_api::sift_par_reinit;
use crate::bm25::par_api::sift_par_set_bind;
use crate::bm25::phrase_api::sift_plan_recheck;
use crate::bm25::rank_api::sift_rank_begin;
use crate::bm25::rank_api::sift_rank_feedback;
use crate::bm25::rank_api::sift_rank_next;
use crate::bm25::rank_api::sift_rank_ties;
use crate::bm25::wbind::scoring::sift_shared_dir;
use crate::f2e_f2agg_ffi::pred_ext::sift_arr_query_add;
use crate::flip7_core_root::col_types::sift_col_numeric_key_fits;
use crate::sys::crt::host::hybrid_driver::sift_hybrid_b_chunk;
use crate::sys::crt::host::hybrid_driver::sift_hybrid_b_chunk_pages;
use crate::sys::crt::host::hybrid_driver::sift_hybrid_b_emit;
use crate::sys::crt::host::hybrid_driver::sift_hybrid_begin;
use crate::sys::crt::host::hybrid_driver::sift_hybrid_set_batch_check;
use crate::sys::crt::host::hybrid_driver::sift_hybrid_set_limit;
use crate::sys::crt::host::runtime_ext::sift_mem_allocset_create;
use crate::sys::crt::host::runtime_ext::sift_mem_commit;
use crate::sys::crt::host::store_host::sift_store_ops_require;
use crate::sys::crt::memtrack::sift_mem_raw_bytes;
use crate::sys::csys::vis_entry::sift_vis_fetch;

use crate::agg_core_b_ffi::sift_rs_owned_drop;
use crate::agg_plan_ffi::ap_pg_externs::ExecIndexBuildScanKeys;
use crate::agg_plan_ffi::ap_pg_externs::IndexGetRelation;
use crate::agg_plan_ffi::ap_pg_externs::deparse_expression;
use crate::agg_plan_ffi::ap_pg_externs::group_int_datum;
use crate::agg_plan_ffi::ap_pg_externs::sift_ap_s1_cb;
use crate::agg_plan_ffi::ap_pg_externs::sift_col_rel;
use crate::agg_plan_ffi::ap_pg_externs::sift_vis_nblocks;
use crate::agg_plan_ffi::ap_pg_externs::tuplestore_end;
use crate::agg_plan_ffi::ap_pg_externs::tuplestore_gettupleslot;
use crate::agg_pwt_ffi::pg_sys::CreateExprContext;
use crate::agg_pwt_ffi::pg_sys::GetMemoryChunkSpace;
use crate::agg_pwt_ffi::pg_sys::MemoryContextDelete;
use crate::agg_pwt_ffi::pg_sys::MemoryContextReset;
use crate::agg_pwt_ffi::pg_sys::cstring_to_text_with_len;
use crate::agg_pwt_ffi::pg_sys::dsm_find_mapping;
use crate::agg_pwt_ffi::pg_sys::get_hash_memory_limit;
use crate::agg_pwt_ffi::pg_sys::table_slot_create;
use crate::agg_pwt_ffi::sift_externs::sift_agg_par_admit;
use crate::agg_pwt_ffi::sift_externs::sift_agg_par_dsm_init;
use crate::agg_pwt_ffi::sift_externs::sift_agg_par_dsm_reinit;
use crate::agg_pwt_ffi::sift_externs::sift_agg_scaled_numeric;
use crate::agg_pwt_ffi::sift_externs::sift_rs_own;
use crate::r3_f1_ct_ffi::f1_host::ReleaseBuffer;
use crate::r3_tbl2_ffi::lock_ovf_hash::dsa_free;
use crate::r3_tbl2_ffi::lock_ovf_hash::dsa_get_address;

use crate::bm25::pg_b::pg_syms::BuildIndexInfo;
use crate::bm25::pg_b::pg_syms::PredicateLockRelation;
use crate::bm25::pg_b::pg_syms::clauselist_selectivity;
use crate::bm25::pg_b::pg_syms::tuplestore_begin_heap;
use crate::bm25::pg_b::pg_syms::tuplestore_puttupleslot;
use crate::r3_aex_ffi::two_ops_exec::TupleDescCopyEntry;

unsafe extern "C" {
    pub(super) fn dsa_allocate_extended(area: *mut c_void, sz: usize, fl: c_int) -> u64;
    pub(super) fn make_ands_explicit(l: *mut c_void) -> *mut c_void;
    pub(super) fn set_deparse_context_plan(
        dc: *mut c_void,
        pl: *mut c_void,
        anc: *mut c_void,
    ) -> *mut c_void;
    pub(super) fn array_iterate(it: *mut c_void, val: *mut u64, isnull: *mut bool) -> bool;
    pub(super) fn array_free_iterator(it: *mut c_void);
    pub(super) fn key_value(ty: u32, tm: i32, d: u64, out: *mut c_void);
    pub(super) fn ArrayGetNItems(ndim: c_int, dims: *const c_int) -> c_int;
    pub(super) fn addRTEPermissionInfo(list: *mut *mut c_void, rte: *mut c_void) -> *mut c_void;
    pub(super) fn setup_simple_rel_arrays(r: *mut c_void);
    pub(super) fn build_simple_rel(
        r: *mut c_void,
        relid: c_int,
        parent: *mut c_void,
    ) -> *mut c_void;
    pub(super) fn estimate_expression_value(r: *mut c_void, node: *mut c_void) -> *mut c_void;
}

#[repr(C)]
pub(super) struct ColView {
    kind: u32,
    i: *const i64,
    f: *const f64,
    s: *const *const c_void,
    slen: *const u32,
    isnull: *const bool,
    tag: *const u8,
}

#[repr(C)]
pub(super) struct ApColValue {
    v: u64,
    len: u32,
}

#[inline]
pub(super) fn tid_of_key(k: u64) -> [u16; 3] {
    let blk = (k >> 16) as u32;
    let off = (k & 0xFFFF) as u16;
    [(blk >> 16) as u16, (blk & 0xFFFF) as u16, off]
}

#[inline]
pub(super) fn key_of_tid(t: [u16; 3]) -> u64 {
    let blk = ((u32::from(t[0])) << 16) | u32::from(t[1]);
    ((u64::from(blk)) << 16) | u64::from(t[2])
}

#[inline]
pub(super) fn s1_cb(idx: u32) -> u64 {
    p2u(unsafe { sift_ap_s1_cb(idx) })
}

pub(super) fn hyb_shell_ptrs(sh: *mut c_void) -> Result<SiftApArgs, SiftError> {
    let mut ra = SiftApArgs::default();
    ra.u[0] = 4;
    ra.p[0] = sh;
    ra.i[0] = 99;
    ap_op_raw(408, &mut ra)?;
    Ok(ra)
}

#[inline]
pub(super) fn typealign(al: usize, len: usize) -> usize {
    (len + al - 1) & !(al - 1)
}

pub(super) fn handle(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    if a.u[0] != 4 {
        return Ok(false);
    }
    let k = a.i[0];
    let [p0, p1, p2, p3] = [p2u(a.p[0]), p2u(a.p[1]), p2u(a.p[2]), p2u(a.p[3])];
    match k {
        1 => {
            let hp = hyb_shell_ptrs(a.p[0])?;
            let (rs_p, own_p) = (hp.p[0].cast::<*mut c_void>(), hp.p[1].cast::<*mut c_void>());
            if !a.p[1].is_null() {
                let qcx = fd_get(a.p[2], FD_ESTATE_ES_QUERY_CXT);
                let own = u2p(tfn(25, sift_rs_own as *mut c_void, &[qcx, p1, p3])?);
                unsafe {
                    *rs_p = a.p[1];
                    *own_p = own;
                }
            } else {
                let cur = unsafe { *own_p };
                if !cur.is_null() {
                    tfn(31, sift_rs_owned_drop as *mut c_void, &[p2u(cur)])?;
                }
                unsafe {
                    *own_p = ptr::null_mut();
                    *rs_p = ptr::null_mut();
                }
            }
            Ok(true)
        }
        2 => {
            let hp = hyb_shell_ptrs(a.p[0])?;
            let tsch = hp.p[4];
            let ops = u2p(tfn(
                27,
                sift_store_ops_require as *mut c_void,
                &[a.u[1], u64::from(a.u[2] != 0)],
            )?);
            if a.u[2] != 0 {
                tfn(
                    232,
                    u2p(fd_get(ops, FD_SIFTSTOREOPS_SCHEMA)),
                    &[a.u[1], 1, p2u(tsch)],
                )?;
            }
            let af = if a.u[2] != 0 {
                u2p(fd_get(tsch, FD_SIFTSTORESCHEMA_ATT_FIRST))
            } else {
                ptr::null_mut()
            };
            let rid = tfn(265, IndexGetRelation as *mut c_void, &[a.u[1], 1])?;
            *a = SiftApArgs {
                p: [
                    ops,
                    af,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                u: [rid, 0, 0, 0, 0, 0, 0, 0],
                ..Default::default()
            };
            Ok(true)
        }
        3 => {
            let hp = hyb_shell_ptrs(a.p[0])?;
            let ii = u2p(tfn(21, BuildIndexInfo as *mut c_void, &[p1])?);
            let hs = u2p(tfn(22, table_slot_create as *mut c_void, &[p2, 0])?);
            unsafe {
                *hp.p[2].cast::<*mut c_void>() = ii;
                *hp.p[3].cast::<*mut c_void>() = hs;
            }
            let es = fd_get(a.p[0], FD_PLANSTATE_STATE);
            let qcx = fd_get(u2p(es), FD_ESTATE_ES_QUERY_CXT);
            let ec1 = u2p(tfn(21, CreateExprContext as *mut c_void, &[es])?);
            let ec2 = u2p(tfn(21, CreateExprContext as *mut c_void, &[es])?);
            let mcx = u2p(tfn(
                22,
                sift_mem_allocset_create as *mut c_void,
                &[qcx, p2u(c"sift hybrid scan".as_ptr().cast())],
            )?);
            *a = SiftApArgs {
                p: [
                    ec1,
                    ec2,
                    hs,
                    mcx,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                ..Default::default()
            };
            Ok(true)
        }
        4 => {
            let (mut sk, mut rt, mut ak) = (
                ptr::null_mut::<c_void>(),
                ptr::null_mut::<c_void>(),
                ptr::null_mut::<c_void>(),
            );
            let (mut nk, mut nrt, mut na): (c_int, c_int, c_int) = (0, 0, 0);
            tfn(
                233,
                ExecIndexBuildScanKeys as *mut c_void,
                &[
                    p0,
                    p1,
                    p2,
                    0,
                    p2u((&mut sk as *mut *mut c_void).cast()),
                    p2u((&mut nk as *mut c_int).cast()),
                    p2u((&mut rt as *mut *mut c_void).cast()),
                    p2u((&mut nrt as *mut c_int).cast()),
                    p2u((&mut ak as *mut *mut c_void).cast()),
                    p2u((&mut na as *mut c_int).cast()),
                ],
            )?;
            *a = SiftApArgs {
                p: [
                    sk,
                    rt,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                u: [
                    (nk as u32 as u64) | ((nrt as u32 as u64) << 32),
                    struct_size(SZ_SCANKEYDATA),
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                ],
                ..Default::default()
            };
            Ok(true)
        }
        5 => {
            let sk = if a.u[3] != 0 {
                let rki = u2p(p1 + a.u[1] * struct_size(SZ_INDEXRUNTIMEKEYINFO));
                u2p(fd_get(rki, FD_INDEXRUNTIMEKEYINFO_SCAN_KEY))
            } else {
                u2p(p1 + a.u[1] * struct_size(SZ_SCANKEYDATA))
            };
            let [fl, att, sub, arg] = fd_batch(
                sk,
                [
                    FD_SCANKEYDATA_SK_FLAGS,
                    FD_SCANKEYDATA_SK_ATTNO,
                    FD_SCANKEYDATA_SK_SUBTYPE,
                    FD_SCANKEYDATA_SK_ARGUMENT,
                ],
            );
            let sz: u32 = if (fl & 0x0004) != 0 && (fl & 0x0001) == 0 && arg != 0 {
                let mut da = SiftApArgs::default();
                da.u[0] = 0;
                da.u[1] = arg;
                ap_op(107, &mut da)?;
                let arr = da.p[0].cast::<i32>();
                // ArrayType layout: int32 vl_len_, int32 ndim, int32 dataoffset, Oid elemtype, int32 dims[]
                let ndim = unsafe { *arr.add(1) };
                let dims = unsafe { arr.add(4) };
                tfn(
                    400,
                    ArrayGetNItems as *mut c_void,
                    &[ndim as u64, p2u(dims.cast())],
                )? as u32
            } else {
                0
            };
            let ix = a.p[2];
            let ty = if !ix.is_null() {
                let mut td = SiftApArgs::default();
                td.u[0] = 10;
                td.p[0] = ix;
                td.i[0] = att as i64;
                ap_q(11, &mut td);
                td.u[0] as u32
            } else {
                0
            };
            let ex = if ix.is_null() || (fl & (0x0001 | 0x0010 | 0x0020 | 0x0004)) != 0 {
                true
            } else if ty == 1700 {
                let cr = u2p(tfn(21, sift_col_rel as *mut c_void, &[p2])?);
                let first = arr_rw(u2p(fd_get(cr, FD_SIFTCOLREL_FIRST)), 4, att, false, 1) as u64;
                let cols = fd_get(u2p(fd_get(cr, FD_SIFTCOLREL_SCHEMA)), FD_SIFTCOLSCHEMA_COLS);
                let sc = fd_get(
                    u2p(cols + first * struct_size(SZ_SIFTCOLDEF)),
                    FD_SIFTCOLDEF_SCALE,
                );
                tfn(399, sift_col_numeric_key_fits as *mut c_void, &[sc, arg])? != 0
            } else if ty == 700 || ty == 701 {
                let eff = if sub != 0 { sub as u32 } else { ty };
                let fv = if eff == 700 {
                    f64::from(f32::from_bits(arg as u32))
                } else {
                    f64::from_bits(arg)
                };
                !fv.is_nan()
            } else {
                true
            };
            *a = SiftApArgs {
                u: [
                    fl & 0xFFFF_FFFF,
                    u64::from(sz),
                    u64::from(ex),
                    0,
                    0,
                    0,
                    0,
                    0,
                ],
                ..Default::default()
            };
            Ok(true)
        }
        6 => {
            let cr = u2p(tfn(21, sift_col_rel as *mut c_void, &[p1])?);
            let sc = u2p(fd_get(cr, FD_SIFTCOLREL_SCHEMA));
            let d = u2p(fd_get(sc, FD_SIFTCOLSCHEMA_COLS) + a.u[1] * struct_size(SZ_SIFTCOLDEF));
            let [fl, ty, scale, lanes] = fd_batch(
                d,
                [
                    FD_SIFTCOLDEF_FLAGS,
                    FD_SIFTCOLDEF_TYPE,
                    FD_SIFTCOLDEF_SCALE,
                    FD_SIFTCOLDEF_LANES,
                ],
            );
            let arrlen_h = ty == 19 && lanes == 3 && (fl & 0x0004) == 0;
            let num_ok = if a.u[2] == 1700 && ty == 7 && lanes <= 1 {
                let relid = fd_get(a.p[1], FD_RELATIONDATA_RD_ID);
                let ops = u2p(tfn(27, sift_store_ops_require as *mut c_void, &[relid, 0])?);
                let hy = u2p(fd_get(ops, FD_SIFTSTOREOPS_HYBRID));
                fd_get(hy, FD_SIFTHYBRIDOPS_NUMERIC_KEYS) != 0
            } else {
                false
            };
            *a = SiftApArgs {
                u: [
                    (fl & 0xFFFF) | (u64::from(arrlen_h) << 16) | (u64::from(num_ok) << 17),
                    scale,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                ],
                ..Default::default()
            };
            Ok(true)
        }
        7 => {
            let ty = a.u[1];
            let eff_ty = if ty == 1043 { 25 } else { ty };
            tfn(
                394,
                key_value as *mut c_void,
                &[eff_ty, (-1i64) as u64, a.u[2], p1],
            )?;
            if ty == 25 || ty == 1043 {
                let cv = unsafe { &mut *a.p[1].cast::<ApColValue>() };
                let dst = mem_op(
                    7,
                    a.p[2],
                    ptr::null_mut(),
                    ptr::null_mut(),
                    u64::from(cv.len.max(1)),
                    0,
                    0,
                )?;
                unsafe {
                    ptr::copy_nonoverlapping(
                        cv.v as usize as *const u8,
                        dst.cast::<u8>(),
                        cv.len as usize,
                    )
                };
                cv.v = p2u(dst);
            }
            Ok(true)
        }
        8 if a.u[1] != 0 => {
            if a.u[1] == 1 {
                let (mut val, mut nu) = (0u64, false);
                if tfn(
                    3,
                    array_iterate as *mut c_void,
                    &[
                        p1,
                        p2u((&mut val as *mut u64).cast()),
                        p2u((&mut nu as *mut bool).cast()),
                    ],
                )? == 0
                {
                    a.u[0] = 0;
                } else if nu {
                    fd_set(a.p[2], FD_SIFTARRQUERY_HAS_NULL, 1);
                    *a = SiftApArgs {
                        u: [1, 0, 0, 0, 0, 0, 0, 0],
                        ..Default::default()
                    };
                } else {
                    let old = mem_op(6, a.p[4], ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                    let kd = fd_get(a.p[2], FD_SIFTARRQUERY_KIND);
                    let added = if kd == 2 {
                        // SIFT_ARR_TEXT == 2
                        let mut ta = SiftApArgs::default();
                        ta.u[0] = 6;
                        ta.u[1] = val;
                        crate::agg_plan_ffi::ap_host::ap_op(106, &mut ta)?;
                        tfn(
                            352,
                            sift_arr_query_add as *mut c_void,
                            &[p2, p2u(ta.p[0]), ta.u[0], 0, p3],
                        )?
                    } else {
                        let iv = if kd == 0 {
                            val as i32 as i64
                        } else {
                            val as i64
                        };
                        tfn(
                            352,
                            sift_arr_query_add as *mut c_void,
                            &[p2, 0, 0, iv as u64, p3],
                        )?
                    };
                    let _ = mem_op(6, old, ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                    a.u[0] = 1;
                    a.u[1] = u64::from(added == 0);
                }
            } else {
                tfn(31, array_free_iterator as *mut c_void, &[p1])?;
                let [n, hn] = fd_batch(a.p[2], [FD_SIFTARRQUERY_N, FD_SIFTARRQUERY_HAS_NULL]);
                if a.u[2] == 0 && n > 0 {
                    let seen = mem_op(8, a.p[3], ptr::null_mut(), ptr::null_mut(), n * 4, 0, 0)?;
                    fd_set(a.p[2], FD_SIFTARRQUERY_SEEN, p2u(seen));
                }
                *a = SiftApArgs {
                    u: [n, hn, struct_size(SZ_SIFTARRQUERY), 0, 0, 0, 0, 0],
                    ..Default::default()
                };
            }
            Ok(true)
        }
        9 if a.u[1] == 0 => {
            let mut g0 = SiftApArgs::default();
            ap_q(10, &mut g0);
            let cx = u2p(tfn(
                22,
                sift_mem_allocset_create as *mut c_void,
                &[
                    p2u(g0.p[0]),
                    p2u(c"sift hybrid bound selectivity".as_ptr().cast()),
                ],
            )?);
            let old = mem_op(6, cx, ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
            let mk = |id: u64| -> Result<*mut c_void, SiftError> {
                let mut m = SiftApArgs::default();
                m.u[0] = 0;
                m.u[1] = id;
                make_node_op(&mut m)
            };
            let q = mk(1)?; // Query
            let glob = mk(39)?; // PlannerGlobal
            let r = mk(35)?; // PlannerInfo
            let jd = mk(40)?; // JoinDomain
            let rte = mk(2)?; // RangeTblEntry
            let jds = list_op(5, jd, ptr::null_mut(), 0, 0)?.p[0];
            let es = u2p(fd_get(a.p[0], FD_PLANSTATE_STATE));
            let bp = fd_get(es, FD_ESTATE_ES_PARAM_LIST_INFO);
            fd_set(glob, FD_PLANNERGLOBAL_BOUNDPARAMS, bp);
            fd_set(q, FD_QUERY_COMMANDTYPE, 1); // CMD_SELECT
            fd_set_batch(
                r,
                [
                    (FD_PLANNERINFO_PARSE, p2u(q)),
                    (FD_PLANNERINFO_GLOB, p2u(glob)),
                    (FD_PLANNERINFO_QUERY_LEVEL, 1),
                    (FD_PLANNERINFO_PLANNER_CXT, p2u(cx)),
                ],
            );
            fd_set_batch(
                r,
                [
                    (FD_PLANNERINFO_WT_PARAM_ID, (-1i64) as u64),
                    (FD_PLANNERINFO_JOIN_DOMAINS, p2u(jds)),
                    (FD_PLANNERINFO_JOIN_DOMAINS, p2u(jds)),
                    (FD_PLANNERINFO_JOIN_DOMAINS, p2u(jds)),
                ],
            );
            let relid = fd_get(a.p[1], FD_RELATIONDATA_RD_ID);
            fd_set_batch(
                rte,
                [
                    (FD_RANGETBLENTRY_RTEKIND, 0),
                    (FD_RANGETBLENTRY_RELID, relid),
                    (FD_RANGETBLENTRY_RELKIND, u64::from(b'r')),
                    (FD_RANGETBLENTRY_RELLOCKMODE, 1),
                ],
            );
            fd_set(rte, FD_RANGETBLENTRY_INFROMCL, 1);
            let rtbl = list_op(5, rte, ptr::null_mut(), 0, 0)?.p[0];
            fd_set(q, FD_QUERY_RTABLE, p2u(rtbl));
            tfn(
                22,
                addRTEPermissionInfo as *mut c_void,
                &[p2u(fd_addr(q, FD_QUERY_RTEPERMINFOS)), p2u(rte)],
            )?;
            tfn(31, setup_simple_rel_arrays as *mut c_void, &[p2u(r)])?;
            tfn(402, build_simple_rel as *mut c_void, &[p2u(r), 1, 0])?;
            let mut cp = SiftApArgs::default();
            cp.u[0] = 0;
            cp.u[1] = 0;
            cp.p[0] = a.p[2];
            let cl_cp = make_node_op(&mut cp)?;
            let est = tfn(
                22,
                estimate_expression_value as *mut c_void,
                &[p2u(r), p2u(cl_cp)],
            )?;
            let sel = f64::from_bits(tfn(
                403,
                clauselist_selectivity as *mut c_void,
                &[p2u(r), est, 1, 0, 0],
            )?);
            let _ = mem_op(6, old, ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
            tfn(31, MemoryContextDelete as *mut c_void, &[p2u(cx)])?;
            a.d[0] = sel;
            Ok(true)
        }
        9 if a.u[1] == 1 => {
            let hp = hyb_shell_ptrs(a.p[0])?;
            let par = u2p(hp.u[2]);
            let es = fd_get(a.p[0], FD_PLANSTATE_STATE);
            let dsa = fd_get(u2p(es), FD_ESTATE_ES_QUERY_DSA);
            if a.u[2] == 3 {
                fd_set_batch(
                    par,
                    [
                        (FD_SIFTPAR_SH, p2),
                        (FD_SIFTPAR_AREA, dsa),
                        (FD_SIFTPAR_AREA, dsa),
                        (FD_SIFTPAR_AREA, dsa),
                    ],
                );
            } else {
                let sbp = hp.u[5];
                let nblk = tfn(199, sift_vis_nblocks as *mut c_void, &[p3])?;
                let nsb = (nblk + sbp - 1) / sbp;
                let mut g0 = SiftApArgs::default();
                ap_q(10, &mut g0);
                let tmp = u2p(tfn(
                    22,
                    sift_mem_allocset_create as *mut c_void,
                    &[p2u(g0.p[0]), p2u(c"sift hybrid par dir".as_ptr().cast())],
                )?);
                let old = mem_op(6, tmp, ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                let ist = u2p(tfn(
                    22,
                    sift_state_open as *mut c_void,
                    &[p2u(a.p[4]), p2u(tmp)],
                )?);
                let mut len: usize = 0;
                let dir = fd_get(ist, FD_SIFTINDEXSTATE_DIR);
                let blob = tfn(
                    22,
                    sift_dir_export as *mut c_void,
                    &[dir, p2u((&mut len as *mut usize).cast())],
                )?;
                let sh_p = if a.u[2] == 2 {
                    fd_get(par, FD_SIFTPAR_SH)
                } else {
                    p2
                };
                fd_set_batch(
                    par,
                    [
                        (FD_SIFTPAR_SH, sh_p),
                        (FD_SIFTPAR_AREA, dsa),
                        (FD_SIFTPAR_AREA, dsa),
                        (FD_SIFTPAR_AREA, dsa),
                    ],
                );
                let nw = fd_get(a.p[1], FD_PARALLELCONTEXT_NWORKERS);
                if a.u[2] == 2 {
                    tfn(353, sift_par_reinit as *mut c_void, &[sh_p, dsa, nw, nsb])?;
                } else {
                    tfn(354, sift_par_init as *mut c_void, &[sh_p, nw, nsb])?;
                }
                tfn(
                    355,
                    sift_par_set_bind as *mut c_void,
                    &[sh_p, dsa, blob, len as u64],
                )?;
                tfn(31, sift_state_close as *mut c_void, &[p2u(ist)])?;
                let _ = mem_op(6, old, ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                tfn(31, MemoryContextDelete as *mut c_void, &[p2u(tmp)])?;
            }
            Ok(true)
        }
        9 if a.u[1] == 2 && a.u[2] != 0 => {
            let es = fd_get(a.p[0], FD_PLANSTATE_STATE);
            let dsa = fd_get(u2p(es), FD_ESTATE_ES_QUERY_DSA);
            if a.u[2] == 1 {
                if a.u[3] != 0 && dsa != 0 {
                    tfn(187, dsa_free as *mut c_void, &[dsa, a.u[3]])?;
                }
            } else {
                a.p[0] = if a.u[3] != 0 && dsa != 0 {
                    u2p(tfn(245, dsa_get_address as *mut c_void, &[dsa, a.u[3]])?)
                } else {
                    ptr::null_mut()
                };
            }
            Ok(true)
        }
        9 if a.u[1] == 3 => {
            let hp = hyb_shell_ptrs(a.p[0])?;
            let (owner, eng) = (hp.p[5], hp.p[7]);
            let old = mem_op(6, a.p[4], ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
            tfn(
                33,
                sift_agg_par_launched as *mut c_void,
                &[
                    p2u(owner),
                    p2u(a.p[4]),
                    p2u(fd_addr(a.p[1], FD_SIFTAGGPARDSMHDR_MEM_BUDGET)),
                ],
            )?;
            let mut run = a.p[3];
            if run.is_null() {
                let ec = u2p(fd_get(a.p[0], FD_PLANSTATE_PS_EXPRCONTEXT));
                let ptm = fd_get(ec, FD_EXPRCONTEXT_ECXT_PER_TUPLE_MEMORY);
                let es = u2p(fd_get(a.p[0], FD_PLANSTATE_STATE));
                let snap = fd_get(es, FD_ESTATE_ES_SNAPSHOT);
                tfn(
                    401,
                    sift_agg_par_engine_make as *mut c_void,
                    &[
                        p2u(eng),
                        p2u(a.p[5]),
                        p2u(a.p[4]),
                        ptm,
                        p2u(a.p[6]),
                        p1,
                        0,
                        0,
                        snap,
                    ],
                )?;
                fd_set(eng, FD_SIFTAGGPARENGINE_SCAN_MORSEL, s1_cb(27));
                fd_set(eng, FD_SIFTAGGPARENGINE_SCAN_UNMATCHED, 0);
                run = u2p(tfn(
                    25,
                    sift_agg_par_run_new as *mut c_void,
                    &[p1, p2u(eng), 0],
                )?);
            }
            let _ = mem_op(6, old, ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
            a.p[3] = run;
            // Delegate only the PG_TRY-guarded `sift_agg_par_next` with `ap_cur_par_shell` to C
            Ok(false)
        }
        _ => return tail::handle_part(a),
    }
}
