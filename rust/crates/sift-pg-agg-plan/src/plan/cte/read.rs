//! Direct Rust `PgAstHost` engine for `sift_vec::cte_plan_ops::read_engine`
//! and `run_cte_readers_raise_alike_rs`.

#![cfg(feature = "host-pg")]
#![allow(unused_imports)]

use core::cell::RefCell;

use sift_abi::pg::BOOLOID;
use sift_host::SiftError;
use sift_plan_ir::cte::barrier_driver::run_mat_barrier_props;
use sift_plan_ir::cte::barrier_driver::run_query_mat_barrier;
use sift_plan_ir::cte::body_driver::ColReachParams;
use sift_plan_ir::cte::body_driver::run_check_body;
use sift_plan_ir::cte::body_driver::run_col_reaches_rel;
use sift_plan_ir::cte::body_driver::run_from_covers_uncond;
use sift_plan_ir::cte::body_driver::run_grouped_bounds_ok;
use sift_plan_ir::cte::body_driver::run_lhs_rels;
use sift_plan_ir::cte::body_driver::run_reader_covers_cols;
use sift_plan_ir::cte::body_driver::run_reader_takes_cols;
use sift_plan_ir::cte::body_driver::run_ref_in_reading;
use sift_plan_ir::cte::body_driver::run_setop_props;
use sift_plan_ir::cte::body_driver::run_sub_quals_ok;
use sift_plan_ir::cte::fold_driver::run_fold_consts;
use sift_plan_ir::cte::fold_driver::run_query_own_raises;
use sift_plan_ir::cte::hoist_driver::run_find_ancestors;
use sift_plan_ir::cte::hoist_driver::run_parents_top_first;
use sift_plan_ir::cte::hoist_driver::run_resolve_uncond_reach_ctes;
use sift_plan_ir::cte::props_driver::SPINE_NONEMPTY;
use sift_plan_ir::cte::props_driver::run_rel_unnullable_in_from;
use sift_plan_ir::cte::props_driver::run_series_eval_fn;
use sift_plan_ir::cte::props_driver::run_series_nonempty_ex;
use sift_plan_ir::cte::props_driver::run_series_query_safe;
use sift_plan_ir::cte::read_eval_driver::run_cte_inlined;
use sift_plan_ir::cte::read_eval_driver::run_cte_union_all;
use sift_plan_ir::cte::read_eval_driver::run_drops_rows;
use sift_plan_ir::cte::read_eval_driver::run_from_has_full_join;
use sift_plan_ir::cte::read_eval_driver::run_full_join_leaves;
use sift_plan_ir::cte::read_eval_driver::run_full_join_merged_nonnull_ok;
use sift_plan_ir::cte::read_eval_driver::run_full_join_reads_both;
use sift_plan_ir::cte::read_eval_driver::run_note_exact_reader;
use sift_plan_ir::cte::read_eval_driver::run_postagg_mat_dep_ok;
use sift_plan_ir::cte::read_eval_driver::run_quiet_own_raises_ok;
use sift_plan_ir::cte::read_eval_driver::run_reader_conds;
use sift_plan_ir::cte::read_eval_driver::run_record_lat_fence;
use sift_plan_ir::cte::window_driver::run_window_subquery_props;
use sift_plan_ir::pg_ast::PgPtr;
use sift_vec::cte_plan::left_engine::run_grouped_barrier;
use sift_vec::cte_plan::left_engine::run_grouped_setop;
use sift_vec::cte_plan::left_engine::run_lat_fn_after_body;
use sift_vec::cte_plan::left_engine::run_lat_join_after_uncond;
use sift_vec::cte_plan::left_engine::run_lat_subq_after_body;
use sift_vec::cte_plan::left_engine::run_left_nonempty_walk;
use sift_vec::cte_plan::left_engine::run_left_spine_ok;
use sift_vec::cte_plan::left_engine::run_projection_source;
use sift_vec::cte_plan::left_engine::run_quals_ec_safe;
use sift_vec::cte_plan::left_engine::run_rte_subquery;
use sift_vec::cte_plan::pg::PgAstHost;
use sift_vec::cte_plan::read_engine::ReadEngine;
use sift_vec::cte_plan::series_engine::run_resolve_rte_values_rows;
use sift_vec::cte_plan::series_engine::run_series_column_ref;
use sift_vec::cte_plan::series_engine::run_series_multi_ok;
use sift_vec::cte_plan::series_engine::run_values_query_inspect;

use crate::plan::bridge::pg_ast::PgCteHost;
use crate::plan::cte::fold::{OwnRaisesCxRs, folded_query_cached_rs};
use crate::plan::cte::hoist::is_jsonb_srf_oid_rs;
use crate::plan::cte::leaf::{
    F_DATE_TIMESTAMP, F_GENERATE_SERIES_INT4_INT4, F_GENERATE_SERIES_INT4_INT4_INT4,
    F_GENERATE_SERIES_INT8_INT8, F_GENERATE_SERIES_INT8_INT8_INT8,
    F_GENERATE_SERIES_NUMERIC_NUMERIC, F_GENERATE_SERIES_NUMERIC_NUMERIC_NUMERIC,
    F_GENERATE_SERIES_TIMESTAMP_TIMESTAMP_INTERVAL,
    F_GENERATE_SERIES_TIMESTAMPTZ_TIMESTAMPTZ_INTERVAL, FD_CONST_ISNULL, FD_CONST_TYPE,
    FD_CONST_VAL, FD_CTE_NAME, FD_CTE_QUERY, FD_CTE_REC, FD_CTE_REFCOUNT, FD_CTEST_COLL,
    FD_CTEST_TYPID, FD_CTEST_TYPMOD, FD_FE_ARGS, FD_FE_COLLID, FD_FE_FUNCID, FD_FE_RETSET,
    FD_FE_RETTYPE, FD_FROM_LIST, FD_FROM_QUALS, FD_JOIN_ALIAS, FD_JOIN_LARG, FD_JOIN_QUALS,
    FD_JOIN_RARG, FD_JOIN_RTI, FD_JOIN_TYPE, FD_JOIN_USING, FD_NTEST_ARG, FD_NTEST_ISROW,
    FD_NTEST_TYPE, FD_OPER_ARGS, FD_OPER_NO, FD_OPER_RETSET, FD_Q_CMD_TYPE, FD_Q_CTES,
    FD_Q_DCLAUSE, FD_Q_GCLAUSE, FD_Q_GSETS, FD_Q_HAS_AGGS, FD_Q_HAS_MOD_CTE, FD_Q_HAS_RLS,
    FD_Q_HAS_SRFS, FD_Q_HAS_SUBLINKS, FD_Q_HAS_WIN, FD_Q_HAVING, FD_Q_JOINTREE, FD_Q_LIMIT_CNT,
    FD_Q_LIMIT_OFF, FD_Q_LIMIT_OPT, FD_Q_ROWMARKS, FD_Q_RTABLE, FD_Q_SCLAUSE, FD_Q_SETOPS,
    FD_Q_TLIST, FD_RTE_CTE_LVL, FD_RTE_CTENAME, FD_RTE_FUNCS, FD_RTE_GROUPEXPRS, FD_RTE_KIND,
    FD_RTE_LATERAL, FD_RTE_SEC_BARRIER, FD_RTE_SEC_QUALS, FD_RTE_SELF_REF, FD_RTE_SUBQUERY,
    FD_RTE_TABLEFUNC, FD_RTE_TABLESAMPLE, FD_RTE_VALUES, FD_RTF_EXPR, FD_RTR_RTI,
    FD_SET_COMBINE_ALL, FD_SET_COMBINE_LARG, FD_SET_COMBINE_OP, FD_SET_COMBINE_RARG,
    FD_SL_SUBSELECT, FD_SL_TESTEXPR, FD_SL_TYPE, FD_TE_EXPR, FD_TE_RESJUNK, FD_TE_RESNO,
    FD_TE_SGREF, FD_VAR_ATTNO, FD_VAR_LVLSUP, FD_VAR_NO, FD_VAR_NULLING, NK_CONST, NK_DISTINCT,
    NK_FROM, NK_FUNC, NK_JOIN, NK_LIST, NK_NULLTEST, NK_OP, NK_PARAM, NK_QUERY, NK_RELABEL, NK_RTE,
    NK_RTR, NK_SETOP, NK_SUBLINK, NK_SUBPLAN, NK_VAR, PG_CMD_SELECT, PG_JOIN_FULL, PG_JOIN_INNER,
    PG_JOIN_LEFT, PG_JOIN_RIGHT, PG_LIMIT_COUNT, PG_NTEST_IS_NOT_NULL, PG_NTEST_IS_NULL,
    PG_RTE_CTE, PG_RTE_FUNCTION, PG_RTE_GROUP, PG_RTE_RELATION, PG_RTE_SUBQUERY, PG_RTE_VALUES,
    PG_SET_COMBINE_UNION, PG_SL_EXISTS, PL_FIRST_NORMAL_OID, QTW_IGNORE_CTE_SUBQUERIES,
    QTW_IGNORE_JOINALIASES, QTW_IGNORE_RT_SUBQUERIES, cstr_eq_str, cstr_u64, fd_get, fd_set,
    node_tags, p_bms_add, p_bms_empty, p_bms_free, p_bms_member, p_bms_members, p_lappend,
    p_list_append_unique_ptr, p_list_free, p_list_len, p_list_make5, p_list_member_ptr, p_list_nth,
    p_list_nth_int, p_list_nth_oid, p_list_vec, p_ptrs_to_list, pg_is_18_plus, pred,
};
use crate::plan::cte::tree::{
    WalkCtrl, child_cols_read, fold_values_expr, make_int_const, mutate_expr, planner_replaces,
    series_subst_mutator, unwrap_relabel, walk_expr, walk_query,
};
use crate::plan::host::client::read;

use crate::plan::cte::engines::{pg_cb_rs, run_values_query_quiet_direct};
use crate::plan::cte::left::{LeftHost, run_lateral_subq_after_body_ok_rs};

// =========================================================================
// ReadEngine host & `run_cte_readers_raise_alike_rs` (replaces agg_plan_pl_cte_c.c)
// =========================================================================

struct ReadMutState {
    uncond_reach_ctes: u64,
    mat_edge_ctes: u64,
    mat_edge_deps: u64,
    need_uncond_groups: u64,
    mat_barriers: u64,
    fence_rtes: u64,
    deferred_fence_rtes: u64,
}

struct ReadHost {
    owner: u64,
    body: u64,
    name_ptr: u64,
    name_str: String,
    raising: u64,
    folded: u64,
    safe_queries: u64,
    parents_top_first: u64,
    folded_cache: u64,
    inline_dimension: bool,
    where_raises: bool,
    rest_raises: bool,
    st: RefCell<ReadMutState>,
}

fn independent_agg_branch_rs(
    q: u64,
    stack: &[u64],
    rte: u64,
    cte: u64,
    rti: u32,
    flags: u8,
    full_join_leaves: u64,
) -> Result<bool, SiftError> {
    let sub = if cte != 0 {
        fd_get(cte, FD_CTE_QUERY)
    } else {
        fd_get(rte, FD_RTE_SUBQUERY)
    };
    let jt = fd_get(q, FD_Q_JOINTREE);
    if (flags & 3) != 3
        || fd_get(rte, FD_RTE_LATERAL) != 0
        || sub == 0
        || fd_get(sub, FD_Q_LIMIT_CNT) != 0
        || fd_get(sub, FD_Q_LIMIT_OFF) != 0
        || fd_get(sub, FD_Q_HAS_SRFS) != 0
        || jt == 0
    {
        return Ok(false);
    }
    let fl = fd_get(jt, FD_FROM_LIST);
    if p_list_len(fl) != 1 {
        return Ok(false);
    }
    let j = p_list_nth(fl, 0);
    if node_tags(j).1 != NK_JOIN {
        return Ok(false);
    }
    let jtype = fd_get(j, FD_JOIN_TYPE);
    if jtype == PG_JOIN_FULL {
        if !p_bms_member(full_join_leaves, rti as i32) {
            return Ok(false);
        }
    } else {
        let la = fd_get(j, FD_JOIN_LARG);
        let ra = fd_get(j, FD_JOIN_RARG);
        if fd_get(jt, FD_FROM_QUALS) != 0 || node_tags(la).1 != NK_RTR || node_tags(ra).1 != NK_RTR
        {
            return Ok(false);
        }
        let ok_side = (jtype == PG_JOIN_LEFT && fd_get(la, FD_RTR_RTI) as u32 == rti)
            || (jtype == PG_JOIN_RIGHT && fd_get(ra, FD_RTR_RTI) as u32 == rti);
        if !ok_side {
            return Ok(false);
        }
    }
    if fd_get(sub, FD_Q_HAS_AGGS) != 0 || fd_get(sub, FD_Q_GCLAUSE) != 0 {
        return Ok(true);
    }
    let sjt = fd_get(sub, FD_Q_JOINTREE);
    if sjt == 0
        || fd_get(sjt, FD_FROM_QUALS) != 0
        || fd_get(sub, FD_Q_HAVING) != 0
        || p_list_len(fd_get(sjt, FD_FROM_LIST)) != 1
    {
        return Ok(false);
    }
    let sj = p_list_nth(fd_get(sjt, FD_FROM_LIST), 0);
    if node_tags(sj).1 != NK_JOIN
        || fd_get(sj, FD_JOIN_TYPE) != PG_JOIN_LEFT
        || fd_get(sj, FD_JOIN_QUALS) == 0
    {
        return Ok(false);
    }
    let skip = if cte != 0 {
        fd_get(rte, FD_RTE_CTE_LVL) as usize
    } else {
        0
    };
    let mut sub_stack = vec![sub];
    if skip < stack.len() {
        sub_stack.extend_from_slice(&stack[skip..]);
    }
    let mut host = LeftHost { cx: None };
    run_left_spine_ok(&mut host, sub, &sub_stack, sj)
}

fn post_srf_whole_reader_rs(f: u64, rconds: u64, rti: u32, body: u64) -> Result<bool, SiftError> {
    let mut srf_rtis = 0u64;
    for (idx, &brte) in crate::plan::cte::leaf::p_list_slice(read::query_rtable(body))
        .iter()
        .enumerate()
    {
        let bi = (idx + 1) as i32;
        if read::rte_kind(brte) == PG_RTE_FUNCTION
            && pred(5, body, fd_get(brte, FD_RTE_FUNCS), 0)? != 0
        {
            srf_rtis = p_bms_add(srf_rtis, bi)?;
        } else {
            let l5 = p_list_make5(
                fd_get(brte, FD_RTE_FUNCS),
                fd_get(brte, FD_RTE_VALUES),
                fd_get(brte, FD_RTE_SEC_QUALS),
                fd_get(brte, FD_RTE_TABLESAMPLE),
                fd_get(brte, FD_RTE_TABLEFUNC),
            )?;
            let r = pred(5, body, l5, 0)? != 0;
            p_list_free(l5);
            if r {
                p_bms_free(srf_rtis);
                return Ok(false);
            }
        }
    }
    if p_bms_empty(srf_rtis) {
        return Ok(false);
    }
    let btlist = read::query_target_list(body);
    for &cond in crate::plan::cte::leaf::p_list_slice(rconds) {
        if pred(6, f, cond, 0)? != 0 {
            p_bms_free(srf_rtis);
            return Ok(false);
        }
        let mut bvars = 0u64;
        for &v in crate::plan::cte::leaf::p_list_slice(pred(103, cond, 0, 0)?) {
            if read::var_no(v) as u32 == rti && read::var_levelsup(v) == 0 {
                let att = read::var_attno(v) as i32;
                if att > 0 {
                    let te = pred(105, btlist, att as u64, 0)?;
                    if te != 0 {
                        let vn = pred(104, read::tle_expr(te), 0, 0)?;
                        bvars = pred(98, bvars, vn, 0)?;
                        p_bms_free(vn);
                    }
                }
            }
        }
        let ok = pred(92, srf_rtis, bvars, 0)? != 0;
        p_bms_free(bvars);
        if !ok {
            p_bms_free(srf_rtis);
            return Ok(false);
        }
    }
    p_bms_free(srf_rtis);
    Ok(true)
}

impl PgAstHost for ReadHost {
    type Error = SiftError;

    fn pg(&self, op: u32, a: u64, b: u64, c: i32) -> Result<[u64; 4], SiftError> {
        pg_cb_rs(op, a, b, c)
    }

    fn ext(
        &self,
        op: u32,
        a: u64,
        b: u64,
        c: i32,
        in_u64: &[u64],
        in_i32: &[i32],
        io_u8: &mut [u8],
    ) -> Result<[u64; 4], SiftError> {
        let mut out = [0u64; 4];
        let mut h = PgCteHost;
        match op {
            100 => return LeftHost { cx: None }.ext(100, a, b, c, in_u64, in_i32, io_u8),
            200 => out[0] = folded_query_cached_rs(self.folded_cache, a)?,
            201 => out[0] = run_reader_conds(&mut h, PgPtr(a))?.0,
            202 => out[0] = u64::from(run_grouped_bounds_ok(&mut h, PgPtr(a))?),
            203 => out[0] = u64::from(run_cte_union_all(&mut h, PgPtr(a))?),
            204 => {
                let n = in_i32.first().copied().unwrap_or(0).max(0) as usize;
                let lim = (n + 1).min(io_u8.len());
                run_setop_props(&h, PgPtr(a), c as u8, &mut io_u8[..lim], &|s| {
                    fd_get(s.0, FD_SET_COMBINE_OP) == PG_SET_COMBINE_UNION
                });
            }
            205 => out[0] = run_full_join_leaves(&mut h, PgPtr(a), PgPtr(b))?.0,
            206 => {
                let stk = p_ptrs_to_list(in_u64)?;
                let nrt = in_i32.first().copied().unwrap_or(0).max(0) as u32;
                let want_pjf = in_i32.get(1).copied().unwrap_or(0) != 0;
                let res = run_window_subquery_props(
                    &mut h,
                    PgPtr(a),
                    PgPtr(b),
                    PgPtr(stk),
                    c != 0,
                    nrt,
                    PgPtr(self.folded_cache),
                    want_pjf,
                )?;
                p_list_free(stk);
                if res.matched
                    && let Some(slot) = io_u8.get_mut(res.rti as usize)
                {
                    *slot = res.rt_flag;
                }
                out[0] = u64::from(res.matched);
                out[1] = u64::from(res.post_join_filter);
            }
            207 => out[0] = u64::from(run_full_join_merged_nonnull_ok(&mut h, PgPtr(a), PgPtr(b))?),
            208 => {
                let stk = p_ptrs_to_list(in_u64)?;
                let n = in_i32.first().copied().unwrap_or(0).max(0) as usize;
                let lim = (n + 1).min(io_u8.len());
                let res = run_mat_barrier_props(
                    &mut h,
                    PgPtr(a),
                    PgPtr(b),
                    PgPtr(stk),
                    PgPtr(self.owner),
                    &self.name_str,
                    c != 0,
                    &io_u8[..lim],
                )?;
                p_list_free(stk);
                for (rti, fl) in res.rt_marks {
                    if let Some(slot) = io_u8.get_mut(rti as usize) {
                        *slot = fl;
                    }
                }
                let mut st = self.st.borrow_mut();
                for cte in res.barriers {
                    st.mat_barriers = p_list_append_unique_ptr(st.mat_barriers, cte.0)?;
                }
            }
            209 => {
                let is_cov = in_u64.first().copied().unwrap_or(0) != 0;
                let all = in_u64.get(1).copied().unwrap_or(0) != 0;
                let whole = in_u64.get(2).copied().unwrap_or(0) != 0;
                let cols = if is_cov {
                    run_reader_covers_cols(
                        &mut h,
                        PgPtr(a),
                        c as u32,
                        all,
                        PgPtr(b),
                        whole,
                        PgPtr(self.raising),
                        PgPtr(self.folded),
                    )?
                } else {
                    run_reader_takes_cols(
                        &mut h,
                        PgPtr(a),
                        c as u32,
                        all,
                        PgPtr(b),
                        PgPtr(self.raising),
                    )?
                };
                let mut bms = 0u64;
                for v in cols {
                    bms = p_bms_add(bms, v)?;
                }
                out[0] = bms;
            }
            210 => {
                let stk = p_ptrs_to_list(in_u64)?;
                let mut uo = PgPtr(b);
                let mut ua = in_i32.first().copied().unwrap_or(0);
                let mut mx = in_i32.get(1).copied().unwrap_or(0) != 0;
                run_note_exact_reader(&mut h, PgPtr(a), PgPtr(stk), c, &mut uo, &mut ua, &mut mx)?;
                p_list_free(stk);
                out = [uo.0, ua as i64 as u64, u64::from(mx), 0];
            }
            211 => {
                let all = in_u64.first().copied().unwrap_or(0) != 0;
                let guar = in_u64.get(1).copied().unwrap_or(0) != 0;
                let (bms, aout) = child_cols_read(a, c as u32, all, b, self.folded_cache, guar)?;
                out[0] = bms;
                out[1] = u64::from(aout);
            }
            212 => {
                let cte = in_u64.first().copied().unwrap_or(0);
                let fjl = in_u64.get(1).copied().unwrap_or(0);
                let stk = if in_u64.len() > 2 { &in_u64[2..] } else { &[] };
                let fl = in_i32.first().copied().unwrap_or(0) as u8;
                out[0] = u64::from(independent_agg_branch_rs(
                    a, stk, b, cte, c as u32, fl, fjl,
                )?);
            }
            213 => {
                let mut rr = 0u64;
                for &x in in_i32 {
                    rr = p_bms_add(rr, x)?;
                }
                let rc = p_ptrs_to_list(in_u64)?;
                let cname = cstr_u64(fd_get(b, FD_CTE_NAME));
                let ok = run_ref_in_reading(&mut h, PgPtr(a), &cname, PgPtr(rr), PgPtr(rc))?;
                p_bms_free(rr);
                p_list_free(rc);
                out[0] = u64::from(ok);
            }
            214 => out[0] = u64::from(run_from_covers_uncond(&h, PgPtr(a), PgPtr(b))),
            215 => {
                let stk = p_ptrs_to_list(in_u64)?;
                let (ok, ij) = run_lateral_subq_after_body_ok_rs(
                    a,
                    c as u32,
                    b,
                    self.folded_cache,
                    stk,
                    self.parents_top_first,
                    self.owner,
                    self.body,
                    &self.name_str,
                    self.safe_queries,
                    self.where_raises,
                )?;
                p_list_free(stk);
                out[0] = u64::from(ok);
                out[1] = u64::from(ij);
            }
            216 => {
                let mut st = self.st.borrow_mut();
                let mut fr = PgPtr(st.fence_rtes);
                let mut dr = PgPtr(st.deferred_fence_rtes);
                run_record_lat_fence(
                    &mut h,
                    PgPtr(a),
                    PgPtr(b),
                    PgPtr(self.body),
                    c != 0,
                    &mut fr,
                    &mut dr,
                )?;
                st.fence_rtes = fr.0;
                st.deferred_fence_rtes = dr.0;
            }
            217 => {
                let mut pairs = 0u64;
                fn sl_walk(n: u64, pairs: &mut u64) -> Result<(), SiftError> {
                    walk_expr(n, true, &mut |x| {
                        if node_tags(x).1 == NK_SUBLINK {
                            *pairs = p_lappend(*pairs, fd_get(x, FD_SL_SUBSELECT))?;
                            *pairs = p_lappend(
                                *pairs,
                                u64::from(fd_get(x, FD_SL_TYPE) != PG_SL_EXISTS),
                            )?;
                            sl_walk(fd_get(x, FD_SL_TESTEXPR), pairs)?;
                            return Ok(WalkCtrl::Skip);
                        }
                        Ok(WalkCtrl::Recurse)
                    })?;
                    Ok(())
                }
                walk_query(
                    a,
                    QTW_IGNORE_RT_SUBQUERIES | QTW_IGNORE_JOINALIASES | QTW_IGNORE_CTE_SUBQUERIES,
                    true,
                    &mut |x| {
                        sl_walk(x, &mut pairs)?;
                        Ok(WalkCtrl::Skip)
                    },
                )?;
                out[0] = pairs;
            }
            218 => {
                let stk = p_ptrs_to_list(in_u64)?;
                let cte = run_query_mat_barrier(
                    &mut h,
                    PgPtr(a),
                    PgPtr(b),
                    PgPtr(stk),
                    PgPtr(self.owner),
                    &self.name_str,
                )?;
                p_list_free(stk);
                out[0] = cte.0;
            }
            219 => {
                let stk = p_ptrs_to_list(in_u64)?;
                let ocx = OwnRaisesCxRs {
                    owner: self.owner,
                    body: self.body,
                    name_ptr: self.name_ptr,
                    stack_list: stk,
                };
                let rest_only = self.raising == 0 && self.rest_raises && !self.where_raises;
                let res = run_query_own_raises(
                    &mut h,
                    PgPtr(a),
                    PgPtr(b),
                    c as u32,
                    in_i32.first().copied().unwrap_or(0) != 0,
                    in_i32.get(1).copied().unwrap_or(0) != 0,
                    rest_only,
                    self.where_raises,
                    PgPtr(self.folded_cache),
                    PgPtr(core::ptr::from_ref(&ocx) as usize as u64),
                )?;
                p_list_free(stk);
                out[0] = u64::from(res.raises);
                out[1] = u64::from(res.pre_scan_raises);
            }
            220 => {
                let ok = if run_values_query_quiet_direct(a, in_u64)? {
                    true
                } else if c != 0 {
                    let oq = p_ptrs_to_list(in_u64)?;
                    let s = run_series_query_safe(&mut h, PgPtr(a), PgPtr(oq))?;
                    p_list_free(oq);
                    s
                } else {
                    false
                };
                out[0] = u64::from(ok);
            }
            221 => {
                let ur = in_u64.first().copied().unwrap_or(0);
                let ar = in_u64.get(1).copied().unwrap_or(0);
                let stk = p_ptrs_to_list(if in_u64.len() > 2 { &in_u64[2..] } else { &[] })?;
                let mut st = self.st.borrow_mut();
                let mut fr = PgPtr(st.fence_rtes);
                let mut dr = PgPtr(st.deferred_fence_rtes);
                let mut wff = false;
                let ok = run_quiet_own_raises_ok(
                    &mut h,
                    PgPtr(a),
                    PgPtr(b),
                    (c & 1) != 0,
                    self.where_raises,
                    (c & 2) != 0,
                    PgPtr(ur),
                    PgPtr(ar),
                    self.inline_dimension,
                    PgPtr(stk),
                    PgPtr(self.parents_top_first),
                    PgPtr(self.owner),
                    PgPtr(self.body),
                    PgPtr(self.name_ptr),
                    PgPtr(self.safe_queries),
                    &mut fr,
                    &mut dr,
                    &mut wff,
                )?;
                st.fence_rtes = fr.0;
                st.deferred_fence_rtes = dr.0;
                p_list_free(stk);
                out[0] = u64::from(ok);
                out[1] = u64::from(wff);
            }
            222 => {
                let stk = p_ptrs_to_list(in_u64)?;
                let ok = run_postagg_mat_dep_ok(
                    &mut h,
                    PgPtr(a),
                    PgPtr(stk),
                    PgPtr(self.owner),
                    PgPtr(self.body),
                    PgPtr(self.name_ptr),
                    self.where_raises,
                )?;
                p_list_free(stk);
                out[0] = u64::from(ok);
            }
            223 => out[0] = u64::from(run_full_join_reads_both(&mut h, PgPtr(a), PgPtr(b))?),
            224 => out[0] = u64::from(run_from_has_full_join(&mut h, PgPtr(a))?),
            225 => {
                out[0] = if let Some(rti) = run_lhs_rels(&h, PgPtr(a)) {
                    p_bms_add(0, rti as i32)?
                } else {
                    0
                };
            }
            226 => {
                let lhs = in_u64.first().copied().unwrap_or(0);
                let fn_rte = in_u64.get(1).copied().unwrap_or(0);
                let stk = p_ptrs_to_list(if in_u64.len() > 2 { &in_u64[2..] } else { &[] })?;
                let rt = read::query_rtable(a);
                let rlen = p_list_len(rt);
                let found = walk_expr(b, true, &mut |n| {
                    let (_, k, _) = node_tags(n);
                    if k == NK_QUERY {
                        return Ok(WalkCtrl::Skip);
                    }
                    if k == NK_VAR {
                        let vno = read::var_no(n) as u32;
                        let att = read::var_attno(n) as i16;
                        if read::var_levelsup(n) as i32 == c
                            && p_bms_member(lhs, vno as i32)
                            && vno >= 1
                            && (vno as usize) <= rlen
                        {
                            let lrte = p_list_nth(rt, (vno - 1) as usize);
                            if read::rte_kind(lrte) == PG_RTE_RELATION {
                                return Ok(WalkCtrl::Stop);
                            }
                            if att > 0 {
                                let params = ColReachParams {
                                    parents_top_first: PgPtr(self.parents_top_first),
                                    owner: PgPtr(self.owner),
                                    body: PgPtr(self.body),
                                    name: self.name_str.clone(),
                                    safe_queries: PgPtr(self.safe_queries),
                                    reader_varno: vno,
                                    fn_rte: PgPtr(fn_rte),
                                    depth: c,
                                    where_raises: self.where_raises,
                                    require_body: false,
                                };
                                if run_col_reaches_rel(
                                    &mut h,
                                    PgPtr(a),
                                    PgPtr(stk),
                                    vno,
                                    att,
                                    &params,
                                    0,
                                )? {
                                    return Ok(WalkCtrl::Stop);
                                }
                            }
                        }
                        return Ok(WalkCtrl::Skip);
                    }
                    Ok(WalkCtrl::Recurse)
                })?;
                p_list_free(stk);
                out[0] = u64::from(found);
            }
            227 => out[0] = u64::from(run_sub_quals_ok(&mut h, PgPtr(a))?),
            228 => {
                let body = in_u64.first().copied().unwrap_or(0);
                out[0] = u64::from(post_srf_whole_reader_rs(a, b, c as u32, body)?);
            }
            229 => {
                let mut st = self.st.borrow_mut();
                let mut mb = PgPtr(st.mat_barriers);
                let ok = run_resolve_uncond_reach_ctes(
                    &mut h,
                    PgPtr(st.uncond_reach_ctes),
                    PgPtr(st.mat_edge_ctes),
                    PgPtr(st.mat_edge_deps),
                    PgPtr(st.need_uncond_groups),
                    &mut mb,
                )?;
                st.mat_barriers = mb.0;
                out[0] = u64::from(ok);
            }
            230 => out[0] = u64::from(p_list_member_ptr(self.safe_queries, a)),
            231 => {
                let mut st = self.st.borrow_mut();
                match c {
                    1 => st.uncond_reach_ctes = p_list_append_unique_ptr(st.uncond_reach_ctes, a)?,
                    2 => {
                        st.mat_edge_ctes = p_lappend(st.mat_edge_ctes, a)?;
                        st.mat_edge_deps = p_lappend(st.mat_edge_deps, p_ptrs_to_list(in_u64)?)?;
                    }
                    3 => st.mat_barriers = p_list_append_unique_ptr(st.mat_barriers, a)?,
                    4 => {
                        st.need_uncond_groups =
                            p_lappend(st.need_uncond_groups, p_ptrs_to_list(in_u64)?)?;
                    }
                    _ => {}
                }
            }
            232 => out[0] = u64::from(cstr_eq_str(fd_get(a, FD_RTE_CTENAME), &self.name_str)),
            233 => out[0] = u64::from(cstr_eq_str(fd_get(a, FD_CTE_NAME), &self.name_str)),
            _ => {}
        }
        Ok(out)
    }
}

#[derive(Debug)]
pub struct ReadersRaiseOut {
    pub ok: bool,
    pub copies: i32,
    pub serial_append: bool,
    pub full_join_order: bool,
    pub keep_mat: bool,
    pub mat_barriers: u64,
    pub fence_rtes: u64,
    pub deferred_fence_rtes: u64,
}

fn free_list_of_lists(lists: u64) {
    for &l in crate::plan::cte::leaf::p_list_slice(lists) {
        p_list_free(l);
    }
    p_list_free(lists);
}

#[allow(clippy::too_many_arguments)]
fn run_try_one(
    top: u64,
    cte: u64,
    owner: u64,
    body: u64,
    raising: u64,
    folded: u64,
    rest: bool,
    where_r: bool,
    folded_cache: u64,
    safe_queries: u64,
    parents_tf: u64,
    indim: bool,
    max_copies: i32,
    sflags: u32,
    has_fj_out: bool,
    want_mb: bool,
    want_fr: bool,
    want_dr: bool,
) -> Result<ReadersRaiseOut, SiftError> {
    let rc: Vec<i32> = p_bms_members(raising)
        .into_iter()
        .map(|x| x as i32)
        .collect();
    let max_steps = pred(70, 0, 0, 0)?;
    let name_ptr = fd_get(cte, FD_CTE_NAME);
    let mut host = ReadHost {
        owner,
        body,
        name_ptr,
        name_str: cstr_u64(name_ptr),
        raising,
        folded,
        safe_queries,
        parents_top_first: parents_tf,
        folded_cache,
        inline_dimension: indim,
        where_raises: where_r,
        rest_raises: rest,
        st: RefCell::new(ReadMutState {
            uncond_reach_ctes: 0,
            mat_edge_ctes: 0,
            mat_edge_deps: 0,
            need_uncond_groups: 0,
            mat_barriers: 0,
            fence_rtes: 0,
            deferred_fence_rtes: 0,
        }),
    };
    let mut eng = ReadEngine::new(
        max_steps,
        max_copies,
        fd_get(cte, FD_CTE_REFCOUNT) as i32,
        &rc,
        sflags,
        owner,
        body,
    );
    let (ok, copies, serial_append, fj_order, keep_mat, fold_inputs) =
        eng.run_try_readers(&mut host, top, has_fj_out)?;
    let mut st = host.st.into_inner();
    let mat_barriers = if keep_mat && want_mb {
        for fi in fold_inputs {
            st.mat_barriers = p_list_append_unique_ptr(st.mat_barriers, fi)?;
        }
        st.mat_barriers
    } else {
        p_list_free(st.mat_barriers);
        0
    };
    let fence_rtes = if ok && want_fr {
        st.fence_rtes
    } else {
        p_list_free(st.fence_rtes);
        0
    };
    let deferred_fence_rtes = if ok && want_dr {
        st.deferred_fence_rtes
    } else {
        p_list_free(st.deferred_fence_rtes);
        0
    };
    p_list_free(st.uncond_reach_ctes);
    p_list_free(st.mat_edge_ctes);
    free_list_of_lists(st.mat_edge_deps);
    free_list_of_lists(st.need_uncond_groups);
    Ok(ReadersRaiseOut {
        ok,
        copies,
        serial_append,
        full_join_order: fj_order,
        keep_mat,
        mat_barriers,
        fence_rtes,
        deferred_fence_rtes,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn run_cte_readers_raise_alike_rs(
    top: u64,
    owner: u64,
    cte: u64,
    folded_cache: u64,
    proof: u32,
    max_copies: i32,
    safe_queries: u64,
    force_where_raises: bool,
    has_fj_out: bool,
    want_mb: bool,
    want_fr: bool,
    want_dr: bool,
) -> Result<ReadersRaiseOut, SiftError> {
    let body = fd_get(cte, FD_CTE_QUERY);
    let mut h = PgCteHost;
    let ancestors = run_find_ancestors(&mut h, PgPtr(top), PgPtr(owner))?.0;
    let parents_tf = run_parents_top_first(&mut h, PgPtr(ancestors))?.0;
    let cb = run_check_body(
        &mut h,
        PgPtr(top),
        PgPtr(owner),
        PgPtr(cte),
        PgPtr(ancestors),
        PgPtr(parents_tf),
        PgPtr(safe_queries),
        force_where_raises,
    )?;
    p_list_free(ancestors);
    let mut res = ReadersRaiseOut {
        ok: false,
        copies: 0,
        serial_append: false,
        full_join_order: false,
        keep_mat: false,
        mat_barriers: 0,
        fence_rtes: 0,
        deferred_fence_rtes: 0,
    };
    if cb.ok {
        let mut raising = 0u64;
        for c in cb.raising {
            raising = p_bms_add(raising, c)?;
        }
        let mut folded = 0u64;
        for c in cb.folded {
            folded = p_bms_add(folded, c)?;
        }
        let qb = raising == 0 && !cb.where_raises && !cb.rest;
        let indim = proof == 3;
        let sf = (u32::from(indim) << 1)
            | (u32::from(has_fj_out && !cb.where_raises) << 2)
            | (u32::from(cb.where_raises) << 3)
            | (u32::from(cb.exact_where) << 4)
            | (u32::from(cb.only_hoist_where) << 5)
            | (u32::from(qb) << 6)
            | (u32::from(cb.rest) << 7);
        if qb || (!indim && !run_drops_rows(&mut h, PgPtr(owner), PgPtr(body))?) {
            res = run_try_one(
                top,
                cte,
                owner,
                body,
                raising,
                folded,
                cb.rest,
                cb.where_raises,
                folded_cache,
                safe_queries,
                parents_tf,
                indim,
                max_copies,
                sf,
                has_fj_out,
                want_mb,
                want_fr,
                want_dr,
            )?;
        }
        if !res.ok && (proof == 1 || proof == 2) {
            res = run_try_one(
                top,
                cte,
                owner,
                body,
                raising,
                folded,
                cb.rest,
                cb.where_raises,
                folded_cache,
                safe_queries,
                parents_tf,
                indim,
                max_copies,
                sf | 1,
                has_fj_out,
                want_mb,
                want_fr,
                want_dr,
            )?;
        }
        p_bms_free(raising);
        p_bms_free(folded);
    }
    p_list_free(parents_tf);
    Ok(res)
}
