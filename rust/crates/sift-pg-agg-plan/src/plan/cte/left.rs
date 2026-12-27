//! Direct Rust `PgAstHost` engine for `sift_vec::cte_plan_ops::left_engine`.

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
    QTW_IGNORE_JOINALIASES, QTW_IGNORE_RT_SUBQUERIES, cstr_u64, fd_get, fd_set, node_tags,
    p_bms_add, p_bms_empty, p_bms_free, p_bms_member, p_bms_members, p_lappend,
    p_list_append_unique_ptr, p_list_free, p_list_len, p_list_make5, p_list_member_ptr, p_list_nth,
    p_list_nth_int, p_list_nth_oid, p_list_vec, p_ptrs_to_list, pg_is_18_plus, pred,
};
use crate::plan::cte::tree::{
    WalkCtrl, child_cols_read, fold_values_expr, make_int_const, mutate_expr, planner_replaces,
    series_subst_mutator, unwrap_relabel, walk_expr, walk_query,
};
use crate::plan::host::client::read;

use crate::plan::cte::engines::{
    pg_cb_rs, run_series_nonempty_direct, run_target_series_nonempty_direct,
    run_target_series_nonempty_ex_rs, run_values_query_quiet_direct,
};

// =========================================================================
// Left engine host (replaces cte_left_ext_cb in agg_plan_pl_cte_read_left.c)
// =========================================================================

#[derive(Default, Debug)]
pub struct LeftLatCx {
    folded_cache: u64,
    lat_q: u64,
    owner: u64,
    body: u64,
    uncond_reach_rtis: u64,
    stack_list: u64,
    parents_top_first: u64,
    safe_queries: u64,
    name_str: String,
    where_raises: bool,
    is_jsonb_srf: RefCell<bool>,
}

#[derive(Debug)]
pub struct LeftHost<'a> {
    pub cx: Option<&'a LeftLatCx>,
}

impl PgAstHost for LeftHost<'_> {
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
        _io_u8: &mut [u8],
    ) -> Result<[u64; 4], SiftError> {
        let mut out = [0u64; 4];
        match op {
            100 => {
                if c != 0 {
                    out[0] = u64::from(run_target_series_nonempty_ex_rs(
                        a, in_u64, b as u8, in_i32,
                    )?);
                } else {
                    let oq = p_ptrs_to_list(in_u64)?;
                    let mut tr = 0u64;
                    for &x in in_i32 {
                        tr = p_bms_add(tr, x)?;
                    }
                    let mut host = PgCteHost;
                    let ok =
                        run_series_nonempty_ex(&mut host, PgPtr(a), PgPtr(oq), b as u8, PgPtr(tr))?;
                    p_bms_free(tr);
                    p_list_free(oq);
                    out[0] = u64::from(ok);
                }
            }
            103 => {
                let mut host = PgCteHost;
                let ok = run_series_nonempty_direct(&mut host, a, in_u64)?
                    || (run_target_series_nonempty_direct(a, in_u64)?
                        && run_values_query_quiet_direct(a, in_u64)?)
                    || (b == 0 && fd_get(a, FD_Q_HAS_SRFS) != 0);
                out[0] = u64::from(ok);
            }
            101 => {
                if let Some(cx) = self.cx {
                    out[0] = folded_query_cached_rs(cx.folded_cache, a)?;
                }
            }
            102 => {
                if let Some(cx) = self.cx
                    && a != 0
                {
                    let mut has_uncond = false;
                    let mut bad = false;
                    let mut host = PgCteHost;
                    walk_expr(read::func_args(a), true, &mut |n| {
                        if bad {
                            return Ok(WalkCtrl::Stop);
                        }
                        let (_, k, _) = node_tags(n);
                        if k == NK_VAR {
                            if read::var_levelsup(n) as i32 != c {
                                bad = true;
                                return Ok(WalkCtrl::Stop);
                            }
                            let vno = read::var_no(n) as u32;
                            if p_bms_member(cx.uncond_reach_rtis, vno as i32) {
                                let params = ColReachParams {
                                    parents_top_first: PgPtr(cx.parents_top_first),
                                    owner: PgPtr(cx.owner),
                                    body: PgPtr(cx.body),
                                    name: cx.name_str.clone(),
                                    safe_queries: PgPtr(cx.safe_queries),
                                    reader_varno: vno,
                                    fn_rte: PgPtr(b),
                                    depth: c,
                                    where_raises: cx.where_raises,
                                    require_body: true,
                                };
                                if run_col_reaches_rel(
                                    &mut host,
                                    PgPtr(cx.lat_q),
                                    PgPtr(cx.stack_list),
                                    vno,
                                    read::var_attno(n) as i16,
                                    &params,
                                    0,
                                )? {
                                    has_uncond = true;
                                }
                            }
                            return Ok(WalkCtrl::Skip);
                        }
                        if matches!(k, NK_QUERY | NK_PARAM | NK_SUBLINK | NK_SUBPLAN) {
                            bad = true;
                            return Ok(WalkCtrl::Stop);
                        }
                        Ok(WalkCtrl::Recurse)
                    })?;
                    *cx.is_jsonb_srf.borrow_mut() = is_jsonb_srf_oid_rs(read::func_id(a) as u32)?;
                    out[0] = u64::from(!bad && has_uncond);
                }
            }
            _ => {}
        }
        Ok(out)
    }
}

pub fn run_rte_subquery_rs(
    q: u64,
    stack: &[u64],
    rti: i32,
    inline_only: bool,
) -> Result<Option<(u64, Vec<u64>)>, SiftError> {
    let mut host = LeftHost { cx: None };
    run_rte_subquery(&mut host, q, stack, rti, inline_only)
}

pub fn run_right_grouped_barrier_rs(q: u64, stack: &[u64], node: u64) -> Result<bool, SiftError> {
    if node == 0 || node_tags(node).1 != NK_RTR {
        return Ok(false);
    }
    let Some((sub, sub_stack)) =
        run_rte_subquery_rs(q, stack, fd_get(node, FD_RTR_RTI) as i32, true)?
    else {
        return Ok(false);
    };
    let mut host = LeftHost { cx: None };
    let so = fd_get(sub, FD_Q_SETOPS);
    if so != 0 && !run_grouped_setop(&mut host, sub, &sub_stack, so, 0)? {
        return Ok(false);
    }
    run_grouped_barrier(&mut host, sub, &sub_stack, 0)
}

pub fn run_projection_source_rs(
    q: u64,
    stack: &[u64],
    rti: u32,
    cross: bool,
) -> Result<bool, SiftError> {
    let mut host = LeftHost { cx: None };
    run_projection_source(&mut host, q, stack, rti as i32, cross)
}

pub fn run_left_column_nonconstant_rs(q: u64, stack: &[u64], var: u64) -> Result<bool, SiftError> {
    let leaf_rtr = pred(138, read::var_no(var), 0, 0)?;
    let tracked = [read::var_attno(var) as i32];
    let mut host = LeftHost { cx: None };
    run_left_nonempty_walk(&mut host, q, stack, leaf_rtr, 2, &tracked)
}

pub fn run_quals_ec_safe_seen_rs(
    quals: u64,
    flags: u8,
    seen_in: u64,
) -> Result<(bool, u64), SiftError> {
    let mut host = LeftHost { cx: None };
    run_quals_ec_safe(&mut host, quals, flags, seen_in)
}

#[allow(clippy::too_many_arguments)]
pub fn run_lateral_fn_after_body_ok_rs(
    q: u64,
    rte: u64,
    uncond_reach_rtis: u64,
    stack_list: u64,
    parents_top_first: u64,
    owner: u64,
    body: u64,
    name_ptr: u64,
    safe_queries: u64,
    where_raises: bool,
) -> Result<(bool, bool), SiftError> {
    if q == 0 || rte == 0 {
        return Ok((false, false));
    }
    let cx = LeftLatCx {
        folded_cache: 0,
        lat_q: q,
        owner,
        body,
        uncond_reach_rtis,
        stack_list,
        parents_top_first,
        safe_queries,
        name_str: cstr_u64(name_ptr),
        where_raises,
        is_jsonb_srf: RefCell::new(false),
    };
    let mut host = LeftHost { cx: Some(&cx) };
    let ok = run_lat_fn_after_body(&mut host, q, rte, !p_bms_empty(uncond_reach_rtis))?;
    let is_j = *cx.is_jsonb_srf.borrow();
    Ok((ok, is_j))
}

#[allow(clippy::too_many_arguments)]
pub fn run_lateral_subq_after_body_ok_rs(
    q: u64,
    lat_rti: u32,
    uncond_reach_rtis: u64,
    folded_cache: u64,
    stack_list: u64,
    parents_top_first: u64,
    owner: u64,
    body: u64,
    name_str: &str,
    safe_queries: u64,
    where_raises: bool,
) -> Result<(bool, bool), SiftError> {
    if q == 0 {
        return Ok((false, false));
    }
    let mut host0 = LeftHost { cx: None };
    let jt = fd_get(q, FD_Q_JOINTREE);
    if !sift_vec::cte_plan::left_engine::run_from_contains_rti(&mut host0, jt, lat_rti)?
        || !run_lat_join_after_uncond(&mut host0, jt, lat_rti, true)?
    {
        return Ok((false, false));
    }
    let cx = LeftLatCx {
        folded_cache,
        lat_q: q,
        owner,
        body,
        uncond_reach_rtis,
        stack_list,
        parents_top_first,
        safe_queries,
        name_str: name_str.to_owned(),
        where_raises,
        is_jsonb_srf: RefCell::new(false),
    };
    let mut host = LeftHost { cx: Some(&cx) };
    let ok = run_lat_subq_after_body(
        &mut host,
        q,
        lat_rti as i32,
        !p_bms_empty(uncond_reach_rtis),
    )?;
    let is_j = *cx.is_jsonb_srf.borrow();
    Ok((ok, is_j))
}
