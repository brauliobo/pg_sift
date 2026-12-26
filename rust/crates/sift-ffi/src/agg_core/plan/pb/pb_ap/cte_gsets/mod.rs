//! `PBO_CTE_PG` (1021) and `PBO_GSETS_PG` (1022) over `ap_host`.

mod cte_b;
use core::ffi::{CStr, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use super::{op_d, op_e, p2u, pb_cb, tfn, u2p};
use crate::agg_core::plan::pb::SiftPbLeafArgs;
use crate::agg_plan_ffi::ap_fds::*;
use crate::agg_plan_ffi::ap_host::{
    SiftApArgs, ap_op, ap_q, arr_rw, ast_op, bms_op, bms_q, fd_addr, fd_batch, fd_get, fd_set,
    fd_set_batch, list_op, list_q, make_node_op, mem_op, node_tags, struct_size,
};

use crate::agg_core::exec::cube_approx::sift_stats_index_advice;
use crate::agg_core::plan::col_scope_keys::sift_scope_word_type;
use crate::agg_core::plan::pg_scope_keymap::sift_keymap_column_refusal;
use crate::agg_plan_ffi::scope_route_host_rt::sift_agg_scope_planned;
use crate::agg_plan_pl_rest_ffi::ast_helpers::sift_agg_plain_var;
use crate::agg_plan_pl_rest_ffi::ast_helpers::sift_agg_stmt_has_node;
use crate::agg_plan_pl_rest_ffi::plan_core::sift_agg_add_group_path;
use crate::agg_plan_pl_rest_ffi::plan_core::sift_agg_compile_head;
use crate::agg_plan_pl_rest_ffi::plan_core::sift_agg_compile_on;
use crate::agg_plan_pl_rest_ffi::plan_core::sift_agg_outputs_as_written;
use crate::agg_plan_pl_rest_ffi::tail_a::sift_agg_union_buckets_rewrite;
use crate::agg_plan_pl_rest_ffi::union_collapse::sift_agg_union_cte_collapse;
use crate::agg_plan_pl_rest_ffi::union_collapse::sift_agg_union_scans_safe;
use crate::bm25::pg_b::exports_plan::sift_is_score_expr;
use crate::f2::preagg::pdl_pg::derived_ops::sift_derived_predicate_ok;
use crate::ile::keys_src::sift_agg_plan_bind;
use crate::ile::keys_src::sift_agg_source_close;
use crate::ile::keys_src::sift_agg_source_open;
use crate::ile::periodic_text::sift_agg_text_match;
use crate::ile::safety::agg_aggref_raises;
use crate::ile::safety_pred::agg_node_may_raise;
use crate::ile::safety_pred::agg_query_expr_may_raise;
use crate::ile::safety_pred::agg_query_one_row;
use crate::planner_ir_ffi::pl_cte_exports::sift_agg_plan_index;
use crate::planner_ir_ffi::pl_cte_exports::sift_cte_collect_deferred_fences;
use crate::planner_ir_ffi::pl_cte_exports::sift_cte_dimension_candidate;
use crate::planner_ir_ffi::pl_cte_exports::sift_cte_enter_proof_cx;
use crate::planner_ir_ffi::pl_cte_exports::sift_cte_fact_has_competing_index;
use crate::planner_ir_ffi::pl_cte_exports::sift_cte_hit_deferred_fences;
use crate::planner_ir_ffi::pl_cte_exports::sift_cte_hoist_in_body_and_deps;
use crate::planner_ir_ffi::pl_cte_exports::sift_cte_inlined;
use crate::planner_ir_ffi::pl_cte_exports::sift_cte_move_readers;
use crate::planner_ir_ffi::pl_cte_exports::sift_cte_needs_materialization;
use crate::planner_ir_ffi::pl_cte_exports::sift_cte_prepare_filters;
use crate::planner_ir_ffi::pl_cte_exports::sift_cte_prepare_safe_queries;
use crate::planner_ir_ffi::pl_cte_exports::sift_cte_quiet_dimension;
use crate::planner_ir_ffi::pl_cte_exports::sift_cte_readers_raise_alike;
use crate::planner_ir_ffi::pl_cte_exports::sift_cte_resolve_rte_values_rows;
use crate::planner_ir_ffi::pl_cte_exports::sift_cte_restore_deferred_fences;
use crate::planner_ir_ffi::pl_cte_exports::sift_cte_same_join_order;
use crate::planner_ir_ffi::pl_cte_exports::sift_cte_scope_key;
use crate::planner_ir_ffi::pl_cte_exports::sift_cte_swapped_join_order;
use crate::planner_ir_ffi::pl_cte_exports::sift_cte_tag_deferred_fences;
use crate::planner_ir_ffi::pl_cte_exports::sift_cte_tag_join_inputs;
use crate::planner_ir_ffi::pl_cte_exports::sift_cte_tuplestore_cost;
use crate::planner_ir_ffi::pl_cte_exports::sift_cte_union_all;
use crate::planner_ir_ffi::pl_cte_exports::sift_cte_wrap_deferred_fences;
use crate::planner_ir_ffi::pl_cte_exports::sift_cte_wrap_rte_offset_zero;
use crate::sys::crt::host::store_host::sift_store_ops_for_oid;

use crate::agg_plan_ffi::ap_pg_externs::deparse_expression;

unsafe extern "C" {
    pub(super) fn sift_cte_keep_shared_non_scope_dim(
        c: *const c_void,
        rd: *const c_void,
        wk: *const c_void,
    ) -> bool;
    pub(super) fn sift_cte_lateral_share_eligible(
        c: *const c_void,
        ow: *const c_void,
        top: *const c_void,
        rd: *const c_void,
    ) -> bool;
    pub(super) fn deparse_context_for(alias: *const core::ffi::c_char, relid: u32) -> *mut c_void;
}

pub(super) struct AdviceCtx {
    base: *mut c_void,
    natts: i64,
    indkeys: *mut c_void,
    remap: bool,
    valid: bool,
}

mod gsets;
use gsets::op_gsets;

pub(super) unsafe extern "C" fn advice_qual_mut(
    n: *mut c_void,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    if n.is_null() {
        return ptr::null_mut();
    }
    let mut out = n;
    // SAFETY: `err` and `st` are valid writable pointers from `ap_walk_mut_op`.
    let rc = unsafe {
        crate::guard::run_ffi(err, || {
            let q = &mut *ctx.cast::<AdviceCtx>();
            let tg = node_tags(n, false).1;
            if tg == 6 {
                let v = ast_op(20, n, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
                let [lvl, mut att] = fd_batch(v, [FD_VAR_VARLEVELSUP, FD_VAR_VARATTNO]);
                let mut att_i = att as i64;
                if lvl != 0 || att_i <= 0 || (q.remap && att_i > q.natts) {
                    q.valid = false;
                } else if q.remap && !q.indkeys.is_null() {
                    att_i = arr_rw(q.indkeys, 2, (att_i - 1) as u64, false, 1) as i64;
                    att = att_i as u64;
                    fd_set(v, FD_VAR_VARATTNO, att);
                }
                q.valid &= att_i > 0;
                fd_set_batch(
                    v,
                    [
                        (FD_VAR_VARNO, 1),
                        (FD_VAR_VARNOSYN, 1),
                        (FD_VAR_VARATTNOSYN, att),
                    ],
                );
                out = v;
                return Ok(());
            }
            if tg == 8 || tg == 27 {
                q.valid = false;
            }
            let mut wa = SiftApArgs::default();
            wa.u[0] = 3;
            wa.u[1] = 0;
            wa.p[0] = n;
            wa.p[1] = advice_qual_mut as *mut c_void;
            wa.p[2] = ctx;
            ap_op(5, &mut wa)?;
            out = wa.p[0];
            Ok(())
        })
    };
    if rc != SiftStatus::Ok {
        unsafe { *st = rc };
    }
    out
}

pub(super) fn members_flags(p: *mut c_void, ok: bool) -> Result<u64, SiftError> {
    let sp = fd_addr(p, FD_AGGPLAN_SPEC);
    let [jm, vq, nf, ext] = fd_batch(
        sp,
        [
            FD_SIFTAGGSPEC_JMEMBERS,
            FD_SIFTAGGSPEC_VQUAL,
            FD_SIFTAGGSPEC_NFILTERS,
            FD_SIFTAGGSPEC_EXT,
        ],
    );
    let [ops, txt] = fd_batch(p, [FD_AGGPLAN_OPS, FD_AGGPLAN_TEXT]);
    let mut oa = SiftApArgs::default();
    oa.p[0] = u2p(ops);
    oa.u[2] = 3;
    let jb_fl = op_e(1, 13, oa)?.u[0];
    let (pc, ic, ev) = ((jb_fl & 1) != 0, (jb_fl & 2) != 0, (jb_fl & 4) != 0);
    let (mut mp, mut rz) = (false, false);
    for i in 0..list_q(0, u2p(jm), 0, ptr::null_mut(), 0) as i64 {
        let m = u2p(list_q(1, u2p(jm), i, ptr::null_mut(), 0));
        let mut ia = SiftApArgs::default();
        ia.u[0] = 3;
        ia.p[0] = u2p(list_q(1, m, 2, ptr::null_mut(), 0));
        ia.i[0] = 1;
        let ty = ap_q(11, &mut ia);
        let len = list_q(0, m, 0, ptr::null_mut(), 0) as i64;
        let last = u2p(list_q(1, m, len - 1, ptr::null_mut(), 0));
        let bc = ty == 16 && node_tags(last, false).1 == 7;
        mp |= !pc && !bc;
        rz |= ty != 25 && !bc;
    }
    Ok(1 | (u64::from(ok) << 1)
        | (u64::from(mp) << 2)
        | (u64::from(ic) << 3)
        | (u64::from(ev) << 4)
        | (u64::from(rz) << 5)
        | (u64::from(vq != 0 || (nf as i64) > 0 || ext != 0 || txt != 0) << 6))
}

pub(super) fn op_cte(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let w = a.p[1];
    let mut ap = SiftApArgs::default();
    match a.u[0] {
        0 => {
            a.u[0] = tfn(
                3,
                sift_agg_stmt_has_node as *mut c_void,
                &[p2u(a.p[0]), p2u(pb_cb(13)), 0],
            )?
        }
        1 => {
            let p = p2u(a.p[0]);
            let b0 = tfn(
                3,
                sift_agg_stmt_has_node as *mut c_void,
                &[p, p2u(pb_cb(13)), 0],
            )?;
            let b1 = tfn(
                3,
                sift_agg_stmt_has_node as *mut c_void,
                &[p, p2u(pb_cb(13)), 1],
            )?;
            let b2 = tfn(0, sift_agg_scope_planned as *mut c_void, &[p])?;
            let b3 = tfn(
                3,
                sift_agg_stmt_has_node as *mut c_void,
                &[p, p2u(pb_cb(14)), 0],
            )?;
            a.u[0] = b0 | (b1 << 1) | (b2 << 2) | (b3 << 3);
        }
        2 => {
            ap.p = a.p;
            ap.i = a.i;
            a.p[0] = op_d(3, 0, ap)?.p[0];
        }
        3 => {
            tfn(31, sift_cte_move_readers as *mut c_void, &[p2u(a.p[0])])?;
        }
        4 => {
            let nm = mem_op(5, a.p[1], ptr::null_mut(), ptr::null_mut(), a.u[1], 0, 0)?;
            a.p[0] = mem_op(13, a.p[0], nm, ptr::null_mut(), 0, 0, 0)?;
        }
        5 => {
            fd_set_batch(
                w,
                [
                    (FD_CTEWALK_TOP, p2u(a.p[0])),
                    (FD_CTEWALK_SCOPE_ONLY, u64::from(a.u[1] != 0)),
                    (FD_CTEWALK_PROOF_CX, 0),
                    (FD_CTEWALK_FOLDED_CACHE, 0),
                ],
            );
            let [uc, km] = fd_batch(
                w,
                [FD_CTEWALK_UNION_COLLAPSED, FD_CTEWALK_KEEP_MATERIALIZED],
            );
            if uc != 0 && km != 0 {
                let _ = list_op(28, u2p(km), ptr::null_mut(), 0, 0)?;
                let nkm = tfn(
                    23,
                    sift_cte_prepare_filters as *mut c_void,
                    &[p2u(a.p[0]), 0],
                )?;
                fd_set(w, FD_CTEWALK_KEEP_MATERIALIZED, nkm);
            }
            ap.p[0] = a.p[0];
            ap.p[1] = w;
            a.p[0] = op_d(3, 1, ap)?.p[0];
        }
        6 => {
            let [cte, rd, wk] = [a.p[1], a.p[2], a.p[3]];
            if list_q(6, u2p(fd_get(wk, FD_CTEWALK_KEEP_MATERIALIZED)), 0, cte, 0) != 0 {
                a.u[0] = 0;
                return Ok(());
            }
            if tfn(
                3,
                sift_cte_keep_shared_non_scope_dim as *mut c_void,
                &[p2u(cte), p2u(rd), p2u(wk)],
            )? != 0
            {
                fd_set(cte, FD_COMMONTABLEEXPR_CTEMATERIALIZED, 1); // CTEMaterializeAlways
                fd_set(rd, FD_CTEREAD_INLINED, 0);
                a.u[0] = 0;
                return Ok(());
            }
            let [bcs, copies] = fd_batch(rd, [FD_CTEREAD_BODY_COPIES, FD_CTEREAD_COPIES]);
            let n = list_q(0, u2p(bcs), 0, ptr::null_mut(), 0) as usize;
            let bc = mem_op(
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                (n.max(1) * 4) as u64,
                0,
                0,
            )?;
            let be = mem_op(
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                (n.max(1) * 4) as u64,
                0,
                0,
            )?;
            for i in 0..n {
                let e = u2p(list_q(1, u2p(bcs), i as i64, ptr::null_mut(), 0));
                let [ec, er] = fd_batch(e, [FD_CTECOPIES_COPIES, FD_CTECOPIES_READ]);
                let ex = fd_get(u2p(er), FD_CTEREAD_EXPANDED_COPIES);
                arr_rw(bc, 4, i as u64, true, ec);
                arr_rw(be, 4, i as u64, true, ex);
            }
            *a = SiftPbLeafArgs {
                p: [
                    bc,
                    be,
                    u2p(fd_get(cte, FD_COMMONTABLEEXPR_CTEQUERY)),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                u: [1, 0, 0, 0, 0, 0, 0, 0],
                i: [copies as i64, n as i64, 0, 0],
                ..Default::default()
            };
        }
        7 => {
            let [q, cte, rd, wk] = [a.p[0], a.p[1], a.p[2], a.p[3]];
            let mc = a.i[0];
            let pagg = (a.u[1] & 1) != 0;
            let er = (a.u[1] & 2) != 0;
            let [body, rec, mat_m, rcnt, cnm] = fd_batch(
                cte,
                [
                    FD_COMMONTABLEEXPR_CTEQUERY,
                    FD_COMMONTABLEEXPR_CTERECURSIVE,
                    FD_COMMONTABLEEXPR_CTEMATERIALIZED,
                    FD_COMMONTABLEEXPR_CTEREFCOUNT,
                    FD_COMMONTABLEEXPR_CTENAME,
                ],
            );
            let [b_ct, b_rm, b_so, b_ha, b_gc, b_gs, b_hq] = fd_batch(
                u2p(body),
                [
                    FD_QUERY_COMMANDTYPE,
                    FD_QUERY_ROWMARKS,
                    FD_QUERY_SETOPERATIONS,
                    FD_QUERY_HASAGGS,
                    FD_QUERY_GROUPCLAUSE,
                    FD_QUERY_GROUPINGSETS,
                    FD_QUERY_HAVINGQUAL,
                ],
            );
            let [r_sc, r_map, r_dp, r_rz, r_rzb, r_bc] = fd_batch(
                rd,
                [
                    FD_CTEREAD_SCANNABLE,
                    FD_CTEREAD_MAT_AGG_PRODUCER,
                    FD_CTEREAD_DEPS,
                    FD_CTEREAD_RAISES,
                    FD_CTEREAD_RAISES_BELOW,
                    FD_CTEREAD_BODY_COPIES,
                ],
            );
            let [w_so, w_top, w_uc, w_sq, w_jo, w_sl, w_lse] = fd_batch(
                wk,
                [
                    FD_CTEWALK_SCOPE_ONLY,
                    FD_CTEWALK_TOP,
                    FD_CTEWALK_UNION_COLLAPSED,
                    FD_CTEWALK_SAFE_QUERIES,
                    FD_CTEWALK_JOIN_ORIGINS,
                    FD_CTEWALK_SHARE_LATERAL,
                    FD_CTEWALK_LATERAL_SHARE_ELIGIBLE,
                ],
            );
            let (mut bar, mut fn_, mut df, mut es) = (
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            );
            let (mut sh, mut sk, mut le, mut fwr, mut ns) = (false, false, false, false, false);
            let mut copies: c_int = 0;
            let rcnt_i = rcnt as i64;
            if w_so == 0
                && rec == 0
                && mat_m != 2
                && (rcnt_i > 1 || mat_m == 1)
                && !(rcnt_i > 1 && pagg)
                && b_ct == 1
                && b_rm == 0
                && tfn(
                    2,
                    sift_cte_needs_materialization as *mut c_void,
                    &[body, r_dp, u64::from(rcnt_i > 1)],
                )? == 0
                && (r_sc != 0 || r_map != 0)
                && rcnt_i <= mc
            {
                let oc = u2p(tfn(21, sift_cte_enter_proof_cx as *mut c_void, &[p2u(wk)])?);
                let mut g0 = SiftApArgs::default();
                ap_q(10, &mut g0);
                let scope_on = (g0.u[0] & (1 << 3)) != 0;
                if !(scope_on
                    && tfn(
                        222,
                        sift_cte_dimension_candidate as *mut c_void,
                        &[p2u(cte), w_top],
                    )? != 0)
                    && tfn(
                        223,
                        sift_cte_prepare_safe_queries as *mut c_void,
                        &[
                            w_top,
                            p2u(q),
                            body,
                            r_dp,
                            r_rzb,
                            w_sq,
                            p2u((&mut es as *mut *mut c_void).cast()),
                            p2u((&mut fwr as *mut bool).cast()),
                        ],
                    )? != 0
                {
                    let ub = w_uc != 0
                        || (b_so != 0 && tfn(0, sift_cte_union_all as *mut c_void, &[b_so])? != 0);
                    let fc = fd_get(wk, FD_CTEWALK_FOLDED_CACHE);
                    let fj_ptr = if w_jo != 0 {
                        p2u(fd_addr(wk, FD_CTEWALK_FULL_JOIN_ORDER_NEEDED))
                    } else {
                        0
                    };
                    sh = tfn(
                        224,
                        sift_cte_readers_raise_alike as *mut c_void,
                        &[
                            w_top,
                            p2u(q),
                            p2u(cte),
                            fc,
                            if ub { 2 } else { 1 },
                            mc as u64,
                            p2u((&mut copies as *mut c_int).cast()),
                            p2u(es),
                            u64::from(fwr),
                            p2u((&mut ns as *mut bool).cast()),
                            fj_ptr,
                            p2u((&mut bar as *mut *mut c_void).cast()),
                            p2u((&mut fn_ as *mut *mut c_void).cast()),
                            p2u((&mut df as *mut *mut c_void).cast()),
                        ],
                    )? != 0;
                }
                let _ = mem_op(6, oc, ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                if sh && ns {
                    fd_set(wk, FD_CTEWALK_SERIAL_APPEND_NEEDED, 1);
                }
                let _ = list_op(28, es, ptr::null_mut(), 0, 0)?;
            }
            if !sh && r_sc == 0 {
                let oc = u2p(tfn(21, sift_cte_enter_proof_cx as *mut c_void, &[p2u(wk)])?);
                let fc = fd_get(wk, FD_CTEWALK_FOLDED_CACHE);
                sk = tfn(
                    151,
                    sift_cte_scope_key as *mut c_void,
                    &[
                        p2u(cte),
                        p2u(q),
                        w_top,
                        fd_get(wk, FD_CTEWALK_SAFE_QUERIES),
                        fc,
                    ],
                )? != 0;
                let _ = mem_op(6, oc, ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
            }
            let mat = w_so == 0
                && !sh
                && !sk
                && rec == 0
                && mat_m == 2
                && rcnt_i > 1
                && pagg
                && (r_sc != 0 || r_map != 0)
                && r_rz == 0
                && r_rzb == 0
                && ast_op(6, u2p(body), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0] == 0;
            if w_so == 0 && !sh && !sk && !mat && (w_sl != 0 || w_lse == 0) {
                let oc = u2p(tfn(21, sift_cte_enter_proof_cx as *mut c_void, &[p2u(wk)])?);
                le = tfn(
                    149,
                    sift_cte_lateral_share_eligible as *mut c_void,
                    &[p2u(cte), p2u(q), w_top, p2u(rd)],
                )? != 0;
                let _ = mem_op(6, oc, ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
            }
            if le {
                fd_set(wk, FD_CTEWALK_LATERAL_SHARE_ELIGIBLE, 1);
            }
            let mut rf = false;
            if sh || sk {
                fd_set(
                    wk,
                    FD_CTEWALK_FOUND,
                    (fd_get(wk, FD_CTEWALK_FOUND) as i64 + 1) as u64,
                );
                fd_set(
                    wk,
                    FD_CTEWALK_SCOPE_KEYS,
                    (fd_get(wk, FD_CTEWALK_SCOPE_KEYS) as i64 + i64::from(sk)) as u64,
                );
                fd_set(cte, FD_COMMONTABLEEXPR_CTEMATERIALIZED, 2);
                if sh {
                    let sq2 =
                        list_op(0, u2p(fd_get(wk, FD_CTEWALK_SAFE_QUERIES)), u2p(body), 0, 0)?.p[0];
                    let km2 =
                        list_op(17, u2p(fd_get(wk, FD_CTEWALK_KEEP_MATERIALIZED)), bar, 0, 0)?.p[0];
                    let fr2 = list_op(17, u2p(fd_get(wk, FD_CTEWALK_FENCE_RTES)), fn_, 0, 0)?.p[0];
                    let df2 = list_op(
                        17,
                        u2p(fd_get(wk, FD_CTEWALK_DEFERRED_FENCE_RTES)),
                        df,
                        0,
                        0,
                    )?
                    .p[0];
                    let hr2 = list_op(0, u2p(fd_get(wk, FD_CTEWALK_HOIST_READS)), rd, 0, 0)?.p[0];
                    fd_set_batch(
                        wk,
                        [
                            (FD_CTEWALK_SAFE_QUERIES, p2u(sq2)),
                            (FD_CTEWALK_KEEP_MATERIALIZED, p2u(km2)),
                            (FD_CTEWALK_FENCE_RTES, p2u(fr2)),
                            (FD_CTEWALK_DEFERRED_FENCE_RTES, p2u(df2)),
                        ],
                    );
                    fd_set(wk, FD_CTEWALK_HOIST_READS, p2u(hr2));
                }
            } else if mat {
                fd_set_batch(
                    wk,
                    [
                        (
                            FD_CTEWALK_FOUND,
                            (fd_get(wk, FD_CTEWALK_FOUND) as i64 + 1) as u64,
                        ),
                        (FD_CTEWALK_MATERIALIZED_AGG, 1),
                    ],
                );
                fd_set(cte, FD_COMMONTABLEEXPR_CTEMATERIALIZED, 1);
            } else if w_sl != 0 && le {
                let sln = list_op(
                    0,
                    u2p(fd_get(wk, FD_CTEWALK_SHARED_LATERAL_NAMES)),
                    u2p(cnm),
                    0,
                    0,
                )?
                .p[0];
                fd_set_batch(
                    wk,
                    [
                        (
                            FD_CTEWALK_FOUND,
                            (fd_get(wk, FD_CTEWALK_FOUND) as i64 + 1) as u64,
                        ),
                        (FD_CTEWALK_MATERIALIZED_LATERAL, 1),
                        (FD_CTEWALK_SHARED_LATERAL_NAMES, p2u(sln)),
                    ],
                );
                fd_set(cte, FD_COMMONTABLEEXPR_CTEMATERIALIZED, 1);
            } else {
                rf = er
                    && w_so == 0
                    && r_sc != 0
                    && tfn(0, sift_cte_inlined as *mut c_void, &[p2u(cte)])? == 0
                    && rcnt_i > 1
                    && b_ha == 0
                    && b_gc == 0
                    && b_gs == 0
                    && b_hq == 0;
            }
            let inl = tfn(0, sift_cte_inlined as *mut c_void, &[p2u(cte)])?;
            fd_set(rd, FD_CTEREAD_INLINED, inl);
            if sh && inl != 0 {
                fd_set(rd, FD_CTEREAD_EXPANDED_COPIES, copies as i64 as u64);
                if copies > 1 {
                    for i in 0..list_q(0, u2p(r_bc), 0, ptr::null_mut(), 0) as i64 {
                        let e = u2p(list_q(1, u2p(r_bc), i, ptr::null_mut(), 0));
                        let [ec, er_] = fd_batch(e, [FD_CTECOPIES_COPIES, FD_CTECOPIES_READ]);
                        let cur = fd_get(u2p(er_), FD_CTEREAD_EXPANDED_COPIES) as i64;
                        fd_set(
                            u2p(er_),
                            FD_CTEREAD_EXPANDED_COPIES,
                            (cur + (copies as i64 - 1) * (ec as i64)) as u64,
                        );
                    }
                }
            }
            let _ = list_op(28, bar, ptr::null_mut(), 0, 0)?;
            let _ = list_op(28, fn_, ptr::null_mut(), 0, 0)?;
            let _ = list_op(28, df, ptr::null_mut(), 0, 0)?;
            a.u[0] = u64::from(rf);
        }
        _ => return cte_b::op_cte_part(a),
    }
    Ok(())
}

pub(super) fn dispatch(op: u32, a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    if op == 1021 { op_cte(a) } else { op_gsets(a) }
}
