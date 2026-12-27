//! Direct Rust `PgAstHost` engines for `sift_vec::cte_plan_ops::{left_engine,
//! read_engine, series_engine}` plus `sift_cte_pg_cb_rs` and `run_cte_readers_raise_alike_rs`.

#![cfg(feature = "host-pg")]
#![allow(unused_imports)]

mod rewrite_ast;
use crate::plan::host::cte;
use crate::plan::host::pg;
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

pub fn resolve_values_rtes_rs(q: u64, outer: u64) -> Result<u64, SiftError> {
    pred(162, q, outer, 0)
}

#[inline]
fn pack_qflags_rs(q: u64) -> u64 {
    if q == 0 {
        return 0;
    }
    let jt = read::query_jointree(q);
    let fl = if jt != 0 { read::from_list(jt) } else { 0 };
    let f0 = if p_list_len(fl) == 1 {
        p_list_nth(fl, 0)
    } else {
        0
    };
    let rt = read::query_rtable(q);
    let rlen = p_list_len(rt);
    let rti0 = if f0 != 0 && node_tags(f0).1 == NK_RTR {
        read::range_index(f0) as usize
    } else {
        0
    };
    let f0_fn =
        rti0 >= 1 && rti0 <= rlen && read::rte_kind(p_list_nth(rt, rti0 - 1)) == PG_RTE_FUNCTION;
    let jq = if jt != 0 { read::from_quals(jt) } else { 0 };
    let bit = |cond: bool, sh: u32| if cond { 1u64 << sh } else { 0 };
    bit(read::query_command_type(q) == PG_CMD_SELECT, 0)
        | bit(read::query_set_operations(q) != 0, 1)
        | bit(read::query_limit_count(q) != 0, 2)
        | bit(read::query_limit_offset(q) != 0, 3)
        | bit(read::query_having_qual(q) != 0, 4)
        | bit(jt != 0, 5)
        | bit(jq != 0, 6)
        | bit(read::query_has_aggs(q) != 0, 7)
        | bit(read::query_group_clause(q) != 0, 8)
        | bit(read::query_grouping_sets(q) != 0, 9)
        | bit(read::query_has_window_funcs(q) != 0, 10)
        | bit(read::query_distinct_clause(q) != 0, 11)
        | bit(read::query_has_sub_links(q) != 0, 12)
        | bit(read::query_row_marks(q) != 0, 13)
        | bit(read::query_has_target_srfs(q) != 0, 14)
        | bit(read::query_cte_list(q) != 0, 15)
        | bit(read::query_sort_clause(q) != 0, 16)
        | bit(read::query_has_modifying_cte(q) != 0, 17)
        | bit(read::query_has_row_security(q) != 0, 18)
        | bit(jt != 0 && fl == 0, 19)
        | bit(f0 != 0, 20)
        | bit(rti0 != 0, 21)
        | bit(f0 != 0 && node_tags(f0).1 == NK_JOIN, 22)
        | bit(f0_fn, 23)
        | bit(rlen == 0, 24)
        | bit(rlen == 1, 25)
        | bit(rlen == 3, 26)
        | bit(jq != 0 && node_tags(jq).1 == NK_CONST, 27)
        | bit(read::query_limit_option(q) == PG_LIMIT_COUNT, 28)
        | bit(rlen == 1 && rti0 == 1 && f0_fn, 29)
}

pub(super) fn rewrite_tag(a: u64, b: u64) -> Result<[u64; 4], SiftError> {
    let mut out = [0; 4];
    let n = if b == 1 { unwrap_relabel(a) } else { a };
    if n != 0 {
        if pred(114, n, 0, 0)? != 0 {
            out[0] = 14;
            out[1] = pred(115, n, 0, 0)?;
        } else {
            let (_, k, _) = node_tags(n);
            out[0] = match k {
                NK_QUERY => 1,
                NK_RTE => 2,
                NK_VAR => 3,
                NK_CONST => 4,
                NK_RELABEL => 5,
                NK_FROM => 6,
                NK_JOIN => 7,
                NK_RTR => 8,
                NK_SETOP => 9,
                NK_OP => 10,
                NK_NULLTEST => 11,
                NK_FUNC => 12,
                NK_DISTINCT => 13,
                NK_SUBLINK => 15,
                NK_LIST => 16,
                _ => 17,
            };
            out[1] = n;
        }
    }
    Ok(out)
}
pub(super) fn rewrite_rte(a: u64) -> Result<[u64; 4], SiftError> {
    let rk = read::rte_kind(a);
    let k = match rk {
        PG_RTE_VALUES => 1,
        PG_RTE_SUBQUERY => 2,
        PG_RTE_CTE => 3,
        PG_RTE_FUNCTION => 4,
        PG_RTE_RELATION => 5,
        PG_RTE_GROUP if pg_is_18_plus() => 6,
        _ => 0,
    };
    let flags = k
        | (u64::from(fd_get(a, FD_RTE_LATERAL) != 0) << 4)
        | (u64::from(fd_get(a, FD_RTE_SEC_QUALS) != 0) << 5)
        | (u64::from(fd_get(a, FD_RTE_SELF_REF) != 0) << 6)
        | (u64::from(fd_get(a, FD_RTE_VALUES) != 0) << 7)
        | (u64::from(fd_get(a, FD_RTE_SEC_BARRIER) != 0) << 8);
    let aux = match k {
        2 => fd_get(a, FD_RTE_SUBQUERY),
        1 => fd_get(a, FD_RTE_VALUES),
        4 => fd_get(a, FD_RTE_FUNCS),
        6 => fd_get(a, FD_RTE_GROUPEXPRS),
        _ => fd_get(a, FD_RTE_CTENAME),
    };
    Ok([flags, aux, fd_get(a, FD_RTE_CTE_LVL), a])
}
pub(super) fn rewrite_join(a: u64) -> Result<[u64; 4], SiftError> {
    let jt = match fd_get(a, FD_JOIN_TYPE) {
        PG_JOIN_INNER => 0,
        PG_JOIN_LEFT => 1,
        PG_JOIN_FULL => 2,
        PG_JOIN_RIGHT => 3,
        _ => 4,
    };
    Ok([
        jt,
        fd_get(a, FD_JOIN_LARG),
        fd_get(a, FD_JOIN_RARG),
        fd_get(a, FD_JOIN_QUALS),
    ])
}
pub(super) fn rewrite_const(a: u64) -> Result<[u64; 4], SiftError> {
    let isnull = read::const_isnull(a);
    let ty = read::const_type(a);
    let val = read::const_value(a);
    let is_true = if isnull == 0 && ty as u32 == BOOLOID {
        crate::plan::host::client::read::const_value(a)
    } else {
        0
    };
    Ok([isnull, ty, val, is_true])
}
pub(super) fn rewrite_operator(a: u64) -> Result<[u64; 4], SiftError> {
    let args = read::op_args(a);
    let opno = read::op_no(a) as u32;
    let hj = if p_list_len(args) == 2 {
        let t0 = pred(71, p_list_nth(args, 0), 0, 0)?;
        u64::from((cte::operator_flags(u64::from(opno), t0)? & 2) != 0)
    } else {
        0
    };
    Ok([
        args,
        u64::from(opno),
        u64::from(opno < PL_FIRST_NORMAL_OID),
        hj,
    ])
}
pub(super) fn rewrite_function(a: u64) -> Result<[u64; 4], SiftError> {
    let fid = read::func_id(a) as u32;
    Ok([
        read::func_args(a),
        u64::from(fid),
        fd_get(a, FD_FE_RETSET),
        u64::from(is_jsonb_srf_oid_rs(fid)?),
    ])
}

/// Core PG AST callback logic (`sift_cte_pg_cb`) implemented in Rust via `pl_cte_leaf`.
pub fn pg_cb_rs(op: u32, a: u64, b: u64, c: i32) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    match op {
        1 => out = rewrite_tag(a, b)?,
        2 => match c {
            -1 => out[0] = p_list_len(a) as u64,
            -2 => out[0] = p_lappend(a, b)?,
            -3 => p_list_free(a),
            -4 => out[0] = p_lappend(0, a)?,
            -5 => out[0] = p_list_append_unique_ptr(a, b)?,
            -6 => out[0] = u64::from(p_list_member_ptr(a, b)),
            i if i >= 0 => {
                out[0] = match b {
                    1 => p_list_nth_int(a, i as usize) as i64 as u64,
                    2 => u64::from(p_list_nth_oid(a, i as usize)),
                    _ => p_list_nth(a, i as usize),
                };
            }
            _ => {}
        },
        3 => match c {
            0 => out[0] = pred(89, a, b, 0)?,
            1 => out[0] = u64::from(p_bms_member(a, b as i32)),
            2 => out[0] = p_bms_add(a, b as i32)?,
            3 => out[0] = pred(91, a, b, 0)?,
            4 => out[0] = pred(92, a, b, 0)?,
            5 => p_bms_free(a),
            6 => out[0] = pred(93, a, 0, 0)?,
            _ => {}
        },
        4 => {
            if c == 0 {
                out = [
                    pack_qflags_rs(a),
                    read::query_rtable(a),
                    fd_get(a, FD_Q_JOINTREE),
                    read::query_target_list(a),
                ];
            } else {
                out = [
                    fd_get(a, FD_Q_SETOPS),
                    fd_get(a, FD_Q_CTES),
                    fd_get(a, FD_Q_HAVING),
                    fd_get(a, FD_Q_SCLAUSE),
                ];
            }
        }
        5 => out = rewrite_rte(a)?,
        6 => {
            let cq = fd_get(a, FD_CTE_QUERY);
            let cname = fd_get(a, FD_CTE_NAME);
            let name_eq =
                b != 0 && crate::plan::cte::leaf::cstr_eq_u64(cname, fd_get(b, FD_RTE_CTENAME));
            let flags = u64::from(fd_get(a, FD_CTE_REC) == 0)
                | (u64::from(node_tags(cq).1 == NK_QUERY) << 1)
                | (u64::from(name_eq) << 3);
            out = [flags, cq, fd_get(a, FD_CTE_REFCOUNT), cname];
        }
        7 => match c {
            0 => out[0] = fd_get(a, FD_RTR_RTI),
            1 => {
                out[0] = fd_get(a, FD_FROM_LIST);
                out[1] = fd_get(a, FD_FROM_QUALS);
            }
            2 if b == 1 => {
                out[0] = fd_get(a, FD_JOIN_RTI);
                out[1] = u64::from(fd_get(a, FD_JOIN_ALIAS) == 0 && fd_get(a, FD_JOIN_USING) == 0);
            }
            2 => out = rewrite_join(a)?,
            3 => {
                out[0] = u64::from(
                    fd_get(a, FD_SET_COMBINE_OP) == PG_SET_COMBINE_UNION
                        && fd_get(a, FD_SET_COMBINE_ALL) != 0,
                );
                out[1] = fd_get(a, FD_SET_COMBINE_LARG);
                out[2] = fd_get(a, FD_SET_COMBINE_RARG);
            }
            4 => {
                out = [
                    read::tle_expr(a),
                    read::tle_resno(a),
                    read::tle_resjunk(a),
                    fd_get(a, FD_TE_SGREF),
                ];
            }
            5 => {
                out = [
                    read::var_no(a),
                    read::var_attno(a),
                    read::var_levelsup(a),
                    read::var_nulling(a),
                ];
            }
            6 => out = rewrite_const(a)?,
            7 => out = rewrite_operator(a)?,
            8 => {
                let nt = fd_get(a, FD_NTEST_TYPE);
                out[0] = fd_get(a, FD_NTEST_ARG);
                out[1] = u64::from(nt == PG_NTEST_IS_NOT_NULL)
                    | (u64::from(nt == PG_NTEST_IS_NULL) << 1)
                    | (u64::from(fd_get(a, FD_NTEST_ISROW) != 0) << 2);
            }
            9 if b == 1 => out[0] = fd_get(a, FD_RTF_EXPR),
            9 => out = rewrite_function(a)?,
            _ => {}
        },
        8 => match c {
            0 => out[0] = pred(101, a, b, 0)?,
            1 | 18 => {
                let mut host = PgCteHost;
                let (ok, res) =
                    run_fold_consts(&mut host, PgPtr(a), 2, if c == 18 { b as i32 } else { 0 })?;
                out[0] = u64::from(ok);
                out[1] = res.0;
            }
            2 => out[0] = pred(102, a, 0, 0)?,
            3 => out[0] = pred(103, a, 0, 0)?,
            4 => out[0] = pred(104, a, 0, 0)?,
            5 => out[0] = pred(46, a, 1, 0)?,
            6 => out[0] = pred(105, a, b, 0)?,
            7 => out[0] = pred(106, a, 0, 0)?,
            8 => out[0] = u64::from(planner_replaces(a)?),
            9 => out[0] = pred(107, a, 0, 0)?,
            10 => out[0] = pred(108, a, 0, 0)?,
            11 => out[0] = pred(109, a, 0, 0)?,
            12 => out[0] = pred(110, a, 0, 0)?,
            13 => {
                let host = PgCteHost;
                out[0] = u64::from(run_rel_unnullable_in_from(&host, PgPtr(a), b as u32));
            }
            14 => out[0] = pred(6, b, a, 0)?,
            15 => out[0] = pred(5, b, a, 0)?,
            16 => out[0] = pred(7, a, 0, 0)?,
            17 => out[0] = pred(15, a, 0, 0)?,
            19 => out[0] = pred(111, a, 0, 0)?,
            20 => out[0] = pred(112, a, 0, 0)?,
            21 => out[0] = pred(113, a, b, 0)?,
            22 => out[0] = u64::from(run_cte_inlined(&mut PgCteHost, PgPtr(a))?),
            _ => {}
        },
        _ => {}
    }
    Ok(out)
}

// =========================================================================
// Series engine host (replaces cte_series_ext_cb in agg_plan_pl_cte_read_series.c)
// =========================================================================

struct SeriesHost;

impl PgAstHost for SeriesHost {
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
            300 => {
                let (mut count, mut series, mut bad) = (0u64, 0u64, false);
                walk_expr(a, true, &mut |n| {
                    if bad {
                        return Ok(WalkCtrl::Stop);
                    }
                    let (_, k, _) = node_tags(n);
                    if k == NK_QUERY || (k == NK_OP && fd_get(n, FD_OPER_RETSET) != 0) {
                        bad = true;
                        return Ok(WalkCtrl::Stop);
                    }
                    if k == NK_FUNC && fd_get(n, FD_FE_RETSET) != 0 {
                        let na = p_list_len(read::func_args(n));
                        let id = read::func_id(n) as u32;
                        let ok = (na == 2
                            && matches!(
                                id,
                                F_GENERATE_SERIES_INT4_INT4
                                    | F_GENERATE_SERIES_INT8_INT8
                                    | F_GENERATE_SERIES_NUMERIC_NUMERIC
                            ))
                            || (na == 3
                                && matches!(
                                    id,
                                    F_GENERATE_SERIES_INT4_INT4_INT4
                                        | F_GENERATE_SERIES_INT8_INT8_INT8
                                        | F_GENERATE_SERIES_NUMERIC_NUMERIC_NUMERIC
                                        | F_GENERATE_SERIES_TIMESTAMP_TIMESTAMP_INTERVAL
                                        | F_GENERATE_SERIES_TIMESTAMPTZ_TIMESTAMPTZ_INTERVAL
                                ));
                        count += 1;
                        if count > 1 || !ok {
                            bad = true;
                            return Ok(WalkCtrl::Stop);
                        }
                        series = n;
                    }
                    Ok(WalkCtrl::Recurse)
                })?;
                out = [count, series, u64::from(bad), 0];
            }
            301 => {
                let mut ok = true;
                let rlen = p_list_len(b) as i32;
                let res = mutate_expr(a, &mut |n| {
                    if !ok {
                        return Ok(Some(0));
                    }
                    if node_tags(n).1 == NK_VAR {
                        let att = read::var_attno(n) as i32;
                        if read::var_levelsup(n) != 0
                            || read::var_no(n) as i32 != c
                            || att < 1
                            || att > rlen
                        {
                            ok = false;
                            return Ok(Some(0));
                        }
                        return Ok(Some(pred(63, p_list_nth(b, (att - 1) as usize), 0, 0)?));
                    }
                    Ok(None)
                })?;
                out[0] = u64::from(ok);
                out[1] = res;
            }
            302 => {
                let repl = in_u64.first().copied().unwrap_or(0);
                out[0] = mutate_expr(a, &mut |n| {
                    if n == b {
                        Ok(Some(pred(63, repl, 0, 0)?))
                    } else {
                        Ok(None)
                    }
                })?;
            }
            303 => {
                if let Some(f) = fold_values_expr(a)? {
                    out[0] = 1;
                    out[1] = f;
                }
            }
            304 => {
                let ct = pred(125, 0, 0, 0)?;
                fd_set(ct, FD_CTEST_TYPID, fd_get(a, FD_FE_RETTYPE))?;
                fd_set(ct, FD_CTEST_TYPMOD, (-1i32) as i64 as u64)?;
                fd_set(ct, FD_CTEST_COLL, fd_get(a, FD_FE_COLLID))?;
                out[0] = ct;
            }
            305 => {
                let id = a as u32;
                out[0] = match id {
                    F_GENERATE_SERIES_INT4_INT4 | F_GENERATE_SERIES_INT4_INT4_INT4 => 1,
                    F_GENERATE_SERIES_INT8_INT8 | F_GENERATE_SERIES_INT8_INT8_INT8 => 2,
                    F_GENERATE_SERIES_NUMERIC_NUMERIC
                    | F_GENERATE_SERIES_NUMERIC_NUMERIC_NUMERIC => 3,
                    F_GENERATE_SERIES_TIMESTAMP_TIMESTAMP_INTERVAL => 4,
                    F_GENERATE_SERIES_TIMESTAMPTZ_TIMESTAMPTZ_INTERVAL => 5,
                    _ => 0,
                };
            }
            306 => {
                let c2 = if c != 0 {
                    in_u64.first().copied().unwrap_or(0)
                } else {
                    0
                };
                let f0 = pg::constant_value(a as *mut _, 0)?.finite != 0;
                let f1 = pg::constant_value(b as *mut _, 0)?.finite != 0;
                let f2 = c2 == 0 || pg::constant_value(c2 as *mut _, 0)?.finite != 0;
                let bad = !(f0 && f1 && f2);
                out[0] = u64::from(bad);
                if !bad {
                    use crate::plan::host::client::read::const_value;
                    out[1] = if c2 == 0 {
                        1
                    } else {
                        pg::numeric_compare(const_value(c2), 0, 0)? as u64
                    };
                    out[2] = pg::numeric_compare(const_value(a), const_value(b), 0)? as u64;
                } else {
                    out[1] = 1;
                }
            }
            307 => {
                let c2 = in_u64.first().copied().unwrap_or(0);
                let r = pg::evaluate_step(
                    u64::from(c != 0),
                    0,
                    a as *mut _,
                    b as *mut _,
                    c2 as *mut _,
                )?;
                out[..3].copy_from_slice(&[r.ok, r.comparison, r.node as u64]);
            }
            308 => {
                let c2 = in_u64.first().copied().unwrap_or(0);
                let i0 = pg::constant_value(a as *mut _, 0)?;
                let i1 = pg::constant_value(b as *mut _, 0)?;
                let i2 = pg::constant_value(c2 as *mut _, 0)?;
                let bad = i0.finite == 0 || i1.finite == 0 || i2.finite == 0;
                let month = (i2.months_days >> 32) as u32;
                let day = i2.months_days as u32;
                let sc = if !bad { i2.date_or_sign as u32 } else { 0 };
                out[0] = u64::from(bad) | (u64::from(month) << 32);
                out[1] = u64::from(day) | (u64::from(sc) << 32);
                out[2] = i2.time;
            }
            309 => {
                let c2 = in_u64.first().copied().unwrap_or(0);
                let r = pg::evaluate_step(c as u64, 1, a as *mut _, b as *mut _, c2 as *mut _)?;
                out[..3].copy_from_slice(&[r.ok, r.comparison, r.node as u64]);
            }
            310 => {
                out[0] = make_int_const(a as u32, c == 1, b as i64)?;
            }
            311 => {
                if a != 0 && read::tle_resjunk(a) == 0 {
                    let row = if p_list_len(b) == 1 {
                        p_list_nth(b, 0)
                    } else {
                        0
                    };
                    let keep_v = in_u64.first().copied().unwrap_or(0) as u32;
                    let expr = if row == 0 {
                        Some(read::tle_expr(a))
                    } else {
                        series_subst_mutator(read::tle_expr(a), c as u32, keep_v, 0, 0, 0, row)?
                    };
                    if let Some(ex) = expr {
                        let mut host = PgCteHost;
                        let (ok, f) = run_fold_consts(&mut host, PgPtr(ex), 2, 0)?;
                        out[0] = u64::from(ok);
                        out[1] = f.0;
                    }
                }
            }
            312 => {
                let mut host = PgCteHost;
                if in_i32.first().copied().unwrap_or(0) == 0 {
                    let want_c = in_u64.get(3).copied().unwrap_or(0) != 0;
                    let (res, _) = run_series_eval_fn(
                        &mut host,
                        PgPtr(a),
                        c as u32,
                        PgPtr(b),
                        0,
                        PgPtr::default(),
                        PgPtr::default(),
                        want_c,
                        want_c,
                        true,
                        false,
                    )?;
                    out[0] = u64::from(res.ok);
                    out[1] = u64::from(res.multi);
                    out[2] = res.c0.0;
                    out[3] = if res.ok {
                        res.c1.0
                    } else {
                        u64::from(res.clean_empty)
                    };
                } else {
                    let (res, expr) = run_series_eval_fn(
                        &mut host,
                        PgPtr(a),
                        c as u32,
                        PgPtr(b),
                        in_u64.first().copied().unwrap_or(0) as u32,
                        PgPtr(in_u64.get(1).copied().unwrap_or(0)),
                        PgPtr(in_u64.get(2).copied().unwrap_or(0)),
                        false,
                        false,
                        false,
                        true,
                    )?;
                    out[0] = u64::from(res.ok);
                    out[1] = expr.0;
                }
            }
            313 => out[0] = u64::from(a as u32 == F_DATE_TIMESTAMP),
            _ => {}
        }
        Ok(out)
    }
}

pub fn run_resolve_rte_values_rows_rs(
    q: u64,
    rte: u64,
    outer: &[u64],
    depth: i32,
) -> Result<u64, SiftError> {
    if q == 0 || rte == 0 {
        return Ok(0);
    }
    let mut h = SeriesHost;
    run_resolve_rte_values_rows(&mut h, q, rte, outer, depth)
}

pub fn run_target_series_nonempty_ex_rs(
    q: u64,
    outer: &[u64],
    proof: u8,
    tracked: &[i32],
) -> Result<bool, SiftError> {
    let need_multi = proof != SPINE_NONEMPTY;
    let mut h = SeriesHost;
    let (ne, _, m) = run_values_query_inspect(
        &mut h,
        q,
        outer,
        if need_multi { tracked } else { &[] },
        need_multi,
        proof == 2,
    )?;
    Ok(ne && (!need_multi || m))
}

pub fn run_target_series_nonempty_direct(q: u64, outer: &[u64]) -> Result<bool, SiftError> {
    run_target_series_nonempty_ex_rs(q, outer, SPINE_NONEMPTY, &[])
}

pub fn run_values_query_quiet_direct(q: u64, outer: &[u64]) -> Result<bool, SiftError> {
    let mut h = SeriesHost;
    let (_, quiet, _) = run_values_query_inspect(&mut h, q, outer, &[], false, false)?;
    Ok(quiet)
}

pub fn run_series_nonempty_direct(
    host: &mut PgCteHost,
    q: u64,
    outer: &[u64],
) -> Result<bool, SiftError> {
    let oq = p_ptrs_to_list(outer)?;
    let ok = run_series_nonempty_ex(host, PgPtr(q), PgPtr(oq), SPINE_NONEMPTY, PgPtr::default())?;
    p_list_free(oq);
    Ok(ok)
}

pub fn run_series_column_ref_rs(
    q: u64,
    r1: u32,
    r2: u32,
    values_lists: u64,
    tracked_bms: u64,
) -> Result<bool, SiftError> {
    if q == 0 {
        return Ok(false);
    }
    let tr: Vec<i32> = p_bms_members(tracked_bms)
        .into_iter()
        .map(|x| x as i32)
        .collect();
    let mut h = SeriesHost;
    run_series_column_ref(&mut h, q, r1 as i32, r2 as i32, values_lists, &tr)
}

pub fn run_series_multi_ok_rs(
    rq: u64,
    values_lists: u64,
    rti: u32,
    fn_varno: u32,
    fn_ptr: u64,
    rtf: u64,
    tracked_bms: u64,
) -> Result<bool, SiftError> {
    if rq == 0 || values_lists == 0 {
        return Ok(false);
    }
    let tr: Vec<i32> = p_bms_members(tracked_bms)
        .into_iter()
        .map(|x| x as i32)
        .collect();
    let mut h = SeriesHost;
    run_series_multi_ok(
        &mut h,
        rq,
        values_lists,
        rti as i32,
        fn_varno as i32,
        fn_ptr,
        rtf,
        &tr,
    )
}

pub use crate::plan::cte::left::*;
pub use crate::plan::cte::read::*;
