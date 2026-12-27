use super::hook_dispatch;
use super::host;
use super::planner_costs;
use crate::planner_maintenance::planner;

use core::cell::Cell;
use core::ffi::c_void;
use core::ptr;
use sift_pg_base::sys::pg_layout;

use sift_bm25::planner_rules::{tie_hybrid_k, tie_limit_rows, tie_ranked_scan_ok};
use sift_host::SiftError;

use crate::guard::opt_slice;
use crate::planner_maintenance::plan::ast::BTEQUAL_STRAT;
use crate::planner_maintenance::plan::ast::BTREE_AM_OID;
use crate::planner_maintenance::plan::ast::FLOAT8OID;
use crate::planner_maintenance::plan::ast::INT8OID;
use crate::planner_maintenance::plan::ast::INTERNALOID;
use crate::planner_maintenance::plan::ast::NT_CONST;
use crate::planner_maintenance::plan::ast::NT_CUSTOMSCAN;
use crate::planner_maintenance::plan::ast::NT_FUNCEXPR;
use crate::planner_maintenance::plan::ast::NT_GATHER;
use crate::planner_maintenance::plan::ast::NT_GATHERMERGE;
use crate::planner_maintenance::plan::ast::NT_INCREMENTALSORT;
use crate::planner_maintenance::plan::ast::NT_LIMIT;
use crate::planner_maintenance::plan::ast::NT_MERGEAPPEND;
use crate::planner_maintenance::plan::ast::NT_OPEXPR;
use crate::planner_maintenance::plan::ast::NT_PARAM;
use crate::planner_maintenance::plan::ast::NT_RESTRICTINFO;
use crate::planner_maintenance::plan::ast::NT_RESULT;
use crate::planner_maintenance::plan::ast::NT_SAOP;
use crate::planner_maintenance::plan::ast::NT_VAR;
use crate::planner_maintenance::plan::ast::SIFT_PRIV_GROUP;
use crate::planner_maintenance::plan::ast::SIFT_PRIV_K;
use crate::planner_maintenance::plan::ast::SIFT_PRIV_KEYOPS;
use crate::planner_maintenance::plan::ast::SIFT_PRIV_LATE;
use crate::planner_maintenance::plan::ast::SIFT_PRIV_MODE;
use crate::planner_maintenance::plan::ast::SIFT_PRIV_TIES;
use crate::planner_maintenance::plan::ast::TEXTOID;
use crate::planner_maintenance::plan::ast::bms_is_empty;
use crate::planner_maintenance::plan::ast::bms_is_member;
use crate::planner_maintenance::plan::ast::bms_is_subset;
use crate::planner_maintenance::plan::ast::bms_next_member;
use crate::planner_maintenance::plan::ast::bms_singleton_member;
use crate::planner_maintenance::plan::ast::catalog_oids;
use crate::planner_maintenance::plan::ast::idx_info;
use crate::planner_maintenance::plan::ast::list_append;
use crate::planner_maintenance::plan::ast::list_concat;
use crate::planner_maintenance::plan::ast::list_len;
use crate::planner_maintenance::plan::ast::list_nth;
use crate::planner_maintenance::plan::ast::list_nth_int;
use crate::planner_maintenance::plan::ast::list_set_nth;
use crate::planner_maintenance::plan::ast::list_set_nth_int;
use crate::planner_maintenance::plan::ast::make_bool_const;
use crate::planner_maintenance::plan::ast::make_int4_const;
use crate::planner_maintenance::plan::ast::make_int8_const;
use crate::planner_maintenance::plan::ast::make_oid_const;
use crate::planner_maintenance::plan::ast::node_equal;
use crate::planner_maintenance::plan::ast::node_inspect;
use crate::planner_maintenance::plan::ast::planner_globals;
use crate::planner_maintenance::plan::ast::root_info;
use crate::planner_maintenance::plan::ast::strip_relabel;

const SELF_ITEM_POINTER_ATTR: i64 = -1;
const SIFT_HYBP_DIR: usize = 0;
const SIFT_HYBP_K: usize = 4;
const SIFT_HYBP_RANKED: usize = 5;
const SIFT_HYBP_TIES: usize = 6;

thread_local! {
    static FLOAT_FAMILY_OID: Cell<u32> = const { Cell::new(0) };
}

fn key_column_is(
    expr: *mut sift_abi::PgNode,
    relid: u32,
    attno: i32,
    keyexpr: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let e = strip_relabel(expr)?;
    if attno != 0 {
        let vi = node_inspect(e);
        return Ok(vi.tag == NT_VAR
            && vi.kind as u32 == relid
            && vi.level == 0
            && vi.number as i32 == attno);
    }
    node_equal(e, strip_relabel(keyexpr)?.cast())
}

fn sections_elements(expr: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgList, SiftError> {
    let fi = node_inspect(expr);
    if fi.tag != NT_FUNCEXPR {
        return Ok(ptr::null_mut());
    }
    let args = fi.child;
    let funcid = fi.oid as u32;
    let r = planner_costs::sections_elems(args.cast(), u64::from(funcid))?;
    Ok(r)
}

pub(crate) fn key_is_whole(
    nkey: usize,
    keys: &[i32],
    exprs: *mut sift_abi::PgList,
    relid: u32,
    expr: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let e = strip_relabel(expr)?;
    if nkey == 1 {
        let ke = if keys[0] == 0 {
            list_nth(exprs, 0)
        } else {
            ptr::null_mut()
        };
        return key_column_is(e, relid, keys[0], ke);
    }
    let elems = sections_elements(e)?;
    if list_len(elems) != nkey {
        return Ok(false);
    }
    let mut kpos = 0usize;
    for (k, &attno) in keys.iter().take(nkey).enumerate() {
        let ke = if attno == 0 {
            let v = list_nth(exprs, kpos);
            kpos += 1;
            v
        } else {
            ptr::null_mut()
        };
        if !key_column_is(list_nth(elems, k), relid, attno, ke)? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn index_matches_key(
    index: *mut sift_abi::HostIndexOptInfo,
    expr: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let cat = catalog_oids()?;
    let idx = crate::planner_maintenance::plan::ast::idx_info(index);
    if idx.am as u32 != cat.am {
        return Ok(false);
    }
    let nkey = idx.nkeys.max(0) as usize;
    let keys = unsafe { opt_slice(idx.keys.cast::<i32>(), nkey) };
    key_is_whole(nkey, keys, idx.expressions, idx.relid as u32, expr)
}

fn unwrap_promotable_clause(
    mut clause: *mut sift_abi::PgNode,
    index: *mut sift_abi::HostIndexOptInfo,
) -> Result<Option<(host::IdxInfo, host::NodeInfo)>, SiftError> {
    let idx = idx_info(index);
    let mut ci = node_inspect(clause);
    if ci.tag == NT_RESTRICTINFO {
        let ok = planner::promotable(clause, idx.rel)?;
        if !ok {
            return Ok(None);
        }
        clause = ci.child;
        ci = node_inspect(clause);
    }
    Ok(Some((idx, ci)))
}

pub(crate) fn match_clause(
    clause: *mut sift_abi::PgNode,
    index: *mut sift_abi::HostIndexOptInfo,
) -> Result<Option<*mut sift_abi::PgNode>, SiftError> {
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
        let a3 = node_inspect(list_nth(a.cast(), 2));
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
    let lhs = list_nth(args.cast(), 0);
    let rhs = list_nth(args.cast(), 1);
    if !index_matches_key(index, lhs)? {
        return Ok(None);
    }
    let bad = planner::has_vars(rhs)?;
    if bad {
        return Ok(None);
    }
    Ok(Some(rhs))
}

fn match_any_clause(
    clause: *mut sift_abi::PgNode,
    index: *mut sift_abi::HostIndexOptInfo,
) -> Result<Option<*mut sift_abi::PgNode>, SiftError> {
    let cat = catalog_oids()?;
    let Some((_, ci)) = unwrap_promotable_clause(clause, index)? else {
        return Ok(None);
    };
    if ci.tag != NT_SAOP || !ci.use_or || ci.oid as u32 != cat.match_op {
        return Ok(None);
    }
    let lhs = list_nth(ci.child.cast(), 0);
    let rhs = list_nth(ci.child.cast(), 1);
    if !index_matches_key(index, lhs)? || planner::has_vars(rhs)? {
        return Ok(None);
    }
    Ok(Some(rhs))
}

fn match_or_clause(
    mut clause: *mut sift_abi::PgNode,
    index: *mut sift_abi::HostIndexOptInfo,
) -> Result<Option<*mut sift_abi::PgNode>, SiftError> {
    let idx = crate::planner_maintenance::plan::ast::idx_info(index);
    let ci = node_inspect(clause);
    if ci.tag == NT_RESTRICTINFO {
        let ok = planner::promotable(clause, idx.rel)?;
        if !ok {
            return Ok(None);
        }
        clause = ci.child;
    }
    let or_args = host::or_args(clause);
    if or_args.is_null() {
        return Ok(None);
    }
    let mut queries = ptr::null_mut();
    let mut all_const = true;
    let nb = list_len(or_args);
    for i in 0..nb {
        let Some(q) = match_clause(list_nth(or_args, i), index)? else {
            return Ok(None);
        };
        let arg = strip_relabel(q)?;
        let ty = planner::expr_type(arg)? as u32;
        if ty != TEXTOID {
            return Ok(None);
        }
        let ai = node_inspect(arg);
        all_const &= ai.tag == NT_CONST && !ai.is_null;
        queries = list_append(queries, arg)?;
    }
    let arr = planner_costs::build_text_array(queries, all_const)?;
    Ok(Some(arr))
}

pub(crate) fn rel_secured(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
) -> Result<bool, SiftError> {
    let qsec = root_info(root).security;
    let br = host::rel_info(rel).restricts;
    let n = list_len(br);
    for i in 0..n {
        let ri = node_inspect(list_nth(br, i));
        if ri.oid < qsec {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn rinfo_pushable(ri: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    let r = node_inspect(ri);
    if r.oid == 0 {
        return Ok(true);
    }
    Ok(!planner::leaked_vars(r.child)?)
}

pub(crate) fn scan_match_clause(
    root: *mut sift_abi::HostPlannerInfo,
    mut clause: *mut sift_abi::PgNode,
    index: *mut sift_abi::HostIndexOptInfo,
    ranked: bool,
) -> Result<Option<*mut sift_abi::PgNode>, SiftError> {
    let g = planner_globals();
    if ranked && g.rls_scores {
        let ci = node_inspect(clause);
        if ci.tag == NT_RESTRICTINFO {
            let qsec = crate::planner_maintenance::plan::ast::root_info(root).security;
            if ci.oid < qsec {
                return Ok(None);
            }
            clause = ci.child;
        }
    }
    if let Some(q) = match_clause(clause, index)? {
        return Ok(Some(q));
    }
    if let Some(q) = match_any_clause(clause, index)? {
        return Ok(Some(q));
    }
    match_or_clause(clause, index)
}

pub(crate) fn is_score_expr(
    expr: *mut sift_abi::PgNode,
    relid: u32,
) -> Result<Option<bool>, SiftError> {
    let fi = node_inspect(expr);
    if fi.tag != NT_FUNCEXPR {
        return Ok(None);
    }
    let cat = catalog_oids()?;
    let funcid = fi.oid as u32;
    if funcid != cat.score_func && funcid != cat.max_score_func {
        return Ok(None);
    }
    let arg = strip_relabel(list_nth(fi.child.cast(), 0))?;
    let vi = node_inspect(arg);
    if vi.tag != NT_VAR
        || vi.kind as u32 != relid
        || vi.level != 0
        || vi.number != SELF_ITEM_POINTER_ATTR
    {
        return Ok(None);
    }
    Ok(Some(funcid == cat.max_score_func))
}

pub(crate) fn score_walker_collect(
    node: *mut sift_abi::PgNode,
    relid: u32,
    found: *mut sift_abi::PgList,
) -> Result<*mut sift_abi::PgList, SiftError> {
    if node.is_null() {
        return Ok(found);
    }
    Ok(host::score_refs(node, found, u64::from(relid))?)
}

pub(crate) fn reads_score_of(node: *mut sift_abi::PgNode, relid: u32) -> Result<bool, SiftError> {
    Ok(!score_walker_collect(node, relid, ptr::null_mut())?.is_null())
}

fn score_operand(mut arg: *mut c_void, relid: u32) -> Result<bool, SiftError> {
    let fi = node_inspect(arg.cast());
    if fi.tag == NT_FUNCEXPR && fi.float_cast {
        arg = list_nth(fi.child.cast(), 0).cast();
    }
    Ok(is_score_expr(arg.cast(), relid)? == Some(false))
}

fn score_cutoff(clause: *mut sift_abi::PgNode, relid: u32) -> Result<Option<bool>, SiftError> {
    let ci = node_inspect(clause);
    if ci.tag != NT_OPEXPR || list_len(ci.child.cast()) != 2 {
        return Ok(None);
    }
    let a0 = list_nth(ci.child.cast(), 0);
    let a1 = list_nth(ci.child.cast(), 1);
    let score_left = score_operand(a0.cast(), relid)?;
    if !score_left && !score_operand(a1.cast(), relid)? {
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
    let cutoff = if score_left { a1 } else { a0 };
    if planner::unsafe_clause(cutoff)? {
        return Ok(None);
    }
    let lower = if score_left {
        strat > BTEQUAL_STRAT
    } else {
        strat < BTEQUAL_STRAT
    };
    Ok(Some(lower))
}

pub(crate) fn cuts_from_above(cuts: *mut sift_abi::PgList, relid: u32) -> Result<bool, SiftError> {
    let n = list_len(cuts);
    for i in 0..n {
        let clause = node_inspect(list_nth(cuts, i)).child;
        if score_cutoff(clause, relid)? != Some(true) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn is_partition(rel: *mut sift_abi::HostRelOptInfo) -> Result<bool, SiftError> {
    Ok(host::rel_info(rel).kind == i64::from(pg_layout().relopt_other_member_rel))
}

fn pathkey_members(
    pk: *mut sift_abi::PgNode,
    rel: *mut sift_abi::HostRelOptInfo,
) -> Result<*mut sift_abi::PgList, SiftError> {
    Ok(host::path_members(pk, rel)?)
}

fn pathkey_exprs(
    pk: *mut sift_abi::PgNode,
    rel: *mut sift_abi::HostRelOptInfo,
) -> Result<*mut sift_abi::PgList, SiftError> {
    let members = pathkey_members(pk, rel)?;
    let mut exprs = ptr::null_mut();
    let n = list_len(members);
    for i in 0..n {
        let em = host::member_info(list_nth(members, i));
        exprs = list_append(exprs, em.expr)?;
    }
    Ok(exprs)
}

pub(crate) fn score_exprs(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
) -> Result<*mut sift_abi::PgList, SiftError> {
    let part = is_partition(rel)?;
    let ri = host::rel_info(rel);
    let relid = ri.relid as u32;
    let top_relid = if part {
        bms_singleton_member(ri.parents)? as u32
    } else {
        relid
    };
    let rinfo = crate::planner_maintenance::plan::ast::root_info(root);
    let mut found = score_walker_collect(rinfo.targets, top_relid, ptr::null_mut())?;
    found = score_walker_collect(rinfo.having, top_relid, found)?;
    let mut own = ptr::null_mut();
    let nf = list_len(found);
    for i in 0..nf {
        let e = list_nth(found, i);
        let adj = if part {
            hook_dispatch::adjust_attrs(root, e, rel)?
        } else {
            e
        };
        own = list_append(own, adj)?;
    }
    if !rinfo.pathkeys.is_null() {
        let pk0 = list_nth(rinfo.pathkeys, 0);
        let pexprs = pathkey_exprs(pk0, rel)?;
        own = score_walker_collect(pexprs.cast(), relid, own)?;
    }
    Ok(own)
}

fn is_score_key(
    pk: *mut sift_abi::PgNode,
    rel: *mut sift_abi::HostRelOptInfo,
) -> Result<bool, SiftError> {
    if !host::descending(pk) {
        return Ok(false);
    }
    let relid = host::rel_info(rel).relid as u32;
    let exprs = pathkey_exprs(pk, rel)?;
    let n = list_len(exprs);
    for i in 0..n {
        if is_score_expr(list_nth(exprs, i), relid)? == Some(false) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn sorted_by_score(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
) -> Result<Option<*mut sift_abi::PgNode>, SiftError> {
    let qpk = crate::planner_maintenance::plan::ast::root_info(root).pathkeys;
    if qpk.is_null() {
        return Ok(None);
    }
    let pk = list_nth(qpk, 0);
    Ok(is_score_key(pk, rel)?.then_some(pk))
}

pub(crate) fn query_limit(root: *mut sift_abi::HostPlannerInfo) -> Result<i64, SiftError> {
    let lt = crate::planner_maintenance::plan::ast::root_info(root).limit;
    if !(lt > 0.0) {
        return Ok(0);
    }
    if lt >= f64::from(i32::MAX) {
        return Ok(i64::from(i32::MAX));
    }
    Ok(lt.ceil() as i64)
}

pub(crate) fn scan_limit(
    root: *mut sift_abi::HostPlannerInfo,
    ranked: bool,
) -> Result<i64, SiftError> {
    let k = query_limit(root)?;
    let qpk = crate::planner_maintenance::plan::ast::root_info(root).pathkeys;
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
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    k: i64,
    kept: f64,
    skip: *mut sift_abi::PgBitmapset,
) -> Result<i64, SiftError> {
    if k <= 0 {
        return Ok(k);
    }
    let rinfo = crate::planner_maintenance::plan::ast::root_info(root);
    let rel_info = host::rel_info(rel);
    let mut pass = kept;
    let mut x = -1i32;
    loop {
        x = bms_next_member(rinfo.baserels, x)?;
        if x < 0 {
            break;
        }
        let other = host::range_info(root, x as u64);
        if other.rel.is_null()
            || other.rel == rel
            || other.tuples <= 0.0
            || bms_is_member(x, rel_info.parents)?
            || bms_is_member(x, skip)?
        {
            continue;
        }
        let mut inner = true;
        let nj = list_len(rinfo.joins);
        for j in 0..nj {
            let sj = host::join_info(list_nth(rinfo.joins, j));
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

pub(crate) fn param_limits(
    root: *mut sift_abi::HostPlannerInfo,
) -> Result<*mut sift_abi::PgList, SiftError> {
    let q = host::query_limit(root);
    if !q.simple || q.count.is_null() {
        return Ok(ptr::null_mut());
    }
    let lc = node_inspect(q.count);
    if lc.tag != NT_PARAM || lc.kind != i64::from(pg_layout().param_extern) {
        return Ok(ptr::null_mut());
    }
    let mut out = list_append(ptr::null_mut(), q.count)?;
    if q.offset.is_null() {
        return Ok(out);
    }
    let lo = node_inspect(q.offset);
    if lo.tag == NT_CONST || (lo.tag == NT_PARAM && lo.kind == i64::from(pg_layout().param_extern))
    {
        out = list_append(out, q.offset)?;
        return Ok(out);
    }
    Ok(ptr::null_mut())
}

#[derive(Copy, Clone)]
pub(crate) struct KeyedOrder {
    pub pathkeys: *mut sift_abi::PgList,
    pub exprs: *mut sift_abi::PgList,
    pub keyops: *mut sift_abi::PgList,
}

impl Default for KeyedOrder {
    fn default() -> Self {
        Self {
            pathkeys: ptr::null_mut(),
            exprs: ptr::null_mut(),
            keyops: ptr::null_mut(),
        }
    }
}

pub(crate) fn keyed_order(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
) -> Result<Option<KeyedOrder>, SiftError> {
    let mut ko = KeyedOrder::default();
    let qpk = crate::planner_maintenance::plan::ast::root_info(root).pathkeys;
    let ri = host::rel_info(rel);
    let relid = ri.relid as u32;
    let relids = ri.relids;
    let npk = list_len(qpk);
    for i in 0..npk {
        let pk = list_nth(qpk, i);
        if is_score_key(pk, rel)? {
            ko.pathkeys = list_append(ko.pathkeys, pk)?;
            break;
        }
        let members = pathkey_members(pk, rel)?;
        let nm = list_len(members);
        let mut chosen = ptr::null_mut();
        let mut chosen_expr = ptr::null_mut();
        let mut chosen_dt = 0u32;
        for j in 0..nm {
            let em_ptr = list_nth(members, j);
            let em = host::member_info(em_ptr);
            let varnos = planner::varnos(root, em.expr)?;
            if !bms_is_empty(varnos)?
                && bms_is_subset(varnos, relids)?
                && !reads_score_of(em.expr, relid)?
                && !planner::volatile_or_subplan(em.expr)?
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
        ko.pathkeys = list_append(ko.pathkeys, pk)?;
        let sk = host::sort_key(pk, u64::from(chosen_dt))?;
        let sortop = sk.operator as u32;
        if sortop == 0 {
            return Err(SiftError::Invariant {
                msg: format!(
                    "sift: missing ordering operator for type {chosen_dt} in operator family {}",
                    sk.family
                ),
            });
        }
        ko.exprs = list_append(ko.exprs, chosen_expr)?;
        let mut triple = list_append(ptr::null_mut(), make_oid_const(sortop)?)?;
        triple = list_append(triple, make_oid_const(sk.collation as u32)?)?;
        triple = list_append(triple, make_bool_const(sk.nulls_first)?)?;
        ko.keyops = list_concat(ko.keyops, triple)?;
    }
    Ok((!ko.exprs.is_null()).then_some(ko))
}

/* ---- Ties & MergeAppend floor (`bm25_plan_match.c` lines 590-726) ---- */

fn rows_below(mut plan: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    while !plan.is_null() {
        let pi = node_inspect(plan);
        let pass = pi.detail.is_null()
            && ((pi.tag == NT_RESULT && !pi.constant_qual)
                || pi.tag == NT_GATHER
                || pi.tag == NT_GATHERMERGE);
        if !pass {
            break;
        }
        plan = pi.child;
    }
    Ok(plan)
}

fn private_int(cs_priv: *mut sift_abi::PgList, field: i64) -> Result<i64, SiftError> {
    let ci = node_inspect(list_nth(cs_priv, field as usize));
    Ok(if ci.oid as u32 == INT8OID {
        ci.value as i64
    } else {
        i64::from(ci.value as i32)
    })
}

fn ranked_scan(plan: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let pi = node_inspect(plan);
    if pi.tag != NT_CUSTOMSCAN || pi.kind != 1 {
        return Ok(ptr::null_mut());
    }
    let cp = pi.extra;
    let ok = tie_ranked_scan_ok(
        private_int(cp, SIFT_PRIV_MODE)? as i32,
        private_int(cp, SIFT_PRIV_K)?,
        private_int(cp, SIFT_PRIV_LATE)?,
        !list_nth(cp, SIFT_PRIV_KEYOPS as usize).is_null(),
        !pi.detail.is_null(),
    );
    Ok(if ok { plan } else { ptr::null_mut() })
}

fn tie_scan(plan: *mut sift_abi::PgNode, rows: i64) -> Result<(), SiftError> {
    let pi = node_inspect(plan);
    if pi.tag == NT_CUSTOMSCAN && pi.kind == 3 {
        let ints = list_nth(pi.extra, 0);
        if let Some(next_k) = tie_hybrid_k(
            list_nth_int(ints.cast(), SIFT_HYBP_DIR),
            list_nth_int(ints.cast(), SIFT_HYBP_RANKED) != 0,
            list_nth_int(ints.cast(), SIFT_HYBP_K),
            rows,
        ) {
            list_set_nth_int(ints.cast(), SIFT_HYBP_K, next_k);
            list_set_nth_int(ints.cast(), SIFT_HYBP_TIES, 1);
        }
        return Ok(());
    }
    let cs = ranked_scan(plan)?;
    if cs.is_null() {
        return Ok(());
    }
    let cp = node_inspect(cs).extra;
    list_set_nth(cp, SIFT_PRIV_K as usize, make_int8_const(rows)?);
    list_set_nth(cp, SIFT_PRIV_TIES as usize, make_int4_const(1)?);
    Ok(())
}

fn floor_scans(
    stmt: *mut c_void,
    merge: *mut sift_abi::PgNode,
    rows: i64,
) -> Result<(), SiftError> {
    let g = planner_globals();
    let mplans = node_inspect(merge).extra;
    let n = list_len(mplans);
    if !g.parallel_scan || n < 2 {
        return Ok(());
    }
    for i in 0..n {
        let p = list_nth(mplans, i);
        let cs = ranked_scan(p)?;
        if cs.is_null() || private_int(node_inspect(cs).extra, SIFT_PRIV_K)? != rows {
            return Ok(());
        }
    }
    let pid = host::add_param(stmt, u64::from(INTERNALOID))? as i32;
    for i in 0..n {
        let cp = node_inspect(list_nth(mplans, i)).extra;
        list_set_nth(cp, SIFT_PRIV_GROUP as usize, make_int4_const(pid)?);
    }
    Ok(())
}

pub(crate) fn tie_node(stmt: *mut c_void, plan: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    let pi = node_inspect(plan);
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
    let below = rows_below(pi.child)?;
    let bi = node_inspect(below);
    if bi.tag == NT_INCREMENTALSORT {
        tie_scan(rows_below(bi.child)?, rows)?;
    } else if bi.tag == NT_MERGEAPPEND {
        floor_scans(stmt, below, rows)?;
    }
    Ok(())
}
