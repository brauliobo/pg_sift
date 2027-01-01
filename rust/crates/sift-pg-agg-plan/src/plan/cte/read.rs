//! Direct Rust `PgAstHost` engine for `sift_vec::cte_plan_ops::read_engine`
//! and `run_cte_readers_raise_alike_rs`.

#![cfg(feature = "host-pg")]

use crate::pg::NodeOpt;
use crate::pg::borrow_node;
use crate::plan::bridge::pg_ast::NodePtr;
use crate::plan::cte::leaf::{
    FD_CTE_NAME, FD_CTE_QUERY, FD_CTE_REFCOUNT, FD_FROM_LIST, FD_FROM_QUALS, FD_JOIN_LARG, FD_JOIN_QUALS, FD_JOIN_RARG,
    FD_JOIN_TYPE, FD_Q_GCLAUSE, FD_Q_HAS_AGGS, FD_Q_HAS_SRFS, FD_Q_HAVING, FD_Q_JOINTREE, FD_Q_LIMIT_CNT,
    FD_Q_LIMIT_OFF, FD_RTE_CTE_LVL, FD_RTE_CTENAME, FD_RTE_FUNCS, FD_RTE_LATERAL, FD_RTE_SEC_QUALS, FD_RTE_SUBQUERY,
    FD_RTE_TABLEFUNC, FD_RTE_TABLESAMPLE, FD_RTE_VALUES, FD_RTR_RTI, FD_SET_COMBINE_OP, FD_SL_SUBSELECT,
    FD_SL_TESTEXPR, FD_SL_TYPE, NK_JOIN, NK_QUERY, NK_RTR, NK_SUBLINK, NK_VAR, PG_JOIN_FULL, PG_JOIN_LEFT,
    PG_JOIN_RIGHT, PG_RTE_FUNCTION, PG_RTE_RELATION, PG_SET_COMBINE_UNION, PG_SL_EXISTS, QTW_IGNORE_CTE_SUBQUERIES,
    QTW_IGNORE_JOINALIASES, QTW_IGNORE_RT_SUBQUERIES, cstr_eq_str, cstr_string, fd_get, fd_ptr, node_tags, p_bms_add,
    p_bms_empty, p_bms_free, p_bms_member, p_bms_members, p_lappend, p_list_free, p_list_len, p_list_member_ptr,
    p_list_nth, p_list_of, p_list_slice, p_u64s_to_list, small_cstr_ref,
};
use crate::plan::host::cte::expressions;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::{client, snapshot};
use crate::plan::join::pg::u64_p;
use core::cell::RefCell;
use core::ptr;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::PgRef;

use sift_host::SiftError;
use sift_plan_ir::cte::barrier_driver::{run_mat_barrier_props, run_query_mat_barrier};
use sift_plan_ir::cte::body_driver::{
    ColReachParams, run_check_body, run_col_reaches_rel, run_from_covers_uncond, run_grouped_bounds_ok, run_lhs_rels,
    run_reader_covers_cols, run_reader_takes_cols, run_ref_in_reading, run_setop_props, run_sub_quals_ok,
};
use sift_plan_ir::cte::fold_driver::run_query_own_raises;
use sift_plan_ir::cte::hoist_driver::{run_find_ancestors, run_parents_top_first, run_resolve_uncond_reach_ctes};
use sift_plan_ir::cte::props_driver::run_series_query_safe;
use sift_plan_ir::cte::read_eval_driver::{
    run_cte_union_all, run_drops_rows, run_from_has_full_join, run_full_join_leaves, run_full_join_merged_nonnull_ok,
    run_full_join_reads_both, run_note_exact_reader, run_postagg_mat_dep_ok, run_quiet_own_raises_ok, run_reader_conds,
    run_record_lat_fence,
};
use sift_plan_ir::cte::window_driver::run_window_subquery_props;
use sift_vec::cte_plan::left_engine::run_left_spine_ok;
use sift_vec::cte_plan::pg::PgAstHost;
use sift_vec::cte_plan::read_engine::ReadEngine;

use crate::plan::bridge::pg_ast::PgCteHost;
use crate::plan::cte::fold::{OwnRaisesCxRs, folded_query_cached_rs};
use crate::plan::cte::tree::{WalkCtrl, child_cols_read, walk_expr, walk_query};
use crate::plan::host::client::read;

use crate::plan::cte::engines::run_values_query_quiet_direct;
use crate::plan::cte::left::{LeftHost, LeftLatCx};

// =========================================================================
// ReadEngine host & `run_cte_readers_raise_alike_rs` (replaces agg_plan_pl_cte_c.c)
// =========================================================================

#[derive(Default)]
struct ReadMutState<'pg> {
    uncond_reach_ctes: NodeOpt<'pg>,
    mat_edge_ctes: NodeOpt<'pg>,
    mat_edge_deps: NodeOpt<'pg>,
    need_uncond_groups: NodeOpt<'pg>,
    mat_barriers: NodeOpt<'pg>,
    fence_rtes: NodeOpt<'pg>,
    deferred_fence_rtes: NodeOpt<'pg>,
}

struct ReadHost<'pg> {
    owner: NodeOpt<'pg>,
    body: NodeOpt<'pg>,
    name_ptr: NodeOpt<'pg>,
    name_str: String,
    raising: NodeOpt<'pg>,
    folded: NodeOpt<'pg>,
    safe_queries: NodeOpt<'pg>,
    parents_top_first: NodeOpt<'pg>,
    folded_cache: NodeOpt<'pg>,
    inline_dimension: bool,
    where_raises: bool,
    rest_raises: bool,
    st: RefCell<ReadMutState<'pg>>,
}

fn independent_agg_branch_rs(
    q: NodeOpt<'_>,
    stack: &[u64],
    rte: NodeOpt<'_>,
    cte: NodeOpt<'_>,
    rti: u32,
    flags: u8,
    full_join_leaves: NodeOpt<'_>,
) -> Result<bool, SiftError> {
    let sub = if cte.is_some() { fd_ptr(cte.node(), FD_CTE_QUERY) } else { fd_ptr(rte.node(), FD_RTE_SUBQUERY) };
    let jt = fd_ptr(q.node(), FD_Q_JOINTREE);
    if (flags & 3) != 3
        || fd_get(rte.node(), FD_RTE_LATERAL) != 0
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
    let j = p_list_nth(fl, 0);
    if node_tags(j).1 != NK_JOIN {
        return Ok(false);
    }
    let jtype = fd_get(j, FD_JOIN_TYPE);
    if jtype == PG_JOIN_FULL {
        if !p_bms_member(full_join_leaves.node(), rti as i32) {
            return Ok(false);
        }
    } else {
        let la = fd_ptr(j, FD_JOIN_LARG);
        let ra = fd_ptr(j, FD_JOIN_RARG);
        if !fd_ptr(jt, FD_FROM_QUALS).is_null() || node_tags(la).1 != NK_RTR || node_tags(ra).1 != NK_RTR {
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
    let sj = p_list_nth(fd_ptr(sjt, FD_FROM_LIST), 0);
    if node_tags(sj).1 != NK_JOIN || fd_get(sj, FD_JOIN_TYPE) != PG_JOIN_LEFT || fd_get(sj, FD_JOIN_QUALS) == 0 {
        return Ok(false);
    }
    let skip = if cte.is_some() { fd_get(rte.node(), FD_RTE_CTE_LVL) as usize } else { 0 };
    let mut sub_stack = vec![u64_p(sub)];
    if skip < stack.len() {
        sub_stack.extend_from_slice(&stack[skip..]);
    }
    let mut host = LeftHost { cx: None };
    run_left_spine_ok(&mut host, u64_p(sub), &sub_stack, u64_p(sj))
}

fn post_srf_whole_reader_rs(
    f: NodeOpt<'_>,
    rconds: NodeOpt<'_>,
    rti: u32,
    body: NodeOpt<'_>,
) -> Result<bool, SiftError> {
    let mut srf_rtis = ptr::null_mut::<PgNode>();
    for (idx, &brte) in p_list_slice(read::query_rtable(body.node()).cast()).iter().enumerate() {
        let bi = (idx + 1) as i32;
        if read::rte_kind(brte) == PG_RTE_FUNCTION
            && checks::query_expr_raises(body, unsafe { borrow_node(fd_ptr(brte, FD_RTE_FUNCS)) })? != 0
        {
            srf_rtis = p_bms_add(srf_rtis, bi)?;
        } else {
            let l5 = p_list_of(&[
                unsafe { borrow_node(fd_ptr(brte, FD_RTE_FUNCS)) },
                unsafe { borrow_node(fd_ptr(brte, FD_RTE_VALUES)) },
                unsafe { borrow_node(fd_ptr(brte, FD_RTE_SEC_QUALS)) },
                unsafe { borrow_node(fd_ptr(brte, FD_RTE_TABLESAMPLE)) },
                unsafe { borrow_node(fd_ptr(brte, FD_RTE_TABLEFUNC)) },
            ])?;
            let r = checks::query_expr_raises(body, unsafe { borrow_node(l5) })? != 0;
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
    let btlist = read::query_target_list(body.node()).cast::<PgNode>();
    for &cond in p_list_slice(rconds.node()) {
        if checks::query_qual_raises(f, unsafe { borrow_node(cond) })? != 0 {
            p_bms_free(srf_rtis);
            return Ok(false);
        }
        let mut bvars = ptr::null_mut::<PgNode>();
        for &v in p_list_slice(expressions::pull_vars(unsafe { borrow_node(cond) })?.node()) {
            if read::var_no(v) as u32 == rti && read::var_levelsup(v) == 0 {
                let att = read::var_attno(v) as i32;
                if att > 0 {
                    let te = expressions::target_by_resno(unsafe { borrow_node(btlist) }, att as u64)?.node();
                    if !te.is_null() {
                        let vn_node = expressions::varnos(unsafe { borrow_node(read::tle_expr(te)) })?;
                        let vn = vn_node.node();
                        bvars = expressions::bitmap_extend(unsafe { borrow_node(bvars) }, vn_node)?.node();
                        p_bms_free(vn);
                    }
                }
            }
        }
        let ok = expressions::bitmap_subset(unsafe { borrow_node(srf_rtis) }, unsafe { borrow_node(bvars) })? != 0;
        p_bms_free(bvars);
        if !ok {
            p_bms_free(srf_rtis);
            return Ok(false);
        }
    }
    p_bms_free(srf_rtis);
    Ok(true)
}

impl PgAstHost for ReadHost<'_> {
    type Error = SiftError;

    fn ast(&self) -> &impl sift_vec::cte_plan::pg::CteRead<Error = SiftError> {
        &crate::plan::bridge::pg_ast::PgCteHost(core::marker::PhantomData)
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
        let mut h = PgCteHost::default();
        let a_ptr = crate::pg::node_ptr(a);
        let a_node = || unsafe { borrow_node(a_ptr) };
        let b_ptr = crate::pg::node_ptr(b);
        let b_node = || unsafe { borrow_node(b_ptr) };
        let arg = |idx: usize| crate::pg::node_ptr(in_u64.get(idx).copied().unwrap_or(0));
        match op {
            100 => return LeftHost { cx: None }.ext(100, a, b, c, in_u64, in_i32, io_u8),
            200 => out[0] = u64_p(folded_query_cached_rs(self.folded_cache, a_node())?.node()),
            201 => out[0] = u64_p(run_reader_conds(&mut h, a_node())?.node()),
            202 => out[0] = u64::from(run_grouped_bounds_ok(&mut h, a_node())?),
            203 => out[0] = u64::from(run_cte_union_all(&mut h, a_node())?),
            204 => {
                let n = in_i32.first().copied().unwrap_or(0).max(0) as usize;
                let lim = (n + 1).min(io_u8.len());
                run_setop_props(&h, a_node(), c as u8, &mut io_u8[..lim], &|s| {
                    client::fd_get(s.node(), FD_SET_COMBINE_OP) == PG_SET_COMBINE_UNION
                });
            }
            205 => out[0] = u64_p(run_full_join_leaves(&mut h, a_node(), b_node())?.node()),
            206 => {
                let nrt = in_i32.first().copied().unwrap_or(0).max(0) as u32;
                let want_pjf = in_i32.get(1).copied().unwrap_or(0) != 0;
                let res = unsafe {
                    if let (Some(q), Some(f)) = (a_node(), b_node()) {
                        let stack = in_u64
                            .iter()
                            .map(|&p| PgRef::from_raw(crate::pg::node_ptr(p)))
                            .collect::<Option<Vec<_>>>()
                            .ok_or_else(|| SiftError::invalid("missing window query in stack"))?;
                        run_window_subquery_props(
                            &mut crate::plan::bridge::query_tree::PlannerTree::default(),
                            q,
                            f,
                            &stack,
                            c != 0,
                            nrt,
                            self.folded_cache,
                            want_pjf,
                        )?
                    } else {
                        Default::default()
                    }
                };
                if res.matched
                    && let Some(slot) = io_u8.get_mut(res.rti as usize)
                {
                    *slot = res.rt_flag;
                }
                out[0] = u64::from(res.matched);
                out[1] = u64::from(res.post_join_filter);
            }
            207 => out[0] = u64::from(run_full_join_merged_nonnull_ok(&mut h, a_node(), b_node())?),
            208 => {
                let stk = p_u64s_to_list(in_u64)?;
                let n = in_i32.first().copied().unwrap_or(0).max(0) as usize;
                let lim = (n + 1).min(io_u8.len());
                let res = run_mat_barrier_props(
                    &mut h,
                    a_node(),
                    b_node(),
                    unsafe { borrow_node(stk) },
                    self.owner,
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
                    st.mat_barriers = expressions::append_unique(st.mat_barriers, cte)?;
                }
            }
            209 => {
                let is_cov = in_u64.first().copied().unwrap_or(0) != 0;
                let all = in_u64.get(1).copied().unwrap_or(0) != 0;
                let whole = in_u64.get(2).copied().unwrap_or(0) != 0;
                let cols = if is_cov {
                    run_reader_covers_cols(&mut h, a_node(), c as u32, all, b_node(), whole, self.raising, self.folded)?
                } else {
                    run_reader_takes_cols(&mut h, a_node(), c as u32, all, b_node(), self.raising)?
                };
                let mut bms = ptr::null_mut();
                for v in cols {
                    bms = p_bms_add(bms, v)?;
                }
                out[0] = u64_p(bms);
            }
            210 => {
                let stk = p_u64s_to_list(in_u64)?;
                let mut uo = b_node();
                let mut ua = in_i32.first().copied().unwrap_or(0);
                let mut mx = in_i32.get(1).copied().unwrap_or(0) != 0;
                run_note_exact_reader(&mut h, a_node(), unsafe { borrow_node(stk) }, c, &mut uo, &mut ua, &mut mx)?;
                p_list_free(stk);
                out = [u64_p(uo.node()), ua as i64 as u64, u64::from(mx), 0];
            }
            211 => {
                let all = in_u64.first().copied().unwrap_or(0) != 0;
                let guar = in_u64.get(1).copied().unwrap_or(0) != 0;
                let (bms, aout) = child_cols_read(a_node(), c as u32, all, b_node(), self.folded_cache, guar)?;
                out[0] = u64_p(bms);
                out[1] = u64::from(aout);
            }
            212 => {
                let cte = arg(0);
                let fjl = arg(1);
                let stk = if in_u64.len() > 2 { &in_u64[2..] } else { &[] };
                let fl = in_i32.first().copied().unwrap_or(0) as u8;
                out[0] = u64::from(independent_agg_branch_rs(
                    a_node(),
                    stk,
                    b_node(),
                    unsafe { borrow_node(cte) },
                    c as u32,
                    fl,
                    unsafe { borrow_node(fjl) },
                )?);
            }
            213 => {
                let rr = crate::plan::cte::leaf::p_i32s_to_bms(in_i32)?;
                let rc = p_u64s_to_list(in_u64)?;
                // SAFETY: `FD_CTE_NAME` is null or a live NUL-terminated CTE name string.
                let cname = small_cstr_ref(unsafe { PgRef::from_raw(fd_ptr(b_ptr, FD_CTE_NAME).cast()) });
                let ok = run_ref_in_reading(&mut h, a_node(), &cname, unsafe { borrow_node(rr) }, unsafe {
                    borrow_node(rc)
                })?;
                p_bms_free(rr);
                p_list_free(rc);
                out[0] = u64::from(ok);
            }
            214 => out[0] = u64::from(run_from_covers_uncond(&h, a_node(), b_node())),
            215 => {
                let stk = p_u64s_to_list(in_u64)?;
                let (ok, ij) = LeftLatCx {
                    folded_cache: self.folded_cache,
                    lat_q: a_node(),
                    owner: self.owner,
                    body: self.body,
                    uncond_reach_rtis: b_node(),
                    stack_list: unsafe { borrow_node(stk) },
                    parents_top_first: self.parents_top_first,
                    safe_queries: self.safe_queries,
                    name_str: self.name_str.clone(),
                    where_raises: self.where_raises,
                    is_jsonb_srf: Default::default(),
                }
                .subquery_after_body(c as u32)?;
                p_list_free(stk);
                out[0] = u64::from(ok);
                out[1] = u64::from(ij);
            }
            216 => {
                let mut st = self.st.borrow_mut();
                let mut fr = st.fence_rtes;
                let mut dr = st.deferred_fence_rtes;
                run_record_lat_fence(&mut h, a_node(), b_node(), self.body, c != 0, &mut fr, &mut dr)?;
                st.fence_rtes = fr;
                st.deferred_fence_rtes = dr;
            }
            217 => {
                let mut pairs = None;
                fn sl_walk<'pg>(n: NodeOpt<'pg>, pairs: &mut NodeOpt<'pg>) -> Result<(), SiftError> {
                    walk_expr(n.node(), true, &mut |x| {
                        if node_tags(x).1 == NK_SUBLINK {
                            *pairs = unsafe { borrow_node(p_lappend(pairs.node(), fd_ptr(x, FD_SL_SUBSELECT))?) };
                            *pairs = unsafe {
                                borrow_node(p_lappend(
                                    pairs.node(),
                                    usize::from(fd_get(x, FD_SL_TYPE) != PG_SL_EXISTS) as *mut PgNode,
                                )?)
                            };
                            sl_walk(unsafe { borrow_node(fd_ptr(x, FD_SL_TESTEXPR)) }, pairs)?;
                            return Ok(WalkCtrl::Skip);
                        }
                        Ok(WalkCtrl::Recurse)
                    })?;
                    Ok(())
                }
                walk_query(
                    a_ptr,
                    QTW_IGNORE_RT_SUBQUERIES | QTW_IGNORE_JOINALIASES | QTW_IGNORE_CTE_SUBQUERIES,
                    true,
                    &mut |x| {
                        sl_walk(unsafe { borrow_node(x) }, &mut pairs)?;
                        Ok(WalkCtrl::Skip)
                    },
                )?;
                out[0] = u64_p(pairs.node());
            }
            218 => {
                let stk = p_u64s_to_list(in_u64)?;
                let cte = run_query_mat_barrier(
                    &mut h,
                    a_node(),
                    b_node(),
                    unsafe { borrow_node(stk) },
                    self.owner,
                    &self.name_str,
                )?;
                p_list_free(stk);
                out[0] = u64_p(cte.node());
            }
            219 => {
                let rest_only = self.raising.is_none() && self.rest_raises && !self.where_raises;
                let res = unsafe {
                    let (Some(orig), Some(folded)) = (a_node(), b_node()) else {
                        return Err(SiftError::invalid("missing query for CTE evaluation"));
                    };
                    run_query_own_raises(
                        &mut crate::plan::bridge::query_tree::PlannerTree::default(),
                        orig,
                        folded,
                        c as u32,
                        in_i32.first().copied().unwrap_or(0) != 0,
                        in_i32.get(1).copied().unwrap_or(0) != 0,
                        rest_only,
                        self.where_raises,
                        PgRef::from_raw(self.folded_cache.cast()),
                        &OwnRaisesCxRs {
                            owner: self.owner,
                            body: self.body,
                            name: PgRef::from_raw(self.name_ptr.cast()),
                            ancestors: in_u64
                                .iter()
                                .skip(1)
                                .map(|&p| PgRef::from_raw(crate::pg::node_ptr(p)))
                                .collect(),
                        },
                    )?
                };
                out[0] = u64::from(res.raises);
                out[1] = u64::from(res.pre_scan_raises);
            }
            220 => {
                let ok = if run_values_query_quiet_direct(a, in_u64)? {
                    true
                } else if c != 0 {
                    let oq = p_u64s_to_list(in_u64)?;
                    let s = run_series_query_safe(&mut h, a_node(), unsafe { borrow_node(oq) })?;
                    p_list_free(oq);
                    s
                } else {
                    false
                };
                out[0] = u64::from(ok);
            }
            221 => {
                let ur = arg(0);
                let ar = arg(1);
                let stk = p_u64s_to_list(if in_u64.len() > 2 { &in_u64[2..] } else { &[] })?;
                let mut st = self.st.borrow_mut();
                let mut fr = st.fence_rtes;
                let mut dr = st.deferred_fence_rtes;
                let mut wff = false;
                let ok = run_quiet_own_raises_ok(
                    &mut h,
                    a_node(),
                    b_node(),
                    (c & 1) != 0,
                    self.where_raises,
                    (c & 2) != 0,
                    unsafe { borrow_node(ur) },
                    unsafe { borrow_node(ar) },
                    self.inline_dimension,
                    unsafe { borrow_node(stk) },
                    self.parents_top_first,
                    self.owner,
                    self.body,
                    self.name_ptr,
                    self.safe_queries,
                    &mut fr,
                    &mut dr,
                    &mut wff,
                )?;
                st.fence_rtes = fr;
                st.deferred_fence_rtes = dr;
                p_list_free(stk);
                out[0] = u64::from(ok);
                out[1] = u64::from(wff);
            }
            222 => {
                let stk = p_u64s_to_list(in_u64)?;
                let ok = run_postagg_mat_dep_ok(
                    &mut h,
                    a_node(),
                    unsafe { borrow_node(stk) },
                    self.owner,
                    self.body,
                    self.name_ptr,
                    self.where_raises,
                )?;
                p_list_free(stk);
                out[0] = u64::from(ok);
            }
            223 => out[0] = u64::from(run_full_join_reads_both(&mut h, a_node(), b_node())?),
            224 => out[0] = u64::from(run_from_has_full_join(&mut h, a_node())?),
            225 => {
                out[0] = if let Some(rti) = run_lhs_rels(&h, a_node()) {
                    u64_p(p_bms_add(ptr::null_mut(), rti as i32)?)
                } else {
                    0
                };
            }
            226 => {
                let lhs = arg(0);
                let fn_rte = arg(1);
                let stk = p_u64s_to_list(if in_u64.len() > 2 { &in_u64[2..] } else { &[] })?;
                let rt = read::query_rtable(a_ptr).cast::<PgNode>();
                let rlen = p_list_len(rt);
                let found = walk_expr(b_ptr, true, &mut |n| {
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
                                    parents_top_first: self.parents_top_first,
                                    owner: self.owner,
                                    body: self.body,
                                    name: self.name_str.clone(),
                                    safe_queries: self.safe_queries,
                                    reader_varno: vno,
                                    fn_rte: unsafe { borrow_node(fn_rte) },
                                    depth: c,
                                    where_raises: self.where_raises,
                                    require_body: false,
                                };
                                if run_col_reaches_rel(
                                    &mut h,
                                    a_node(),
                                    unsafe { borrow_node(stk) },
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
            227 => out[0] = u64::from(run_sub_quals_ok(&mut h, a_node())?),
            228 => {
                out[0] =
                    u64::from(post_srf_whole_reader_rs(a_node(), b_node(), c as u32, unsafe { borrow_node(arg(0)) })?);
            }
            229 => {
                let mut st = self.st.borrow_mut();
                let mut mb = st.mat_barriers;
                let ok = run_resolve_uncond_reach_ctes(
                    &mut h,
                    st.uncond_reach_ctes,
                    st.mat_edge_ctes,
                    st.mat_edge_deps,
                    st.need_uncond_groups,
                    &mut mb,
                )?;
                st.mat_barriers = mb;
                out[0] = u64::from(ok);
            }
            230 => out[0] = u64::from(p_list_member_ptr(self.safe_queries, a_node())),
            231 => {
                let mut st = self.st.borrow_mut();
                match c {
                    1 => st.uncond_reach_ctes = expressions::append_unique(st.uncond_reach_ctes, a_node())?,
                    2 => {
                        st.mat_edge_ctes = expressions::append(st.mat_edge_ctes, a_node())?;
                        st.mat_edge_deps =
                            expressions::append(st.mat_edge_deps, unsafe { borrow_node(p_u64s_to_list(in_u64)?) })?;
                    }
                    3 => st.mat_barriers = expressions::append_unique(st.mat_barriers, a_node())?,
                    4 => {
                        st.need_uncond_groups = expressions::append(st.need_uncond_groups, unsafe {
                            borrow_node(p_u64s_to_list(in_u64)?)
                        })?;
                    }
                    _ => {}
                }
            }
            // SAFETY: `FD_RTE_CTENAME`/`FD_CTE_NAME` are null or live NUL-terminated CTE names.
            232 => {
                out[0] = u64::from(cstr_eq_str(
                    unsafe { PgRef::from_raw(fd_ptr(a_ptr, FD_RTE_CTENAME).cast()) },
                    &self.name_str,
                ))
            }
            // SAFETY: `FD_CTE_NAME` is null or a live NUL-terminated CTE name string.
            233 => {
                out[0] = u64::from(cstr_eq_str(
                    unsafe { PgRef::from_raw(fd_ptr(a_ptr, FD_CTE_NAME).cast()) },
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

fn free_list_of_lists(lists: NodeOpt<'_>) {
    for &l in p_list_slice(lists.node()) {
        p_list_free(l);
    }
    p_list_free(lists.node());
}

fn keep_or_free<'pg>(list: NodeOpt<'pg>, keep: bool) -> NodeOpt<'pg> {
    if keep {
        return list;
    }
    p_list_free(list.node());
    None
}

#[allow(clippy::too_many_arguments)]
fn run_try_one(
    top: NodeOpt<'_>,
    cte: NodeOpt<'_>,
    owner: NodeOpt<'_>,
    body: NodeOpt<'_>,
    raising: NodeOpt<'_>,
    folded: NodeOpt<'_>,
    rest: bool,
    where_r: bool,
    folded_cache: NodeOpt<'_>,
    safe_queries: NodeOpt<'_>,
    parents_tf: NodeOpt<'_>,
    indim: bool,
    max_copies: i32,
    sflags: u32,
    has_fj_out: bool,
    want_mb: bool,
    want_fr: bool,
    want_dr: bool,
) -> Result<ReadersRaiseOut, SiftError> {
    let rc: Vec<i32> = p_bms_members(raising).into_iter().map(|x| x as i32).collect();
    let max_steps = snapshot::plan_limits().cte_steps;
    let name_ptr = fd_ptr(cte.node(), FD_CTE_NAME);
    let mut host = ReadHost {
        owner,
        body,
        name_ptr: unsafe { borrow_node(name_ptr) },
        // SAFETY: `name_ptr` is null or a live NUL-terminated CTE name string on `cte`.
        name_str: cstr_string(unsafe { PgRef::from_raw(name_ptr.cast()) }),
        raising,
        folded,
        safe_queries,
        parents_top_first: parents_tf,
        folded_cache,
        inline_dimension: indim,
        where_raises: where_r,
        rest_raises: rest,
        st: RefCell::default(),
    };
    let mut eng = ReadEngine::new(
        max_steps,
        max_copies,
        fd_get(cte.node(), FD_CTE_REFCOUNT) as i32,
        &rc,
        sflags,
        u64_p(owner.node()),
        u64_p(body.node()),
    );
    let (ok, copies, serial_append, fj_order, keep_mat, fold_inputs) =
        eng.run_try_readers(&mut host, u64_p(top.node()), has_fj_out)?;
    let mut st = host.st.into_inner();
    let mat_barriers = if keep_mat && want_mb {
        for fi in fold_inputs {
            st.mat_barriers =
                expressions::append_unique(st.mat_barriers, unsafe { borrow_node(crate::pg::node_ptr(fi)) })?;
        }
        st.mat_barriers.node()
    } else {
        p_list_free(st.mat_barriers.node());
        ptr::null_mut()
    };
    let fence_rtes = keep_or_free(st.fence_rtes, ok && want_fr).node();
    let deferred_fence_rtes = keep_or_free(st.deferred_fence_rtes, ok && want_dr).node();
    p_list_free(st.uncond_reach_ctes.node());
    p_list_free(st.mat_edge_ctes.node());
    free_list_of_lists(st.mat_edge_deps);
    free_list_of_lists(st.need_uncond_groups);
    Ok(ReadersRaiseOut {
        ok,
        copies,
        serial_append,
        full_join_order: fj_order,
        keep_mat,
        mat_barriers: u64_p(mat_barriers),
        fence_rtes: u64_p(fence_rtes),
        deferred_fence_rtes: u64_p(deferred_fence_rtes),
    })
}

#[allow(clippy::too_many_arguments)]
pub fn run_cte_readers_raise_alike_rs(
    top: NodeOpt<'_>,
    owner: NodeOpt<'_>,
    cte: NodeOpt<'_>,
    folded_cache: NodeOpt<'_>,
    proof: u32,
    max_copies: i32,
    safe_queries: NodeOpt<'_>,
    force_where_raises: bool,
    has_fj_out: bool,
    want_mb: bool,
    want_fr: bool,
    want_dr: bool,
) -> Result<ReadersRaiseOut, SiftError> {
    let body = crate::plan::cte::leaf::child(cte, FD_CTE_QUERY);
    let mut h = PgCteHost::default();
    let ancestors = run_find_ancestors(&mut h, top, owner)?;
    let parents_tf = run_parents_top_first(&mut h, ancestors)?;
    let cb = run_check_body(&mut h, top, owner, cte, ancestors, parents_tf, safe_queries, force_where_raises)?;
    p_list_free(ancestors.node());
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
        let mut raising = ptr::null_mut::<PgNode>();
        for c in cb.raising {
            raising = p_bms_add(raising, c)?;
        }
        let mut folded = ptr::null_mut::<PgNode>();
        for c in cb.folded {
            folded = p_bms_add(folded, c)?;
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
                top,
                cte,
                owner,
                body,
                unsafe { borrow_node(raising) },
                unsafe { borrow_node(folded) },
                cb.rest,
                cb.where_raises,
                folded_cache,
                safe_queries,
                parents_tf,
                indim,
                max_copies,
                flags,
                has_fj_out,
                want_mb,
                want_fr,
                want_dr,
            )
        };
        if qb || (!indim && !run_drops_rows(&mut h, owner, body)?) {
            res = attempt(sf)?;
        }
        if !res.ok && (proof == 1 || proof == 2) {
            res = attempt(sf | 1)?;
        }
        p_bms_free(raising);
        p_bms_free(folded);
    }
    p_list_free(parents_tf.node());
    Ok(res)
}
