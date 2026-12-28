//! Direct Rust `PgAstHost` engine for `sift_vec::cte_plan_ops::read_engine`
//! and `run_cte_readers_raise_alike_rs`.

#![cfg(feature = "host-pg")]

use crate::plan::bridge::ir::pg_ptr;
use crate::plan::cte::leaf::fd_ptr;
pub use crate::plan::cte::read_args::RunCteReadersRaiseAlikeRsArgs;
use crate::plan::host::client;
use crate::plan::host::cte::expressions;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::snapshot;
use core::cell::RefCell;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_plan_ir::pg_ast::PgPtr;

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
use sift_plan_ir::cte::fold_driver::run_query_own_raises;
use sift_plan_ir::cte::hoist_driver::run_find_ancestors;
use sift_plan_ir::cte::hoist_driver::run_parents_top_first;
use sift_plan_ir::cte::hoist_driver::run_resolve_uncond_reach_ctes;
use sift_plan_ir::cte::props_driver::run_series_query_safe;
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
use sift_vec::cte_plan::left_engine::run_left_spine_ok;
use sift_vec::cte_plan::pg::PgAstHost;
use sift_vec::cte_plan::read_engine::ReadEngine;

use crate::plan::bridge::pg_ast::PgCteHost;
use crate::plan::cte::fold::{OwnRaisesCxRs, folded_query_cached_rs};
use crate::plan::cte::leaf::{
    FD_CTE_NAME, FD_CTE_QUERY, FD_CTE_REFCOUNT, FD_FROM_LIST, FD_FROM_QUALS, FD_JOIN_LARG,
    FD_JOIN_QUALS, FD_JOIN_RARG, FD_JOIN_TYPE, FD_Q_GCLAUSE, FD_Q_HAS_AGGS, FD_Q_HAS_SRFS,
    FD_Q_HAVING, FD_Q_JOINTREE, FD_Q_LIMIT_CNT, FD_Q_LIMIT_OFF, FD_RTE_CTE_LVL, FD_RTE_CTENAME,
    FD_RTE_FUNCS, FD_RTE_LATERAL, FD_RTE_SEC_QUALS, FD_RTE_SUBQUERY, FD_RTE_TABLEFUNC,
    FD_RTE_TABLESAMPLE, FD_RTE_VALUES, FD_RTR_RTI, FD_SET_COMBINE_OP, FD_SL_SUBSELECT,
    FD_SL_TESTEXPR, FD_SL_TYPE, NK_JOIN, NK_QUERY, NK_RTR, NK_SUBLINK, NK_VAR, PG_JOIN_FULL,
    PG_JOIN_LEFT, PG_JOIN_RIGHT, PG_RTE_FUNCTION, PG_RTE_RELATION, PG_SET_COMBINE_UNION,
    PG_SL_EXISTS, QTW_IGNORE_CTE_SUBQUERIES, QTW_IGNORE_JOINALIASES, QTW_IGNORE_RT_SUBQUERIES,
    cstr_eq_str, cstr_u64, fd_get, node_tags, p_bms_add, p_bms_empty, p_bms_free, p_bms_member,
    p_bms_members, p_lappend, p_list_append_unique_ptr, p_list_free, p_list_len, p_list_make5,
    p_list_member_ptr, p_list_nth, p_ptrs_to_list,
};
use crate::plan::cte::tree::{WalkCtrl, child_cols_read, walk_expr, walk_query};
use crate::plan::host::client::read;

use crate::plan::cte::engines::run_values_query_quiet_direct;
use crate::plan::cte::left::{
    LeftHost, RunLateralSubqAfterBodyOkRsArgs, run_lateral_subq_after_body_ok_rs,
};

// =========================================================================
// ReadEngine host & `run_cte_readers_raise_alike_rs` (replaces agg_plan_pl_cte_c.c)
// =========================================================================

struct ReadMutState {
    uncond_reach_ctes: *mut PgNode,
    mat_edge_ctes: *mut PgNode,
    mat_edge_deps: *mut PgNode,
    need_uncond_groups: *mut PgNode,
    mat_barriers: *mut PgNode,
    fence_rtes: *mut PgNode,
    deferred_fence_rtes: *mut PgNode,
}

struct ReadHost {
    owner: *mut PgNode,
    body: *mut PgNode,
    name_ptr: *mut PgNode,
    name_str: String,
    raising: *mut PgNode,
    folded: *mut PgNode,
    safe_queries: *mut PgNode,
    parents_top_first: *mut PgNode,
    folded_cache: *mut PgNode,
    inline_dimension: bool,
    where_raises: bool,
    rest_raises: bool,
    st: RefCell<ReadMutState>,
}

fn independent_agg_branch_rs(
    q: *mut sift_abi::PgNode,
    stack: &[u64],
    rte: *mut sift_abi::PgNode,
    cte: *mut sift_abi::PgNode,
    rti: u32,
    flags: u8,
    full_join_leaves: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let sub = if !cte.is_null() {
        fd_ptr(cte, FD_CTE_QUERY)
    } else {
        fd_ptr(rte, FD_RTE_SUBQUERY)
    };
    let jt = fd_ptr(q, FD_Q_JOINTREE);
    if (flags & 3) != 3
        || fd_get(rte, FD_RTE_LATERAL) != 0
        || sub.is_null()
        || !fd_ptr(sub, FD_Q_LIMIT_CNT).is_null()
        || !fd_ptr(sub, FD_Q_LIMIT_OFF).is_null()
        || fd_get(sub, FD_Q_HAS_SRFS) != 0
        || jt.is_null()
    {
        return Ok(false);
    }
    let fl = fd_ptr(jt, FD_FROM_LIST);
    if p_list_len(fl) != 1 {
        return Ok(false);
    }
    let j = p_list_nth(fl, 0).cast::<c_void>();
    if node_tags(j.cast()).1 != NK_JOIN {
        return Ok(false);
    }
    let jtype = fd_get(j, FD_JOIN_TYPE);
    if jtype == PG_JOIN_FULL {
        if !p_bms_member(full_join_leaves.cast(), rti as i32) {
            return Ok(false);
        }
    } else {
        let la = fd_ptr(j, FD_JOIN_LARG);
        let ra = fd_ptr(j, FD_JOIN_RARG);
        if !fd_ptr(jt, FD_FROM_QUALS).is_null()
            || node_tags(la).1 != NK_RTR
            || node_tags(ra).1 != NK_RTR
        {
            return Ok(false);
        }
        let ok_side = (jtype == PG_JOIN_LEFT && fd_get(la, FD_RTR_RTI) as u32 == rti)
            || (jtype == PG_JOIN_RIGHT && fd_get(ra, FD_RTR_RTI) as u32 == rti);
        if !ok_side {
            return Ok(false);
        }
    }
    if fd_get(sub, FD_Q_HAS_AGGS) != 0 || !fd_ptr(sub, FD_Q_GCLAUSE).is_null() {
        return Ok(true);
    }
    let sjt = fd_ptr(sub, FD_Q_JOINTREE);
    if sjt.is_null()
        || !fd_ptr(sjt, FD_FROM_QUALS).is_null()
        || !fd_ptr(sub, FD_Q_HAVING).is_null()
        || p_list_len(fd_ptr(sjt, FD_FROM_LIST)) != 1
    {
        return Ok(false);
    }
    let sj = p_list_nth(fd_ptr(sjt, FD_FROM_LIST), 0).cast::<c_void>();
    if node_tags(sj.cast()).1 != NK_JOIN
        || fd_get(sj, FD_JOIN_TYPE) != PG_JOIN_LEFT
        || fd_get(sj, FD_JOIN_QUALS) == 0
    {
        return Ok(false);
    }
    let skip = if !cte.is_null() {
        fd_get(rte, FD_RTE_CTE_LVL) as usize
    } else {
        0
    };
    let mut sub_stack = vec![(sub) as usize as u64];
    if skip < stack.len() {
        sub_stack.extend_from_slice(&stack[skip..]);
    }
    let mut host = LeftHost { cx: None };
    run_left_spine_ok(
        &mut host,
        sub as usize as u64,
        &sub_stack,
        sj as usize as u64,
    )
}

fn post_srf_whole_reader_rs(
    f: *mut PgNode,
    rconds: *mut sift_abi::PgNode,
    rti: u32,
    body: *mut PgNode,
) -> Result<bool, SiftError> {
    let mut srf_rtis = ptr::null_mut::<PgNode>();
    for (idx, &brte) in
        crate::plan::cte::leaf::p_list_slice(read::query_rtable(body).cast::<c_void>().cast())
            .iter()
            .enumerate()
    {
        let bi = (idx + 1) as i32;
        if read::rte_kind(brte as usize as *mut sift_abi::PgNode) == PG_RTE_FUNCTION
            && checks::query_expr_raises(
                PgPtr::new(body),
                PgPtr::new(
                    fd_ptr(brte as usize as *mut sift_abi::PgNode, FD_RTE_FUNCS).cast::<PgNode>(),
                ),
            )? != 0
        {
            srf_rtis = p_bms_add(srf_rtis, bi)? as usize as *mut PgNode;
        } else {
            let l5 = p_list_make5(
                fd_ptr(brte as usize as *mut sift_abi::PgNode, FD_RTE_FUNCS),
                fd_ptr(brte as usize as *mut sift_abi::PgNode, FD_RTE_VALUES),
                fd_get(brte as usize as *mut sift_abi::PgNode, FD_RTE_SEC_QUALS),
                fd_ptr(brte as usize as *mut sift_abi::PgNode, FD_RTE_TABLESAMPLE),
                fd_ptr(brte as usize as *mut sift_abi::PgNode, FD_RTE_TABLEFUNC),
            )? as usize as *mut PgNode;
            let r = checks::query_expr_raises(PgPtr::new(body), PgPtr::new(l5))? != 0;
            p_list_free(l5.cast());
            if r {
                p_bms_free(srf_rtis.cast());
                return Ok(false);
            }
        }
    }
    if p_bms_empty(srf_rtis.cast()) {
        return Ok(false);
    }
    let btlist = read::query_target_list(body).cast::<PgNode>();
    for &cond in crate::plan::cte::leaf::p_list_slice(rconds) {
        if checks::query_qual_raises(PgPtr::new(f), pg_ptr(cond))? != 0 {
            p_bms_free(srf_rtis.cast());
            return Ok(false);
        }
        let mut bvars = ptr::null_mut::<PgNode>();
        for &v in crate::plan::cte::leaf::p_list_slice(
            expressions::pull_vars(pg_ptr(cond))?
                .raw
                .cast::<c_void>()
                .cast(),
        ) {
            if read::var_no(v as usize as *mut sift_abi::PgNode) as u32 == rti
                && read::var_levelsup(v as usize as *mut sift_abi::PgNode) == 0
            {
                let att = read::var_attno(v as usize as *mut sift_abi::PgNode) as i32;
                if att > 0 {
                    let te = expressions::target_by_resno(PgPtr::new(btlist), att as u64)?
                        .raw
                        .cast::<c_void>();
                    if !te.is_null() {
                        let vn = expressions::varnos(PgPtr::new(read::tle_expr(te)))?.raw;
                        bvars = expressions::bitmap_extend(PgPtr::new(bvars), PgPtr::new(vn))?.raw;
                        p_bms_free(vn.cast());
                    }
                }
            }
        }
        let ok = expressions::bitmap_subset(PgPtr::new(srf_rtis), PgPtr::new(bvars))? != 0;
        p_bms_free(bvars.cast());
        if !ok {
            p_bms_free(srf_rtis.cast());
            return Ok(false);
        }
    }
    p_bms_free(srf_rtis.cast());
    Ok(true)
}

impl PgAstHost for ReadHost {
    type Error = SiftError;

    fn ast(&self) -> &impl sift_vec::cte_plan::pg::CteRead<Error = SiftError> {
        &crate::plan::bridge::pg_ast::PgCteHost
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
            200 => {
                out[0] = (folded_query_cached_rs(self.folded_cache, a as usize as *mut PgNode)?)
                    as usize as u64
            }
            201 => out[0] = (run_reader_conds(&mut h, pg_ptr(a))?.raw) as usize as u64,
            202 => out[0] = u64::from(run_grouped_bounds_ok(&mut h, pg_ptr(a))?),
            203 => out[0] = u64::from(run_cte_union_all(&mut h, pg_ptr(a))?),
            204 => {
                let n = in_i32.first().copied().unwrap_or(0).max(0) as usize;
                let lim = (n + 1).min(io_u8.len());
                run_setop_props(&h, pg_ptr(a), c as u8, &mut io_u8[..lim], &|s| {
                    client::fd_get(s.raw.cast(), FD_SET_COMBINE_OP) == PG_SET_COMBINE_UNION
                });
            }
            205 => {
                out[0] = (run_full_join_leaves(&mut h, pg_ptr(a), pg_ptr(b))?.raw) as usize as u64
            }
            206 => {
                let stk = p_ptrs_to_list(in_u64)? as usize as *mut PgNode;
                let nrt = in_i32.first().copied().unwrap_or(0).max(0) as u32;
                let want_pjf = in_i32.get(1).copied().unwrap_or(0) != 0;
                let res = run_window_subquery_props(
                    &mut h,
                    pg_ptr(a),
                    pg_ptr(b),
                    PgPtr::new(stk),
                    c != 0,
                    nrt,
                    PgPtr::new(self.folded_cache),
                    want_pjf,
                )?;
                p_list_free(stk.cast());
                if res.matched
                    && let Some(slot) = io_u8.get_mut(res.rti as usize)
                {
                    *slot = res.rt_flag;
                }
                out[0] = u64::from(res.matched);
                out[1] = u64::from(res.post_join_filter);
            }
            207 => {
                out[0] = u64::from(run_full_join_merged_nonnull_ok(
                    &mut h,
                    pg_ptr(a),
                    pg_ptr(b),
                )?)
            }
            208 => {
                let stk = p_ptrs_to_list(in_u64)? as usize as *mut PgNode;
                let n = in_i32.first().copied().unwrap_or(0).max(0) as usize;
                let lim = (n + 1).min(io_u8.len());
                let res = run_mat_barrier_props(
                    &mut h,
                    pg_ptr(a),
                    pg_ptr(b),
                    PgPtr::new(stk),
                    PgPtr::new(self.owner),
                    &self.name_str,
                    c != 0,
                    &io_u8[..lim],
                )?;
                p_list_free(stk.cast());
                for (rti, fl) in res.rt_marks {
                    if let Some(slot) = io_u8.get_mut(rti as usize) {
                        *slot = fl;
                    }
                }
                let mut st = self.st.borrow_mut();
                for cte in res.barriers {
                    st.mat_barriers =
                        p_list_append_unique_ptr(st.mat_barriers, (cte.raw) as usize as u64)?
                            .cast();
                }
            }
            209 => {
                let is_cov = in_u64.first().copied().unwrap_or(0) != 0;
                let all = in_u64.get(1).copied().unwrap_or(0) != 0;
                let whole = in_u64.get(2).copied().unwrap_or(0) != 0;
                let cols = if is_cov {
                    run_reader_covers_cols(
                        &mut h,
                        pg_ptr(a),
                        c as u32,
                        all,
                        pg_ptr(b),
                        whole,
                        PgPtr::new(self.raising),
                        PgPtr::new(self.folded),
                    )?
                } else {
                    run_reader_takes_cols(
                        &mut h,
                        pg_ptr(a),
                        c as u32,
                        all,
                        pg_ptr(b),
                        PgPtr::new(self.raising),
                    )?
                };
                let mut bms = 0u64;
                for v in cols {
                    bms = p_bms_add(bms as usize as *mut PgNode, v)?;
                }
                out[0] = bms;
            }
            210 => {
                let stk = p_ptrs_to_list(in_u64)? as usize as *mut PgNode;
                let mut uo = pg_ptr(b);
                let mut ua = in_i32.first().copied().unwrap_or(0);
                let mut mx = in_i32.get(1).copied().unwrap_or(0) != 0;
                run_note_exact_reader(
                    &mut h,
                    pg_ptr(a),
                    PgPtr::new(stk),
                    c,
                    &mut uo,
                    &mut ua,
                    &mut mx,
                )?;
                p_list_free(stk.cast());
                out = [(uo.raw) as usize as u64, ua as i64 as u64, u64::from(mx), 0];
            }
            211 => {
                let all = in_u64.first().copied().unwrap_or(0) != 0;
                let guar = in_u64.get(1).copied().unwrap_or(0) != 0;
                let (bms, aout) = child_cols_read(
                    a as usize as *mut sift_abi::PgNode,
                    c as u32,
                    all,
                    b as usize as *mut sift_abi::PgNode,
                    self.folded_cache.cast(),
                    guar,
                )?;
                out[0] = (bms) as usize as u64;
                out[1] = u64::from(aout);
            }
            212 => {
                let cte = in_u64.first().copied().unwrap_or(0) as usize as *mut sift_abi::PgNode;
                let fjl = in_u64.get(1).copied().unwrap_or(0) as usize as *mut sift_abi::PgNode;
                let stk = if in_u64.len() > 2 { &in_u64[2..] } else { &[] };
                let fl = in_i32.first().copied().unwrap_or(0) as u8;
                out[0] = u64::from(independent_agg_branch_rs(
                    a as usize as *mut sift_abi::PgNode,
                    stk,
                    b as usize as *mut sift_abi::PgNode,
                    cte,
                    c as u32,
                    fl,
                    fjl,
                )?);
            }
            213 => {
                let mut rr = ptr::null_mut::<PgNode>();
                for &x in in_i32 {
                    rr = p_bms_add(rr, x)? as usize as *mut PgNode;
                }
                let rc = p_ptrs_to_list(in_u64)? as usize as *mut PgNode;
                let cname = crate::plan::cte::leaf::small_cstr_u64(fd_get(
                    b as usize as *mut sift_abi::PgNode,
                    FD_CTE_NAME,
                ));
                let ok =
                    run_ref_in_reading(&mut h, pg_ptr(a), &cname, PgPtr::new(rr), PgPtr::new(rc))?;
                p_bms_free(rr.cast());
                p_list_free(rc.cast());
                out[0] = u64::from(ok);
            }
            214 => out[0] = u64::from(run_from_covers_uncond(&h, pg_ptr(a), pg_ptr(b))),
            215 => {
                let stk = p_ptrs_to_list(in_u64)?;
                let (ok, ij) =
                    run_lateral_subq_after_body_ok_rs(RunLateralSubqAfterBodyOkRsArgs {
                        q: a,
                        lat_rti: c as u32,
                        uncond_reach_rtis: b,
                        folded_cache: self.folded_cache.cast(),
                        stack_list: stk,
                        parents_top_first: self.parents_top_first.cast(),
                        owner: self.owner.cast(),
                        body: self.body.cast(),
                        name_str: &self.name_str,
                        safe_queries: self.safe_queries.cast(),
                        where_raises: self.where_raises,
                    })?;
                p_list_free(stk as usize as *mut sift_abi::PgNode);
                out[0] = u64::from(ok);
                out[1] = u64::from(ij);
            }
            216 => {
                let mut st = self.st.borrow_mut();
                let mut fr = PgPtr::new(st.fence_rtes);
                let mut dr = PgPtr::new(st.deferred_fence_rtes);
                run_record_lat_fence(
                    &mut h,
                    pg_ptr(a),
                    pg_ptr(b),
                    PgPtr::new(self.body),
                    c != 0,
                    &mut fr,
                    &mut dr,
                )?;
                st.fence_rtes = fr.raw;
                st.deferred_fence_rtes = dr.raw;
            }
            217 => {
                let mut pairs = 0u64;
                fn sl_walk(n: u64, pairs: &mut u64) -> Result<(), SiftError> {
                    walk_expr(n, true, &mut |x| {
                        if node_tags(x as usize as *mut sift_abi::PgNode).1 == NK_SUBLINK {
                            *pairs = p_lappend(
                                *pairs,
                                fd_get(x as usize as *mut sift_abi::PgNode, FD_SL_SUBSELECT),
                            )?;
                            *pairs = p_lappend(
                                *pairs,
                                u64::from(
                                    fd_get(x as usize as *mut sift_abi::PgNode, FD_SL_TYPE)
                                        != PG_SL_EXISTS,
                                ),
                            )?;
                            sl_walk(
                                fd_get(x as usize as *mut sift_abi::PgNode, FD_SL_TESTEXPR),
                                pairs,
                            )?;
                            return Ok(WalkCtrl::Skip);
                        }
                        Ok(WalkCtrl::Recurse)
                    })?;
                    Ok(())
                }
                walk_query(
                    a as usize as *mut sift_abi::PgNode,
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
                let stk = p_ptrs_to_list(in_u64)? as usize as *mut PgNode;
                let cte = run_query_mat_barrier(
                    &mut h,
                    pg_ptr(a),
                    pg_ptr(b),
                    PgPtr::new(stk),
                    PgPtr::new(self.owner),
                    &self.name_str,
                )?;
                p_list_free(stk.cast());
                out[0] = (cte.raw) as usize as u64;
            }
            219 => {
                let stk = p_ptrs_to_list(in_u64)?;
                let ocx = OwnRaisesCxRs {
                    owner: (self.owner) as usize as u64,
                    body: (self.body) as usize as u64,
                    name_ptr: (self.name_ptr) as usize as u64,
                    stack_list: stk,
                };
                let rest_only = self.raising.is_null() && self.rest_raises && !self.where_raises;
                let res = run_query_own_raises(
                    &mut h,
                    pg_ptr(a),
                    pg_ptr(b),
                    c as u32,
                    in_i32.first().copied().unwrap_or(0) != 0,
                    in_i32.get(1).copied().unwrap_or(0) != 0,
                    rest_only,
                    self.where_raises,
                    PgPtr::new(self.folded_cache),
                    PgPtr::new(ptr::from_ref(&ocx).cast_mut().cast()),
                )?;
                p_list_free(stk as usize as *mut sift_abi::PgNode);
                out[0] = u64::from(res.raises);
                out[1] = u64::from(res.pre_scan_raises);
            }
            220 => {
                let ok = if run_values_query_quiet_direct(a, in_u64)? {
                    true
                } else if c != 0 {
                    let oq = p_ptrs_to_list(in_u64)? as usize as *mut PgNode;
                    let s = run_series_query_safe(&mut h, pg_ptr(a), PgPtr::new(oq))?;
                    p_list_free(oq.cast());
                    s
                } else {
                    false
                };
                out[0] = u64::from(ok);
            }
            221 => {
                let ur = in_u64.first().copied().unwrap_or(0) as usize as *mut PgNode;
                let ar = in_u64.get(1).copied().unwrap_or(0) as usize as *mut PgNode;
                let stk = p_ptrs_to_list(if in_u64.len() > 2 { &in_u64[2..] } else { &[] })?
                    as usize as *mut PgNode;
                let mut st = self.st.borrow_mut();
                let mut fr = PgPtr::new(st.fence_rtes);
                let mut dr = PgPtr::new(st.deferred_fence_rtes);
                let mut wff = false;
                let ok = run_quiet_own_raises_ok(
                    &mut h,
                    pg_ptr(a),
                    pg_ptr(b),
                    (c & 1) != 0,
                    self.where_raises,
                    (c & 2) != 0,
                    PgPtr::new(ur),
                    PgPtr::new(ar),
                    self.inline_dimension,
                    PgPtr::new(stk),
                    PgPtr::new(self.parents_top_first),
                    PgPtr::new(self.owner),
                    PgPtr::new(self.body),
                    PgPtr::new(self.name_ptr),
                    PgPtr::new(self.safe_queries),
                    &mut fr,
                    &mut dr,
                    &mut wff,
                )?;
                st.fence_rtes = fr.raw;
                st.deferred_fence_rtes = dr.raw;
                p_list_free(stk.cast());
                out[0] = u64::from(ok);
                out[1] = u64::from(wff);
            }
            222 => {
                let stk = p_ptrs_to_list(in_u64)? as usize as *mut PgNode;
                let ok = run_postagg_mat_dep_ok(
                    &mut h,
                    pg_ptr(a),
                    PgPtr::new(stk),
                    PgPtr::new(self.owner),
                    PgPtr::new(self.body),
                    PgPtr::new(self.name_ptr),
                    self.where_raises,
                )?;
                p_list_free(stk.cast());
                out[0] = u64::from(ok);
            }
            223 => out[0] = u64::from(run_full_join_reads_both(&mut h, pg_ptr(a), pg_ptr(b))?),
            224 => out[0] = u64::from(run_from_has_full_join(&mut h, pg_ptr(a))?),
            225 => {
                out[0] = if let Some(rti) = run_lhs_rels(&h, pg_ptr(a)) {
                    p_bms_add(ptr::null_mut(), rti as i32)?
                } else {
                    0
                };
            }
            226 => {
                let lhs = in_u64.first().copied().unwrap_or(0) as usize as *mut sift_abi::PgNode;
                let fn_rte = in_u64.get(1).copied().unwrap_or(0) as usize as *mut PgNode;
                let stk = p_ptrs_to_list(if in_u64.len() > 2 { &in_u64[2..] } else { &[] })?
                    as usize as *mut PgNode;
                let rt = read::query_rtable(a as usize as *mut sift_abi::PgNode).cast::<c_void>();
                let rlen = p_list_len(rt.cast());
                let found = walk_expr(b, true, &mut |n| {
                    let (_, k, _) = node_tags(n as usize as *mut sift_abi::PgNode);
                    if k == NK_QUERY {
                        return Ok(WalkCtrl::Skip);
                    }
                    if k == NK_VAR {
                        let vno = read::var_no(n as usize as *mut sift_abi::PgNode) as u32;
                        let att = read::var_attno(n as usize as *mut sift_abi::PgNode) as i16;
                        if read::var_levelsup(n as usize as *mut sift_abi::PgNode) as i32 == c
                            && p_bms_member(lhs.cast(), vno as i32)
                            && vno >= 1
                            && (vno as usize) <= rlen
                        {
                            let lrte = p_list_nth(rt.cast(), (vno - 1) as usize).cast::<c_void>();
                            if read::rte_kind(lrte) == PG_RTE_RELATION {
                                return Ok(WalkCtrl::Stop);
                            }
                            if att > 0 {
                                let params = ColReachParams {
                                    parents_top_first: PgPtr::new(self.parents_top_first),
                                    owner: PgPtr::new(self.owner),
                                    body: PgPtr::new(self.body),
                                    name: self.name_str.clone(),
                                    safe_queries: PgPtr::new(self.safe_queries),
                                    reader_varno: vno,
                                    fn_rte: PgPtr::new(fn_rte),
                                    depth: c,
                                    where_raises: self.where_raises,
                                    require_body: false,
                                };
                                if run_col_reaches_rel(
                                    &mut h,
                                    pg_ptr(a),
                                    PgPtr::new(stk),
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
                p_list_free(stk.cast());
                out[0] = u64::from(found);
            }
            227 => out[0] = u64::from(run_sub_quals_ok(&mut h, pg_ptr(a))?),
            228 => {
                let body = in_u64.first().copied().unwrap_or(0) as usize as *mut sift_abi::PgNode;
                out[0] = u64::from(post_srf_whole_reader_rs(
                    a as usize as *mut PgNode,
                    b as usize as *mut sift_abi::PgNode,
                    c as u32,
                    body.cast::<PgNode>(),
                )?);
            }
            229 => {
                let mut st = self.st.borrow_mut();
                let mut mb = PgPtr::new(st.mat_barriers);
                let ok = run_resolve_uncond_reach_ctes(
                    &mut h,
                    PgPtr::new(st.uncond_reach_ctes),
                    PgPtr::new(st.mat_edge_ctes),
                    PgPtr::new(st.mat_edge_deps),
                    PgPtr::new(st.need_uncond_groups),
                    &mut mb,
                )?;
                st.mat_barriers = mb.raw;
                out[0] = u64::from(ok);
            }
            230 => {
                out[0] = u64::from(p_list_member_ptr(
                    self.safe_queries,
                    a as usize as *mut PgNode,
                ))
            }
            231 => {
                let mut st = self.st.borrow_mut();
                match c {
                    1 => {
                        st.uncond_reach_ctes =
                            p_list_append_unique_ptr(st.uncond_reach_ctes, a)?.cast()
                    }
                    2 => {
                        st.mat_edge_ctes = p_lappend((st.mat_edge_ctes) as usize as u64, a)?
                            as usize as *mut PgNode;
                        st.mat_edge_deps =
                            p_lappend((st.mat_edge_deps) as usize as u64, p_ptrs_to_list(in_u64)?)?
                                as usize as *mut PgNode;
                    }
                    3 => st.mat_barriers = p_list_append_unique_ptr(st.mat_barriers, a)?.cast(),
                    4 => {
                        st.need_uncond_groups = p_lappend(
                            (st.need_uncond_groups) as usize as u64,
                            p_ptrs_to_list(in_u64)?,
                        )? as usize as *mut PgNode;
                    }
                    _ => {}
                }
            }
            232 => {
                out[0] = u64::from(cstr_eq_str(
                    fd_ptr(a as usize as *mut sift_abi::PgNode, FD_RTE_CTENAME),
                    &self.name_str,
                ))
            }
            233 => {
                out[0] = u64::from(cstr_eq_str(
                    fd_ptr(a as usize as *mut sift_abi::PgNode, FD_CTE_NAME),
                    &self.name_str,
                ))
            }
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

fn free_list_of_lists(lists: *mut sift_abi::PgNode) {
    for &l in crate::plan::cte::leaf::p_list_slice(lists) {
        p_list_free(l as usize as *mut sift_abi::PgNode);
    }
    p_list_free(lists);
}
fn keep_or_free(list: *mut sift_abi::PgNode, keep: bool) -> *mut sift_abi::PgNode {
    if keep {
        return list;
    }
    p_list_free(list.cast());
    ptr::null_mut()
}

#[allow(clippy::too_many_arguments)]
fn run_try_one(
    top: *mut sift_abi::PgNode,
    cte: *mut sift_abi::PgNode,
    owner: *mut sift_abi::PgNode,
    body: *mut sift_abi::PgNode,
    raising: *mut sift_abi::PgNode,
    folded: *mut sift_abi::PgNode,
    rest: bool,
    where_r: bool,
    folded_cache: *mut sift_abi::PgNode,
    safe_queries: *mut sift_abi::PgNode,
    parents_tf: *mut sift_abi::PgNode,
    indim: bool,
    max_copies: i32,
    sflags: u32,
    has_fj_out: bool,
    want_mb: bool,
    want_fr: bool,
    want_dr: bool,
) -> Result<ReadersRaiseOut, SiftError> {
    let rc: Vec<i32> = p_bms_members(raising.cast())
        .into_iter()
        .map(|x| x as i32)
        .collect();
    let max_steps = snapshot::plan_limits().cte_steps;
    let name_ptr = fd_ptr(cte, FD_CTE_NAME);
    let mut host = ReadHost {
        owner: owner.cast(),
        body: body.cast(),
        name_ptr: name_ptr.cast(),
        name_str: cstr_u64((name_ptr) as usize as u64),
        raising: raising.cast(),
        folded: folded.cast(),
        safe_queries: safe_queries.cast(),
        parents_top_first: parents_tf.cast(),
        folded_cache: folded_cache.cast(),
        inline_dimension: indim,
        where_raises: where_r,
        rest_raises: rest,
        st: RefCell::new(ReadMutState {
            uncond_reach_ctes: ptr::null_mut(),
            mat_edge_ctes: ptr::null_mut(),
            mat_edge_deps: ptr::null_mut(),
            need_uncond_groups: ptr::null_mut(),
            mat_barriers: ptr::null_mut(),
            fence_rtes: ptr::null_mut(),
            deferred_fence_rtes: ptr::null_mut(),
        }),
    };
    let mut eng = ReadEngine::new(
        max_steps,
        max_copies,
        fd_get(cte, FD_CTE_REFCOUNT) as i32,
        &rc,
        sflags,
        owner as usize as u64,
        body as usize as u64,
    );
    let (ok, copies, serial_append, fj_order, keep_mat, fold_inputs) =
        eng.run_try_readers(&mut host, (top) as usize as u64, has_fj_out)?;
    let mut st = host.st.into_inner();
    let mat_barriers = if keep_mat && want_mb {
        for fi in fold_inputs {
            st.mat_barriers = p_list_append_unique_ptr(st.mat_barriers, fi)?.cast();
        }
        st.mat_barriers.cast::<c_void>()
    } else {
        p_list_free(st.mat_barriers.cast());
        ptr::null_mut()
    };
    let fence_rtes = keep_or_free(st.fence_rtes.cast(), ok && want_fr);
    let deferred_fence_rtes = keep_or_free(st.deferred_fence_rtes.cast(), ok && want_dr);
    p_list_free(st.uncond_reach_ctes.cast());
    p_list_free(st.mat_edge_ctes.cast());
    free_list_of_lists(st.mat_edge_deps.cast::<c_void>().cast());
    free_list_of_lists(st.need_uncond_groups.cast::<c_void>().cast());
    Ok(ReadersRaiseOut {
        ok,
        copies,
        serial_append,
        full_join_order: fj_order,
        keep_mat,
        mat_barriers: (mat_barriers) as usize as u64,
        fence_rtes: (fence_rtes) as usize as u64,
        deferred_fence_rtes: (deferred_fence_rtes) as usize as u64,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn run_cte_readers_raise_alike_rs(
    RunCteReadersRaiseAlikeRsArgs {
        top,
        owner,
        cte,
        folded_cache,
        proof,
        max_copies,
        safe_queries,
        force_where_raises,
        has_fj_out,
        want_mb,
        want_fr,
        want_dr,
    }: RunCteReadersRaiseAlikeRsArgs,
) -> Result<ReadersRaiseOut, SiftError> {
    let body = fd_ptr(cte, FD_CTE_QUERY).cast::<PgNode>();
    let mut h = PgCteHost;
    let ancestors = run_find_ancestors(&mut h, PgPtr::new(top), PgPtr::new(owner))?.raw;
    let parents_tf = run_parents_top_first(&mut h, PgPtr::new(ancestors))?.raw;
    let cb = run_check_body(
        &mut h,
        PgPtr::new(top),
        PgPtr::new(owner),
        PgPtr::new(cte),
        PgPtr::new(ancestors),
        PgPtr::new(parents_tf),
        PgPtr::new(safe_queries),
        force_where_raises,
    )?;
    p_list_free(ancestors.cast());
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
        let mut raising = ptr::null_mut::<sift_abi::PgNode>();
        for c in cb.raising {
            raising = (p_bms_add(raising.cast(), c)? as usize as *mut sift_abi::PgNode).cast();
        }
        let mut folded = ptr::null_mut::<sift_abi::PgNode>();
        for c in cb.folded {
            folded = (p_bms_add(folded.cast(), c)? as usize as *mut sift_abi::PgNode).cast();
        }
        let qb = raising.is_null() && !cb.where_raises && !cb.rest;
        let indim = proof == 3;
        let sf = (u32::from(indim) << 1)
            | (u32::from(has_fj_out && !cb.where_raises) << 2)
            | (u32::from(cb.where_raises) << 3)
            | (u32::from(cb.exact_where) << 4)
            | (u32::from(cb.only_hoist_where) << 5)
            | (u32::from(qb) << 6)
            | (u32::from(cb.rest) << 7);
        let attempt = |flags: u32| {
            run_try_one(
                top.cast::<c_void>().cast(),
                cte.cast::<c_void>().cast(),
                owner.cast::<c_void>().cast(),
                body.cast::<c_void>().cast(),
                raising.cast(),
                folded.cast(),
                cb.rest,
                cb.where_raises,
                folded_cache.cast(),
                safe_queries.cast::<c_void>().cast(),
                parents_tf.cast::<c_void>().cast(),
                indim,
                max_copies,
                flags,
                has_fj_out,
                want_mb,
                want_fr,
                want_dr,
            )
        };
        if qb || (!indim && !run_drops_rows(&mut h, PgPtr::new(owner), PgPtr::new(body))?) {
            res = attempt(sf)?;
        }
        if !res.ok && (proof == 1 || proof == 2) {
            res = attempt(sf | 1)?;
        }
        p_bms_free(raising.cast());
        p_bms_free(folded.cast());
    }
    p_list_free(parents_tf.cast());
    Ok(res)
}
