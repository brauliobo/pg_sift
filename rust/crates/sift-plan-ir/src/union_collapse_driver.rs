//! Host-trait drivers for UNION ALL CTE collapse and union scan safety
//! (`src/agg/plan/union_collapse.c`).

use crate::pg_ast::{
    PG_JOIN_INNER, PG_NODE_JOIN_EXPR, PG_NODE_QUERY, PG_NODE_RANGE_TBL_REF, PG_Q_HAS_AGGS,
    PG_Q_HAS_CTES, PG_Q_HAS_DISTINCT, PG_Q_HAS_GROUP_CLAUSE, PG_Q_HAS_GSETS, PG_Q_HAS_HAVING,
    PG_Q_HAS_LIMIT, PG_Q_HAS_MOD_CTE, PG_Q_HAS_OFFSET, PG_Q_HAS_PERMINFOS, PG_Q_HAS_ROW_SEC,
    PG_Q_HAS_ROWMARKS, PG_Q_HAS_SORT, PG_Q_HAS_SRFS, PG_Q_HAS_SUBLINKS, PG_Q_HAS_WINDOW,
    PG_Q_SELECT, PG_RTE_CTE, PG_RTE_FOREIGN_TABLE, PG_RTE_RELATION, PG_RTE_SEC_BARRIER,
    PG_RTE_SEC_QUALS, PG_RTE_SELF_REF, PG_RTE_SUBQUERY, PG_RTE_TABLESAMPLE, PgAstRead, PgPtr,
    collect_child_queries, list_ptrs,
};
use crate::union_collapse::{
    BranchQualInput, CollapseMode, CommonQualFlags, ConstRangeIsEmptyArgs, MergeArmColFlags,
    MergeColStrategy, ParsedArmBranch, const_range_is_empty, eval_raising_filter_safe,
    parse_arm_branch, partition_common_quals, plan_guarded_quals, plan_merge_column,
    range_type_for_type, select_collapse_mode,
};

/// Key metadata resolved on the first matching branch qual of a union collapse.
#[derive(Copy, Clone, Debug, Default)]
pub struct UcKeyInfo {
    pub key_var: PgPtr,
    pub key_varno: u32,
    pub key_type: u32,
    pub key_coll: u32,
    pub btree_opf: u32,
    pub eq_op: u32,
    pub lt_op: u32,
    pub le_op: u32,
    pub gt_op: u32,
    pub ge_op: u32,
    pub range_type: u32,
}

/// Extracted properties of one scan plan node for `sift_agg_union_scans_safe`.
#[derive(Clone, Debug, Default)]
pub struct UcPlanScan {
    pub is_scan_node: bool,
    pub is_agg_scan_excl_join_filter: bool,
    pub in_raising_relations: bool,
    pub has_ext_param: bool,
    pub qual_raises: Vec<bool>,
}

/// Host abstraction over PostgreSQL AST nodes for `union_collapse.c`.
pub trait UnionCollapseHost: PgAstRead {
    fn list_append_unique_oid(&mut self, list: PgPtr, oid: u32) -> Result<PgPtr, Self::Error>;

    fn collect_union_arms(&mut self, q: PgPtr, nrtes: i32) -> Result<Vec<PgPtr>, Self::Error>;
    fn arm_conjuncts(&mut self, arm_q: PgPtr) -> Result<Vec<PgPtr>, Self::Error>;
    fn first_input_quiet(
        &mut self,
        first_arm: PgPtr,
        parents_with_q: &[PgPtr],
    ) -> Result<bool, Self::Error>;
    fn arm_perminfos_equal(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, Self::Error>;
    fn setop_ncols(&self, setop: PgPtr) -> usize;
    fn setop_col_is_date(&self, setop: PgPtr, col: usize) -> bool;

    fn inspect_branch_qual(
        &mut self,
        arm_q: PgPtr,
        qual: PgPtr,
        key: &mut UcKeyInfo,
    ) -> Result<(BranchQualInput, PgPtr), Self::Error>;

    fn build_range_val(
        &mut self,
        key: &UcKeyInfo,
        branch: &ParsedArmBranch,
        rhs0: PgPtr,
        rhs1: PgPtr,
    ) -> Result<(PgPtr, bool), Self::Error>;

    fn inspect_common_qual(
        &mut self,
        parents_with_q: &[PgPtr],
        first_arm: PgPtr,
        qual: PgPtr,
        fact_rti: u32,
        inner_sources_all: bool,
    ) -> Result<CommonQualFlags, Self::Error>;

    fn fact_rel_info(&mut self, arm: PgPtr, fact_rti: u32) -> Result<(u32, bool), Self::Error>;
    fn query_own_aggs_may_raise(&mut self, q: PgPtr) -> Result<bool, Self::Error>;
    fn rel_exact_bounded(
        &mut self,
        raising_rel: u32,
        fact_rti: u32,
        first_arm: PgPtr,
        top: PgPtr,
    ) -> Result<bool, Self::Error>;

    fn jointree_has_var(&mut self, jt: PgPtr, rti: u32, attno: i16) -> Result<bool, Self::Error>;

    fn inspect_merge_col(
        &mut self,
        arms: &[PgPtr],
        setop: PgPtr,
        col: usize,
        parents_with_q: &[PgPtr],
        is_date: bool,
    ) -> Result<(Vec<MergeArmColFlags>, bool, bool), Self::Error>;

    fn emit_collapsed_body(
        &mut self,
        q: PgPtr,
        setop: PgPtr,
        arms: &[PgPtr],
        arm_quals: &[Vec<PgPtr>],
        arm_rhs: &[(PgPtr, PgPtr)],
        branches: &[ParsedArmBranch],
        mode: CollapseMode,
        key: &UcKeyInfo,
        common_quals: &[PgPtr],
        quiet_indices: &[u32],
        guard_indices: &[u32],
        has_raising: bool,
        raising_idx: u32,
        col_strategies: &[(MergeColStrategy, u32)],
        has_sublinks: bool,
    ) -> Result<PgPtr, Self::Error>;

    fn set_cte_query(&mut self, cte: PgPtr, body: PgPtr);
    fn add_cte_refcount(&mut self, cte: PgPtr, delta: i32);
    fn collect_plan_scans(
        &mut self,
        stmt: PgPtr,
        relations: PgPtr,
        baseline: bool,
    ) -> Result<Vec<UcPlanScan>, Self::Error>;
}

struct WalkState {
    parents: Vec<PgPtr>,
    raising_rels: PgPtr,
    changed: bool,
    checked_aggs: bool,
    aggs_raise: bool,
    exact_safe: bool,
}

fn inner_sources<H: UnionCollapseHost>(host: &mut H, n: PgPtr) -> Result<bool, H::Error> {
    host.check_stack_and_int()?;
    match host.node_kind(n) {
        PG_NODE_RANGE_TBL_REF => Ok(true),
        PG_NODE_JOIN_EXPR => {
            let ji = host.join_info(n);
            Ok(ji.jtype == PG_JOIN_INNER
                && inner_sources(host, ji.a)?
                && inner_sources(host, ji.b)?)
        }
        _ => Ok(false),
    }
}

fn all_from_inner_sources<H: UnionCollapseHost>(
    host: &mut H,
    jointree: PgPtr,
) -> Result<bool, H::Error> {
    let fromlist = host.join_info(jointree).a;
    for i in 0..host.list_len(fromlist) {
        if !inner_sources(host, host.list_nth(fromlist, i))? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn tree_aggs_may_raise<H: UnionCollapseHost>(host: &mut H, q: PgPtr) -> Result<bool, H::Error> {
    if q.is_none() {
        return Ok(false);
    }
    host.check_stack_and_int()?;
    let qi = host.query_info(q);
    if (qi.flags & PG_Q_HAS_AGGS) != 0 && host.query_own_aggs_may_raise(q)? {
        return Ok(true);
    }
    for child in collect_child_queries(host, q, true)? {
        if tree_aggs_may_raise(host, child)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn cte_col_in_outer_quals<H: UnionCollapseHost>(
    host: &mut H,
    q: PgPtr,
    ctename: &str,
    attno: i16,
    depth: i32,
) -> Result<bool, H::Error> {
    if q.is_none() {
        return Ok(false);
    }
    host.check_stack_and_int()?;
    let cur_depth = depth + 1;
    let qi = host.query_info(q);
    for (i, ptr) in list_ptrs(host, qi.rtable).into_iter().enumerate() {
        let rte = host.rte_info(ptr);
        if rte.kind == PG_RTE_CTE
            && (rte.flags & PG_RTE_SELF_REF) == 0
            && rte.ctelevelsup as i32 == cur_depth
            && rte.ctename == ctename
            && qi.jointree.is_some()
            && host.jointree_has_var(qi.jointree, (i + 1) as u32, attno)?
        {
            return Ok(true);
        }
    }
    for i in 0..host.list_len(qi.ctes) {
        let cte = host.cte_info(host.list_nth(qi.ctes, i));
        if cte.ctequery.is_some()
            && host.node_kind(cte.ctequery) == PG_NODE_QUERY
            && cte_col_in_outer_quals(host, cte.ctequery, ctename, attno, cur_depth)?
        {
            return Ok(true);
        }
    }
    for i in 0..host.list_len(qi.rtable) {
        let rte = host.rte_info(host.list_nth(qi.rtable, i));
        if rte.kind == PG_RTE_SUBQUERY
            && rte.subquery.is_some()
            && cte_col_in_outer_quals(host, rte.subquery, ctename, attno, cur_depth)?
        {
            return Ok(true);
        }
    }
    for sub_q in host.collect_sublink_queries(q)? {
        if cte_col_in_outer_quals(host, sub_q, ctename, attno, cur_depth)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn check_matching_inputs<H: UnionCollapseHost>(
    host: &mut H,
    arms: &[PgPtr],
    parents_with_q: &[PgPtr],
) -> Result<bool, H::Error> {
    let first = arms[0];
    let fqi = host.query_info(first);
    let ffrom = host.join_info(fqi.jointree).a;
    for i in 0..host.list_len(fqi.rtable) {
        let r = host.rte_info(host.list_nth(fqi.rtable, i));
        if (r.flags & (PG_RTE_SEC_QUALS | PG_RTE_TABLESAMPLE | PG_RTE_SEC_BARRIER)) != 0
            || (r.kind == PG_RTE_RELATION && (r.flags & PG_RTE_FOREIGN_TABLE) != 0)
        {
            return Ok(false);
        }
    }
    for &aq in arms {
        let aqi = host.query_info(aq);
        let afrom = host.join_info(aqi.jointree).a;
        if !host.equal(aqi.rtable, fqi.rtable)?
            || !host.arm_perminfos_equal(aq, first)?
            || !host.equal(afrom, ffrom)?
        {
            return Ok(false);
        }
    }
    host.first_input_quiet(first, parents_with_q)
}

fn collapse_union_query<H: UnionCollapseHost>(
    host: &mut H,
    q: PgPtr,
    ctename: &str,
    w: &mut WalkState,
) -> Result<Option<(PgPtr, u32)>, H::Error> {
    let qi = host.query_info(q);
    let nrtes = host.list_len(qi.rtable);
    let disqual = PG_Q_HAS_AGGS
        | PG_Q_HAS_GROUP_CLAUSE
        | PG_Q_HAS_GSETS
        | PG_Q_HAS_HAVING
        | PG_Q_HAS_WINDOW
        | PG_Q_HAS_SRFS
        | PG_Q_HAS_DISTINCT
        | PG_Q_HAS_SORT
        | PG_Q_HAS_LIMIT
        | PG_Q_HAS_OFFSET
        | PG_Q_HAS_CTES
        | PG_Q_HAS_ROWMARKS
        | PG_Q_HAS_MOD_CTE
        | PG_Q_HAS_ROW_SEC
        | PG_Q_HAS_PERMINFOS;
    if qi.setops.is_none()
        || (qi.flags & PG_Q_SELECT) == 0
        || qi.jointree.is_none()
        || (qi.flags & disqual) != 0
        || nrtes < 2
    {
        return Ok(None);
    }
    let jt = host.join_info(qi.jointree);
    if host.list_len(jt.a) != 0 || jt.quals.is_some() {
        return Ok(None);
    }

    let arms = host.collect_union_arms(q, nrtes as i32)?;
    if arms.len() != nrtes {
        return Ok(None);
    }

    let mut stack = w.parents.clone();
    stack.push(q);
    if !check_matching_inputs(host, &arms, &stack)? {
        return Ok(None);
    }

    let ncols = host.setop_ncols(qi.setops);
    let mut raw_arm_quals = Vec::with_capacity(arms.len());
    let mut uniq_quals: Vec<PgPtr> = Vec::new();
    let mut arm_qids: Vec<Vec<u32>> = Vec::with_capacity(arms.len());
    for &aq in &arms {
        let qs = host.arm_conjuncts(aq)?;
        let mut ids = Vec::with_capacity(qs.len());
        for &qn in &qs {
            let mut found = None;
            for (idx, &uq) in uniq_quals.iter().enumerate() {
                if host.equal(uq, qn)? {
                    found = Some(idx as u32);
                    break;
                }
            }
            let id = match found {
                Some(i) => i,
                None => {
                    let i = uniq_quals.len() as u32;
                    uniq_quals.push(qn);
                    i
                }
            };
            ids.push(id);
        }
        raw_arm_quals.push(qs);
        arm_qids.push(ids);
    }

    let (common_ids, resid_positions) = partition_common_quals(&arm_qids);
    let common_quals: Vec<PgPtr> = common_ids
        .iter()
        .map(|&id| uniq_quals[id as usize])
        .collect();
    let mut arm_resids: Vec<Vec<PgPtr>> = Vec::with_capacity(arms.len());
    for (i, pos_list) in resid_positions.iter().enumerate() {
        arm_resids.push(
            pos_list
                .iter()
                .map(|&p| raw_arm_quals[i][p as usize])
                .collect(),
        );
    }

    let mut key = UcKeyInfo::default();
    let mut branches = Vec::with_capacity(arms.len());
    let mut arm_rhs = Vec::with_capacity(arms.len());
    let mut has_sublinks = false;
    for (i, &aq) in arms.iter().enumerate() {
        let aqi = host.query_info(aq);
        if host.list_len(aqi.tlist) != ncols {
            return Ok(None);
        }
        let rqs = &arm_resids[i];
        if rqs.is_empty() || rqs.len() > 2 {
            return Ok(None);
        }
        let mut qinputs = Vec::with_capacity(rqs.len());
        let mut rhs_pair = (PgPtr::default(), PgPtr::default());
        for (j, &rq) in rqs.iter().enumerate() {
            let (bqi, rhs) = host.inspect_branch_qual(aq, rq, &mut key)?;
            if key.key_type != 0 && key.range_type == 0 {
                key.range_type = range_type_for_type(key.key_type);
            }
            if j == 0 {
                rhs_pair.0 = rhs;
            } else {
                rhs_pair.1 = rhs;
            }
            qinputs.push(bqi);
        }
        let Some(parsed) = parse_arm_branch(&qinputs, key.key_type, key.range_type) else {
            return Ok(None);
        };
        branches.push(parsed);
        arm_rhs.push(rhs_pair);
        has_sublinks |= (aqi.flags & PG_Q_HAS_SUBLINKS) != 0;
    }

    let mode = select_collapse_mode(
        &branches,
        key.range_type != 0,
        key.ge_op != 0,
        key.gt_op != 0,
        key.le_op != 0,
        key.lt_op != 0,
    );
    if mode == CollapseMode::Reject {
        return Ok(None);
    }

    if mode == CollapseMode::RangeValues {
        let mut has_rows = false;
        for (i, b) in branches.iter().enumerate() {
            let (_, non_empty) = host.build_range_val(&key, b, arm_rhs[i].0, arm_rhs[i].1)?;
            has_rows |= non_empty;
        }
        if !has_rows {
            return Ok(None);
        }
    }

    let first = arms[0];
    let first_jt = host.query_info(first).jointree;
    let all_inner = all_from_inner_sources(host, first_jt)?;
    let (fact_relid, fact_part_or_inh) = host.fact_rel_info(first, key.key_varno)?;
    let mut cflags = Vec::with_capacity(common_quals.len());
    for &cq in &common_quals {
        cflags.push(host.inspect_common_qual(&stack, first, cq, key.key_varno, all_inner)?);
    }
    let gplan = plan_guarded_quals(&cflags, fact_part_or_inh);
    if !gplan.ok {
        return Ok(None);
    }
    let mut raising_rel = if gplan.has_raising { fact_relid } else { 0 };
    if raising_rel != 0 {
        let top = w.parents[0];
        if !w.checked_aggs {
            w.aggs_raise = tree_aggs_may_raise(host, top)?;
            w.checked_aggs = true;
        }
        let exact_bounded = if w.aggs_raise || gplan.need_exact {
            host.rel_exact_bounded(raising_rel, key.key_varno, first, top)?
        } else {
            false
        };
        let (safe, exact_safe) =
            eval_raising_filter_safe(w.aggs_raise, gplan.need_exact, exact_bounded);
        if !safe {
            return Ok(None);
        }
        if exact_safe {
            raising_rel = 0;
            w.exact_safe = true;
        }
    }

    let owner = w.parents.last().copied().unwrap_or_default();
    let nt = host.list_len(qi.tlist);
    if nt != ncols {
        return Ok(None);
    }
    let mut col_strats = Vec::with_capacity(ncols);
    for col in 0..ncols {
        let is_date = host.setop_col_is_date(qi.setops, col);
        let (mflags, arm0_raises, day_shift_ok) =
            host.inspect_merge_col(&arms, qi.setops, col, &stack, is_date)?;
        let all_eq = mflags
            .iter()
            .all(|m| !m.resjunk && m.type_ok && m.eq_to_arm0);
        let in_outer = if all_eq && arm0_raises {
            if owner.is_none() || ctename.is_empty() {
                true
            } else {
                cte_col_in_outer_quals(host, owner, ctename, (col + 1) as i16, -1)?
            }
        } else {
            false
        };
        let strat = plan_merge_column(&mflags, arm0_raises, in_outer, is_date, day_shift_ok);
        if strat == MergeColStrategy::Reject {
            return Ok(None);
        }
        let wrap_arm = match strat {
            MergeColStrategy::IntervalShiftValues { wrapper_arm } => wrapper_arm,
            _ => 0,
        };
        col_strats.push((strat, wrap_arm));
    }

    let body = host.emit_collapsed_body(
        q,
        qi.setops,
        &arms,
        &arm_resids,
        &arm_rhs,
        &branches,
        mode,
        &key,
        &common_quals,
        &gplan.quiet_indices,
        &gplan.guard_indices,
        gplan.has_raising,
        gplan.raising_idx,
        &col_strats,
        has_sublinks,
    )?;
    if body.is_none() {
        return Ok(None);
    }
    Ok(Some((body, raising_rel)))
}

fn adjust_cte_refs<H: UnionCollapseHost>(
    host: &mut H,
    q: PgPtr,
    parents: &mut Vec<PgPtr>,
    ref_depth: usize,
    delta: i32,
) -> Result<(), H::Error> {
    if q.is_none() {
        return Ok(());
    }
    host.check_stack_and_int()?;
    parents.push(q);
    let qi = host.query_info(q);
    for i in 0..host.list_len(qi.rtable) {
        let rte = host.rte_info(host.list_nth(qi.rtable, i));
        if rte.kind == PG_RTE_CTE && (rte.flags & PG_RTE_SELF_REF) == 0 {
            let level = (parents.len() as isize) - 1 - (rte.ctelevelsup as isize);
            if level >= 0 && (level as usize) < ref_depth {
                let owner = parents[level as usize];
                let ctes = host.query_info(owner).ctes;
                for j in 0..host.list_len(ctes) {
                    let cte = host.list_nth(ctes, j);
                    if host.cte_info(cte).name == rte.ctename {
                        host.add_cte_refcount(cte, delta);
                        break;
                    }
                }
            }
        } else if rte.kind == PG_RTE_SUBQUERY && rte.subquery.is_some() {
            adjust_cte_refs(host, rte.subquery, parents, ref_depth, delta)?;
        }
    }
    for i in 0..host.list_len(qi.ctes) {
        let cte = host.cte_info(host.list_nth(qi.ctes, i));
        if cte.ctequery.is_some() && host.node_kind(cte.ctequery) == PG_NODE_QUERY {
            adjust_cte_refs(host, cte.ctequery, parents, ref_depth, delta)?;
        }
    }
    for sub_q in host.collect_sublink_queries(q)? {
        adjust_cte_refs(host, sub_q, parents, ref_depth, delta)?;
    }
    parents.pop();
    Ok(())
}

fn walk_union_ctes<H: UnionCollapseHost>(
    host: &mut H,
    q: PgPtr,
    w: &mut WalkState,
) -> Result<(), H::Error> {
    if q.is_none() {
        return Ok(());
    }
    host.check_stack_and_int()?;
    w.parents.push(q);
    let qi = host.query_info(q);
    for i in 0..host.list_len(qi.ctes) {
        let cte_ptr = host.list_nth(qi.ctes, i);
        let cte = host.cte_info(cte_ptr);
        if cte.recursive
            || cte.refcount == 0
            || cte.ctequery.is_none()
            || host.node_kind(cte.ctequery) != PG_NODE_QUERY
        {
            continue;
        }
        if let Some((body, raising_rel)) = collapse_union_query(host, cte.ctequery, &cte.name, w)? {
            let ref_depth = w.parents.len();
            adjust_cte_refs(host, cte.ctequery, &mut w.parents, ref_depth, -1)?;
            adjust_cte_refs(host, body, &mut w.parents, ref_depth, 1)?;
            host.set_cte_query(cte_ptr, body);
            w.changed = true;
            if raising_rel != 0 {
                w.raising_rels = host.list_append_unique_oid(w.raising_rels, raising_rel)?;
            }
        }
    }
    for child in collect_child_queries(host, q, true)? {
        walk_union_ctes(host, child, w)?;
    }
    w.parents.pop();
    Ok(())
}

/// Runs `sift_agg_union_cte_collapse`, returning `(changed, raising_rels, exact_safe)`.
pub fn run_union_cte_collapse<H: UnionCollapseHost>(
    host: &mut H,
    parse: PgPtr,
) -> Result<(bool, PgPtr, bool), H::Error> {
    let mut w = WalkState {
        parents: Vec::new(),
        raising_rels: PgPtr::default(),
        changed: false,
        checked_aggs: false,
        aggs_raise: false,
        exact_safe: false,
    };
    walk_union_ctes(host, parse, &mut w)?;
    Ok((w.changed, w.raising_rels, w.exact_safe))
}

#[derive(Debug)]
pub struct CheckConstRangeEmptyArgs {
    pub key_type: u32,
    pub has_lo: bool,
    pub lo_inc: bool,
    pub lo_val: i64,
    pub has_hi: bool,
    pub hi_inc: bool,
    pub hi_val: i64,
    pub cmp_result: i32,
}
/// Exposes `const_range_is_empty` for range-bound verification.
pub const fn check_const_range_empty(
    CheckConstRangeEmptyArgs {
        key_type,
        has_lo,
        lo_inc,
        lo_val,
        has_hi,
        hi_inc,
        hi_val,
        cmp_result,
    }: CheckConstRangeEmptyArgs,
) -> bool {
    const_range_is_empty(ConstRangeIsEmptyArgs {
        key_type,
        has_lo,
        lo_inc,
        lo_val,
        has_hi,
        hi_inc,
        hi_val,
        cmp_result,
    })
}
