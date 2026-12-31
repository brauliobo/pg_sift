use super::{hook_dispatch, host, planner_costs};
use crate::planner_maintenance::plan::ast::{
    BTEQUAL_STRAT, BTREE_AM_OID, FLOAT8OID, INT8OID, INTERNALOID, NT_CONST, NT_CUSTOMSCAN, NT_FUNCEXPR, NT_GATHER,
    NT_GATHERMERGE, NT_INCREMENTALSORT, NT_LIMIT, NT_MERGEAPPEND, NT_OPEXPR, NT_PARAM, NT_RESTRICTINFO, NT_RESULT,
    NT_SAOP, NT_VAR, PlanIndex, PlanList, PlanNode, PlanRel, PlanRoot, PlanSet, PlanStmt, SIFT_PRIV_GROUP, SIFT_PRIV_K,
    SIFT_PRIV_KEYOPS, SIFT_PRIV_LATE, SIFT_PRIV_MODE, SIFT_PRIV_TIES, TEXTOID, bms_is_empty, bms_is_member,
    bms_is_subset, bms_singleton_member, catalog_oids, idx_info, list_append, list_concat, list_int_at, list_iter,
    list_len, list_pair, list_ptr_at, list_set_nth, list_set_nth_int, make_bool_const, make_int4_const,
    make_int8_const, make_oid_const, node_equal, node_inspect, opt_node_ptr, plan_live, planner_globals, root_info,
    strip_relabel,
};
use crate::planner_maintenance::planner;
use core::cell::Cell;
use core::ptr;
use sift_bm25::planner_rules::{tie_hybrid_k, tie_limit_rows, tie_ranked_scan_ok};
use sift_host::SiftError;
use sift_pg_base::sys::pg_layout;
const SELF_ITEM_POINTER_ATTR: i64 = -1;
const SIFT_HYBP_DIR: usize = 0;
const SIFT_HYBP_K: usize = 4;
const SIFT_HYBP_RANKED: usize = 5;
const SIFT_HYBP_TIES: usize = 6;
sift_pg_base::pg_backend_local! {
    static FLOAT_FAMILY_OID: Cell<u32> = const { Cell::new(0) };
}
fn key_column_is(
    expr: Option<PlanNode<'_>>,
    relid: u32,
    attno: i32,
    keyexpr: Option<PlanNode<'_>>,
) -> Result<bool, SiftError> {
    let e = strip_relabel(opt_node_ptr(expr))?;
    if attno != 0 {
        let vi = node_inspect(e);
        return Ok(vi.tag == NT_VAR && vi.kind as u32 == relid && vi.level == 0 && vi.number as i32 == attno);
    }
    node_equal(e, strip_relabel(opt_node_ptr(keyexpr))?.cast())
}
fn sections_elements<'a>(expr: Option<PlanNode<'a>>) -> Result<PlanList<'a>, SiftError> {
    let fi = node_inspect(opt_node_ptr(expr));
    if fi.tag != NT_FUNCEXPR {
        return Ok(PlanList::NIL);
    }
    let (args, funcid) = (fi.child, fi.oid as u32);
    // SAFETY: `args` is NIL or a live argument list of `FuncExpr`.
    planner_costs::sections_elems(unsafe { PlanList::from_raw(args.cast()) }, u64::from(funcid))
}
pub(crate) fn key_is_whole(
    nkey: usize,
    keys: &[i32],
    exprs: PlanList<'_>,
    relid: u32,
    expr: Option<PlanNode<'_>>,
) -> Result<bool, SiftError> {
    // SAFETY: `strip_relabel` returns null or a live planner node.
    let e = unsafe { PlanNode::from_raw(strip_relabel(opt_node_ptr(expr))?.cast()) };
    if nkey == 1 {
        let ke = if keys[0] == 0 { exprs.get(0) } else { None };
        return key_column_is(e, relid, keys[0], ke);
    }
    let elems = sections_elements(e)?;
    if elems.len() != nkey {
        return Ok(false);
    }
    let mut expr_it = exprs.iter();
    for (&attno, elem) in keys.iter().take(nkey).zip(elems.iter()) {
        let ke = if attno == 0 { expr_it.next().flatten() } else { None };
        if !key_column_is(elem, relid, attno, ke)? {
            return Ok(false);
        }
    }
    Ok(true)
}
pub(crate) fn index_matches_key(index: PlanIndex<'_>, expr: Option<PlanNode<'_>>) -> Result<bool, SiftError> {
    let cat = catalog_oids()?;
    let idx = idx_info(index.as_ptr().cast());
    if idx.am as u32 != cat.am {
        return Ok(false);
    }
    let keys = idx.key_cols();
    // SAFETY: `idx.expressions` is NIL or a live list belonging to `index`.
    let exprs = unsafe { PlanList::from_raw(idx.expressions.cast()) };
    key_is_whole(keys.len(), keys, exprs, idx.relid as u32, expr)
}
fn unwrap_promotable_clause(
    clause: PlanNode<'_>,
    index: PlanIndex<'_>,
) -> Result<Option<(host::IdxInfo, host::NodeInfo)>, SiftError> {
    let idx = idx_info(index.as_ptr().cast());
    let mut clause_p = clause.as_ptr().cast();
    let mut ci = node_inspect(clause_p);
    if ci.tag == NT_RESTRICTINFO {
        // SAFETY: `idx.rel` is the live `RelOptInfo` of `index`.
        let ok = planner::promotable(clause, unsafe { plan_live(idx.rel)? })?;
        if !ok {
            return Ok(None);
        }
        clause_p = ci.child;
        ci = node_inspect(clause_p);
    }
    Ok(Some((idx, ci)))
}
pub(crate) fn match_clause_node<'a>(
    clause: PlanNode<'a>,
    index: PlanIndex<'a>,
) -> Result<Option<PlanNode<'a>>, SiftError> {
    let cat = catalog_oids()?;
    let Some((idx, ci)) = unwrap_promotable_clause(clause, index)? else {
        return Ok(None);
    };
    let args = if ci.tag == NT_OPEXPR && ci.oid as u32 == cat.match_op {
        ci.child
    } else if ci.tag == NT_FUNCEXPR && ci.oid as u32 == cat.match_func {
        ci.child
    } else if ci.tag == NT_FUNCEXPR && ci.oid as u32 == cat.match_idx_func {
        let a = ci.child;
        let a3 = node_inspect(list_ptr_at(a.cast(), 2));
        if a3.tag != NT_CONST {
            return Ok(None);
        }
        let serves = planner::serves(idx.oid, a3.value)?;
        if !serves {
            return Ok(None);
        }
        a
    } else {
        return Ok(None);
    };
    let (lhs, rhs) = list_pair(args.cast());
    // SAFETY: `lhs` is null or a live argument node of `args`.
    if !index_matches_key(index, unsafe { PlanNode::from_raw(lhs.cast()) })? {
        return Ok(None);
    }
    let bad = planner::has_vars(unsafe { PlanNode::from_raw(rhs.cast()) })?;
    if bad {
        return Ok(None);
    }
    // SAFETY: `rhs` is a live expression node belonging to `clause`.
    Ok(unsafe { PlanNode::from_raw(rhs.cast()) })
}
pub fn match_clause(
    clause: *mut sift_abi::PgNode,
    index: *mut sift_abi::HostIndexOptInfo,
) -> Result<Option<*mut sift_abi::PgNode>, SiftError> {
    // SAFETY: cross-crate planner callers pass live `Node` and `IndexOptInfo` pointers.
    let (Some(clause), Some(index)) =
        (unsafe { PlanNode::from_raw(clause.cast()) }, unsafe { PlanIndex::from_raw(index.cast()) })
    else {
        return Ok(None);
    };
    Ok(match_clause_node(clause, index)?.map(|n| n.as_ptr().cast()))
}
fn match_any_clause<'a>(clause: PlanNode<'a>, index: PlanIndex<'a>) -> Result<Option<PlanNode<'a>>, SiftError> {
    let cat = catalog_oids()?;
    let Some((_, ci)) = unwrap_promotable_clause(clause, index)? else {
        return Ok(None);
    };
    if ci.tag != NT_SAOP || !ci.use_or || ci.oid as u32 != cat.match_op {
        return Ok(None);
    }
    let (lhs, rhs) = list_pair(ci.child.cast());
    // SAFETY: `lhs` is null or a live argument node of `ci.child`.
    if !index_matches_key(index, unsafe { PlanNode::from_raw(lhs.cast()) })?
        || planner::has_vars(unsafe { PlanNode::from_raw(rhs.cast()) })?
    {
        return Ok(None);
    }
    // SAFETY: `rhs` is a live expression node belonging to `clause`.
    Ok(unsafe { PlanNode::from_raw(rhs.cast()) })
}
fn match_or_clause<'a>(clause: PlanNode<'a>, index: PlanIndex<'a>) -> Result<Option<PlanNode<'a>>, SiftError> {
    let idx = idx_info(index.as_ptr().cast());
    let mut clause_p = clause.as_ptr().cast();
    let ci = node_inspect(clause_p);
    if ci.tag == NT_RESTRICTINFO {
        // SAFETY: `idx.rel` is the live `RelOptInfo` of `index`.
        let ok = planner::promotable(clause, unsafe { plan_live(idx.rel)? })?;
        if !ok {
            return Ok(None);
        }
        clause_p = ci.child;
    }
    let or_args = host::or_args(clause_p);
    if or_args.is_null() {
        return Ok(None);
    }
    let mut queries = ptr::null_mut();
    let mut all_const = true;
    for or_arg in list_iter(or_args) {
        // SAFETY: each element of `or_args` is a live clause node.
        let Some(arg_ref) = (unsafe { PlanNode::from_raw(or_arg.cast()) }) else {
            return Ok(None);
        };
        let Some(q) = match_clause_node(arg_ref, index)? else {
            return Ok(None);
        };
        let arg = strip_relabel(q.as_ptr().cast())?;
        // SAFETY: `arg` is null or a live expression node.
        let ty = planner::expr_type(unsafe { PlanNode::from_raw(arg.cast()) })? as u32;
        if ty != TEXTOID {
            return Ok(None);
        }
        let ai = node_inspect(arg);
        all_const &= ai.tag == NT_CONST && !ai.is_null;
        queries = list_append(queries, arg)?;
    }
    // SAFETY: `queries` is a live planner list.
    let arr = planner_costs::build_text_array(unsafe { PlanList::from_raw(queries.cast()) }, all_const)?;
    Ok(Some(arr))
}
pub(crate) fn rel_secured(root: PlanRoot<'_>, rel: PlanRel<'_>) -> Result<bool, SiftError> {
    let qsec = root_info(root.as_ptr().cast()).security;
    Ok(list_iter(host::rel_info(rel.as_ptr().cast()).restricts).any(|r| node_inspect(r).oid < qsec))
}
pub(crate) fn rinfo_pushable(ri: PlanNode<'_>) -> Result<bool, SiftError> {
    let r = node_inspect(ri.as_ptr().cast());
    if r.oid == 0 {
        return Ok(true);
    }
    // SAFETY: `r.child` is null or the live clause of `RestrictInfo`.
    Ok(!planner::leaked_vars(unsafe { PlanNode::from_raw(r.child.cast()) })?)
}
pub(crate) fn scan_match_clause<'a>(
    root: PlanRoot<'a>,
    mut clause: PlanNode<'a>,
    index: PlanIndex<'a>,
    ranked: bool,
) -> Result<Option<PlanNode<'a>>, SiftError> {
    let g = planner_globals();
    if ranked && g.rls_scores {
        let ci = node_inspect(clause.as_ptr().cast());
        if ci.tag == NT_RESTRICTINFO {
            let qsec = root_info(root.as_ptr().cast()).security;
            if ci.oid < qsec {
                return Ok(None);
            }
            // SAFETY: `ci.child` is the live clause inside `RestrictInfo`.
            clause = unsafe { plan_live(ci.child)? };
        }
    }
    if let Some(q) = match_clause_node(clause, index)? {
        return Ok(Some(q));
    }
    if let Some(q) = match_any_clause(clause, index)? {
        return Ok(Some(q));
    }
    match_or_clause(clause, index)
}
pub(crate) fn is_score_expr(expr: Option<PlanNode<'_>>, relid: u32) -> Result<Option<bool>, SiftError> {
    let Some(expr) = expr else {
        return Ok(None);
    };
    let fi = node_inspect(expr.as_ptr().cast());
    if fi.tag != NT_FUNCEXPR {
        return Ok(None);
    }
    let cat = catalog_oids()?;
    let funcid = fi.oid as u32;
    if funcid != cat.score_func && funcid != cat.max_score_func {
        return Ok(None);
    }
    let arg = strip_relabel(list_ptr_at(fi.child.cast(), 0))?;
    let vi = node_inspect(arg);
    if vi.tag != NT_VAR || vi.kind as u32 != relid || vi.level != 0 || vi.number != SELF_ITEM_POINTER_ATTR {
        return Ok(None);
    }
    Ok(Some(funcid == cat.max_score_func))
}
pub(crate) fn score_walker_collect<'a>(
    node: Option<PlanNode<'a>>,
    relid: u32,
    found: PlanList<'a>,
) -> Result<PlanList<'a>, SiftError> {
    let Some(node) = node else {
        return Ok(found);
    };
    let res = host::score_refs(node.as_ptr().cast(), found.as_ptr().cast(), u64::from(relid))?;
    // SAFETY: `score_refs` returns NIL or a live planner list.
    Ok(unsafe { PlanList::from_raw(res.cast()) })
}
pub(crate) fn reads_score_of(node: Option<PlanNode<'_>>, relid: u32) -> Result<bool, SiftError> {
    Ok(!score_walker_collect(node, relid, PlanList::NIL)?.is_empty())
}
fn score_operand(mut arg: Option<PlanNode<'_>>, relid: u32) -> Result<bool, SiftError> {
    let fi = node_inspect(opt_node_ptr(arg));
    if fi.tag == NT_FUNCEXPR && fi.float_cast {
        // SAFETY: first argument of the cast function is a live expression node.
        arg = unsafe { PlanNode::from_raw(list_ptr_at(fi.child.cast(), 0).cast()) };
    }
    Ok(is_score_expr(arg, relid)? == Some(false))
}
fn score_cutoff(clause: Option<PlanNode<'_>>, relid: u32) -> Result<Option<bool>, SiftError> {
    let ci = node_inspect(opt_node_ptr(clause));
    if ci.tag != NT_OPEXPR || list_len(ci.child.cast()) != 2 {
        return Ok(None);
    }
    let (a0, a1) = list_pair(ci.child.cast());
    // SAFETY: `a0` and `a1` are live operand nodes of `OpExpr`.
    let (a0_ref, a1_ref) = unsafe { (PlanNode::from_raw(a0.cast()), PlanNode::from_raw(a1.cast())) };
    let score_left = score_operand(a0_ref, relid)?;
    if !score_left && !score_operand(a1_ref, relid)? {
        return Ok(None);
    }
    let mut ff = FLOAT_FAMILY_OID.with(Cell::get);
    if ff == 0 {
        ff = planner::opfamily(u64::from(FLOAT8OID), u64::from(BTREE_AM_OID))? as u32;
        FLOAT_FAMILY_OID.with(|cell| cell.set(ff));
    }
    let strat = planner::op_strategy(ci.oid, u64::from(ff))? as i32;
    if strat == 0 || strat == BTEQUAL_STRAT {
        return Ok(None);
    }
    let cutoff = if score_left { a1_ref } else { a0_ref };
    if planner::unsafe_clause(cutoff)? {
        return Ok(None);
    }
    let lower = if score_left { strat > BTEQUAL_STRAT } else { strat < BTEQUAL_STRAT };
    Ok(Some(lower))
}
pub(crate) fn cuts_from_above(cuts: PlanList<'_>, relid: u32) -> Result<bool, SiftError> {
    for cut in cuts.iter().flatten() {
        // SAFETY: `child` of a `RestrictInfo` is its live clause node.
        let clause = unsafe { PlanNode::from_raw(node_inspect(cut.as_ptr().cast()).child.cast()) };
        if score_cutoff(clause, relid)? != Some(true) {
            return Ok(true);
        }
    }
    Ok(false)
}
pub(crate) fn is_partition(rel: PlanRel<'_>) -> Result<bool, SiftError> {
    Ok(host::rel_info(rel.as_ptr().cast()).kind == i64::from(pg_layout().relopt_other_member_rel))
}
fn pathkey_members<'a>(pk: PlanNode<'a>, rel: PlanRel<'a>) -> Result<PlanList<'a>, SiftError> {
    let members = host::path_members(pk.as_ptr().cast(), rel.as_ptr().cast())?;
    // SAFETY: `path_members` returns NIL or a live list of `EquivalenceMember`s.
    Ok(unsafe { PlanList::from_raw(members.cast()) })
}
fn pathkey_exprs<'a>(pk: PlanNode<'a>, rel: PlanRel<'a>) -> Result<PlanList<'a>, SiftError> {
    let mut exprs = ptr::null_mut();
    for m in pathkey_members(pk, rel)?.iter().flatten() {
        exprs = list_append(exprs, host::member_info(m.as_ptr().cast()).expr)?;
    }
    // SAFETY: `exprs` is NIL or a live list built in the planner context.
    Ok(unsafe { PlanList::from_raw(exprs.cast()) })
}
pub(crate) fn score_exprs<'a>(root: PlanRoot<'a>, rel: PlanRel<'a>) -> Result<PlanList<'a>, SiftError> {
    let part = is_partition(rel)?;
    let ri = host::rel_info(rel.as_ptr().cast());
    let relid = ri.relid as u32;
    let top_relid = if part { bms_singleton_member(ri.parents)? as u32 } else { relid };
    let rinfo = root_info(root.as_ptr().cast());
    // SAFETY: `rinfo.targets` and `rinfo.having` are null or live planner nodes.
    let mut found =
        score_walker_collect(unsafe { PlanNode::from_raw(rinfo.targets.cast()) }, top_relid, PlanList::NIL)?;
    found = score_walker_collect(unsafe { PlanNode::from_raw(rinfo.having.cast()) }, top_relid, found)?;
    let mut own = ptr::null_mut();
    for e in found.iter().flatten() {
        let adj = if part { hook_dispatch::adjust_attrs(root, e, rel)? } else { e };
        own = list_append(own, adj.as_ptr().cast())?;
    }
    // SAFETY: `own` is NIL or a live list built in the planner context.
    let mut own_list = unsafe { PlanList::from_raw(own.cast()) };
    if !rinfo.pathkeys.is_null() {
        // SAFETY: `rinfo.pathkeys` is a non-empty list of live `PathKey`s.
        if let Some(pk0) = unsafe { PlanNode::from_raw(list_ptr_at(rinfo.pathkeys, 0).cast()) } {
            let pexprs = pathkey_exprs(pk0, rel)?;
            // SAFETY: a `List` is a `Node`.
            own_list = score_walker_collect(unsafe { PlanNode::from_raw(pexprs.as_ptr().cast()) }, relid, own_list)?;
        }
    }
    Ok(own_list)
}
fn is_score_key(pk: PlanNode<'_>, rel: PlanRel<'_>) -> Result<bool, SiftError> {
    if !host::descending(pk.as_ptr().cast()) {
        return Ok(false);
    }
    let relid = host::rel_info(rel.as_ptr().cast()).relid as u32;
    for e in pathkey_exprs(pk, rel)?.iter() {
        if is_score_expr(e, relid)? == Some(false) {
            return Ok(true);
        }
    }
    Ok(false)
}
pub(crate) fn sorted_by_score<'a>(root: PlanRoot<'a>, rel: PlanRel<'a>) -> Result<Option<PlanNode<'a>>, SiftError> {
    let qpk = root_info(root.as_ptr().cast()).pathkeys;
    if qpk.is_null() {
        return Ok(None);
    }
    // SAFETY: `qpk` is a non-empty list of live `PathKey`s.
    let Some(pk) = (unsafe { PlanNode::from_raw(list_ptr_at(qpk, 0).cast()) }) else {
        return Ok(None);
    };
    Ok(is_score_key(pk, rel)?.then_some(pk))
}
pub(crate) fn query_limit(root: PlanRoot<'_>) -> Result<i64, SiftError> {
    let lt = root_info(root.as_ptr().cast()).limit;
    if !(lt > 0.0) {
        return Ok(0);
    }
    if lt >= f64::from(i32::MAX) {
        return Ok(i64::from(i32::MAX));
    }
    Ok(lt.ceil() as i64)
}
pub(crate) fn scan_limit(root: PlanRoot<'_>, ranked: bool) -> Result<i64, SiftError> {
    let k = query_limit(root)?;
    let qpk = root_info(root.as_ptr().cast()).pathkeys;
    if !ranked {
        return Ok(if qpk.is_null() { k } else { 0 });
    }
    if k > 0 && list_len(qpk) > 1 {
        let nk = crate::rank_search::sift_rank_next_k(k + 1);
        return Ok(nk.min(i64::from(i32::MAX)));
    }
    Ok(k)
}
pub(crate) fn joined_limit(
    root: PlanRoot<'_>,
    rel: PlanRel<'_>,
    k: i64,
    kept: f64,
    skip: PlanSet<'_>,
) -> Result<i64, SiftError> {
    if k <= 0 {
        return Ok(k);
    }
    let (root_p, rel_p) = (root.as_ptr().cast(), rel.as_ptr().cast());
    let rinfo = root_info(root_p);
    let rel_info = host::rel_info(rel_p);
    let mut pass = kept;
    for x in unsafe { sift_pg_base::pg::ast::bms_iter(rinfo.baserels.cast()) } {
        let other = host::range_info(root_p, x as u64);
        if other.rel.is_null()
            || other.rel == rel_p
            || other.tuples <= 0.0
            || bms_is_member(x, rel_info.parents)?
            || bms_is_member(x, skip.as_ptr().cast())?
        {
            continue;
        }
        let mut inner = true;
        for join in list_iter(rinfo.joins) {
            let sj = host::join_info(join);
            inner &= !bms_is_member(x, sj.min_left)? && !bms_is_member(x, sj.min_right)?;
        }
        if inner {
            pass *= (other.rows / other.tuples).min(1.0);
        }
    }
    if pass > 0.99 {
        return Ok(k);
    }
    let mean = ((3.0 + (9.0 + 4.0 * (k as f64)).sqrt()) / 2.0).powi(2);
    let est = (mean / pass.max(1.0 / 4096.0)).ceil().min(4096.0) as i64;
    Ok(k.max(est))
}
pub(crate) fn param_limits<'a>(root: PlanRoot<'a>) -> Result<PlanList<'a>, SiftError> {
    let q = host::query_limit(root.as_ptr().cast());
    if !q.simple || q.count.is_null() {
        return Ok(PlanList::NIL);
    }
    let lc = node_inspect(q.count);
    if lc.tag != NT_PARAM || lc.kind != i64::from(pg_layout().param_extern) {
        return Ok(PlanList::NIL);
    }
    let mut out = list_append(ptr::null_mut(), q.count)?;
    if q.offset.is_null() {
        // SAFETY: `out` is a live planner list.
        return Ok(unsafe { PlanList::from_raw(out.cast()) });
    }
    let lo = node_inspect(q.offset);
    if lo.tag == NT_CONST || (lo.tag == NT_PARAM && lo.kind == i64::from(pg_layout().param_extern)) {
        out = list_append(out, q.offset)?;
        // SAFETY: `out` is a live planner list.
        return Ok(unsafe { PlanList::from_raw(out.cast()) });
    }
    Ok(PlanList::NIL)
}
#[derive(Copy, Clone)]
pub(crate) struct KeyedOrder<'a> {
    pub pathkeys: PlanList<'a>,
    pub exprs: PlanList<'a>,
    pub keyops: PlanList<'a>,
}
impl Default for KeyedOrder<'_> {
    fn default() -> Self {
        Self { pathkeys: PlanList::NIL, exprs: PlanList::NIL, keyops: PlanList::NIL }
    }
}
pub(crate) fn keyed_order<'a>(root: PlanRoot<'a>, rel: PlanRel<'a>) -> Result<Option<KeyedOrder<'a>>, SiftError> {
    let (mut pathkeys, mut exprs, mut keyops) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    let (root_p, rel_p) = (root.as_ptr().cast(), rel.as_ptr().cast());
    let qpk = root_info(root_p).pathkeys;
    let ri = host::rel_info(rel_p);
    let relid = ri.relid as u32;
    let relids = ri.relids;
    for pk in list_iter(qpk) {
        // SAFETY: each entry of `qpk` is a live `PathKey`.
        let Some(pk_ref) = (unsafe { PlanNode::from_raw(pk.cast()) }) else {
            break;
        };
        if is_score_key(pk_ref, rel)? {
            pathkeys = list_append(pathkeys, pk)?;
            break;
        }
        let mut chosen = ptr::null_mut();
        let mut chosen_expr = ptr::null_mut();
        let mut chosen_dt = 0u32;
        for em_ref in pathkey_members(pk_ref, rel)?.iter().flatten() {
            let em_ptr = em_ref.as_ptr().cast();
            let em = host::member_info(em_ptr);
            // SAFETY: `em.expr` is a live expression node.
            let em_expr_ref = unsafe { PlanNode::from_raw(em.expr.cast()) };
            let varnos = planner::varnos(root, em_expr_ref)?;
            if !bms_is_empty(varnos.as_ptr().cast())?
                && bms_is_subset(varnos.as_ptr().cast(), relids)?
                && !reads_score_of(em_expr_ref, relid)?
                && !planner::volatile_or_subplan(em_expr_ref)?
            {
                chosen = em_ptr;
                chosen_expr = em.expr;
                chosen_dt = em.datatype as u32;
                break;
            }
        }
        if chosen.is_null() {
            break;
        }
        pathkeys = list_append(pathkeys, pk)?;
        let sk = host::sort_key(pk, u64::from(chosen_dt))?;
        let sortop = sk.operator as u32;
        if sortop == 0 {
            return Err(SiftError::invariant(format!(
                "sift: missing ordering operator for type {chosen_dt} in operator family {}",
                sk.family
            )));
        }
        exprs = list_append(exprs, chosen_expr)?;
        let mut triple = list_append(ptr::null_mut(), make_oid_const(sortop)?)?;
        triple = list_append(triple, make_oid_const(sk.collation as u32)?)?;
        triple = list_append(triple, make_bool_const(sk.nulls_first)?)?;
        keyops = list_concat(keyops, triple)?;
    }
    // SAFETY: `pathkeys`, `exprs`, and `keyops` are NIL or live planner lists.
    let ko = unsafe {
        KeyedOrder {
            pathkeys: PlanList::from_raw(pathkeys.cast()),
            exprs: PlanList::from_raw(exprs.cast()),
            keyops: PlanList::from_raw(keyops.cast()),
        }
    };
    Ok((!ko.exprs.is_empty()).then_some(ko))
}
/* ---- Ties & MergeAppend floor (`bm25_plan_match.c` lines 590-726) ---- */
fn rows_below<'a>(mut plan: Option<PlanNode<'a>>) -> Result<Option<PlanNode<'a>>, SiftError> {
    while let Some(p) = plan {
        let pi = node_inspect(p.as_ptr().cast());
        let pass = pi.detail.is_null()
            && ((pi.tag == NT_RESULT && !pi.constant_qual) || pi.tag == NT_GATHER || pi.tag == NT_GATHERMERGE);
        if !pass {
            break;
        }
        // SAFETY: `pi.child` is null or the live lefttree of `plan`.
        plan = unsafe { PlanNode::from_raw(pi.child.cast()) };
    }
    Ok(plan)
}
fn private_int(cs_priv: PlanList<'_>, field: i64) -> Result<i64, SiftError> {
    let ci = node_inspect(list_ptr_at(cs_priv.as_ptr().cast(), field as usize));
    Ok(if ci.oid as u32 == INT8OID { ci.value as i64 } else { i64::from(ci.value as i32) })
}
fn ranked_scan<'a>(plan: Option<PlanNode<'a>>) -> Result<Option<PlanNode<'a>>, SiftError> {
    let Some(plan) = plan else {
        return Ok(None);
    };
    let pi = node_inspect(plan.as_ptr().cast());
    if pi.tag != NT_CUSTOMSCAN || pi.kind != 1 {
        return Ok(None);
    }
    // SAFETY: `pi.extra` is the `custom_private` list of the `CustomScan`.
    let cp = unsafe { PlanList::from_raw(pi.extra.cast()) };
    let ok = tie_ranked_scan_ok(
        private_int(cp, SIFT_PRIV_MODE)? as i32,
        private_int(cp, SIFT_PRIV_K)?,
        private_int(cp, SIFT_PRIV_LATE)?,
        cp.get(SIFT_PRIV_KEYOPS as usize).is_some(),
        !pi.detail.is_null(),
    );
    Ok(ok.then_some(plan))
}
fn tie_scan(plan: Option<PlanNode<'_>>, rows: i64) -> Result<(), SiftError> {
    let pi = node_inspect(opt_node_ptr(plan));
    if pi.tag == NT_CUSTOMSCAN && pi.kind == 3 {
        let ints = list_ptr_at(pi.extra, 0);
        if let Some(next_k) = tie_hybrid_k(
            list_int_at(ints.cast(), SIFT_HYBP_DIR),
            list_int_at(ints.cast(), SIFT_HYBP_RANKED) != 0,
            list_int_at(ints.cast(), SIFT_HYBP_K),
            rows,
        ) {
            list_set_nth_int(ints.cast(), SIFT_HYBP_K, next_k);
            list_set_nth_int(ints.cast(), SIFT_HYBP_TIES, 1);
        }
        return Ok(());
    }
    let Some(cs) = ranked_scan(plan)? else {
        return Ok(());
    };
    let cp = node_inspect(cs.as_ptr().cast()).extra;
    list_set_nth(cp, SIFT_PRIV_K as usize, make_int8_const(rows)?);
    list_set_nth(cp, SIFT_PRIV_TIES as usize, make_int4_const(1)?);
    Ok(())
}
fn floor_scans(stmt: PlanStmt<'_>, merge: PlanNode<'_>, rows: i64) -> Result<(), SiftError> {
    let g = planner_globals();
    let mplans = node_inspect(merge.as_ptr().cast()).extra;
    if !g.parallel_scan || list_len(mplans) < 2 {
        return Ok(());
    }
    for p in list_iter(mplans) {
        // SAFETY: each element of `mplans` is a live `Plan` node.
        let cs = ranked_scan(unsafe { PlanNode::from_raw(p.cast()) })?;
        let Some(cs) = cs else {
            return Ok(());
        };
        // SAFETY: `extra` of `CustomScan` is its `custom_private` list.
        let cp = unsafe { PlanList::from_raw(node_inspect(cs.as_ptr().cast()).extra.cast()) };
        if private_int(cp, SIFT_PRIV_K)? != rows {
            return Ok(());
        }
    }
    let pid = host::add_param(stmt.as_ptr().cast(), u64::from(INTERNALOID))? as i32;
    for p in list_iter(mplans) {
        let cp = node_inspect(p).extra;
        list_set_nth(cp, SIFT_PRIV_GROUP as usize, make_int4_const(pid)?);
    }
    Ok(())
}
pub(crate) fn tie_node(stmt: PlanStmt<'_>, plan: PlanNode<'_>) -> Result<(), SiftError> {
    let pi = node_inspect(plan.as_ptr().cast());
    if pi.tag != NT_LIMIT || pi.kind != i64::from(pg_layout().limit_option_count) {
        return Ok(());
    }
    let cnt = node_inspect(pi.extra.cast());
    if cnt.tag != NT_CONST || cnt.is_null {
        return Ok(());
    }
    let off_val = if !pi.lists.is_null() {
        let off = node_inspect(pi.lists.cast());
        if off.tag != NT_CONST || off.is_null {
            return Ok(());
        }
        off.value as i64
    } else {
        0
    };
    let max_hint = host::limit_hint();
    let Some(rows) = tie_limit_rows(cnt.value as i64, off_val, max_hint) else {
        return Ok(());
    };
    // SAFETY: `pi.child` is null or the live child plan of `Limit`.
    let below = rows_below(unsafe { PlanNode::from_raw(pi.child.cast()) })?;
    let bi = node_inspect(opt_node_ptr(below));
    if bi.tag == NT_INCREMENTALSORT {
        // SAFETY: `bi.child` is null or the live child plan of `IncrementalSort`.
        tie_scan(rows_below(unsafe { PlanNode::from_raw(bi.child.cast()) })?, rows)?;
    } else if bi.tag == NT_MERGEAPPEND
        && let Some(below) = below
    {
        floor_scans(stmt, below, rows)?;
    }
    Ok(())
}
