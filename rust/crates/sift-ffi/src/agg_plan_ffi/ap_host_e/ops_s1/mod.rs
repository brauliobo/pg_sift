//! Rust handlers for slimmed `agg_plan_pg_e.c` ops `407` (`ap_e_s1_gen`) and
//! `408 sub 0..=3` (`BufFile`, `TupleDesc/Exec`, `PlanState/Relation`, `SiftStarLazy/FirstRow/Pipe`).
#![cfg(feature = "host-pg")]

mod tail;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use super::{p2u, u2p};
use crate::agg_plan_ffi::ap_fds::*;
use crate::agg_plan_ffi::ap_host::{
    SiftApArgs, ap_op, ap_op_raw, ap_q, arr_rw, fd_addr, fd_batch, fd_get, fd_set, fd_set_batch,
    list_q, make_node_op, mem_op, node_tags, struct_size, tfn,
};

#[repr(C, align(16))]
pub(super) struct ApStrView2 {
    len: u32,
    prefix: [u8; 4],
    u: u64,
}

#[inline]
pub(super) fn strview_bytes(sv: &ApStrView2) -> *const c_void {
    if sv.len <= 12 {
        sv.prefix.as_ptr().cast()
    } else {
        sv.u as usize as *const c_void
    }
}

use crate::agg_core::plan::bsort_cursor::sift_bsort_begin_raw;
use crate::agg_core::plan::bsort_cursor::sift_bsort_begin_tuple;
use crate::agg_core::plan::bsort_cursor::sift_bsort_next_raw;
use crate::agg_core::plan::pb::misc::sift_agg_cut_of;
use crate::agg_core::plan::pg_scope::sift_star_put_cell;
use crate::agg_core_b_ffi::scan_exec::sift_agg_exec_detach_bypassed;
use crate::agg_plan_ffi::scope_route_host_rt::sift_agg_route_keys;
use crate::r3_apv_ffi::core_a::datum::sift_agg_result_put;

use crate::agg_plan_ffi::ap_pg_externs::CreateStandaloneExprContext;
use crate::agg_plan_ffi::ap_pg_externs::ExecInitQual;
use crate::agg_plan_ffi::ap_pg_externs::GetActiveSnapshot;
use crate::agg_plan_ffi::ap_pg_externs::RelationGetNumberOfBlocksInFork;
use crate::agg_plan_ffi::ap_pg_externs::ScanKeyInit;
use crate::agg_plan_ffi::ap_pg_externs::index_endscan;
use crate::agg_plan_ffi::ap_pg_externs::index_getnext_slot;
use crate::agg_plan_ffi::ap_pg_externs::index_rescan;
use crate::agg_plan_ffi::ap_pg_externs::try_index_open;
use crate::agg_pwt_ffi::pg_sys::BufFileClose;
use crate::agg_pwt_ffi::pg_sys::BufFileReadExact;
use crate::agg_pwt_ffi::pg_sys::BufFileSeek;
use crate::agg_pwt_ffi::pg_sys::BufFileWrite;
use crate::agg_pwt_ffi::pg_sys::CreateExprContext;
use crate::agg_pwt_ffi::pg_sys::ExecDropSingleTupleTableSlot;
use crate::agg_pwt_ffi::pg_sys::FreeExprContext;
use crate::agg_pwt_ffi::pg_sys::FunctionCall2Coll;
use crate::agg_pwt_ffi::pg_sys::MemoryContextDelete;
use crate::agg_pwt_ffi::pg_sys::TupleDescInitEntry;
use crate::agg_pwt_ffi::pg_sys::TupleDescInitEntryCollation;
use crate::agg_pwt_ffi::pg_sys::cstring_to_text_with_len;
use crate::agg_pwt_ffi::pg_sys::index_close;
use crate::agg_pwt_ffi::pg_sys::table_slot_create;

use crate::bm25::pg_a::host_ranges::BufFileCreateTemp;
use crate::bm25::pg_b::pg_syms::check_enable_rls;
use crate::bm25::pg_b::pg_syms::fmgr_info_cxt;
use crate::f2::cube::abi::pg_leaf::BufFileTell;
use crate::r3_tbl2_ffi::tbl_leaf_fast::ActiveSnapshotSet;

unsafe extern "C" {
    pub(super) fn CreateTupleDescCopy(td: *mut c_void) -> *mut c_void;
    pub(super) fn ExecTypeFromTL(tl: *mut c_void) -> *mut c_void;
    pub(super) fn ExecBuildProjectionInfo(
        tl: *mut c_void,
        ec: *mut c_void,
        sl: *mut c_void,
        ps: *mut c_void,
        td: *mut c_void,
    ) -> *mut c_void;
    pub(super) fn ReScanExprContext(ec: *mut c_void);
    pub(super) fn RelationGetIndexExpressions(rel: *mut c_void) -> *mut c_void;
    pub(super) fn RelationGetIndexPredicate(rel: *mut c_void) -> *mut c_void;
    pub(super) fn PrepareSortSupportFromOrderingOp(op: u32, ssup: *mut c_void);
    pub(super) fn getRTEPermissionInfo(list: *mut c_void, rte: *mut c_void) -> *mut c_void;
}

pub(super) fn op_407(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    let sub = a.u[0];
    let ga = a.p[1];
    match sub {
        1 if a.i[0] == 0 => {
            let [cx, bv, tl] = fd_batch(
                ga,
                [FD_AGGGENAGG_CX, FD_AGGGENAGG_TBYVAL, FD_AGGGENAGG_TLEN],
            );
            let ptm = fd_get(u2p(cx), FD_EXPRCONTEXT_ECXT_PER_TUPLE_MEMORY);
            let old = mem_op(6, u2p(ptm), ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
            let mut cp = SiftApArgs::default();
            cp.u[0] = 1;
            cp.u[1] = a.u[1];
            cp.i[0] = bv as i64;
            cp.i[1] = tl as i64;
            ap_op(106, &mut cp)?;
            let _ = mem_op(6, old, ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
            a.u[0] = cp.u[0];
            Ok(true)
        }
        5 if a.i[0] < 0 => {
            a.u[0] = fd_get(a.p[0], FD_SIFTAGGGROUP_NSETS);
            Ok(true)
        }
        6 if a.i[0] == 1 => {
            let mut ma = SiftApArgs::default();
            ma.u[0] = 0;
            ma.u[1] = 41; // AggState
            let as_p = make_node_op(&mut ma)?;
            fd_set(as_p, FD_AGGSTATE_TMPCONTEXT, p2u(a.p[0]));
            a.p[0] = as_p;
            Ok(true)
        }
        6 if a.i[0] == 2 => {
            a.u[0] = tfn(404, sift_agg_cut_of as *mut c_void, &[p2u(a.p[0])])?;
            Ok(true)
        }
        6 if a.i[0] == 3 => {
            let st = a.p[0];
            let is_cs = node_tags(st, false).2 == 35; // CustomScanState
            if !is_cs {
                a.u[0] = 0;
                return Ok(true);
            }
            let pl = fd_get(st, FD_PLANSTATE_PLAN);
            let mut hs = SiftApArgs::default();
            hs.u[0] = 16;
            hs.u[1] = 2;
            hs.p[0] = u2p(pl);
            let has_sp = ap_q(11, &mut hs) != 0;
            let [sp, nsrc, srcs] = fd_batch(
                st,
                [
                    FD_SIFTAGGSTATE_SPEC,
                    FD_SIFTAGGSTATE_NSOURCES,
                    FD_SIFTAGGSTATE_SOURCES,
                ],
            );
            if !has_sp
                || sp == 0
                || (fd_get(u2p(sp), FD_SIFTAGGSPEC_NORD) as i64) <= 0
                || nsrc != 1
                || srcs == 0
            {
                a.u[0] = 0;
                return Ok(true);
            }
            let ops = fd_get(u2p(srcs), FD_SIFTAGGSCANSRC_OPS);
            let pa = if ops != 0 {
                fd_get(u2p(ops), FD_SIFTSTOREOPS_PREAGG)
            } else {
                0
            };
            let kc = if pa != 0 {
                fd_get(u2p(pa), FD_SIFTPREAGGOPS_KEEPS_CUBES)
            } else {
                0
            };
            if kc == 0 {
                a.u[0] = 0;
                return Ok(true);
            }
            let [rid, it] = fd_batch(u2p(sp), [FD_SIFTAGGSPEC_RELID, FD_SIFTAGGSPEC_IS_TABLE]);
            a.u[0] = tfn(7, u2p(kc), &[rid, it])?;
            Ok(true)
        }
        _ => {
            let _ = sift_agg_cut_of as *const c_void;
            Ok(false)
        }
    }
}

fn op_408_0_3(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    let sub = a.u[0];
    let [p0, p1, p2, p3] = [p2u(a.p[0]), p2u(a.p[1]), p2u(a.p[2]), p2u(a.p[3])];
    match sub {
        0 => {
            match a.i[0] {
                0 => a.p[0] = u2p(tfn(340, BufFileCreateTemp as *mut c_void, &[0])?),
                1 => {
                    tfn(31, BufFileClose as *mut c_void, &[p0])?;
                }
                2 => {
                    let (mut fn_, mut off): (c_int, i64) = (0, 0);
                    tfn(
                        33,
                        BufFileTell as *mut c_void,
                        &[
                            p0,
                            p2u((&mut fn_ as *mut c_int).cast()),
                            p2u((&mut off as *mut i64).cast()),
                        ],
                    )?;
                    *a = SiftApArgs {
                        u: [fn_ as u32 as u64, off as u64, 0, 0, 0, 0, 0, 0],
                        ..Default::default()
                    };
                }
                3 => {
                    a.u[0] = u64::from(
                        tfn(341, BufFileSeek as *mut c_void, &[p0, a.u[1], a.u[2], 0])? != 0,
                    )
                }
                4 => {
                    tfn(342, BufFileWrite as *mut c_void, &[p0, p1, a.u[1]])?;
                }
                _ => {
                    tfn(342, BufFileReadExact as *mut c_void, &[p0, p1, a.u[1]])?;
                }
            }
            Ok(true)
        }
        1 if a.i[0] != 11 && a.i[0] != 14 => {
            match a.i[0] {
                0 => {
                    tfn(
                        306,
                        TupleDescInitEntryCollation as *mut c_void,
                        &[p0, a.u[1], a.u[2]],
                    )?;
                }
                1 => a.p[0] = u2p(tfn(21, CreateTupleDescCopy as *mut c_void, &[p0])?),
                2 => a.p[0] = u2p(tfn(21, ExecTypeFromTL as *mut c_void, &[p0])?),
                3 => {
                    let td = fd_get(a.p[4], FD_TUPLETABLESLOT_TTS_TUPLEDESCRIPTOR);
                    a.p[0] = u2p(tfn(
                        178,
                        ExecBuildProjectionInfo as *mut c_void,
                        &[p0, p1, p2, p3, td],
                    )?);
                }
                4 => a.p[0] = u2p(tfn(69, CreateStandaloneExprContext as *mut c_void, &[])?),
                5 => {
                    tfn(31, ReScanExprContext as *mut c_void, &[p0])?;
                }
                6 => {
                    tfn(260, FreeExprContext as *mut c_void, &[p0, 1])?;
                }
                7 => {
                    let mut ea = SiftApArgs::default();
                    ea.u[0] = 6;
                    ea.p[0] = a.p[0];
                    ea.p[1] = a.p[1];
                    ap_op_raw(404, &mut ea)?;
                    a.u[0] = ea.u[0];
                    a.u[1] = ea.u[1];
                }
                8 => {
                    let fi = mem_op(
                        8,
                        a.p[0],
                        ptr::null_mut(),
                        ptr::null_mut(),
                        struct_size(SZ_FMGRINFO),
                        0,
                        0,
                    )?;
                    tfn(343, fmgr_info_cxt as *mut c_void, &[a.u[1], p2u(fi), p0])?;
                    a.p[0] = fi;
                }
                9 => {
                    tfn(
                        305,
                        TupleDescInitEntry as *mut c_void,
                        &[p0, a.u[1], p1, a.u[2], a.i[1] as u64, 0],
                    )?;
                }
                10 => {
                    a.u[0] = u64::from(
                        tfn(
                            267,
                            FunctionCall2Coll as *mut c_void,
                            &[p0, a.u[1], a.u[2], a.u[3]],
                        )? != 0,
                    )
                }
                12 => {
                    let mut raw: *const u8 = ptr::null();
                    let mut len: u32 = 0;
                    a.u[0] = tfn(
                        3,
                        sift_bsort_next_raw as *mut c_void,
                        &[
                            p0,
                            p2u((&mut raw as *mut *const u8).cast()),
                            p2u((&mut len as *mut u32).cast()),
                        ],
                    )?;
                    a.p[0] = raw.cast_mut().cast();
                }
                13 => {
                    tfn(346, a.p[0], &[p1, a.u[1], a.u[2], a.i[1] as u64])?;
                }
                15 => {
                    let [rcx, ec] = fd_batch(
                        a.p[2],
                        [FD_SIFTAGGPGEXPR_RESULT_CX, FD_SIFTAGGPGEXPR_ECONTEXT],
                    );
                    let cx = if rcx != 0 {
                        rcx
                    } else {
                        fd_get(u2p(ec), FD_EXPRCONTEXT_ECXT_PER_TUPLE_MEMORY)
                    };
                    let old = mem_op(6, u2p(cx), ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                    tfn(
                        115,
                        sift_agg_result_put as *mut c_void,
                        &[a.u[1], p0, a.u[2], a.u[3]],
                    )?;
                    let _ = mem_op(6, old, ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                }
                16 => {
                    a.p[0] = u2p(tfn(
                        344,
                        sift_bsort_begin_tuple as *mut c_void,
                        &[
                            p0,
                            p1,
                            (a.i[1] & 0xFFFF) as u64,
                            p2,
                            p3,
                            p2u(a.p[4]),
                            p2u(a.p[5]),
                            (a.i[1] >> 16) as u64,
                            (-1i64) as u64,
                            0,
                        ],
                    )?)
                }
                _ => {
                    a.p[0] = u2p(tfn(
                        345,
                        sift_bsort_begin_raw as *mut c_void,
                        &[p0, a.u[1], (-1i64) as u64, 0, 1, p1, p2],
                    )?)
                }
            }
            Ok(true)
        }
        _ => return tail::op_408_0_3_part(a),
    }
}

pub(super) fn handle(op: u32, a: &mut SiftApArgs) -> Result<bool, SiftError> {
    if op == 407 { op_407(a) } else { op_408_0_3(a) }
}
