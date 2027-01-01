#![cfg(feature = "host-pg")]

use crate::pg::NodeOpt;

use crate::plan::bridge::pg_ast::NodePtr;
use crate::plan::cte::leaf::{
    FD_CTE_QUERY, FD_CTE_REFCOUNT, FD_FROM_LIST, FD_FROM_QUALS, FD_JOIN_LARG, FD_JOIN_QUALS, FD_JOIN_RARG,
    FD_JOIN_TYPE, FD_Q_GCLAUSE, FD_Q_HAS_AGGS, FD_Q_HAS_SRFS, FD_Q_HAVING, FD_Q_JOINTREE, FD_Q_LIMIT_CNT,
    FD_Q_LIMIT_OFF, FD_RTE_CTE_LVL, FD_RTE_FUNCS, FD_RTE_LATERAL, FD_RTE_SEC_QUALS, FD_RTE_SUBQUERY, FD_RTE_TABLEFUNC,
    FD_RTE_TABLESAMPLE, FD_RTE_VALUES, FD_RTR_RTI, FD_SET_COMBINE_OP, FD_SL_SUBSELECT, FD_SL_TYPE, NK_JOIN, NK_QUERY,
    NK_RTR, NK_SUBLINK, NK_VAR, PG_JOIN_FULL, PG_JOIN_LEFT, PG_JOIN_RIGHT, PG_RTE_FUNCTION, PG_RTE_RELATION,
    PG_SET_COMBINE_UNION, PG_SL_EXISTS, cstr_string, fd_get, fd_ptr, node_tags, p_bms_free, p_bms_member,
    p_bms_members, p_list_free, p_list_len, p_list_member_ptr, p_list_nth, p_list_slice,
};
use crate::plan::host::cte::expressions;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::{client, snapshot};
use crate::plan::join::pg::u64_p;
use core::cell::RefCell;

use sift_abi::PgNode;
use sift_pg_base::pg::borrow::PgRef;

use crate::plan::bridge::pg_ast::pg_list_from;
use crate::plan::cte::leaf::child;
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
use sift_plan_ir::pg_ast::PgAstRead;
use sift_vec::cte_plan::left_engine::run_left_spine_ok;
use sift_vec::cte_plan::read_engine::ReadEngine;
use sift_vec::cte_plan::read_engine::{AggregateBranch, QuietReader, ReaderHost};

use crate::plan::bridge::pg_ast::PgCteHost;
use crate::plan::cte::fold::{OwnRaisesCxRs, folded_query_cached_rs};
use crate::plan::cte::tree::{WalkCtrl, child_cols_read, walk_expr};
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
    name_ptr: Option<PgRef<'pg, core::ffi::c_char>>,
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
    stack: &[NodeOpt<'_>],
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
        sub_stack.extend(stack[skip..].iter().map(|n| u64_p(n.node())));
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
    use super::leaf::{FD_Q_RTABLE, node_list};
    let mut srf_rtis = None;
    let table = node_list(child(body, FD_Q_RTABLE));
    for (idx, rte) in table.iter().enumerate() {
        let funcs = child(rte, FD_RTE_FUNCS);
        if read::rte_kind(rte.node()) == PG_RTE_FUNCTION && checks::query_expr_raises(body, funcs)? != 0 {
            srf_rtis = expressions::bitmap_add(srf_rtis, (idx + 1) as u64)?;
        } else {
            let fields = pg_list_from([
                funcs,
                child(rte, FD_RTE_VALUES),
                child(rte, FD_RTE_SEC_QUALS),
                child(rte, FD_RTE_TABLESAMPLE),
                child(rte, FD_RTE_TABLEFUNC),
            ])?;
            let raises = checks::query_expr_raises(body, fields)? != 0;
            p_list_free(fields.node());
            if raises {
                p_bms_free(srf_rtis.node());
                return Ok(false);
            }
        }
    }
    if srf_rtis.is_none() {
        return Ok(false);
    }
    let targets = child(body, super::leaf::FD_Q_TLIST);
    let conditions = node_list(rconds);
    for cond in conditions.iter() {
        if checks::query_qual_raises(f, cond)? != 0 {
            p_bms_free(srf_rtis.node());
            return Ok(false);
        }
        let mut bvars = None;
        let vars = expressions::pull_vars(cond)?;
        let vars = node_list(vars);
        for v in vars.iter().flatten() {
            if read::var_no(v.as_ptr()) as u32 == rti && read::var_levelsup(v.as_ptr()) == 0 {
                let att = read::var_attno(v.as_ptr()) as i32;
                if att > 0
                    && let Some(te) = expressions::target_by_resno(targets, att as u64)?
                {
                    let vn = expressions::varnos(child(Some(te), super::leaf::FD_TE_EXPR))?;
                    bvars = expressions::bitmap_extend(bvars, vn)?;
                    p_bms_free(vn.node());
                }
            }
        }
        let ok = expressions::bitmap_subset(srf_rtis, bvars)? != 0;
        p_bms_free(bvars.node());
        if !ok {
            p_bms_free(srf_rtis.node());
            return Ok(false);
        }
    }
    p_bms_free(srf_rtis.node());
    Ok(true)
}

impl<'pg> ReaderHost<PgRef<'pg, PgNode>> for ReadHost<'pg> {
    type Error = SiftError;
    fn ast(&self) -> impl PgAstRead<Node = PgRef<'pg, PgNode>, Error = SiftError> {
        PgCteHost::<'pg>::default()
    }
    fn flags(&self, query: NodeOpt<'pg>) -> u64 {
        super::engines::pack_qflags_rs(query)
    }
    fn free_list(&self, list: NodeOpt<'pg>) {
        if list.is_some() {
            p_list_free(list.node())
        }
    }
    fn free_bitmap(&self, set: NodeOpt<'pg>) {
        if set.is_some() {
            p_bms_free(set.node())
        }
    }
    fn folded_q(&self, a: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
        folded_query_cached_rs(self.folded_cache, a)
    }
    fn reader_conds(&self, a: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
        let mut h = PgCteHost::default();
        run_reader_conds(&mut h, a)
    }
    fn grouped_bounds(&self, a: NodeOpt<'pg>) -> Result<bool, SiftError> {
        let mut h = PgCteHost::default();
        run_grouped_bounds_ok(&mut h, a)
    }
    fn union_all(&self, a: NodeOpt<'pg>) -> Result<bool, SiftError> {
        let mut h = PgCteHost::default();
        run_cte_union_all(&mut h, a)
    }
    fn set_combine_props(&self, a: NodeOpt<'pg>, c: i32, io_u8: &mut [u8]) -> Result<(), SiftError> {
        let h = PgCteHost::default();
        run_setop_props(&h, a, c as u8, io_u8, &|s| {
            client::fd_get(s.node(), FD_SET_COMBINE_OP) == PG_SET_COMBINE_UNION
        });
        Ok(())
    }
    fn fj_leaves(&self, a: NodeOpt<'pg>, b: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
        let mut h = PgCteHost::default();
        run_full_join_leaves(&mut h, a, b)
    }
    fn win_subq_props(
        &self,
        a: NodeOpt<'pg>,
        b: NodeOpt<'pg>,
        whole: bool,
        stack: &[NodeOpt<'pg>],
        want_pjf: bool,
        io_u8: &mut [u8],
    ) -> Result<(bool, bool), SiftError> {
        let nrt = io_u8.len().saturating_sub(1) as u32;
        let res = if let (Some(q), Some(f)) = (a, b) {
            let stack = stack
                .iter()
                .copied()
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| SiftError::invalid("missing window query in stack"))?;
            run_window_subquery_props(
                &mut crate::plan::bridge::query_tree::PlannerTree::default(),
                q,
                f,
                &stack,
                whole,
                nrt,
                self.folded_cache,
                want_pjf,
            )?
        } else {
            Default::default()
        };
        if res.matched
            && let Some(slot) = io_u8.get_mut(res.rti as usize)
        {
            *slot = res.rt_flag;
        }
        Ok((res.matched, res.post_join_filter))
    }
    fn fj_merged_ok(&self, a: NodeOpt<'pg>, b: NodeOpt<'pg>) -> Result<bool, SiftError> {
        let mut h = PgCteHost::default();
        run_full_join_merged_nonnull_ok(&mut h, a, b)
    }
    fn mat_bar_props(
        &self,
        a: NodeOpt<'pg>,
        b: NodeOpt<'pg>,
        whole: bool,
        stack: &[NodeOpt<'pg>],
        io_u8: &mut [u8],
    ) -> Result<(), SiftError> {
        let mut h = PgCteHost::default();
        let stk = pg_list_from(stack.iter().copied())?;
        let res = run_mat_barrier_props(&mut h, a, b, stk, self.owner, &self.name_str, whole, io_u8)?;
        p_list_free(stk.node());
        for (rti, fl) in res.rt_marks {
            if let Some(slot) = io_u8.get_mut(rti as usize) {
                *slot = fl;
            }
        }
        let mut st = self.st.borrow_mut();
        for cte in res.barriers {
            st.mat_barriers = expressions::append_unique(st.mat_barriers, cte)?;
        }
        Ok(())
    }
    fn reader_cols(
        &self,
        a: NodeOpt<'pg>,
        b: NodeOpt<'pg>,
        c: i32,
        is_cov: bool,
        all: bool,
        whole: bool,
    ) -> Result<Vec<i32>, SiftError> {
        let mut h = PgCteHost::default();
        if is_cov {
            run_reader_covers_cols(&mut h, a, c as u32, all, b, whole, self.raising, self.folded)
        } else {
            run_reader_takes_cols(&mut h, a, c as u32, all, b, self.raising)
        }
    }
    fn note_exact(
        &self,
        a: NodeOpt<'pg>,
        b: NodeOpt<'pg>,
        c: i32,
        stack: &[NodeOpt<'pg>],
        arms: i32,
        mixed: bool,
    ) -> Result<(NodeOpt<'pg>, i32, bool), SiftError> {
        let mut h = PgCteHost::default();
        let stk = pg_list_from(stack.iter().copied())?;
        let (mut uo, mut ua, mut mx) = (b, arms, mixed);
        run_note_exact_reader(&mut h, a, stk, c, &mut uo, &mut ua, &mut mx)?;
        p_list_free(stk.node());
        Ok((uo, ua, mx))
    }
    fn child_cols(
        &self,
        a: NodeOpt<'pg>,
        b: NodeOpt<'pg>,
        c: i32,
        all: bool,
        guar: bool,
    ) -> Result<(NodeOpt<'pg>, bool), SiftError> {
        child_cols_read(a, c as u32, all, b, self.folded_cache, guar)
    }
    fn indep_agg(
        &self,
        reader: AggregateBranch<PgRef<'pg, PgNode>>,
        stack: &[NodeOpt<'pg>],
    ) -> Result<bool, SiftError> {
        independent_agg_branch_rs(
            reader.query,
            stack,
            reader.rte,
            reader.cte,
            reader.rti as u32,
            reader.flags,
            reader.full_join_leaves,
        )
    }
    fn ref_in_reading(
        &self,
        a: NodeOpt<'pg>,
        b: NodeOpt<'pg>,
        stack: &[NodeOpt<'pg>],
        in_i32: &[i32],
    ) -> Result<bool, SiftError> {
        let mut h = PgCteHost::default();
        let rr = crate::plan::cte::leaf::p_i32s_to_bms(in_i32)?;
        let rc = pg_list_from(stack.iter().copied())?;
        let cname = h.cte_info(b).name;
        let ok = run_ref_in_reading(&mut h, a, &cname, rr, rc)?;
        p_bms_free(rr.node());
        p_list_free(rc.node());
        Ok(ok)
    }
    fn from_covers_uncond(&self, a: NodeOpt<'pg>, b: NodeOpt<'pg>) -> Result<bool, SiftError> {
        let h = PgCteHost::default();
        Ok(run_from_covers_uncond(&h, a, b))
    }
    fn lat_subq_ok(
        &self,
        a: NodeOpt<'pg>,
        b: NodeOpt<'pg>,
        c: i32,
        stack: &[NodeOpt<'pg>],
    ) -> Result<(bool, bool), SiftError> {
        let stk = pg_list_from(stack.iter().copied())?;
        let (ok, ij) = LeftLatCx {
            folded_cache: self.folded_cache,
            lat_q: a,
            owner: self.owner,
            body: self.body,
            uncond_reach_rtis: b,
            stack_list: stk,
            parents_top_first: self.parents_top_first,
            safe_queries: self.safe_queries,
            name_str: self.name_str.clone(),
            where_raises: self.where_raises,
            is_jsonb_srf: Default::default(),
        }
        .subquery_after_body(c as u32)?;
        p_list_free(stk.node());
        Ok((ok, ij))
    }
    fn record_fence(&self, a: NodeOpt<'pg>, b: NodeOpt<'pg>, join: bool) -> Result<(), SiftError> {
        let mut h = PgCteHost::default();
        let mut st = self.st.borrow_mut();
        let mut fr = st.fence_rtes;
        let mut dr = st.deferred_fence_rtes;
        run_record_lat_fence(&mut h, a, b, self.body, join, &mut fr, &mut dr)?;
        st.fence_rtes = fr;
        st.deferred_fence_rtes = dr;
        Ok(())
    }
    fn sublinks(&self, query: NodeOpt<'pg>) -> Result<Vec<(NodeOpt<'pg>, bool)>, SiftError> {
        let mut pairs = Vec::new();
        super::tree::query_parts(query, |node, kind| {
            if kind == NK_SUBLINK {
                pairs.push((child(node, FD_SL_SUBSELECT), fd_get(node.node(), FD_SL_TYPE) != PG_SL_EXISTS));
            }
        })?;
        Ok(pairs)
    }
    fn query_mat_bar(
        &self,
        a: NodeOpt<'pg>,
        b: NodeOpt<'pg>,
        stack: &[NodeOpt<'pg>],
    ) -> Result<NodeOpt<'pg>, SiftError> {
        let mut h = PgCteHost::default();
        let stk = pg_list_from(stack.iter().copied())?;
        let cte = run_query_mat_barrier(&mut h, a, b, stk, self.owner, &self.name_str)?;
        p_list_free(stk.node());
        Ok(cte)
    }
    fn query_own_raises(
        &self,
        a: NodeOpt<'pg>,
        b: NodeOpt<'pg>,
        c: i32,
        stack: &[NodeOpt<'pg>],
        rest_cov: bool,
        skip_tlist: bool,
    ) -> Result<(bool, bool), SiftError> {
        let rest_only = self.raising.is_none() && self.rest_raises && !self.where_raises;
        let res = {
            let (Some(orig), Some(folded)) = (a, b) else {
                return Err(SiftError::invalid("missing query for CTE evaluation"));
            };
            run_query_own_raises(
                &mut crate::plan::bridge::query_tree::PlannerTree::default(),
                orig,
                folded,
                c as u32,
                rest_cov,
                skip_tlist,
                rest_only,
                self.where_raises,
                unsafe { PgRef::from_raw(self.folded_cache.cast()) },
                &OwnRaisesCxRs {
                    owner: self.owner,
                    body: self.body,
                    name: self.name_ptr,
                    ancestors: stack.iter().skip(1).copied().collect(),
                },
            )?
        };
        Ok((res.raises, res.pre_scan_raises))
    }
    fn values_or_series(&self, a: NodeOpt<'pg>, series: bool, stack: &[NodeOpt<'pg>]) -> Result<bool, SiftError> {
        let mut h = PgCteHost::default();
        let ok = if run_values_query_quiet_direct(
            u64_p(a.node()),
            &stack.iter().map(|n| u64_p(n.node())).collect::<Vec<_>>(),
        )? {
            true
        } else if series {
            let oq = pg_list_from(stack.iter().copied())?;
            let s = run_series_query_safe(&mut h, a, oq)?;
            p_list_free(oq.node());
            s
        } else {
            false
        };
        Ok(ok)
    }
    fn quiet_own_ok(
        &self,
        reader: QuietReader<PgRef<'pg, PgNode>>,
        stack: &[NodeOpt<'pg>],
    ) -> Result<(bool, bool), SiftError> {
        let mut h = PgCteHost::default();
        let stk = pg_list_from(stack.iter().copied())?;
        let mut st = self.st.borrow_mut();
        let mut fr = st.fence_rtes;
        let mut dr = st.deferred_fence_rtes;
        let mut wff = false;
        let ok = run_quiet_own_raises_ok(
            &mut h,
            reader.query,
            reader.folded,
            reader.unconditional,
            self.where_raises,
            reader.exact,
            reader.required,
            reader.possible,
            self.inline_dimension,
            stk,
            self.parents_top_first,
            self.owner,
            self.body,
            crate::pg::opt_abi(self.name_ptr),
            self.safe_queries,
            &mut fr,
            &mut dr,
            &mut wff,
        )?;
        st.fence_rtes = fr;
        st.deferred_fence_rtes = dr;
        p_list_free(stk.node());
        Ok((ok, wff))
    }
    fn postagg_mat_ok(&self, a: NodeOpt<'pg>, stack: &[NodeOpt<'pg>]) -> Result<bool, SiftError> {
        let mut h = PgCteHost::default();
        let stk = pg_list_from(stack.iter().copied())?;
        let ok = run_postagg_mat_dep_ok(
            &mut h,
            a,
            stk,
            self.owner,
            self.body,
            crate::pg::opt_abi(self.name_ptr),
            self.where_raises,
        )?;
        p_list_free(stk.node());
        Ok(ok)
    }
    fn fj_reads_both(&self, a: NodeOpt<'pg>, b: NodeOpt<'pg>) -> Result<bool, SiftError> {
        let mut h = PgCteHost::default();
        run_full_join_reads_both(&mut h, a, b)
    }
    fn has_fj(&self, a: NodeOpt<'pg>) -> Result<bool, SiftError> {
        let mut h = PgCteHost::default();
        run_from_has_full_join(&mut h, a)
    }
    fn lhs_rels(&self, a: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
        let mut h = PgCteHost::default();
        match run_lhs_rels(&h, a) {
            Some(rti) => h.bms_add(None, rti as i32),
            None => Ok(None),
        }
    }
    fn has_lhs_var(
        &self,
        a: NodeOpt<'pg>,
        b: NodeOpt<'pg>,
        c: i32,
        lhs: NodeOpt<'pg>,
        fn_rte: NodeOpt<'pg>,
        stack: &[NodeOpt<'pg>],
    ) -> Result<bool, SiftError> {
        let mut h = PgCteHost::default();
        let stk = pg_list_from(stack.iter().copied())?;
        let rt = read::query_rtable(a.node()).cast::<PgNode>();
        let rlen = p_list_len(rt);
        let found = walk_expr(b.node(), true, &mut |n| {
            let (_, k, _) = node_tags(n);
            if k == NK_QUERY {
                return Ok(WalkCtrl::Skip);
            }
            if k == NK_VAR {
                let vno = read::var_no(n) as u32;
                let att = read::var_attno(n) as i16;
                if read::var_levelsup(n) as i32 == c
                    && p_bms_member(lhs.node(), vno as i32)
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
                            fn_rte: fn_rte,
                            depth: c,
                            where_raises: self.where_raises,
                            require_body: false,
                        };
                        if run_col_reaches_rel(&mut h, a, stk, vno, att, &params, 0)? {
                            return Ok(WalkCtrl::Stop);
                        }
                    }
                }
                return Ok(WalkCtrl::Skip);
            }
            Ok(WalkCtrl::Recurse)
        })?;
        p_list_free(stk.node());
        Ok(found)
    }
    fn sub_quals_ok(&self, a: NodeOpt<'pg>) -> Result<bool, SiftError> {
        let mut h = PgCteHost::default();
        run_sub_quals_ok(&mut h, a)
    }
    fn post_srf_check(&self, a: NodeOpt<'pg>, b: NodeOpt<'pg>, c: i32, body: NodeOpt<'pg>) -> Result<bool, SiftError> {
        post_srf_whole_reader_rs(a, b, c as u32, body)
    }
    fn resolve_uncond(&self) -> Result<bool, SiftError> {
        let mut h = PgCteHost::default();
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
        Ok(ok)
    }
    fn check_safe(&self, a: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(p_list_member_ptr(self.safe_queries, a))
    }
    fn record_unconditional(&self, a: NodeOpt<'pg>) -> Result<(), SiftError> {
        let mut st = self.st.borrow_mut();
        st.uncond_reach_ctes = expressions::append_unique(st.uncond_reach_ctes, a)?;
        Ok(())
    }
    fn rte_is_target(&self, a: NodeOpt<'pg>) -> Result<bool, SiftError> {
        let h = PgCteHost::default();
        Ok(h.rte_info(a).ctename == self.name_str)
    }
    fn cte_is_target(&self, a: NodeOpt<'pg>) -> Result<bool, SiftError> {
        let h = PgCteHost::default();
        Ok(h.cte_info(a).name == self.name_str)
    }
    fn record_edge(&self, a: NodeOpt<'pg>, stack: &[NodeOpt<'pg>]) -> Result<(), SiftError> {
        let mut st = self.st.borrow_mut();
        st.mat_edge_ctes = expressions::append(st.mat_edge_ctes, a)?;
        st.mat_edge_deps = expressions::append(st.mat_edge_deps, pg_list_from(stack.iter().copied())?)?;
        Ok(())
    }
    fn record_barrier(&self, a: NodeOpt<'pg>) -> Result<(), SiftError> {
        let mut st = self.st.borrow_mut();
        st.mat_barriers = expressions::append_unique(st.mat_barriers, a)?;
        Ok(())
    }
    fn require_group(&self, stack: &[NodeOpt<'pg>]) -> Result<(), SiftError> {
        let mut st = self.st.borrow_mut();
        st.need_uncond_groups = expressions::append(st.need_uncond_groups, pg_list_from(stack.iter().copied())?)?;
        Ok(())
    }
    fn replaces(&self, a: NodeOpt<'pg>) -> Result<bool, SiftError> {
        super::tree::planner_replaces(a.node())
    }
    fn unnullable(&self, a: NodeOpt<'pg>, rti: i32) -> Result<bool, SiftError> {
        let h = PgCteHost::default();
        Ok(sift_plan_ir::cte::props_driver::run_rel_unnullable_in_from(&h, a, rti as u32))
    }
    fn sorts_raise(&self, a: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(checks::sorts_raise(a)? != 0)
    }
    fn qual_raise(&self, a: NodeOpt<'pg>, b: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(checks::query_qual_raises(b, a)? != 0)
    }
    fn left_nonempty(&self, q: NodeOpt<'pg>, stack: &[NodeOpt<'pg>], larg: NodeOpt<'pg>) -> Result<bool, SiftError> {
        sift_vec::cte_plan::left_engine::run_left_nonempty_walk(
            &mut LeftHost { cx: None },
            u64_p(q.node()),
            &stack.iter().map(|n| u64_p(n.node())).collect::<Vec<_>>(),
            u64_p(larg.node()),
            sift_vec::cte_plan::left_spine::SPINE_PROOF_NONEMPTY,
            &[],
        )
    }
    fn left_spine(&self, q: NodeOpt<'pg>, stack: &[NodeOpt<'pg>], join: NodeOpt<'pg>) -> Result<bool, SiftError> {
        run_left_spine_ok(
            &mut LeftHost { cx: None },
            u64_p(q.node()),
            &stack.iter().map(|n| u64_p(n.node())).collect::<Vec<_>>(),
            u64_p(join.node()),
        )
    }
    fn fold_constants(&self, a: NodeOpt<'pg>, depth: i32) -> Result<Option<NodeOpt<'pg>>, SiftError> {
        let (ok, folded) = super::fold::fold_expression(a, 2, depth)?;
        Ok(ok.then_some(folded))
    }
    fn true_const(&self, a: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(super::engines::rewrite_const(a)?[3] != 0)
    }
}
#[derive(Debug)]
pub struct ReadersRaiseOut<'pg> {
    pub ok: bool,
    pub copies: i32,
    pub serial_append: bool,
    pub full_join_order: bool,
    pub keep_mat: bool,
    pub mat_barriers: NodeOpt<'pg>,
    pub fence_rtes: NodeOpt<'pg>,
    pub deferred_fence_rtes: NodeOpt<'pg>,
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
fn run_try_one<'pg>(
    top: NodeOpt<'pg>,
    cte: NodeOpt<'pg>,
    owner: NodeOpt<'pg>,
    body: NodeOpt<'pg>,
    raising: NodeOpt<'pg>,
    folded: NodeOpt<'pg>,
    rest: bool,
    where_r: bool,
    folded_cache: NodeOpt<'pg>,
    safe_queries: NodeOpt<'pg>,
    parents_tf: NodeOpt<'pg>,
    indim: bool,
    max_copies: i32,
    sflags: u32,
    has_fj_out: bool,
    want_mb: bool,
    want_fr: bool,
    want_dr: bool,
) -> Result<ReadersRaiseOut<'pg>, SiftError> {
    let rc: Vec<i32> = p_bms_members(raising).into_iter().map(|x| x as i32).collect();
    let max_steps = snapshot::plan_limits().cte_steps;
    let name_ptr = super::leaf::node_name(cte);
    let host = ReadHost {
        owner,
        body,
        name_ptr,
        name_str: cstr_string(name_ptr),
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
    let mut eng =
        ReadEngine::new(max_steps, max_copies, fd_get(cte.node(), FD_CTE_REFCOUNT) as i32, &rc, sflags, owner, body);
    let (ok, copies, serial_append, fj_order, keep_mat, fold_inputs) = eng.run_try_readers(&host, top, has_fj_out)?;
    let mut st = host.st.into_inner();
    let mat_barriers = if keep_mat && want_mb {
        for fi in fold_inputs {
            st.mat_barriers = expressions::append_unique(st.mat_barriers, fi)?;
        }
        st.mat_barriers
    } else {
        p_list_free(st.mat_barriers.node());
        None
    };
    let fence_rtes = keep_or_free(st.fence_rtes, ok && want_fr);
    let deferred_fence_rtes = keep_or_free(st.deferred_fence_rtes, ok && want_dr);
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
        mat_barriers,
        fence_rtes,
        deferred_fence_rtes,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn run_cte_readers_raise_alike_rs<'pg>(
    top: NodeOpt<'pg>,
    owner: NodeOpt<'pg>,
    cte: NodeOpt<'pg>,
    folded_cache: NodeOpt<'pg>,
    proof: u32,
    max_copies: i32,
    safe_queries: NodeOpt<'pg>,
    force_where_raises: bool,
    has_fj_out: bool,
    want_mb: bool,
    want_fr: bool,
    want_dr: bool,
) -> Result<ReadersRaiseOut<'pg>, SiftError> {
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
        mat_barriers: None,
        fence_rtes: None,
        deferred_fence_rtes: None,
    };
    if cb.ok {
        let raising = super::leaf::p_i32s_to_bms(&cb.raising)?;
        let folded = super::leaf::p_i32s_to_bms(&cb.folded)?;
        let qb = raising.is_none() && !cb.where_raises && !cb.rest;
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
                raising,
                folded,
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
        p_bms_free(raising.node());
        p_bms_free(folded.node());
    }
    p_list_free(parents_tf.node());
    Ok(res)
}
