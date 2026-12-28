//! Host-trait drivers for `src/agg/plan/cte_read_eval.c`.

use std::collections::BTreeSet;

use crate::cte::read_eval::cte_body_filters;
use crate::cte::read_eval::cte_inlined_ok;
use crate::cte::read_eval::eval_exact_reader_update;
use crate::cte::read_eval::float_agg_ok;
use crate::cte::read_eval::is_float_arith_oid;
use crate::cte::read_eval::is_passthrough_wrapper;
use crate::cte::read_eval::lat_fence_needed;
use crate::cte::read_eval::{QueryKeepsRowsArgs, query_keeps_rows};

use crate::pg_ast::{
    PG_JOIN_FULL, PG_NODE_COALESCE, PG_NODE_CONST, PG_NODE_FROM_EXPR, PG_NODE_FUNC_EXPR,
    PG_NODE_JOIN_EXPR, PG_NODE_LIST, PG_NODE_OPER_EXPR, PG_NODE_QUERY, PG_NODE_RANGE_TBL_REF,
    PG_NODE_RELABEL, PG_NODE_SETOP, PG_NODE_TARGET_ENTRY, PG_NODE_VAR, PG_Q_HAS_AGGS,
    PG_Q_HAS_GROUP_CLAUSE, PG_Q_HAS_ROWMARKS, PG_Q_HAS_SETOPS, PG_Q_SELECT, PG_RTE_CTE,
    PG_RTE_JOIN, PG_RTE_RELATION, PG_RTE_SELF_REF, PG_RTE_SUBQUERY, PgAstRead, PgPtr, PgVarInfo,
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
    fn relids_overlap(&mut self, n: PgPtr, bms: PgPtr) -> Result<bool, Self::Error>;
    fn qual_quiet_for_full_join(&mut self, q: PgPtr, quals: PgPtr) -> Result<bool, Self::Error>;
    fn expr_relabel_or_coalesce_arg(&self, n: PgPtr) -> (u8, PgPtr);
    fn merged_nonnull_quals(&mut self, q: PgPtr) -> Result<Option<Vec<PgPtr>>, Self::Error>;
    fn qual_is_const_true_or_notnull(&self, c: PgPtr) -> (bool, bool, PgPtr);

    fn cte_body_may_raise_pg(&mut self, chk: PgPtr) -> Result<bool, Self::Error>;
    fn has_any_sublink_in_expr(&mut self, expr: PgPtr) -> Result<bool, Self::Error>;
    fn query_conds_implicit(&mut self, q: PgPtr) -> Result<Vec<PgPtr>, Self::Error>;
    fn having_non_agg_conds(&mut self, q: PgPtr) -> Result<Vec<PgPtr>, Self::Error>;
    fn cond_on_folded_ok(
        &mut self,
        cond: PgPtr,
        rti: u32,
        folded: PgPtr,
    ) -> Result<bool, Self::Error>;
    fn grouped_bounds_ok(&mut self, q: PgPtr) -> Result<bool, Self::Error>;
    fn fold_having_keeps_rows(&mut self, q: PgPtr) -> Result<(bool, bool), Self::Error>;
    fn expr_has_early_stop_sublink(&mut self, n: PgPtr) -> Result<bool, Self::Error>;
    fn query_exprs_drop_rows(&mut self, q: PgPtr, body: PgPtr) -> Result<bool, Self::Error>;
    fn sgc_expr_is_col(
        &mut self,
        q: PgPtr,
        sgc: PgPtr,
        rti: u32,
        col: i16,
    ) -> Result<bool, Self::Error>;
    fn te_kept_and_expr(&self, te: PgPtr, all: bool, used: PgPtr) -> (bool, PgPtr);
    fn agg_arg_has_col(&mut self, expr: PgPtr, rti: u32, col: i16) -> Result<bool, Self::Error>;

    fn rtf_is_jsonb_srf(&mut self, rtf: PgPtr) -> Result<bool, Self::Error>;
    fn rte_subquery_step(
        &mut self,
        q: PgPtr,
        stack: PgPtr,
        varno: u32,
    ) -> Result<Option<(PgPtr, PgPtr)>, Self::Error>;
    fn list_free(&mut self, list: PgPtr);
    fn list_cons(&mut self, elem: PgPtr, list: PgPtr) -> Result<PgPtr, Self::Error>;
    fn te_by_resno(&self, tlist: PgPtr, attno: i16) -> PgPtr;
    fn expr_op_or_func_info(&mut self, n: PgPtr) -> Result<(u32, PgPtr), Self::Error>;
    fn expr_may_raise(&mut self, q: PgPtr, n: PgPtr) -> Result<bool, Self::Error>;
    fn aggref_float_info(&mut self, a: PgPtr) -> Result<(u32, u32, PgPtr), Self::Error>;
    fn te_expr_only(&self, te: PgPtr) -> (bool, PgPtr);
    fn prepare_chk_query(
        &mut self,
        f: PgPtr,
        stack: PgPtr,
        owner: PgPtr,
        body: PgPtr,
        name: PgPtr,
        strip_float: bool,
        quiet_args: bool,
        strip_having: bool,
    ) -> Result<(PgPtr, PgPtr, PgPtr, bool), Self::Error>;
    fn join_quals_raise(&mut self, chk: PgPtr) -> Result<bool, Self::Error>;
    fn rte_fn_raises(&mut self, chk: PgPtr, rte: PgPtr) -> Result<bool, Self::Error>;
    fn lateral_fn_after_body_ok(
        &mut self,
        f: PgPtr,
        rte: PgPtr,
        uncond_reach: PgPtr,
        stack: PgPtr,
        parents_tf: PgPtr,
        owner: PgPtr,
        body: PgPtr,
        name: PgPtr,
        safe_queries: PgPtr,
        where_raises_non_exact: bool,
    ) -> Result<(bool, bool), Self::Error>;
    fn rte_other_raises(&mut self, chk: PgPtr, rte: PgPtr) -> Result<bool, Self::Error>;
    fn where_qual_raises(&mut self, chk: PgPtr, qual: PgPtr) -> Result<bool, Self::Error>;
    fn pull_expr_varnos(&mut self, expr: PgPtr)
    -> Result<(BTreeSet<u32>, bool, bool), Self::Error>;
    fn sorts_or_having_raises(
        &mut self,
        chk: PgPtr,
        raw_having: PgPtr,
        allow_float_having: bool,
        where_raises: bool,
    ) -> Result<bool, Self::Error>;
    fn tlist_may_raise(&mut self, chk: PgPtr) -> Result<bool, Self::Error>;
    fn inspect_tlist_entry(
        &mut self,
        chk: PgPtr,
        te_expr: PgPtr,
        raw_expr: PgPtr,
        orig_expr: PgPtr,
        skip_plain_agg: bool,
        quiet_args: bool,
    ) -> Result<TlistEntryProbe, Self::Error>;
    fn sorts_raise(&mut self, q: PgPtr) -> Result<bool, Self::Error>;
}

pub(crate) fn bms_to_set<H: PgAstRead + ?Sized>(h: &H, bms: PgPtr) -> BTreeSet<u32> {
    h.bms_members(bms).into_iter().collect()
}

/// Runs `sift_cte_union_all`.
pub fn run_cte_union_all<H: CteReadEvalHost>(host: &mut H, n: PgPtr) -> Result<bool, H::Error> {
    host.check_stack_and_int()?;
    let ji = host.join_info(n);
    if ji.kind == PG_NODE_RANGE_TBL_REF {
        return Ok(true);
    }
    if ji.kind == PG_NODE_SETOP && ji.jtype != 0 {
        return Ok(run_cte_union_all(host, ji.a)? && run_cte_union_all(host, ji.b)?);
    }
    Ok(false)
}

/// Runs `sift_cte_from_has_full_join`.
pub fn run_from_has_full_join<H: CteReadEvalHost>(
    host: &mut H,
    n: PgPtr,
) -> Result<bool, H::Error> {
    if n.is_none() {
        return Ok(false);
    }
    host.check_stack_and_int()?;
    let ji = host.join_info(n);
    match ji.kind {
        PG_NODE_JOIN_EXPR => Ok(ji.jtype == PG_JOIN_FULL
            || run_from_has_full_join(host, ji.a)?
            || run_from_has_full_join(host, ji.b)?),
        PG_NODE_FROM_EXPR => {
            for i in 0..host.list_len(ji.a) {
                if run_from_has_full_join(host, host.list_nth(ji.a, i))? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        _ => Ok(false),
    }
}

/// Runs `sift_cte_full_join_reads_both`.
pub fn run_full_join_reads_both<H: CteReadEvalHost>(
    host: &mut H,
    n: PgPtr,
    readers: PgPtr,
) -> Result<bool, H::Error> {
    if n.is_none() {
        return Ok(false);
    }
    host.check_stack_and_int()?;
    let ji = host.join_info(n);
    match ji.kind {
        PG_NODE_FROM_EXPR => {
            for i in 0..host.list_len(ji.a) {
                if run_full_join_reads_both(host, host.list_nth(ji.a, i), readers)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        PG_NODE_JOIN_EXPR => {
            if ji.jtype == PG_JOIN_FULL
                && host.relids_overlap(ji.a, readers)?
                && host.relids_overlap(ji.b, readers)?
            {
                return Ok(true);
            }
            Ok(run_full_join_reads_both(host, ji.a, readers)?
                || run_full_join_reads_both(host, ji.b, readers)?)
        }
        _ => Ok(false),
    }
}

fn collect_full_join_leaves<H: CteReadEvalHost>(
    host: &mut H,
    q: PgPtr,
    n: PgPtr,
    leaves: &mut Vec<i32>,
) -> Result<bool, H::Error> {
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
pub fn run_full_join_leaves<H: CteReadEvalHost>(
    host: &mut H,
    q: PgPtr,
    j: PgPtr,
) -> Result<PgPtr, H::Error> {
    if j.is_none() {
        return Ok(PgPtr::default());
    }
    let mut leaves = Vec::new();
    if !collect_full_join_leaves(host, q, j, &mut leaves)? {
        return Ok(PgPtr::default());
    }
    let mut bms = PgPtr::default();
    for rti in leaves {
        bms = host.bms_add(bms, rti)?;
    }
    Ok(bms)
}

fn merged_key_leaves<H: CteReadEvalHost>(
    host: &mut H,
    q: PgPtr,
    n: PgPtr,
    leaves: &BTreeSet<u32>,
    covered: &mut BTreeSet<u32>,
) -> Result<bool, H::Error> {
    host.check_stack_and_int()?;
    if n.is_none() {
        return Ok(false);
    }
    let (kind, arg) = host.expr_relabel_or_coalesce_arg(n);
    if kind == PG_NODE_RELABEL {
        return merged_key_leaves(host, q, arg, leaves, covered);
    }
    if kind == PG_NODE_COALESCE {
        for i in 0..host.list_len(arg) {
            if !merged_key_leaves(host, q, host.list_nth(arg, i), leaves, covered)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    if kind == PG_NODE_VAR {
        let PgVarInfo {
            varno,
            varattno: attno,
            levelsup,
            ..
        } = host.var_info(n);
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
            return merged_key_leaves(
                host,
                q,
                host.list_nth(aliasvars, (attno - 1) as usize),
                leaves,
                covered,
            );
        }
    }
    Ok(false)
}

/// Runs `sift_cte_full_join_merged_nonnull_ok`.
pub fn run_full_join_merged_nonnull_ok<H: CteReadEvalHost>(
    host: &mut H,
    q: PgPtr,
    leaves_bms: PgPtr,
) -> Result<bool, H::Error> {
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

fn tree_writes_or_locks<H: CteReadEvalHost>(host: &mut H, q: PgPtr) -> Result<bool, H::Error> {
    if q.is_none() {
        return Ok(false);
    }
    host.check_stack_and_int()?;
    let qi = host.query_info(q);
    if (qi.flags & PG_Q_SELECT) == 0 || (qi.flags & PG_Q_HAS_ROWMARKS) != 0 {
        return Ok(true);
    }
    for i in 0..host.list_len(qi.ctes) {
        let cte = host.cte_info(host.list_nth(qi.ctes, i));
        if cte.ctequery.is_some()
            && host.node_kind(cte.ctequery) == PG_NODE_QUERY
            && tree_writes_or_locks(host, cte.ctequery)?
        {
            return Ok(true);
        }
    }
    for i in 0..host.list_len(qi.rtable) {
        let rte = host.rte_info(host.list_nth(qi.rtable, i));
        if rte.kind == PG_RTE_SUBQUERY
            && rte.subquery.is_some()
            && tree_writes_or_locks(host, rte.subquery)?
        {
            return Ok(true);
        }
    }
    for sub_q in host.collect_sublink_queries(q)? {
        if tree_writes_or_locks(host, sub_q)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn tree_outer_selfref<H: CteReadEvalHost>(
    host: &mut H,
    q: PgPtr,
    depth: u32,
) -> Result<bool, H::Error> {
    if q.is_none() {
        return Ok(false);
    }
    host.check_stack_and_int()?;
    let next_d = depth + 1;
    let qi = host.query_info(q);
    for i in 0..host.list_len(qi.rtable) {
        let rte = host.rte_info(host.list_nth(qi.rtable, i));
        if rte.kind == PG_RTE_CTE && (rte.flags & PG_RTE_SELF_REF) != 0 && rte.ctelevelsup >= next_d
        {
            return Ok(true);
        }
        if rte.kind == PG_RTE_SUBQUERY
            && rte.subquery.is_some()
            && tree_outer_selfref(host, rte.subquery, next_d)?
        {
            return Ok(true);
        }
    }
    for i in 0..host.list_len(qi.ctes) {
        let cte = host.cte_info(host.list_nth(qi.ctes, i));
        if cte.ctequery.is_some()
            && host.node_kind(cte.ctequery) == PG_NODE_QUERY
            && tree_outer_selfref(host, cte.ctequery, next_d)?
        {
            return Ok(true);
        }
    }
    for sub_q in host.collect_sublink_queries(q)? {
        if tree_outer_selfref(host, sub_q, next_d)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Runs `sift_cte_inlined`.
pub fn run_cte_inlined<H: CteReadEvalHost>(host: &mut H, cte: PgPtr) -> Result<bool, H::Error> {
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

fn jointree_quals_and_single_rtr<H: CteReadEvalHost>(
    host: &H,
    jointree: PgPtr,
) -> (bool, bool, bool) {
    if jointree.is_none() {
        return (false, false, false);
    }
    let jt = host.join_info(jointree);
    (
        true,
        jt.quals.is_some(),
        host.list_len(jt.a) == 1 && host.node_kind(host.list_nth(jt.a, 0)) == PG_NODE_RANGE_TBL_REF,
    )
}

fn body_single_rel_info<H: CteReadEvalHost>(
    host: &H,
    body: PgPtr,
) -> (u32, bool, bool, bool, bool) {
    let qi = host.query_info(body);
    let (has_jt, jt_quals, jt_single_rtr) = jointree_quals_and_single_rtr(host, qi.jointree);
    let single_rel = host.list_len(qi.rtable) == 1
        && host.rte_info(host.list_nth(qi.rtable, 0)).kind == PG_RTE_RELATION;
    (qi.flags, has_jt, jt_quals, jt_single_rtr, single_rel)
}

/// Runs `sift_cte_body_filters`.
pub(crate) fn run_body_filters<H: CteReadEvalHost>(host: &H, body: PgPtr) -> bool {
    let (flags, has_jt, jt_quals, jt_single_rtr, single_rel) = body_single_rel_info(host, body);
    cte_body_filters(flags, has_jt, jt_quals, jt_single_rtr, single_rel)
}

pub(crate) fn append_fence_rtis<H: CteReadEvalHost>(
    host: &mut H,
    q: PgPtr,
    rtis_bms: PgPtr,
    out: &mut PgPtr,
) -> Result<(), H::Error> {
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
    q: PgPtr,
    uncond_reach_rtis: PgPtr,
    body: PgPtr,
    is_jsonb: bool,
    fence_rtes: &mut PgPtr,
    deferred_fence_rtes: &mut PgPtr,
) -> Result<(), H::Error> {
    let (flags, has_jt, _, jt_single_rtr, single_rel) = body_single_rel_info(host, body);
    let where_has_any = if has_jt {
        let quals = host.join_info(host.query_info(body).jointree).quals;
        host.has_any_sublink_in_expr(quals)?
    } else {
        false
    };
    if lat_fence_needed(flags, where_has_any, has_jt, jt_single_rtr, single_rel) {
        let target = if is_jsonb {
            deferred_fence_rtes
        } else {
            fence_rtes
        };
        append_fence_rtis(host, q, uncond_reach_rtis, target)?;
    }
    Ok(())
}

/// Runs `sift_cte_col_evaluated`.
pub(crate) fn run_col_evaluated<H: CteReadEvalHost>(
    host: &mut H,
    q: PgPtr,
    rti: u32,
    col: i16,
    all: bool,
    used: PgPtr,
) -> Result<bool, H::Error> {
    let qi = host.query_info(q);
    for i in 0..host.list_len(qi.gclause) {
        if host.sgc_expr_is_col(q, host.list_nth(qi.gclause, i), rti, col)? {
            return Ok(true);
        }
    }
    for i in 0..host.list_len(qi.tlist) {
        let (kept, expr) = host.te_kept_and_expr(host.list_nth(qi.tlist, i), all, used);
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
    q: PgPtr,
    having: PgPtr,
    rti: u32,
    col: i16,
    all: bool,
    used: PgPtr,
) -> Result<bool, H::Error> {
    if run_col_evaluated(host, q, rti, col, all, used)? {
        return Ok(true);
    }
    host.agg_arg_has_col(having, rti, col)
}

/// Runs `sift_cte_reader_conds`.
pub fn run_reader_conds<H: CteReadEvalHost>(host: &mut H, q: PgPtr) -> Result<PgPtr, H::Error> {
    let mut out = PgPtr::default();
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
    conds: PgPtr,
    rti: u32,
    folded: PgPtr,
) -> Result<bool, H::Error> {
    for i in 0..host.list_len(conds) {
        if !host.cond_on_folded_ok(host.list_nth(conds, i), rti, folded)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn query_is_passthrough_wrapper<H: CteReadEvalHost>(host: &H, q: PgPtr) -> bool {
    let qi = host.query_info(q);
    let (has_jt, jt_quals, jt_single_rtr) = jointree_quals_and_single_rtr(host, qi.jointree);
    is_passthrough_wrapper(qi.flags, has_jt, jt_quals, jt_single_rtr)
}

fn count_union_arms<H: CteReadEvalHost>(
    host: &mut H,
    uq: PgPtr,
    n: PgPtr,
) -> Result<i32, H::Error> {
    if n.is_none() {
        return Ok(0);
    }
    let ji = host.join_info(n);
    if ji.kind == PG_NODE_RANGE_TBL_REF {
        let rti = ji.rti as usize;
        let rtable = host.query_info(uq).rtable;
        let mut sub = if rti >= 1 && rti <= host.list_len(rtable) {
            let r = host.rte_info(host.list_nth(rtable, rti - 1));
            if r.kind == PG_RTE_SUBQUERY {
                r.subquery
            } else {
                PgPtr::default()
            }
        } else {
            PgPtr::default()
        };
        while sub.is_some()
            && (host.query_info(sub).flags & PG_Q_HAS_SETOPS) == 0
            && query_is_passthrough_wrapper(host, sub)
        {
            let sqi = host.query_info(sub);
            let srti = host
                .join_info(host.list_nth(host.join_info(sqi.jointree).a, 0))
                .rti as usize;
            let srtable = sqi.rtable;
            sub = if srti >= 1 && srti <= host.list_len(srtable) {
                let sr = host.rte_info(host.list_nth(srtable, srti - 1));
                if sr.kind == PG_RTE_SUBQUERY {
                    sr.subquery
                } else {
                    PgPtr::default()
                }
            } else {
                PgPtr::default()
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
    q: PgPtr,
    stack: PgPtr,
    readers: i32,
    union_owner: &mut PgPtr,
    union_arms: &mut i32,
    mixed_readers: &mut bool,
) -> Result<(), H::Error> {
    let qi = host.query_info(q);
    let mut owner_q = PgPtr::default();
    let in_union_init = (qi.flags & PG_Q_HAS_AGGS) != 0
        && (qi.flags & PG_Q_HAS_GROUP_CLAUSE) != 0
        && host.list_len(stack) >= 2;
    if in_union_init {
        let mut lvl = 1usize;
        while lvl < host.list_len(stack) {
            let uq = host.list_nth(stack, lvl);
            let u_setops = host.query_info(uq).setops;
            if u_setops.is_some() && run_cte_union_all(host, u_setops)? {
                owner_q = uq;
                lvl += 1;
            } else if query_is_passthrough_wrapper(host, uq) {
                lvl += 1;
            } else {
                break;
            }
        }
    }
    let in_union = owner_q.is_some();
    let upd = eval_exact_reader_update(
        readers,
        in_union,
        union_owner.is_none(),
        *union_owner == owner_q,
    );
    if upd.set_owner {
        *union_owner = if in_union { owner_q } else { PgPtr::default() };
        *union_arms = if in_union {
            count_union_arms(host, owner_q, host.query_info(owner_q).setops)?
        } else {
            0
        };
    }
    if upd.set_mixed {
        *mixed_readers = true;
    }
    Ok(())
}

/// Runs `sift_cte_drops_rows` on a `Query *` (or expression node).
pub fn run_drops_rows<H: CteReadEvalHost>(
    host: &mut H,
    n: PgPtr,
    body: PgPtr,
) -> Result<bool, H::Error> {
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
        (
            jt.quals.is_some(),
            len,
            len > 0 && host.node_kind(host.list_nth(jt.a, 0)) == PG_NODE_RANGE_TBL_REF,
        )
    } else {
        (false, 0, false)
    };
    let gb_ok =
        if (qi.flags & (crate::pg_ast::PG_Q_HAS_LIMIT | crate::pg_ast::PG_Q_HAS_OFFSET)) != 0 {
            host.grouped_bounds_ok(n)?
        } else {
            true
        };
    let (having_folded, having_non_agg) = host.fold_having_keeps_rows(n)?;
    if !query_keeps_rows(QueryKeepsRowsArgs {
        q_flags: qi.flags,
        grouped_bounds_ok: gb_ok,
        has_jointree: has_jt,
        jt_has_quals: jt_quals,
        jt_from_len: jt_len,
        jt_first_is_rtr: jt_first_rtr,
        having_folded_ok: having_folded,
        having_has_non_agg_clause: having_non_agg,
    }) {
        return Ok(true);
    }
    host.query_exprs_drop_rows(n, body)
}

/// Runs `float_arith_node_ok` over an expression/list tree.
pub(crate) fn run_float_arith_node_ok<H: CteReadEvalHost>(
    host: &mut H,
    n: PgPtr,
    q: PgPtr,
) -> Result<bool, H::Error> {
    if n.is_none() {
        return Ok(true);
    }
    host.check_stack_and_int()?;
    match host.node_kind(n) {
        PG_NODE_VAR | PG_NODE_CONST => Ok(true),
        PG_NODE_LIST => {
            for i in 0..host.list_len(n) {
                if !run_float_arith_node_ok(host, host.list_nth(n, i), q)? {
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
pub fn run_float_agg_ok<H: CteReadEvalHost>(
    host: &mut H,
    a: PgPtr,
    q: PgPtr,
    quiet_args: bool,
) -> Result<bool, H::Error> {
    let (aggfnoid, flags, args_list) = host.aggref_float_info(a)?;
    if !float_agg_ok(
        (flags & 1) != 0,
        (flags & 2) != 0,
        (flags & 4) != 0,
        aggfnoid,
        true,
    ) {
        return Ok(false);
    }
    let args_ok = if quiet_args {
        !host.expr_may_raise(q, args_list)?
    } else {
        run_float_arith_node_ok(host, args_list, q)?
    };
    Ok(float_agg_ok(
        (flags & 1) != 0,
        (flags & 2) != 0,
        (flags & 4) != 0,
        aggfnoid,
        args_ok,
    ))
}

pub use crate::cte::read_eval_quiet::run_postagg_mat_dep_ok;
pub use crate::cte::read_eval_quiet::run_quiet_own_raises_ok;
