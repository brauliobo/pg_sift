//! Core `PBO_*` throwing leaf ops (`1..10`, `1001..1020`) over `ap_host`.

mod tail;
mod tail2;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use super::{op_d, p2u, pb_cb, tfn, u2p};
use crate::agg_core::plan::pb::SiftPbLeafArgs;
use crate::agg_plan_ffi::ap_fds::*;
use crate::agg_plan_ffi::ap_host::{
    SiftApArgs, ap_op, ap_q, arr_rw, ast_op, bms_op, bms_q, fd_addr, fd_batch, fd_get, fd_set,
    fd_set_batch, list_op, list_q, make_node_op, mem_op, struct_size,
};
use crate::agg_plan_ffi::scope::{SiftRsScopeRelView, SiftRsScopeSpecView};

use crate::agg_core::plan::pb::sift_rs_pb_mut_step;
use crate::agg_core::plan::pb::sift_rs_pb_walk_step;
use crate::agg_core::plan::plan_extract_grain::sift_agg_distinct_semi_scope;
use crate::agg_core_b_ffi::sql_exec::sift_stats_refusal;
use crate::agg_plan_ffi::scope_route_host_rt::sift_agg_scope_placed;
use crate::agg_plan_ffi::scope_route_host_rt::sift_agg_scope_planned;
use crate::agg_plan_ffi::scope_route_host_rt::sift_agg_scope_scan_planned;
use crate::agg_plan_ffi::scope_route_host_rt::sift_agg_scope_unread;
use crate::agg_plan_ffi::scope_route_host_rt::sift_plan_extra_children;
use crate::agg_plan_pl_rest_ffi::ast_helpers::sift_agg_case_when;
use crate::agg_plan_pl_rest_ffi::flat_rewrite::sift_agg_flat_decorrelate;
use crate::agg_plan_pl_rest_ffi::pg_hooks_tail::sift_agg_distinct_key_presence;
use crate::agg_plan_pl_rest_ffi::pg_hooks_tail::sift_agg_invert_parents;
use crate::agg_plan_pl_rest_ffi::pk_strip::sift_agg_pk_strip;
use crate::agg_plan_pl_rest_ffi::tail_a::sift_agg_mark_join_unnest;
use crate::agg_plan_pl_rest_ffi::tail_a_kp::sift_agg_key_push;
use crate::agg_plan_pl_rest_ffi::tail_b_c::sift_agg_having_filter_push;
use crate::agg_plan_pl_rest_ffi::tail_c::sift_agg_cte_lineage_rewrite;
use crate::agg_plan_pl_rest_ffi::tail_c::sift_agg_union_partials;
use crate::agg_plan_pl_rest_ffi::tail_d_sr::sift_shared_reduce_build_ext;
use crate::agg_plan_pl_rest_ffi::tail_e::sift_agg_left_join_partials;
use crate::agg_plan_pl_rest_ffi::tail_e_lu::sift_agg_lateral_union;
use crate::bm25::pg_b::exports_plan::rel_secured;
use crate::bm25::pg_b::exports_plan::score_exprs;
use crate::f2_store::store::sift_table_scope_option;
use crate::ile::bounds::agg_append_and_quals;
use crate::ile::bounds_exists::agg_date_in_range;
use crate::ile::safety_pred::agg_node_has_outer_ref;
use crate::planner_ir_ffi::pl_cte_exports::sift_agg_inline_laterals;
use crate::planner_ir_ffi::pl_cte_exports::sift_agg_inline_mappings;
use crate::planner_ir_ffi::pl_cte_exports::sift_agg_place_dimension_unnests;
use crate::planner_ir_ffi::pl_cte_exports::sift_cte_folded_query_cached;
use crate::planner_ir_ffi::pl_cte_exports::sift_cte_inlined;
use crate::planner_ir_ffi::pl_cte_exports::sift_cte_planner_replaces;
use crate::planner_ir_ffi::pl_cte_exports::sift_cte_prune_materialized_outputs;
use crate::planner_ir_ffi::pl_cte_exports::sift_cte_quals_ec_safe;
use crate::r3_apv_ffi::core_a::latest::sift_agg_first_value_distinct;
use crate::r3_apv_ffi::core_a::latest::sift_agg_window_cut;
use crate::sys::crt::cachebudget_evict::sift_cache_register;
use crate::sys::crt::cachebudget_ops::sift_cache_delete_context;
use crate::sys::crt::dispatch::sift_xact_touch;
use crate::unnest_pg::exists_inits::sift_agg_exists_lookup_rewrite;

use crate::agg_plan_ffi::ap_pg_externs::compute_parallel_worker;
use crate::agg_plan_ffi::ap_pg_externs::pnstrdup;
use crate::agg_plan_ffi::ap_pg_externs::tuplestore_tuple_count;

use crate::f2::scope::store::pg_host::sift_scope_am_pairs;
use crate::pg::externs::appendBinaryStringInfo;
use crate::pg::externs::get_am_name;
use crate::pg::externs::get_rel_name;

unsafe extern "C" {
    pub(super) fn sift_col_options_scope(rel: *mut c_void) -> *const core::ffi::c_char;
    pub(super) fn pg_analyze_and_rewrite_fixedparams(
        raw: *mut c_void,
        sql: *const c_void,
        ptypes: *const c_void,
        n: c_int,
        qe: *mut c_void,
    ) -> *mut c_void;
    pub(super) fn pg_plan_queries(
        qts: *mut c_void,
        sql: *const c_void,
        copts: c_int,
        pms: *mut c_void,
    ) -> *mut c_void;
    pub(super) fn ExecCheckPermissions(rt: *mut c_void, pi: *mut c_void, erep: bool) -> bool;
}

pub(super) fn fill_scope_rel(dst: *mut c_void, v: &SiftRsScopeRelView) -> Result<(), SiftError> {
    let dup = |p: *const core::ffi::c_char| -> Result<u64, SiftError> {
        if p.is_null() {
            Ok(0)
        } else {
            Ok(p2u(mem_op(
                4,
                p.cast_mut().cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                0,
                0,
            )?))
        }
    };
    fd_set_batch(
        dst,
        [
            (FD_SIFTSCOPEREL_SCHEMA, dup(v.schema)?),
            (FD_SIFTSCOPEREL_NAME, dup(v.name)?),
            (FD_SIFTSCOPEREL_A, dup(v.a)?),
            (FD_SIFTSCOPEREL_B, dup(v.b)?),
        ],
    );
    fd_set(dst, FD_SIFTSCOPEREL_INDEX_NAME, dup(v.index_name)?);
    Ok(())
}

pub(super) unsafe extern "C" fn ap_pb_walk_tramp(
    node: *mut c_void,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> bool {
    let mut stop = false;
    // SAFETY: forwarded from `ap_walk_mut_op` with valid `ctx`, `st`, `err`.
    let rc = unsafe { sift_rs_pb_walk_step(ctx, node, &mut stop, err) };
    if rc != SiftStatus::Ok {
        unsafe { *st = rc };
        return true;
    }
    stop
}

pub(super) unsafe extern "C" fn ap_pb_mut_tramp(
    node: *mut c_void,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    // SAFETY: forwarded from `ap_walk_mut_op` with valid `ctx`, `st`, `err`.
    let rc = unsafe { sift_rs_pb_mut_step(ctx, node, &mut out, err) };
    if rc != SiftStatus::Ok {
        unsafe { *st = rc };
        return node;
    }
    out
}

pub(super) fn dispatch(op: u32, a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let mut ap = SiftApArgs::default();
    match op {
        1 => {
            let p = match a.u[0] {
                0 => mem_op(6, a.p[0], ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?,
                1 => mem_op(11, a.p[0], ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?,
                2 => mem_op(10, a.p[0], ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?,
                3 => mem_op(
                    0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    a.u[1],
                    0,
                    0,
                )?,
                4 => mem_op(
                    1,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    a.u[1],
                    0,
                    0,
                )?,
                5 => mem_op(3, a.p[0], ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?,
                6 => mem_op(
                    13,
                    ptr::null_mut(),
                    c"sift explain derived".as_ptr().cast_mut().cast(),
                    ptr::null_mut(),
                    0,
                    0,
                    0,
                )?,
                7 => mem_op(
                    13,
                    ptr::null_mut(),
                    c"sift cost compare".as_ptr().cast_mut().cast(),
                    ptr::null_mut(),
                    0,
                    0,
                    0,
                )?,
                8 => mem_op(16, a.p[0], pb_cb(5), a.p[0], 0, 0, 0)?,
                _ => ptr::null_mut(),
            };
            a.p[0] = p;
        }
        2 => {
            let sub = match a.u[0] {
                0 => 0,
                1 => 1,
                2 => 2,
                3 => 12,
                4 => 15,
                9 => 28,
                10 => 5,
                11 => 6,
                12 => 7,
                15 => 11,
                17 => 14,
                _ => return Ok(()),
            };
            ap.u[0] = sub;
            ap.p[0] = a.p[0];
            ap.p[1] = a.p[1];
            ap.p[2] = a.p[2];
            ap.u[1] = a.u[1];
            ap.i[0] = a.i[0];
            ap_op(1, &mut ap)?;
            a.p[0] = ap.p[0];
        }
        3 => {
            let sub = match a.u[0] {
                0 => 1,
                2 => 9,
                3 => 4,
                5 => 8,
                7 => 11,
                _ => return Ok(()),
            };
            a.p[0] = bms_op(sub, a.p[0], a.p[1], a.i[0], 0)?;
        }
        4 => {
            a.u[0] = match a.u[0] {
                0 => ast_op(0, a.p[0], a.p[1], ptr::null_mut(), 0, 0, 0, 0)?.u[0],
                1 => ast_op(4, a.p[0], ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0],
                2 => ast_op(5, a.p[0], ptr::null_mut(), ptr::null_mut(), 0, 0, a.i[0], 0)?.u[0],
                3 => {
                    ast_op(
                        10,
                        a.p[0],
                        ptr::null_mut(),
                        ptr::null_mut(),
                        0,
                        0,
                        a.i[0],
                        0,
                    )?
                    .u[0]
                }
                4 => ast_op(6, a.p[0], ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0],
                5 => ast_op(8, a.p[0], ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0],
                6 => ast_op(13, a.p[0], ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0],
                7 => {
                    ap.u[0] = 10;
                    ap.p[0] = a.p[0];
                    ap.p[1] = a.p[1];
                    ap_op(201, &mut ap)?;
                    ap.u[0]
                }
                10 => list_op(30, a.p[0], a.p[1], 0, 0)?.u[0],
                _ => 0,
            };
        }
        5 => match a.u[0] {
            0 => {
                *a = SiftPbLeafArgs {
                    p: [
                        ast_op(45, a.p[0], ptr::null_mut(), ptr::null_mut(), 0, 0, 8, 0)?.p[0],
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    ..Default::default()
                }
            }
            1 => {
                *a = SiftPbLeafArgs {
                    p: [
                        ast_op(
                            34,
                            a.p[0],
                            ptr::null_mut(),
                            ptr::null_mut(),
                            a.u[1],
                            0,
                            0,
                            0,
                        )?
                        .p[0],
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    ..Default::default()
                }
            }
            2 => {
                let vn = ast_op(43, a.p[1], a.p[0], ptr::null_mut(), 0, 0, 0, 0)?.p[0];
                *a = SiftPbLeafArgs {
                    u: [bms_q(7, vn, a.p[2], 0), 0, 0, 0, 0, 0, 0, 0],
                    ..Default::default()
                };
            }
            3 => {
                let p = tfn(
                    21,
                    super::sift_range::pull_paramids as *mut c_void,
                    &[p2u(a.p[0])],
                )?;
                *a = SiftPbLeafArgs {
                    p: [
                        u2p(p),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    ..Default::default()
                };
            }
            4 => {
                let ac = ast_op(54, a.p[0], ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
                let vs = ast_op(45, ac, ptr::null_mut(), ptr::null_mut(), 0, 0, 8, 0)?.p[0];
                *a = SiftPbLeafArgs {
                    p: [
                        vs,
                        ac,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    ..Default::default()
                };
            }
            5 => {
                let vs = ast_op(45, a.p[0], ptr::null_mut(), ptr::null_mut(), 0, 0, 8, 0)?.p[0];
                let mut uq = ptr::null_mut();
                let n = list_q(0, vs, 0, ptr::null_mut(), 0);
                for i in 0..n as i64 {
                    let v = u2p(list_q(1, vs, i, ptr::null_mut(), 0));
                    uq = list_op(33, uq, v, 0, 0)?.p[0];
                }
                *a = SiftPbLeafArgs {
                    p: [
                        uq,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    ..Default::default()
                };
            }
            6 => {
                let vs = ast_op(45, a.p[0], ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
                let mut b = ptr::null_mut();
                let mut g2 = SiftApArgs::default();
                g2.u[0] = 2;
                ap_q(10, &mut g2);
                let low = (g2.u[7] >> 32) as i32 as i64;
                for i in 0..list_q(0, vs, 0, ptr::null_mut(), 0) as i64 {
                    let v = u2p(list_q(1, vs, i, ptr::null_mut(), 0));
                    let mut ti = SiftApArgs::default();
                    ti.u[0] = 1;
                    ti.u[1] = fd_get(v, FD_VAR_VARTYPE);
                    ap_op(101, &mut ti)?;
                    if ti.u[5] != 0 {
                        let att = fd_get(v, FD_VAR_VARATTNO) as i64;
                        b = bms_op(1, b, ptr::null_mut(), att - low, 0)?;
                    }
                }
                *a = SiftPbLeafArgs {
                    u: [bms_q(1, b, ptr::null(), 0), 0, 0, 0, 0, 0, 0, 0],
                    ..Default::default()
                };
            }
            7 => {
                let atts = ast_op(34, a.p[0], ptr::null_mut(), ptr::null_mut(), 1, 0, 0, 0)?.p[0];
                let b = if !a.p[1].is_null() {
                    bms_op(5, a.p[1], atts, 0, 0)?
                } else {
                    atts
                };
                let _ = ast_op(
                    28,
                    a.p[0],
                    ptr::null_mut(),
                    ptr::null_mut(),
                    1,
                    a.u[1],
                    0,
                    0,
                )?;
                *a = SiftPbLeafArgs {
                    p: [
                        b,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    ..Default::default()
                };
            }
            8 => {
                *a = SiftPbLeafArgs {
                    p: [
                        ast_op(24, a.p[0], ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0],
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    ..Default::default()
                }
            }
            9 => {
                *a = SiftPbLeafArgs {
                    p: [
                        ast_op(23, a.p[0], ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0],
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    ..Default::default()
                }
            }
            10 => {
                *a = SiftPbLeafArgs {
                    p: [
                        ast_op(20, a.p[0], ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0],
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    ..Default::default()
                }
            }
            11 => {
                *a = SiftPbLeafArgs {
                    p: [
                        ast_op(45, a.p[0], ptr::null_mut(), ptr::null_mut(), 0, 0, 1 | 8, 0)?.p[0],
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    ..Default::default()
                }
            }
            12 => {
                let _ = ast_op(32, a.p[0], ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?;
                *a = SiftPbLeafArgs::default();
            }
            14 => {
                ap.u[0] = 13;
                ap.p[0] = a.p[0];
                ap.p[1] = a.p[1];
                ap_op(201, &mut ap)?;
                *a = SiftPbLeafArgs {
                    p: [
                        ap.p[0],
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    ..Default::default()
                };
            }
            15 => {
                ap.u[0] = 12;
                ap.p[0] = a.p[0];
                ap.p[1] = a.p[1];
                ap_op(201, &mut ap)?;
                *a = SiftPbLeafArgs {
                    p: [
                        ap.p[0],
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    ..Default::default()
                };
            }
            16 => {
                *a = SiftPbLeafArgs {
                    p: [
                        ast_op(
                            50,
                            a.p[0],
                            ptr::null_mut(),
                            ptr::null_mut(),
                            0,
                            0,
                            a.i[0],
                            0,
                        )?
                        .p[0],
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    ..Default::default()
                }
            }
            17 => {
                ap.u[0] = 15;
                ap.p[0] = a.p[0];
                ap.p[1] = a.p[1];
                ap_op(201, &mut ap)?;
                *a = SiftPbLeafArgs {
                    p: [
                        ap.p[0],
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    ..Default::default()
                };
            }
            18 => {
                let sgr = fd_get(a.p[0], FD_PATHTARGET_SORTGROUPREFS);
                let v = if sgr != 0 {
                    crate::agg_plan_ffi::ap_host::arr_rw(u2p(sgr), 4, a.i[0] as u64, false, 0)
                } else {
                    0
                };
                *a = SiftPbLeafArgs {
                    u: [v, 0, 0, 0, 0, 0, 0, 0],
                    ..Default::default()
                };
            }
            19 => {
                ap.p[0] = a.p[0];
                ap_op(100, &mut ap)?;
                *a = SiftPbLeafArgs {
                    u: [ap.u[0], 0, 0, 0, 0, 0, 0, 0],
                    ..Default::default()
                };
            }
            20 => {
                ap.p[0] = a.p[0];
                ap_op(100, &mut ap)?;
                *a = SiftPbLeafArgs {
                    i: [ap.i[0], 0, 0, 0],
                    ..Default::default()
                };
            }
            _ => *a = SiftPbLeafArgs::default(),
        },
        6 => {
            a.p[0] = match a.u[0] {
                0 => {
                    ap.u[1] = 22; // GroupingFunc? Wait: GroupingFunc isn't in ap_make_or_copy! Check!
                    // Actually use GroupingFunc via op_d or add GroupingFunc to ap_make_or_copy (index 38)!
                    ap.u[1] = 38;
                    let gf = make_node_op(&mut ap)?;
                    let cp = ast_op(20, a.p[0], ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
                    let args = list_op(5, cp, ptr::null_mut(), 0, 0)?.p[0];
                    let refs = list_op(
                        10,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        a.u[1] as i32 as i64,
                        0,
                    )?
                    .p[0];
                    fd_set(gf, FD_GROUPINGFUNC_ARGS, p2u(args));
                    fd_set(gf, FD_GROUPINGFUNC_REFS, p2u(refs));
                    fd_set(gf, FD_GROUPINGFUNC_LOCATION, (-1i64) as u64);
                    gf
                }
                1 => {
                    let mut c0 = SiftApArgs::default();
                    c0.u[0] = 2;
                    c0.u[1] = 23;
                    c0.i[0] = -1;
                    c0.i[1] = 4;
                    c0.u[5] = 1;
                    let zero = make_node_op(&mut c0)?;
                    ap.u[0] = 3;
                    ap.u[1] = 96;
                    ap.u[2] = 16;
                    ap.p[0] = a.p[0];
                    ap.p[1] = zero;
                    ap.i[0] = 1;
                    let h = make_node_op(&mut ap)?;
                    let cp = ast_op(20, a.p[1], ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
                    u2p(tfn(
                        22,
                        sift_agg_case_when as *mut c_void,
                        &[p2u(h), p2u(cp)],
                    )?)
                }
                2 => {
                    ap.u[0] = 6;
                    ap.u[1] = a.u[1];
                    ap.u[2] = a.u[2];
                    ap.i[0] = a.i[0];
                    make_node_op(&mut ap)?
                }
                3 => {
                    let v = ast_op(20, a.p[0], ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
                    fd_set(v, FD_VAR_VARNO, 1);
                    fd_set(v, FD_VAR_VARNOSYN, 1);
                    v
                }
                4 => {
                    let [pt, pm, pc] = fd_batch(
                        a.p[0],
                        [
                            FD_PARAM_PARAMTYPE,
                            FD_PARAM_PARAMTYPMOD,
                            FD_PARAM_PARAMCOLLID,
                        ],
                    );
                    let mut ti = SiftApArgs::default();
                    ti.u[0] = 0;
                    ti.u[1] = pt;
                    ap_op(101, &mut ti)?;
                    let (len, bv) = (ti.i[0], ti.u[0] != 0);
                    let val = if pt == 25 || pt == 1043 || pt == 1042 {
                        let mut ta = SiftApArgs::default();
                        ta.u[0] = 10;
                        ta.p[0] = c"".as_ptr().cast_mut().cast();
                        ap_op(106, &mut ta)?;
                        ta.u[0]
                    } else if pt == 2950 {
                        p2u(mem_op(
                            1,
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            16,
                            0,
                            0,
                        )?)
                    } else if pt == 1700 {
                        let mut na = SiftApArgs::default();
                        na.u[0] = 16;
                        na.i[0] = 5;
                        na.i[1] = 0;
                        ap_op(106, &mut na)?;
                        na.u[0]
                    } else if !bv {
                        return Ok({
                            a.p[0] =
                                ast_op(20, a.p[0], ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p
                                    [0];
                        });
                    } else {
                        0
                    };
                    ap.u[0] = 2;
                    ap.u[1] = pt;
                    ap.u[2] = pc;
                    ap.u[3] = val;
                    ap.u[5] = u64::from(bv);
                    ap.i[0] = pm as i64;
                    ap.i[1] = len;
                    make_node_op(&mut ap)?
                }
                _ => ptr::null_mut(),
            };
        }
        7 => {
            if a.u[0] <= 1 {
                ap.u[0] = 4;
                ap.u[1] = a.u[0];
                ap.p[0] = a.p[0];
                ap.p[1] = ap_pb_walk_tramp as *mut c_void;
                ap.p[2] = a.p[1];
                ap.i[0] = a.i[0];
                ap_op(5, &mut ap)?;
                a.u[0] = ap.u[0];
            } else {
                ap.u[0] = 3;
                ap.u[1] = 0;
                ap.p[0] = a.p[0];
                ap.p[1] = ap_pb_mut_tramp as *mut c_void;
                ap.p[2] = a.p[1];
                ap_op(5, &mut ap)?;
                a.p[0] = ap.p[0];
            }
        }
        8 => {
            if a.u[0] == 0 {
                a.p[0] = mem_op(5, a.p[0], ptr::null_mut(), ptr::null_mut(), a.u[1], 0, 0)?;
            } else {
                tfn(
                    208,
                    appendBinaryStringInfo as *mut c_void,
                    &[p2u(a.p[0]), p2u(a.p[1]), a.u[1]],
                )?;
            }
        }
        9 => {
            let _ = ast_op(
                33,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                0,
                0,
                0,
            )?;
        }
        10 => {
            ap.p[0] = a.p[0];
            ap.p[1] = a.p[1];
            let _ = op_d(1, 9, ap)?;
        }
        1001 => {
            let p = match a.u[0] {
                0 => {
                    ap.u[0] = 4;
                    ap.u[1] = a.u[1];
                    ap_op(102, &mut ap)?;
                    ap.p[0]
                }
                1 => {
                    ap.u[0] = 13;
                    ap.u[1] = a.u[1];
                    ap.i[0] = a.i[0];
                    ap.u[2] = 1;
                    ap_op(103, &mut ap)?;
                    ap.p[0]
                }
                2 => {
                    ap.u[0] = 14;
                    ap.u[1] = a.u[1];
                    ap_op(103, &mut ap)?;
                    ap.p[0]
                }
                4 => {
                    ap.u[0] = 5;
                    ap.u[1] = a.u[1];
                    ap_op(102, &mut ap)?;
                    ap.p[0]
                }
                6 => {
                    ap.u[0] = 4;
                    ap.p[0] = a.p[0];
                    ap_op(7, &mut ap)?;
                    ap.p[0]
                }
                _ => ptr::null_mut(),
            };
            *a = SiftPbLeafArgs {
                p: [
                    p,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                ..Default::default()
            };
        }
        _ => return tail::dispatch_part(op, a),
    }
    Ok(())
}
