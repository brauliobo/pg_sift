//! Host-trait drivers for `src/agg/plan/flat_rewrite.c` (subselect & LATERAL decorrelation).

use crate::flat_rewrite::{
    AggEmptyKind, KeyEqInput, SubselectDecorKind, check_key_equality, classify_agg_empty, classify_subselect,
    decor_from_eligible, decor_level_eligible, is_flat_level, is_one_table_query, is_topk_tie_type,
};

use crate::pg_ast::{
    AstResult, Node, Nodes, PG_JOIN_INNER, PG_JOIN_LEFT, PG_NODE_FROM_EXPR, PG_NODE_JOIN_EXPR, PG_NODE_RANGE_TBL_REF,
    PG_Q_HAS_AGGS, PG_Q_HAS_GROUP_CLAUSE, PG_Q_HAS_LIMIT, PG_Q_HAS_ROWMARKS, PG_Q_SELECT, PG_RTE_LATERAL,
    PG_RTE_RELATION, PG_RTE_SUBQUERY, PG_RTE_TABLESAMPLE, PgAstRead, Predicate,
};

/// Host abstraction over PostgreSQL AST nodes for `flat_rewrite.c`.
pub trait FlatRewriteHost: PgAstRead {
    fn node_may_raise(&mut self, n: Node<Self>) -> Predicate<Self>;
    fn contain_vars_lvl1(&mut self, n: Node<Self>) -> Predicate<Self>;

    fn inspect_key_eq(&mut self, c: Node<Self>) -> AstResult<Self, (KeyEqInput, Node<Self>, Node<Self>)>;
    fn query_quals_implicit(&mut self, q: Node<Self>) -> AstResult<Self, Nodes<Self>>;
    fn sublink_kind_and_sub(&self, sl: Node<Self>) -> (bool, bool, Node<Self>);
    fn topk_limit(&mut self, s: Node<Self>) -> AstResult<Self, i32>;
    fn count_nonjunk_tlist(&self, tlist: Node<Self>) -> usize;
    fn rel_scannable(&mut self, relid: u32) -> Predicate<Self>;
    fn unique_lookup_ok(&mut self, s: Node<Self>, eqs: Node<Self>) -> Predicate<Self>;
    fn tlist_empty_agg_kind(&mut self, s: Node<Self>) -> AstResult<Self, (bool, bool)>;

    fn copy_ungrouped_subquery(&mut self, sub: Node<Self>) -> AstResult<Self, Node<Self>>;
    fn lateral_empty_defaults_ok(&mut self, q: Node<Self>, lrti: u32, jrti: u32, s: Node<Self>) -> Predicate<Self>;
    fn lateral_keys_in_scope(&mut self, left: Node<Self>, eqs: Node<Self>) -> Predicate<Self>;
    fn is_on_true_const(&self, quals: Node<Self>) -> bool;
    fn emit_decorrelate_lateral(
        &mut self,
        q: Node<Self>,
        lrti: u32,
        join_expr: Node<Self>,
        g: Node<Self>,
        eqs: Node<Self>,
        rest: Node<Self>,
    ) -> AstResult<Self, ()>;
    fn run_decorrelate_level_pass(&mut self, q: Node<Self>, is_flat: bool) -> Predicate<Self>;
}

/// Runs `sift_agg_key_equality`, returning `Some((in_var, out_var))`.
pub fn run_key_equality<H: FlatRewriteHost>(host: &mut H, c: Node<H>) -> AstResult<H, Option<(Node<H>, Node<H>)>> {
    let (input, lv, rv) = host.inspect_key_eq(c)?;
    Ok(check_key_equality(&input).map(|in_left| if in_left { (lv, rv) } else { (rv, lv) }))
}

/// Runs `sift_agg_one_table`.
pub fn run_one_table<H: FlatRewriteHost>(host: &mut H, s: Node<H>) -> Predicate<H> {
    let qi = host.query_info(s);
    let n_rtable = host.list_len(qi.rtable);
    let rte1_ok = if n_rtable == 1 {
        let r = host.rte_info(host.list_nth(qi.rtable, 0));
        r.kind == PG_RTE_RELATION && (r.flags & PG_RTE_TABLESAMPLE) == 0
    } else {
        false
    };
    let jt = host.join_info(qi.jointree);
    let single_rtr = qi.jointree.is_some()
        && host.list_len(jt.a) == 1
        && host.node_kind(host.list_nth(jt.a, 0)) == PG_NODE_RANGE_TBL_REF;
    if !is_one_table_query(qi.flags, n_rtable, rte1_ok, single_rtr, false, false) {
        return Ok(false);
    }
    Ok(!(host.contain_volatile(s)? || host.node_may_raise(jt.quals)?))
}

/// Runs `sift_agg_split_ties`, returning `Some((eqs_list, rest_list))`.
pub fn run_split_ties<H: FlatRewriteHost>(host: &mut H, s: Node<H>) -> AstResult<H, Option<(Node<H>, Node<H>)>> {
    let mut eqs = None;
    let mut rest = None;
    let mut n_eqs = 0usize;
    for c in host.query_quals_implicit(s)? {
        if run_key_equality(host, c)?.is_some() {
            eqs = host.list_append(eqs, c)?;
            n_eqs += 1;
        } else if host.contain_vars_lvl1(c)? {
            return Ok(None);
        } else {
            rest = host.list_append(rest, c)?;
        }
    }
    Ok((n_eqs > 0).then_some((eqs, rest)))
}

fn check_topk_ties<H: FlatRewriteHost>(host: &mut H, s: Node<H>) -> AstResult<H, Option<(Node<H>, Node<H>)>> {
    let Some((eqs, rest)) = run_split_ties(host, s)? else {
        return Ok(None);
    };
    for item in host.list_items(eqs) {
        let Some((inner, _)) = run_key_equality(host, item)? else {
            return Ok(None);
        };
        if !is_topk_tie_type(host.var_info(inner).vartype) {
            return Ok(None);
        }
    }
    Ok(Some((eqs, rest)))
}

/// Classifies a `SubLink` for decorrelation (`decor_subselect`).
pub fn run_decor_subselect<H: FlatRewriteHost>(
    host: &mut H,
    sl: Node<H>,
) -> AstResult<H, Option<(SubselectDecorKind, Node<H>, Node<H>)>> {
    let (is_expr, is_exists, s) = host.sublink_kind_and_sub(sl);
    if s.is_none() {
        return Ok(None);
    }
    let qi = host.query_info(s);
    if is_expr && host.topk_limit(s)? == 1 && host.count_nonjunk_tlist(qi.tlist) == 1 {
        if let Some((eqs, rest)) = check_topk_ties(host, s)? {
            return Ok(Some((SubselectDecorKind::Topk1, eqs, rest)));
        }
        return Ok(None);
    }
    let one_table = run_one_table(host, s)?;
    let has_group = (qi.flags & PG_Q_HAS_GROUP_CLAUSE) != 0;
    let has_aggs = (qi.flags & PG_Q_HAS_AGGS) != 0;
    if !one_table || has_group {
        return Ok(None);
    }
    if is_exists {
        if !has_aggs && let Some((eqs, rest)) = run_split_ties(host, s)? {
            return Ok(Some((SubselectDecorKind::Exists, eqs, rest)));
        }
        return Ok(None);
    }
    let n_tlist = host.list_len(qi.tlist);
    if !is_expr || n_tlist != 1 {
        return Ok(None);
    }
    let Some((eqs, rest)) = run_split_ties(host, s)? else {
        return Ok(None);
    };
    let unique_ok = host.unique_lookup_ok(s, eqs)?;
    let tlist_raises = if unique_ok { false } else { host.node_may_raise(qi.tlist)? };
    let (null_empty, count_empty) =
        if unique_ok || tlist_raises { (false, false) } else { host.tlist_empty_agg_kind(s)? };
    let kind = classify_subselect(
        is_expr,
        is_exists,
        false,
        0,
        false,
        one_table,
        has_group,
        has_aggs,
        n_tlist,
        true,
        unique_ok,
        tlist_raises,
        null_empty,
        count_empty,
    );
    Ok((kind != SubselectDecorKind::Reject).then_some((kind, eqs, rest)))
}

fn check_decor_lateral<H: FlatRewriteHost>(
    host: &mut H,
    q: Node<H>,
    lrti: u32,
    jrti: u32,
    rte_ptr: Node<H>,
) -> AstResult<H, Option<(Node<H>, Node<H>, Node<H>)>> {
    let rte = host.rte_info(rte_ptr);
    if rte.kind != PG_RTE_SUBQUERY || (rte.flags & PG_RTE_LATERAL) == 0 || rte.subquery.is_none() {
        return Ok(None);
    }
    let s = host.copy_ungrouped_subquery(rte.subquery)?;
    let sqi = host.query_info(s);
    if host.topk_limit(s)? > 0 && host.list_len(sqi.rtable) >= 1 {
        let r1 = host.rte_info(host.list_nth(sqi.rtable, 0));
        if host.rel_scannable(r1.kind as u32)? {
            // Note: `rel_scannable` takes relid, handled below via r1_relid helper.
        }
    }
    let _ = (q, lrti, jrti);
    Ok(None)
}

/// Checks if a `LATERAL` subquery RTE can be decorrelated (`decor_lateral`),
/// taking `rte1_scannable` from the host.
pub(crate) fn check_decor_lateral_with_rel<H: FlatRewriteHost>(
    host: &mut H,
    q: Node<H>,
    lrti: u32,
    jrti: u32,
    rte_ptr: Node<H>,
    rte1_relid: impl Fn(&H, Node<H>) -> u32,
) -> AstResult<H, Option<(Node<H>, Node<H>, Node<H>)>> {
    let rte = host.rte_info(rte_ptr);
    if rte.kind != PG_RTE_SUBQUERY || (rte.flags & PG_RTE_LATERAL) == 0 || rte.subquery.is_none() {
        return Ok(None);
    }
    let s = host.copy_ungrouped_subquery(rte.subquery)?;
    let sqi = host.query_info(s);
    if host.topk_limit(s)? > 0 && host.list_len(sqi.rtable) >= 1 {
        let relid = rte1_relid(host, host.list_nth(sqi.rtable, 0));
        if host.rel_scannable(relid)?
            && let Some((eqs, rest)) = check_topk_ties(host, s)?
        {
            return Ok(Some((s, eqs, rest)));
        }
    }
    if !run_one_table(host, s)?
        || host.node_may_raise(sqi.tlist)?
        || (sqi.flags & PG_Q_HAS_AGGS) == 0
        || host.contain_vars_lvl1(sqi.tlist)?
    {
        return Ok(None);
    }
    let Some((eqs, rest)) = run_split_ties(host, s)? else {
        return Ok(None);
    };
    if (sqi.flags & PG_Q_HAS_GROUP_CLAUSE) == 0 && !host.lateral_empty_defaults_ok(q, lrti, jrti, s)? {
        return Ok(None);
    }
    Ok(Some((s, eqs, rest)))
}

/// Located decorrelatable LATERAL candidate in a query's join tree.
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct LateralCandidate<N> {
    pub lrti: u32,
    pub join_expr: N,
    pub subquery: N,
    pub eqs: N,
    pub rest: N,
}

/// Walks the join tree spine looking for a decorrelatable LATERAL item (`lateral_in_tree`).
pub(crate) fn find_lateral_candidate<H: FlatRewriteHost>(
    host: &mut H,
    q: Node<H>,
    jt: Node<H>,
    at_root: bool,
    rte1_relid: &impl Fn(&H, Node<H>) -> u32,
) -> AstResult<H, Option<LateralCandidate<Node<H>>>> {
    let qi = host.query_info(q);
    let ji = host.join_info(jt);
    if ji.kind == PG_NODE_RANGE_TBL_REF {
        let from_len = host.list_len(host.join_info(qi.jointree).a);
        if !at_root || from_len <= 1 {
            return Ok(None);
        }
        let lrti = ji.rti as u32;
        let rte_ptr = host.list_nth(qi.rtable, (lrti - 1) as usize);
        if let Some((g, eqs, rest)) = check_decor_lateral_with_rel(host, q, lrti, 0, rte_ptr, rte1_relid)? {
            return Ok(Some(LateralCandidate { lrti, join_expr: None, subquery: g, eqs, rest }));
        }
        return Ok(None);
    }
    if ji.kind != PG_NODE_JOIN_EXPR {
        return Ok(None);
    }
    if (ji.jtype == PG_JOIN_INNER || ji.jtype == PG_JOIN_LEFT)
        && host.node_kind(ji.b) == PG_NODE_RANGE_TBL_REF
        && host.is_on_true_const(ji.quals)
    {
        let lrti = host.join_info(ji.b).rti as u32;
        let rte_ptr = host.list_nth(qi.rtable, (lrti - 1) as usize);
        if let Some((g, eqs, rest)) = check_decor_lateral_with_rel(host, q, lrti, ji.rti as u32, rte_ptr, rte1_relid)?
            && host.lateral_keys_in_scope(ji.a, eqs)?
        {
            return Ok(Some(LateralCandidate { lrti, join_expr: jt, subquery: g, eqs, rest }));
        }
    }
    if ji.jtype == PG_JOIN_INNER || ji.jtype == PG_JOIN_LEFT {
        return find_lateral_candidate(host, q, ji.a, false, rte1_relid);
    }
    Ok(None)
}

/// Finds the `JoinExpr` whose `rarg` is `RangeTblRef(rti)` (`find_join_for_rti`).
pub fn find_join_for_rti<H: FlatRewriteHost>(host: &H, jt: Node<H>, rti: u32) -> Node<H> {
    if jt.is_none() {
        return None;
    }
    let ji = host.join_info(jt);
    if ji.kind == PG_NODE_FROM_EXPR {
        for item in host.list_items(ji.a) {
            let found = find_join_for_rti(host, item, rti);
            if found.is_some() {
                return found;
            }
        }
        return None;
    }
    if ji.kind != PG_NODE_JOIN_EXPR {
        return None;
    }
    if host.node_kind(ji.b) == PG_NODE_RANGE_TBL_REF && host.join_info(ji.b).rti as u32 == rti {
        return jt;
    }
    let found = find_join_for_rti(host, ji.a, rti);
    if found.is_some() {
        return found;
    }
    find_join_for_rti(host, ji.b, rti)
}

/// Runs `sift_agg_flat_decorrelate`.
pub fn run_flat_decorrelate<H: FlatRewriteHost>(
    host: &mut H,
    q: Node<H>,
    rte1_relid: impl Fn(&H, Node<H>) -> u32,
) -> Predicate<H> {
    let qi = host.query_info(q);
    if (qi.flags & PG_Q_SELECT) == 0 || (qi.flags & PG_Q_HAS_ROWMARKS) != 0 {
        return Ok(false);
    }
    let from_list = if qi.jointree.is_none() { None } else { host.join_info(qi.jointree).a };
    let n_from = host.list_len(from_list);
    let mut from_changed = false;
    if decor_from_eligible(qi.flags, n_from > 0) {
        let last = host.list_nth(from_list, n_from - 1);
        if let Some(cand) = find_lateral_candidate(host, q, last, true, &rte1_relid)? {
            host.emit_decorrelate_lateral(q, cand.lrti, cand.join_expr, cand.subquery, cand.eqs, cand.rest)?;
            from_changed = true;
        }
    }
    let qi2 = host.query_info(q);
    let has_from2 = qi2.jointree.is_some() && host.list_len(host.join_info(qi2.jointree).a) > 0;
    let level_changed = if decor_level_eligible(qi2.flags, has_from2) {
        host.run_decorrelate_level_pass(q, is_flat_level(qi2.flags, has_from2))?
    } else {
        false
    };
    let _ = (check_decor_lateral::<H>, classify_agg_empty, AggEmptyKind::Other, PG_Q_HAS_LIMIT);
    Ok(level_changed || from_changed)
}
