//! Host-trait drivers for UNION ALL CTE collapse and union scan safety
//! (`src/agg/plan/union_collapse.c`).

use crate::pg_ast::{
    AstResult, Node, Nodes, PG_JOIN_INNER, PG_NODE_JOIN_EXPR, PG_NODE_QUERY, PG_NODE_RANGE_TBL_REF, PG_Q_HAS_AGGS,
    PG_Q_HAS_CTES, PG_Q_HAS_DISTINCT, PG_Q_HAS_GROUP_CLAUSE, PG_Q_HAS_GSETS, PG_Q_HAS_HAVING, PG_Q_HAS_LIMIT,
    PG_Q_HAS_MOD_CTE, PG_Q_HAS_OFFSET, PG_Q_HAS_PERMINFOS, PG_Q_HAS_ROW_SEC, PG_Q_HAS_ROWMARKS, PG_Q_HAS_SORT,
    PG_Q_HAS_SRFS, PG_Q_HAS_SUBLINKS, PG_Q_HAS_WINDOW, PG_Q_SELECT, PG_RTE_CTE, PG_RTE_FOREIGN_TABLE, PG_RTE_RELATION,
    PG_RTE_SEC_BARRIER, PG_RTE_SEC_QUALS, PG_RTE_SELF_REF, PG_RTE_SUBQUERY, PG_RTE_TABLESAMPLE, PgAstRead, Predicate,
    collect_child_queries,
};
use crate::union_collapse::{
    BranchQualInput, CollapseMode, CommonQualFlags, MergeArmColFlags, MergeColStrategy, ParsedArmBranch,
    const_range_is_empty, eval_raising_filter_safe, parse_arm_branch, partition_common_quals, plan_guarded_quals,
    plan_merge_column, range_type_for_type, select_collapse_mode,
};

/// Key metadata resolved on the first matching branch qual of a union collapse.
#[derive(Copy, Clone, Debug, Default)]
pub struct UcKeyInfo<N> {
    pub key_var: N,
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

/// Host abstraction over PostgreSQL AST nodes for `union_collapse.c`.
pub trait UnionCollapseHost: PgAstRead {
    fn list_append_unique_oid(&mut self, list: Node<Self>, oid: u32) -> AstResult<Self, Node<Self>>;

    fn collect_union_arms(&mut self, q: Node<Self>, nrtes: i32) -> AstResult<Self, Nodes<Self>>;
    fn arm_conjuncts(&mut self, arm_q: Node<Self>) -> AstResult<Self, Nodes<Self>>;
    fn first_input_quiet(&mut self, first_arm: Node<Self>, parents_with_q: &[Node<Self>]) -> Predicate<Self>;
    fn arm_perminfos_equal(&mut self, a: Node<Self>, b: Node<Self>) -> Predicate<Self>;
    fn setop_ncols(&self, setop: Node<Self>) -> usize;
    fn setop_col_is_date(&self, setop: Node<Self>, col: usize) -> bool;

    fn inspect_branch_qual(
        &mut self,
        arm_q: Node<Self>,
        qual: Node<Self>,
        key: &mut UcKeyInfo<Node<Self>>,
    ) -> AstResult<Self, (BranchQualInput, Node<Self>)>;

    fn build_range_val(
        &mut self,
        key: &UcKeyInfo<Node<Self>>,
        branch: &ParsedArmBranch,
        rhs0: Node<Self>,
        rhs1: Node<Self>,
    ) -> AstResult<Self, (Node<Self>, bool)>;

    fn inspect_common_qual(
        &mut self,
        parents_with_q: &[Node<Self>],
        first_arm: Node<Self>,
        qual: Node<Self>,
        fact_rti: u32,
        inner_sources_all: bool,
    ) -> AstResult<Self, CommonQualFlags>;

    fn fact_rel_info(&mut self, arm: Node<Self>, fact_rti: u32) -> AstResult<Self, (u32, bool)>;
    fn query_own_aggs_may_raise(&mut self, q: Node<Self>) -> Predicate<Self>;
    fn rel_exact_bounded(
        &mut self,
        raising_rel: u32,
        fact_rti: u32,
        first_arm: Node<Self>,
        top: Node<Self>,
    ) -> Predicate<Self>;

    fn jointree_has_var(&mut self, jt: Node<Self>, rti: u32, attno: i16) -> Predicate<Self>;

    fn inspect_merge_col(
        &mut self,
        arms: &[Node<Self>],
        setop: Node<Self>,
        col: usize,
        parents_with_q: &[Node<Self>],
        is_date: bool,
    ) -> AstResult<Self, (Vec<MergeArmColFlags>, bool, bool)>;

    fn emit_collapsed_body(
        &mut self,
        q: Node<Self>,
        setop: Node<Self>,
        arms: &[Node<Self>],
        arm_quals: &[Nodes<Self>],
        arm_rhs: &[(Node<Self>, Node<Self>)],
        branches: &[ParsedArmBranch],
        mode: CollapseMode,
        key: &UcKeyInfo<Node<Self>>,
        common_quals: &[Node<Self>],
        quiet_indices: &[u32],
        guard_indices: &[u32],
        has_raising: bool,
        raising_idx: u32,
        col_strategies: &[(MergeColStrategy, u32)],
        has_sublinks: bool,
    ) -> AstResult<Self, Node<Self>>;

    fn set_cte_query(&mut self, cte: Node<Self>, body: Node<Self>);
    fn add_cte_refcount(&mut self, cte: Node<Self>, delta: i32);
}

struct WalkState<N> {
    parents: Vec<N>,
    raising_rels: N,
    changed: bool,
    checked_aggs: bool,
    aggs_raise: bool,
    exact_safe: bool,
}

fn inner_sources<H: UnionCollapseHost>(host: &mut H, n: Node<H>) -> Predicate<H> {
    host.check_stack_and_int()?;
    match host.node_kind(n) {
        PG_NODE_RANGE_TBL_REF => Ok(true),
        PG_NODE_JOIN_EXPR => {
            let ji = host.join_info(n);
            Ok(ji.jtype == PG_JOIN_INNER && inner_sources(host, ji.a)? && inner_sources(host, ji.b)?)
        }
        _ => Ok(false),
    }
}

fn all_from_inner_sources<H: UnionCollapseHost>(host: &mut H, jointree: Node<H>) -> Predicate<H> {
    let fromlist = host.join_info(jointree).a;
    for item in host.list_items(fromlist) {
        if !inner_sources(host, item)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn tree_aggs_may_raise<H: UnionCollapseHost>(host: &mut H, q: Node<H>) -> Predicate<H> {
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
    q: Node<H>,
    ctename: &str,
    attno: i16,
    depth: i32,
) -> Predicate<H> {
    if q.is_none() {
        return Ok(false);
    }
    host.check_stack_and_int()?;
    let cur_depth = depth + 1;
    let qi = host.query_info(q);
    for (i, ptr) in host.list_items(qi.rtable).into_iter().enumerate() {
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
    for item in host.list_items(qi.ctes) {
        let cte = host.cte_info(item);
        if cte.ctequery.is_some()
            && host.node_kind(cte.ctequery) == PG_NODE_QUERY
            && cte_col_in_outer_quals(host, cte.ctequery, ctename, attno, cur_depth)?
        {
            return Ok(true);
        }
    }
    for item in host.list_items(qi.rtable) {
        let rte = host.rte_info(item);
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
    arms: &[Node<H>],
    parents_with_q: &[Node<H>],
) -> Predicate<H> {
    let first = arms[0];
    let fqi = host.query_info(first);
    let ffrom = host.join_info(fqi.jointree).a;
    for item in host.list_items(fqi.rtable) {
        let r = host.rte_info(item);
        if (r.flags & (PG_RTE_SEC_QUALS | PG_RTE_TABLESAMPLE | PG_RTE_SEC_BARRIER)) != 0
            || (r.kind == PG_RTE_RELATION && (r.flags & PG_RTE_FOREIGN_TABLE) != 0)
        {
            return Ok(false);
        }
    }
    for &aq in arms {
        let aqi = host.query_info(aq);
        let afrom = host.join_info(aqi.jointree).a;
        if !host.equal(aqi.rtable, fqi.rtable)? || !host.arm_perminfos_equal(aq, first)? || !host.equal(afrom, ffrom)? {
            return Ok(false);
        }
    }
    host.first_input_quiet(first, parents_with_q)
}

fn collapse_union_query<H: UnionCollapseHost>(
    host: &mut H,
    q: Node<H>,
    ctename: &str,
    w: &mut WalkState<Node<H>>,
) -> AstResult<H, Option<(Node<H>, u32)>> {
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
    let mut uniq_quals: Nodes<H> = Vec::new();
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
    let common_quals: Nodes<H> = common_ids.iter().map(|&id| uniq_quals[id as usize]).collect();
    let mut arm_resids: Vec<Nodes<H>> = Vec::with_capacity(arms.len());
    for (i, pos_list) in resid_positions.iter().enumerate() {
        arm_resids.push(pos_list.iter().map(|&p| raw_arm_quals[i][p as usize]).collect());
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
        let mut rhs_pair = (None, None);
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
    let cflags: Vec<_> = (&common_quals)
        .into_iter()
        .map(|&cq| Ok(host.inspect_common_qual(&stack, first, cq, key.key_varno, all_inner)?))
        .collect::<Result<_, _>>()?;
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
        let (safe, exact_safe) = eval_raising_filter_safe(w.aggs_raise, gplan.need_exact, exact_bounded);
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
        let (mflags, arm0_raises, day_shift_ok) = host.inspect_merge_col(&arms, qi.setops, col, &stack, is_date)?;
        let all_eq = mflags.iter().all(|m| !m.resjunk && m.type_ok && m.eq_to_arm0);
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
    q: Node<H>,
    parents: &mut Nodes<H>,
    ref_depth: usize,
    delta: i32,
) -> AstResult<H, ()> {
    if q.is_none() {
        return Ok(());
    }
    host.check_stack_and_int()?;
    parents.push(q);
    let qi = host.query_info(q);
    for item in host.list_items(qi.rtable) {
        let rte = host.rte_info(item);
        if rte.kind == PG_RTE_CTE && (rte.flags & PG_RTE_SELF_REF) == 0 {
            let level = (parents.len() as isize) - 1 - (rte.ctelevelsup as isize);
            if level >= 0 && (level as usize) < ref_depth {
                let owner = parents[level as usize];
                let ctes = host.query_info(owner).ctes;
                for cte in host.list_items(ctes) {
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
    for item in host.list_items(qi.ctes) {
        let cte = host.cte_info(item);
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

fn walk_union_ctes<H: UnionCollapseHost>(host: &mut H, q: Node<H>, w: &mut WalkState<Node<H>>) -> AstResult<H, ()> {
    if q.is_none() {
        return Ok(());
    }
    host.check_stack_and_int()?;
    w.parents.push(q);
    let qi = host.query_info(q);
    for cte_ptr in host.list_items(qi.ctes) {
        let cte = host.cte_info(cte_ptr);
        if cte.recursive || cte.refcount == 0 || cte.ctequery.is_none() || host.node_kind(cte.ctequery) != PG_NODE_QUERY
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
    parse: Node<H>,
) -> AstResult<H, (bool, Node<H>, bool)> {
    let mut w = WalkState {
        parents: Vec::new(),
        raising_rels: None,
        changed: false,
        checked_aggs: false,
        aggs_raise: false,
        exact_safe: false,
    };
    walk_union_ctes(host, parse, &mut w)?;
    Ok((w.changed, w.raising_rels, w.exact_safe))
}

/// Exposes `const_range_is_empty` for range-bound verification.
pub const fn check_const_range_empty(
    key_type: u32,
    has_lo: bool,
    lo_inc: bool,
    lo_val: i64,
    has_hi: bool,
    hi_inc: bool,
    hi_val: i64,
    cmp_result: i32,
) -> bool {
    const_range_is_empty(key_type, has_lo, lo_inc, lo_val, has_hi, hi_inc, hi_val, cmp_result)
}
