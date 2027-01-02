//! Host-trait drivers for `src/agg/plan/cte_read_eval.c`.

use std::collections::BTreeSet;

use crate::cte::read_eval::{
    cte_body_filters, cte_inlined_ok, eval_exact_reader_update, float_agg_ok, is_float_arith_oid,
    is_passthrough_wrapper, lat_fence_needed, query_keeps_rows,
};

use crate::pg_ast::{
    AstResult, Node, Nodes, PG_JOIN_FULL, PG_NODE_COALESCE, PG_NODE_CONST, PG_NODE_FROM_EXPR, PG_NODE_FUNC_EXPR,
    PG_NODE_JOIN_EXPR, PG_NODE_LIST, PG_NODE_OPER_EXPR, PG_NODE_QUERY, PG_NODE_RANGE_TBL_REF, PG_NODE_RELABEL,
    PG_NODE_SETOP, PG_NODE_TARGET_ENTRY, PG_NODE_VAR, PG_Q_HAS_AGGS, PG_Q_HAS_GROUP_CLAUSE, PG_Q_HAS_ROWMARKS,
    PG_Q_HAS_SETOPS, PG_Q_SELECT, PG_RTE_CTE, PG_RTE_JOIN, PG_RTE_RELATION, PG_RTE_SELF_REF, PG_RTE_SUBQUERY,
    PgAstRead, PgVarInfo, Predicate, collect_child_queries,
};

/// Extracted properties of one target entry for `tlist_raising_ok` / `postagg_mat_dep_ok`.
#[derive(Clone, Debug, Default)]
pub struct TlistEntryProbe {
    pub may_raise: bool,
    pub preagg_raise: bool,
    pub vnos: BTreeSet<u32>,
    pub has_planner_replaces: bool,
    pub has_outer_vars: bool,
    pub orig_has_lvl0_vars: bool,
    pub orig_bad_sublink: bool,
    pub stripped_may_raise: bool,
}

/// Host abstraction over PostgreSQL AST nodes for `cte_read_eval.c`.
pub trait CteReadEvalHost: PgAstRead {
    fn relids_overlap(&mut self, n: Node<Self>, bms: Node<Self>) -> Predicate<Self>;
    fn qual_quiet_for_full_join(&mut self, q: Node<Self>, quals: Node<Self>) -> Predicate<Self>;
    fn expr_relabel_or_coalesce_arg(&self, n: Node<Self>) -> (u8, Node<Self>);
    fn merged_nonnull_quals(&mut self, q: Node<Self>) -> AstResult<Self, Option<Nodes<Self>>>;
    fn qual_is_const_true_or_notnull(&self, c: Node<Self>) -> (bool, bool, Node<Self>);

    fn has_any_sublink_in_expr(&mut self, expr: Node<Self>) -> Predicate<Self>;
    fn query_conds_implicit(&mut self, q: Node<Self>) -> AstResult<Self, Nodes<Self>>;
    fn having_non_agg_conds(&mut self, q: Node<Self>) -> AstResult<Self, Nodes<Self>>;
    fn cond_on_folded_ok(&mut self, cond: Node<Self>, rti: u32, folded: Node<Self>) -> Predicate<Self>;
    fn grouped_bounds_ok(&mut self, q: Node<Self>) -> Predicate<Self>;
    fn fold_having_keeps_rows(&mut self, q: Node<Self>) -> AstResult<Self, (bool, bool)>;
    fn query_exprs_drop_rows(&mut self, q: Node<Self>, body: Node<Self>) -> Predicate<Self>;
    fn sgc_expr_is_col(&mut self, q: Node<Self>, sgc: Node<Self>, rti: u32, col: i16) -> Predicate<Self>;
    fn te_kept_and_expr(&self, te: Node<Self>, all: bool, used: Node<Self>) -> (bool, Node<Self>);
    fn agg_arg_has_col(&mut self, expr: Node<Self>, rti: u32, col: i16) -> Predicate<Self>;

    fn rtf_is_jsonb_srf(&mut self, rtf: Node<Self>) -> Predicate<Self>;
    fn rte_subquery_step(
        &mut self,
        q: Node<Self>,
        stack: Node<Self>,
        varno: u32,
    ) -> AstResult<Self, Option<(Node<Self>, Node<Self>)>>;
    fn list_free(&mut self, list: Node<Self>);
    fn list_cons(&mut self, elem: Node<Self>, list: Node<Self>) -> AstResult<Self, Node<Self>>;
    fn te_by_resno(&self, tlist: Node<Self>, attno: i16) -> Node<Self>;
    fn expr_op_or_func_info(&mut self, n: Node<Self>) -> AstResult<Self, (u32, Node<Self>)>;
    fn expr_may_raise(&mut self, q: Node<Self>, n: Node<Self>) -> Predicate<Self>;
    fn aggref_float_info(&mut self, a: Node<Self>) -> AstResult<Self, (u32, u32, Node<Self>)>;
    fn te_expr_only(&self, te: Node<Self>) -> (bool, Node<Self>);
    fn prepare_chk_query(
        &mut self,
        f: Node<Self>,
        stack: Node<Self>,
        owner: Node<Self>,
        body: Node<Self>,
        name: Node<Self>,
        strip_float: bool,
        quiet_args: bool,
        strip_having: bool,
    ) -> AstResult<Self, (Node<Self>, Node<Self>, Node<Self>, bool)>;
    fn join_quals_raise(&mut self, chk: Node<Self>) -> Predicate<Self>;
    fn rte_fn_raises(&mut self, chk: Node<Self>, rte: Node<Self>) -> Predicate<Self>;
    fn lateral_fn_after_body_ok(
        &mut self,
        f: Node<Self>,
        rte: Node<Self>,
        uncond_reach: Node<Self>,
        stack: Node<Self>,
        parents_tf: Node<Self>,
        owner: Node<Self>,
        body: Node<Self>,
        name: Node<Self>,
        safe_queries: Node<Self>,
        where_raises_non_exact: bool,
    ) -> AstResult<Self, (bool, bool)>;
    fn rte_other_raises(&mut self, chk: Node<Self>, rte: Node<Self>) -> Predicate<Self>;
    fn where_qual_raises(&mut self, chk: Node<Self>, qual: Node<Self>) -> Predicate<Self>;
    fn pull_expr_varnos(&mut self, expr: Node<Self>) -> AstResult<Self, (BTreeSet<u32>, bool, bool)>;
    fn sorts_or_having_raises(
        &mut self,
        chk: Node<Self>,
        raw_having: Node<Self>,
        allow_float_having: bool,
        where_raises: bool,
    ) -> Predicate<Self>;
    fn tlist_may_raise(&mut self, chk: Node<Self>) -> Predicate<Self>;
    fn inspect_tlist_entry(
        &mut self,
        chk: Node<Self>,
        te_expr: Node<Self>,
        raw_expr: Node<Self>,
        orig_expr: Node<Self>,
        skip_plain_agg: bool,
        quiet_args: bool,
    ) -> AstResult<Self, TlistEntryProbe>;
    fn sorts_raise(&mut self, q: Node<Self>) -> Predicate<Self>;
}

pub(crate) fn bms_to_set<H: PgAstRead + ?Sized>(h: &H, bms: Node<H>) -> BTreeSet<u32> {
    h.bms_members(bms).into_iter().collect()
}

pub(crate) fn join_tree_all<H: PgAstRead + ?Sized>(
    host: &mut H,
    n: Node<H>,
    want_kind: u8,
    want_jtype: impl Fn(u8) -> bool + Copy,
) -> Predicate<H> {
    host.check_stack_and_int()?;
    let ji = host.join_info(n);
    if ji.kind == PG_NODE_RANGE_TBL_REF {
        return Ok(true);
    }
    if ji.kind == want_kind && want_jtype(ji.jtype) {
        return Ok(
            join_tree_all(host, ji.a, want_kind, want_jtype)? && join_tree_all(host, ji.b, want_kind, want_jtype)?
        );
    }
    Ok(false)
}

/// Runs `sift_cte_union_all`.
pub fn run_cte_union_all<H: PgAstRead + ?Sized>(host: &mut H, n: Node<H>) -> Predicate<H> {
    join_tree_all(host, n, PG_NODE_SETOP, |jt| jt != 0)
}

fn from_any_full_join<H: CteReadEvalHost>(
    host: &mut H,
    n: Node<H>,
    matches_full: &mut impl FnMut(&mut H, Node<H>, Node<H>) -> Predicate<H>,
) -> Predicate<H> {
    if n.is_none() {
        return Ok(false);
    }
    host.check_stack_and_int()?;
    let ji = host.join_info(n);
    match ji.kind {
        PG_NODE_JOIN_EXPR => {
            if ji.jtype == PG_JOIN_FULL && matches_full(host, ji.a, ji.b)? {
                return Ok(true);
            }
            Ok(from_any_full_join(host, ji.a, matches_full)? || from_any_full_join(host, ji.b, matches_full)?)
        }
        PG_NODE_FROM_EXPR => {
            for item in host.list_items(ji.a) {
                if from_any_full_join(host, item, matches_full)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        _ => Ok(false),
    }
}

/// Runs `sift_cte_from_has_full_join`.
pub fn run_from_has_full_join<H: CteReadEvalHost>(host: &mut H, n: Node<H>) -> Predicate<H> {
    from_any_full_join(host, n, &mut |_, _, _| Ok(true))
}

/// Runs `sift_cte_full_join_reads_both`.
pub fn run_full_join_reads_both<H: CteReadEvalHost>(host: &mut H, n: Node<H>, readers: Node<H>) -> Predicate<H> {
    from_any_full_join(host, n, &mut |h, a, b| Ok(h.relids_overlap(a, readers)? && h.relids_overlap(b, readers)?))
}

fn collect_full_join_leaves<H: CteReadEvalHost>(
    host: &mut H,
    q: Node<H>,
    n: Node<H>,
    leaves: &mut Vec<i32>,
) -> Predicate<H> {
    host.check_stack_and_int()?;
    let ji = host.join_info(n);
    if ji.kind == PG_NODE_RANGE_TBL_REF {
        leaves.push(ji.rti);
        return Ok(true);
    }
    if ji.kind == PG_NODE_JOIN_EXPR && ji.jtype == PG_JOIN_FULL {
        return Ok(host.qual_quiet_for_full_join(q, ji.quals)?
            && collect_full_join_leaves(host, q, ji.a, leaves)?
            && collect_full_join_leaves(host, q, ji.b, leaves)?);
    }
    Ok(false)
}

/// Runs `sift_cte_full_join_leaves`, returning a PG `Bitmapset *`.
pub fn run_full_join_leaves<H: CteReadEvalHost>(host: &mut H, q: Node<H>, j: Node<H>) -> AstResult<H, Node<H>> {
    if j.is_none() {
        return Ok(None);
    }
    let mut leaves = Vec::new();
    if !collect_full_join_leaves(host, q, j, &mut leaves)? {
        return Ok(None);
    }
    let mut bms = None;
    for rti in leaves {
        bms = host.bms_add(bms, rti)?;
    }
    Ok(bms)
}

fn merged_key_leaves<H: CteReadEvalHost>(
    host: &mut H,
    q: Node<H>,
    n: Node<H>,
    leaves: &BTreeSet<u32>,
    covered: &mut BTreeSet<u32>,
) -> Predicate<H> {
    host.check_stack_and_int()?;
    if n.is_none() {
        return Ok(false);
    }
    let (kind, arg) = host.expr_relabel_or_coalesce_arg(n);
    if kind == PG_NODE_RELABEL {
        return merged_key_leaves(host, q, arg, leaves, covered);
    }
    if kind == PG_NODE_COALESCE {
        for item in host.list_items(arg) {
            if !merged_key_leaves(host, q, item, leaves, covered)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    if kind == PG_NODE_VAR {
        let PgVarInfo { varno, varattno: attno, levelsup, .. } = host.var_info(n);
        if levelsup != 0 || attno <= 0 {
            return Ok(false);
        }
        if leaves.contains(&varno) {
            covered.insert(varno);
            return Ok(true);
        }
        let rtable = host.query_info(q).rtable;
        let rte_ptr = host.list_nth(rtable, (varno - 1) as usize);
        let rte = host.rte_info(rte_ptr);
        if rte.kind == PG_RTE_JOIN && rte.jtype == PG_JOIN_FULL {
            let aliasvars = host.rte_info(rte_ptr).aux;
            return merged_key_leaves(host, q, host.list_nth(aliasvars, (attno - 1) as usize), leaves, covered);
        }
    }
    Ok(false)
}

/// Runs `sift_cte_full_join_merged_nonnull_ok`.
pub fn run_full_join_merged_nonnull_ok<H: CteReadEvalHost>(
    host: &mut H,
    q: Node<H>,
    leaves_bms: Node<H>,
) -> Predicate<H> {
    let leaves = bms_to_set(host, leaves_bms);
    if leaves.is_empty() {
        return Ok(false);
    }
    let Some(quals) = host.merged_nonnull_quals(q)? else {
        return Ok(false);
    };
    for c in quals {
        let (is_true, is_notnull_nonrow, arg) = host.qual_is_const_true_or_notnull(c);
        if is_true {
            continue;
        }
        if !is_notnull_nonrow {
            return Ok(false);
        }
        let mut covered = BTreeSet::new();
        if !merged_key_leaves(host, q, arg, &leaves, &mut covered)? || covered != leaves {
            return Ok(false);
        }
    }
    Ok(true)
}

fn tree_writes_or_locks<H: CteReadEvalHost>(host: &mut H, q: Node<H>) -> Predicate<H> {
    if q.is_none() {
        return Ok(false);
    }
    host.check_stack_and_int()?;
    let qi = host.query_info(q);
    if (qi.flags & PG_Q_SELECT) == 0 || (qi.flags & PG_Q_HAS_ROWMARKS) != 0 {
        return Ok(true);
    }
    for child in collect_child_queries(host, q, true)? {
        if tree_writes_or_locks(host, child)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn tree_outer_selfref<H: CteReadEvalHost>(host: &mut H, q: Node<H>, depth: u32) -> Predicate<H> {
    if q.is_none() {
        return Ok(false);
    }
    host.check_stack_and_int()?;
    let next_d = depth + 1;
    let qi = host.query_info(q);
    for rte_ptr in host.list_items(qi.rtable) {
        let rte = host.rte_info(rte_ptr);
        if rte.kind == PG_RTE_CTE && (rte.flags & PG_RTE_SELF_REF) != 0 && rte.ctelevelsup >= next_d {
            return Ok(true);
        }
    }
    for child in collect_child_queries(host, q, true)? {
        if tree_outer_selfref(host, child, next_d)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Runs `sift_cte_inlined`.
pub fn run_cte_inlined<H: CteReadEvalHost>(host: &mut H, cte: Node<H>) -> Predicate<H> {
    let ci = host.cte_info(cte);
    if !cte_inlined_ok(ci.mat, ci.refcount, ci.recursive, false, false, false) {
        return Ok(false);
    }
    let q = ci.ctequery;
    if q.is_some() && host.node_kind(q) == PG_NODE_QUERY {
        if tree_writes_or_locks(host, q)? {
            return Ok(false);
        }
        if ci.refcount > 1 && tree_outer_selfref(host, q, 0)? {
            return Ok(false);
        }
    }
    Ok(!host.contain_volatile(q)?)
}

fn jointree_quals_and_single_rtr<H: CteReadEvalHost>(host: &H, jointree: Node<H>) -> (bool, bool, bool) {
    if jointree.is_none() {
        return (false, false, false);
    }
    let jt = host.join_info(jointree);
    (true, jt.quals.is_some(), host.list_single(jt.a).is_some_and(|a0| host.node_kind(a0) == PG_NODE_RANGE_TBL_REF))
}

fn body_single_rel_info<H: CteReadEvalHost>(host: &H, body: Node<H>) -> (u32, bool, bool, bool, bool) {
    let qi = host.query_info(body);
    let (has_jt, jt_quals, jt_single_rtr) = jointree_quals_and_single_rtr(host, qi.jointree);
    let single_rel = host.list_single(qi.rtable).is_some_and(|r0| host.rte_info(r0).kind == PG_RTE_RELATION);
    (qi.flags, has_jt, jt_quals, jt_single_rtr, single_rel)
}

/// Runs `sift_cte_body_filters`.
pub(crate) fn run_body_filters<H: CteReadEvalHost>(host: &H, body: Node<H>) -> bool {
    let (flags, has_jt, jt_quals, jt_single_rtr, single_rel) = body_single_rel_info(host, body);
    cte_body_filters(flags, has_jt, jt_quals, jt_single_rtr, single_rel)
}

pub(crate) fn append_fence_rtis<H: CteReadEvalHost>(
    host: &mut H,
    q: Node<H>,
    rtis_bms: Node<H>,
    out: &mut Node<H>,
) -> AstResult<H, ()> {
    let rtable = host.query_info(q).rtable;
    let nr = host.list_len(rtable) as u32;
    for rti in host.bms_members(rtis_bms) {
        if rti >= 1 && rti <= nr {
            let rte = host.list_nth(rtable, (rti - 1) as usize);
            *out = host.list_append_unique_ptr(*out, rte)?;
        }
    }
    Ok(())
}

/// Runs `sift_cte_record_lat_fence`.
pub fn run_record_lat_fence<H: CteReadEvalHost>(
    host: &mut H,
    q: Node<H>,
    uncond_reach_rtis: Node<H>,
    body: Node<H>,
    is_jsonb: bool,
    fence_rtes: &mut Node<H>,
    deferred_fence_rtes: &mut Node<H>,
) -> AstResult<H, ()> {
    let (flags, has_jt, _, jt_single_rtr, single_rel) = body_single_rel_info(host, body);
    let where_has_any = if has_jt {
        let quals = host.join_info(host.query_info(body).jointree).quals;
        host.has_any_sublink_in_expr(quals)?
    } else {
        false
    };
    if lat_fence_needed(flags, where_has_any, has_jt, jt_single_rtr, single_rel) {
        let target = if is_jsonb { deferred_fence_rtes } else { fence_rtes };
        append_fence_rtis(host, q, uncond_reach_rtis, target)?;
    }
    Ok(())
}

/// Runs `sift_cte_col_evaluated`.
pub(crate) fn run_col_evaluated<H: CteReadEvalHost>(
    host: &mut H,
    q: Node<H>,
    rti: u32,
    col: i16,
    all: bool,
    used: Node<H>,
) -> Predicate<H> {
    let qi = host.query_info(q);
    for g in host.list_items(qi.gclause) {
        if host.sgc_expr_is_col(q, g, rti, col)? {
            return Ok(true);
        }
    }
    for te in host.list_items(qi.tlist) {
        let (kept, expr) = host.te_kept_and_expr(te, all, used);
        if kept && host.agg_arg_has_col(expr, rti, col)? {
            return Ok(true);
        }
    }
    let having = host.query_info(q).ctes; // unused; query having via dedicated helper below.
    let _ = having;
    Ok(false)
}

/// Runs `sift_cte_col_evaluated` with explicit `having_qual`.
pub fn run_col_evaluated_with_having<H: CteReadEvalHost>(
    host: &mut H,
    q: Node<H>,
    having: Node<H>,
    rti: u32,
    col: i16,
    all: bool,
    used: Node<H>,
) -> Predicate<H> {
    if run_col_evaluated(host, q, rti, col, all, used)? {
        return Ok(true);
    }
    host.agg_arg_has_col(having, rti, col)
}

/// Runs `sift_cte_reader_conds`.
pub fn run_reader_conds<H: CteReadEvalHost>(host: &mut H, q: Node<H>) -> AstResult<H, Node<H>> {
    let mut out = None;
    for c in host.query_conds_implicit(q)? {
        out = host.list_append(out, c)?;
    }
    for c in host.having_non_agg_conds(q)? {
        out = host.list_append(out, c)?;
    }
    Ok(out)
}

/// Runs `sift_cte_conds_on_folded`.
pub fn run_conds_on_folded<H: CteReadEvalHost>(
    host: &mut H,
    conds: Node<H>,
    rti: u32,
    folded: Node<H>,
) -> Predicate<H> {
    for cond in host.list_items(conds) {
        if !host.cond_on_folded_ok(cond, rti, folded)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn query_is_passthrough_wrapper<H: CteReadEvalHost>(host: &H, q: Node<H>) -> bool {
    let qi = host.query_info(q);
    let (has_jt, jt_quals, jt_single_rtr) = jointree_quals_and_single_rtr(host, qi.jointree);
    is_passthrough_wrapper(qi.flags, has_jt, jt_quals, jt_single_rtr)
}

fn count_union_arms<H: CteReadEvalHost>(host: &mut H, uq: Node<H>, n: Node<H>) -> AstResult<H, i32> {
    if n.is_none() {
        return Ok(0);
    }
    let ji = host.join_info(n);
    if ji.kind == PG_NODE_RANGE_TBL_REF {
        let rti = ji.rti as usize;
        let rtable = host.query_info(uq).rtable;
        let mut sub = if rti >= 1 && rti <= host.list_len(rtable) {
            let r = host.rte_info(host.list_nth(rtable, rti - 1));
            if r.kind == PG_RTE_SUBQUERY { r.subquery } else { None }
        } else {
            None
        };
        while sub.is_some()
            && (host.query_info(sub).flags & PG_Q_HAS_SETOPS) == 0
            && query_is_passthrough_wrapper(host, sub)
        {
            let sqi = host.query_info(sub);
            let srti = host.join_info(host.list_nth(host.join_info(sqi.jointree).a, 0)).rti as usize;
            let srtable = sqi.rtable;
            sub = if srti >= 1 && srti <= host.list_len(srtable) {
                let sr = host.rte_info(host.list_nth(srtable, srti - 1));
                if sr.kind == PG_RTE_SUBQUERY { sr.subquery } else { None }
            } else {
                None
            };
        }
        if sub.is_some() {
            let s_setops = host.query_info(sub).setops;
            if s_setops.is_some() && run_cte_union_all(host, s_setops)? {
                return count_union_arms(host, sub, s_setops);
            }
        }
        return Ok(1);
    }
    Ok(count_union_arms(host, uq, ji.a)? + count_union_arms(host, uq, ji.b)?)
}

/// Runs `sift_cte_note_exact_reader`.
pub fn run_note_exact_reader<H: CteReadEvalHost>(
    host: &mut H,
    q: Node<H>,
    stack: Node<H>,
    readers: i32,
    union_owner: &mut Node<H>,
    union_arms: &mut i32,
    mixed_readers: &mut bool,
) -> AstResult<H, ()> {
    let qi = host.query_info(q);
    let mut owner_q = None;
    let in_union_init =
        (qi.flags & PG_Q_HAS_AGGS) != 0 && (qi.flags & PG_Q_HAS_GROUP_CLAUSE) != 0 && host.list_len(stack) >= 2;
    if in_union_init {
        for &uq in &host.list_items(stack)[1..] {
            let u_setops = host.query_info(uq).setops;
            if u_setops.is_some() && run_cte_union_all(host, u_setops)? {
                owner_q = uq;
            } else if !query_is_passthrough_wrapper(host, uq) {
                break;
            }
        }
    }
    let in_union = owner_q.is_some();
    let upd = eval_exact_reader_update(readers, in_union, union_owner.is_none(), *union_owner == owner_q);
    if upd.set_owner {
        *union_owner = if in_union { owner_q } else { None };
        *union_arms = if in_union { count_union_arms(host, owner_q, host.query_info(owner_q).setops)? } else { 0 };
    }
    if upd.set_mixed {
        *mixed_readers = true;
    }
    Ok(())
}

/// Runs `sift_cte_drops_rows` on a `Query *` (or expression node).
pub fn run_drops_rows<H: CteReadEvalHost>(host: &mut H, n: Node<H>, body: Node<H>) -> Predicate<H> {
    if n.is_none() || n == body {
        return Ok(false);
    }
    host.check_stack_and_int()?;
    if host.node_kind(n) != PG_NODE_QUERY {
        return host.query_exprs_drop_rows(n, body);
    }
    let qi = host.query_info(n);
    let has_jt = qi.jointree.is_some();
    let (jt_quals, jt_len, jt_first_rtr) = if has_jt {
        let jt = host.join_info(qi.jointree);
        let len = host.list_len(jt.a);
        (jt.quals.is_some(), len, len > 0 && host.node_kind(host.list_nth(jt.a, 0)) == PG_NODE_RANGE_TBL_REF)
    } else {
        (false, 0, false)
    };
    let gb_ok = if (qi.flags & (crate::pg_ast::PG_Q_HAS_LIMIT | crate::pg_ast::PG_Q_HAS_OFFSET)) != 0 {
        host.grouped_bounds_ok(n)?
    } else {
        true
    };
    let (having_folded, having_non_agg) = host.fold_having_keeps_rows(n)?;
    if !query_keeps_rows(qi.flags, gb_ok, has_jt, jt_quals, jt_len, jt_first_rtr, having_folded, having_non_agg) {
        return Ok(true);
    }
    host.query_exprs_drop_rows(n, body)
}

/// Runs `float_arith_node_ok` over an expression/list tree.
pub(crate) fn run_float_arith_node_ok<H: CteReadEvalHost>(host: &mut H, n: Node<H>, q: Node<H>) -> Predicate<H> {
    if n.is_none() {
        return Ok(true);
    }
    host.check_stack_and_int()?;
    match host.node_kind(n) {
        PG_NODE_VAR | PG_NODE_CONST => Ok(true),
        PG_NODE_LIST => {
            for item in host.list_items(n) {
                if !run_float_arith_node_ok(host, item, q)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        PG_NODE_TARGET_ENTRY => {
            let (_, expr) = host.te_expr_only(n);
            run_float_arith_node_ok(host, expr, q)
        }
        PG_NODE_FUNC_EXPR | PG_NODE_OPER_EXPR => {
            let (fid, args) = host.expr_op_or_func_info(n)?;
            if is_float_arith_oid(fid) {
                run_float_arith_node_ok(host, args, q)
            } else {
                Ok(!host.expr_may_raise(q, n)?)
            }
        }
        _ => Ok(!host.expr_may_raise(q, n)?),
    }
}

/// Runs `sift_cte_float_agg_ok`.
pub fn run_float_agg_ok<H: CteReadEvalHost>(host: &mut H, a: Node<H>, q: Node<H>, quiet_args: bool) -> Predicate<H> {
    let (aggfnoid, flags, args_list) = host.aggref_float_info(a)?;
    if !float_agg_ok((flags & 1) != 0, (flags & 2) != 0, (flags & 4) != 0, aggfnoid, true) {
        return Ok(false);
    }
    let args_ok =
        if quiet_args { !host.expr_may_raise(q, args_list)? } else { run_float_arith_node_ok(host, args_list, q)? };
    Ok(float_agg_ok((flags & 1) != 0, (flags & 2) != 0, (flags & 4) != 0, aggfnoid, args_ok))
}

pub use crate::cte::read_eval_quiet::run_postagg_mat_dep_ok;
pub use crate::cte::read_eval_quiet::run_quiet_own_raises_ok;
