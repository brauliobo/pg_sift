//! BM25 planner key/clause matching, score expression walking, cutoffs,
//! limits, keyed order, and tie/floor post-planning
//! (migrated from `src/host_pg/bm25_plan_match.c`).

use core::cell::Cell;
use core::ffi::c_void;
use core::ptr;

use sift_bm25::planner_rules::{tie_hybrid_k, tie_limit_rows, tie_ranked_scan_ok};
use sift_host::SiftError;

use super::plan_ast::{
    BOOLOID, BTEQUAL_STRAT, BTREE_AM_OID, FLOAT8OID, INT4OID, INT8OID, INTERNALOID, NT_ARRAYEXPR,
    NT_CONST, NT_CUSTOMSCAN, NT_FUNCEXPR, NT_GATHER, NT_GATHERMERGE, NT_INCREMENTALSORT, NT_LIMIT,
    NT_MERGEAPPEND, NT_OPEXPR, NT_PARAM, NT_RESTRICTINFO, NT_RESULT, NT_SAOP, NT_VAR, OIDOID,
    SIFT_PRIV_GROUP, SIFT_PRIV_K, SIFT_PRIV_KEYOPS, SIFT_PRIV_LATE, SIFT_PRIV_MODE, SIFT_PRIV_TIES,
    TEXTOID, bms_is_empty, bms_is_member, bms_is_subset, bms_next_member, bms_singleton_member,
    catalog_oids, idx_info, list_append, list_append_oid, list_append_unique, list_concat,
    list_len, list_nth, list_nth_int, list_set_nth, list_set_nth_int, make_bool_const,
    make_int4_const, make_int8_const, make_oid_const, node_equal, node_inspect, planner_globals,
    rel_info, root_info, strip_relabel,
};
use super::{Bm25PgCall, pg_op};
use crate::guard::opt_slice;

const SELF_ITEM_POINTER_ATTR: i64 = -1;
const LIMIT_OPTION_COUNT: i64 = 0;
const PARAM_EXTERN: i64 = 0;
const RELOPT_OTHER_MEMBER_REL: i64 = 2;
const SIFT_HYBP_DIR: usize = 0;
const SIFT_HYBP_K: usize = 4;
const SIFT_HYBP_RANKED: usize = 5;
const SIFT_HYBP_TIES: usize = 6;

thread_local! {
    static FLOAT_FAMILY_OID: Cell<u32> = const { Cell::new(0) };
}

fn key_column_is(
    expr: *mut c_void,
    relid: u32,
    attno: i32,
    keyexpr: *mut c_void,
) -> Result<bool, SiftError> {
    let e = strip_relabel(expr)?;
    if attno != 0 {
        let vi = node_inspect(e)?;
        return Ok(vi.i[1] == NT_VAR
            && vi.i[2] as u32 == relid
            && vi.i[4] == 0
            && vi.i[3] as i32 == attno);
    }
    node_equal(e, strip_relabel(keyexpr)?)
}

fn sections_elements(expr: *mut c_void) -> Result<*mut c_void, SiftError> {
    let fi = node_inspect(expr)?;
    if fi.i[1] != NT_FUNCEXPR {
        return Ok(ptr::null_mut());
    }
    let args = fi.p[1];
    let funcid = fi.u[0] as u32;
    let r = pg_op(22, 0, |c| {
        c.u[0] = u64::from(funcid);
        c.p[0] = args;
    })?;
    Ok(r.p[1])
}

pub(crate) fn key_is_whole(
    nkey: usize,
    keys: &[i32],
    exprs: *mut c_void,
    relid: u32,
    expr: *mut c_void,
) -> Result<bool, SiftError> {
    let e = strip_relabel(expr)?;
    if nkey == 1 {
        let ke = if keys[0] == 0 {
            list_nth(exprs, 0)?
        } else {
            ptr::null_mut()
        };
        return key_column_is(e, relid, keys[0], ke);
    }
    let elems = sections_elements(e)?;
    if list_len(elems)? != nkey {
        return Ok(false);
    }
    let mut kpos = 0usize;
    for (k, &attno) in keys.iter().take(nkey).enumerate() {
        let ke = if attno == 0 {
            let v = list_nth(exprs, kpos)?;
            kpos += 1;
            v
        } else {
            ptr::null_mut()
        };
        if !key_column_is(list_nth(elems, k)?, relid, attno, ke)? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn index_matches_key(index: *mut c_void, expr: *mut c_void) -> Result<bool, SiftError> {
    let cat = catalog_oids()?;
    let idx = pg_op(21, 1, |c| {
        c.i[1] = 2;
        c.p[0] = index;
    })?;
    if idx.u[2] as u32 != cat.am {
        return Ok(false);
    }
    let nkey = idx.i[2].max(0) as usize;
    let keys = unsafe { opt_slice(idx.p[1].cast::<i32>(), nkey) };
    key_is_whole(nkey, keys, idx.p[2], idx.u[1] as u32, expr)
}

fn unwrap_promotable_clause(
    mut clause: *mut c_void,
    index: *mut c_void,
) -> Result<Option<(Bm25PgCall, Bm25PgCall)>, SiftError> {
    let idx = idx_info(index)?;
    let mut ci = node_inspect(clause)?;
    if ci.i[1] == NT_RESTRICTINFO {
        let ok = pg_op(22, 1, |c| {
            c.p[0] = clause;
            c.p[1] = idx.p[3];
        })?
        .b[0];
        if !ok {
            return Ok(None);
        }
        clause = ci.p[1];
        ci = node_inspect(clause)?;
    }
    Ok(Some((idx, ci)))
}

pub(crate) fn match_clause(
    clause: *mut c_void,
    index: *mut c_void,
) -> Result<Option<*mut c_void>, SiftError> {
    let cat = catalog_oids()?;
    let Some((idx, ci)) = unwrap_promotable_clause(clause, index)? else {
        return Ok(None);
    };
    let args = if ci.i[1] == NT_OPEXPR && ci.u[0] as u32 == cat.match_op {
        ci.p[1]
    } else if ci.i[1] == NT_FUNCEXPR && ci.u[0] as u32 == cat.match_func {
        ci.p[1]
    } else if ci.i[1] == NT_FUNCEXPR && ci.u[0] as u32 == cat.match_idx_func {
        let a = ci.p[1];
        let a3 = node_inspect(list_nth(a, 2)?)?;
        if a3.i[1] != NT_CONST {
            return Ok(None);
        }
        let serves = pg_op(22, 2, |c| {
            c.u[0] = idx.u[0];
            c.u[1] = a3.u[1];
        })?
        .b[0];
        if !serves {
            return Ok(None);
        }
        a
    } else {
        return Ok(None);
    };
    let lhs = list_nth(args, 0)?;
    let rhs = list_nth(args, 1)?;
    if !index_matches_key(index, lhs)? {
        return Ok(None);
    }
    let bad = pg_op(22, 3, |c| c.p[0] = rhs)?.b[0];
    if bad {
        return Ok(None);
    }
    Ok(Some(rhs))
}

fn match_any_clause(
    clause: *mut c_void,
    index: *mut c_void,
) -> Result<Option<*mut c_void>, SiftError> {
    let cat = catalog_oids()?;
    let Some((_, ci)) = unwrap_promotable_clause(clause, index)? else {
        return Ok(None);
    };
    if ci.i[1] != NT_SAOP || !ci.b[0] || ci.u[0] as u32 != cat.match_op {
        return Ok(None);
    }
    let lhs = list_nth(ci.p[1], 0)?;
    let rhs = list_nth(ci.p[1], 1)?;
    if !index_matches_key(index, lhs)? || pg_op(22, 3, |c| c.p[0] = rhs)?.b[0] {
        return Ok(None);
    }
    Ok(Some(rhs))
}

fn match_or_clause(
    mut clause: *mut c_void,
    index: *mut c_void,
) -> Result<Option<*mut c_void>, SiftError> {
    let idx = pg_op(21, 1, |c| {
        c.i[1] = 2;
        c.p[0] = index;
    })?;
    let ci = node_inspect(clause)?;
    if ci.i[1] == NT_RESTRICTINFO {
        let ok = pg_op(22, 1, |c| {
            c.p[0] = clause;
            c.p[1] = idx.p[3];
        })?
        .b[0];
        if !ok {
            return Ok(None);
        }
        clause = ci.p[1];
    }
    let or_args = pg_op(22, 4, |c| c.p[0] = clause)?.p[1];
    if or_args.is_null() {
        return Ok(None);
    }
    let mut queries = ptr::null_mut();
    let mut all_const = true;
    let nb = list_len(or_args)?;
    for i in 0..nb {
        let Some(q) = match_clause(list_nth(or_args, i)?, index)? else {
            return Ok(None);
        };
        let arg = strip_relabel(q)?;
        let ty = pg_op(22, 5, |c| c.p[0] = arg)?.u[0] as u32;
        if ty != TEXTOID {
            return Ok(None);
        }
        let ai = node_inspect(arg)?;
        all_const &= ai.i[1] == NT_CONST && !ai.b[0];
        queries = list_append(queries, arg)?;
    }
    let arr = pg_op(22, 6, |c| {
        c.p[0] = queries;
        c.b[0] = all_const;
    })?
    .p[1];
    Ok(Some(arr))
}

pub(crate) fn rel_secured(root: *mut c_void, rel: *mut c_void) -> Result<bool, SiftError> {
    let qsec = root_info(root)?.u[0];
    let br = rel_info(rel, 0)?.p[1];
    let n = list_len(br)?;
    for i in 0..n {
        let ri = node_inspect(list_nth(br, i)?)?;
        if ri.u[0] < qsec {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn rinfo_pushable(ri: *mut c_void) -> Result<bool, SiftError> {
    let r = node_inspect(ri)?;
    if r.u[0] == 0 {
        return Ok(true);
    }
    Ok(!pg_op(22, 7, |c| c.p[0] = r.p[1])?.b[0])
}

pub(crate) fn scan_match_clause(
    root: *mut c_void,
    mut clause: *mut c_void,
    index: *mut c_void,
    ranked: bool,
) -> Result<Option<*mut c_void>, SiftError> {
    let g = planner_globals()?;
    if ranked && g.rls_scores {
        let ci = node_inspect(clause)?;
        if ci.i[1] == NT_RESTRICTINFO {
            let qsec = pg_op(21, 1, |c| {
                c.i[1] = 0;
                c.p[0] = root;
            })?
            .u[0];
            if ci.u[0] < qsec {
                return Ok(None);
            }
            clause = ci.p[1];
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

pub(crate) fn is_score_expr(expr: *mut c_void, relid: u32) -> Result<Option<bool>, SiftError> {
    let fi = node_inspect(expr)?;
    if fi.i[1] != NT_FUNCEXPR {
        return Ok(None);
    }
    let cat = catalog_oids()?;
    let funcid = fi.u[0] as u32;
    if funcid != cat.score_func && funcid != cat.max_score_func {
        return Ok(None);
    }
    let arg = strip_relabel(list_nth(fi.p[1], 0)?)?;
    let vi = node_inspect(arg)?;
    if vi.i[1] != NT_VAR
        || vi.i[2] as u32 != relid
        || vi.i[4] != 0
        || vi.i[3] != SELF_ITEM_POINTER_ATTR
    {
        return Ok(None);
    }
    Ok(Some(funcid == cat.max_score_func))
}

pub(crate) fn score_walker_collect(
    node: *mut c_void,
    relid: u32,
    found: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    if node.is_null() {
        return Ok(found);
    }
    Ok(pg_op(22, 8, |c| {
        c.p[0] = node;
        c.u[0] = u64::from(relid);
        c.p[1] = found;
    })?
    .p[1])
}

pub(crate) fn reads_score_of(node: *mut c_void, relid: u32) -> Result<bool, SiftError> {
    Ok(!score_walker_collect(node, relid, ptr::null_mut())?.is_null())
}

fn score_operand(mut arg: *mut c_void, relid: u32) -> Result<bool, SiftError> {
    let fi = node_inspect(arg)?;
    if fi.i[1] == NT_FUNCEXPR && fi.b[0] {
        arg = list_nth(fi.p[1], 0)?;
    }
    Ok(is_score_expr(arg, relid)? == Some(false))
}

fn score_cutoff(clause: *mut c_void, relid: u32) -> Result<Option<bool>, SiftError> {
    let ci = node_inspect(clause)?;
    if ci.i[1] != NT_OPEXPR || list_len(ci.p[1])? != 2 {
        return Ok(None);
    }
    let a0 = list_nth(ci.p[1], 0)?;
    let a1 = list_nth(ci.p[1], 1)?;
    let score_left = score_operand(a0, relid)?;
    if !score_left && !score_operand(a1, relid)? {
        return Ok(None);
    }
    let mut ff = FLOAT_FAMILY_OID.with(Cell::get);
    if ff == 0 {
        ff = pg_op(20, 4, |c| {
            c.i[1] = 11;
            c.u[0] = u64::from(FLOAT8OID);
            c.u[1] = u64::from(BTREE_AM_OID);
        })?
        .u[2] as u32;
        FLOAT_FAMILY_OID.with(|cell| cell.set(ff));
    }
    let strat = pg_op(20, 4, |c| {
        c.i[1] = 12;
        c.u[0] = ci.u[0];
        c.u[1] = u64::from(ff);
    })?
    .i[2] as i32;
    if strat == 0 || strat == BTEQUAL_STRAT {
        return Ok(None);
    }
    let cutoff = if score_left { a1 } else { a0 };
    if pg_op(22, 9, |c| c.p[0] = cutoff)?.b[0] {
        return Ok(None);
    }
    let lower = if score_left {
        strat > BTEQUAL_STRAT
    } else {
        strat < BTEQUAL_STRAT
    };
    Ok(Some(lower))
}

pub(crate) fn cuts_from_above(cuts: *mut c_void, relid: u32) -> Result<bool, SiftError> {
    let n = list_len(cuts)?;
    for i in 0..n {
        let clause = node_inspect(list_nth(cuts, i)?)?.p[1];
        if score_cutoff(clause, relid)? != Some(true) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn is_partition(rel: *mut c_void) -> Result<bool, SiftError> {
    Ok(pg_op(21, 0, |c| {
        c.i[1] = 0;
        c.p[0] = rel;
    })?
    .i[2]
        == RELOPT_OTHER_MEMBER_REL)
}

fn pathkey_members(pk: *mut c_void, rel: *mut c_void) -> Result<*mut c_void, SiftError> {
    Ok(pg_op(22, 10, |c| {
        c.p[0] = pk;
        c.p[1] = rel;
    })?
    .p[2])
}

fn pathkey_exprs(pk: *mut c_void, rel: *mut c_void) -> Result<*mut c_void, SiftError> {
    let members = pathkey_members(pk, rel)?;
    let mut exprs = ptr::null_mut();
    let n = list_len(members)?;
    for i in 0..n {
        let em = pg_op(21, 1, |c| {
            c.i[1] = 6;
            c.p[0] = list_nth(members, i).unwrap_or(ptr::null_mut());
        })?;
        exprs = list_append(exprs, em.p[1])?;
    }
    Ok(exprs)
}

pub(crate) fn score_exprs(root: *mut c_void, rel: *mut c_void) -> Result<*mut c_void, SiftError> {
    let part = is_partition(rel)?;
    let ri = pg_op(21, 0, |c| {
        c.i[1] = 0;
        c.p[0] = rel;
    })?;
    let relid = ri.u[0] as u32;
    let top_relid = if part {
        bms_singleton_member(ri.p[5])? as u32
    } else {
        relid
    };
    let rinfo = pg_op(21, 1, |c| {
        c.i[1] = 0;
        c.p[0] = root;
    })?;
    let mut found = score_walker_collect(rinfo.p[4], top_relid, ptr::null_mut())?;
    found = score_walker_collect(rinfo.p[5], top_relid, found)?;
    let mut own = ptr::null_mut();
    let nf = list_len(found)?;
    for i in 0..nf {
        let e = list_nth(found, i)?;
        let adj = if part {
            pg_op(22, 11, |c| {
                c.p[0] = root;
                c.p[1] = e;
                c.p[2] = rel;
            })?
            .p[3]
        } else {
            e
        };
        own = list_append(own, adj)?;
    }
    if !rinfo.p[6].is_null() {
        let pk0 = list_nth(rinfo.p[6], 0)?;
        let pexprs = pathkey_exprs(pk0, rel)?;
        own = score_walker_collect(pexprs, relid, own)?;
    }
    Ok(own)
}

fn is_score_key(pk: *mut c_void, rel: *mut c_void) -> Result<bool, SiftError> {
    if !pg_op(22, 12, |c| c.p[0] = pk)?.b[0] {
        return Ok(false);
    }
    let relid = pg_op(21, 0, |c| {
        c.i[1] = 0;
        c.p[0] = rel;
    })?
    .u[0] as u32;
    let exprs = pathkey_exprs(pk, rel)?;
    let n = list_len(exprs)?;
    for i in 0..n {
        if is_score_expr(list_nth(exprs, i)?, relid)? == Some(false) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn sorted_by_score(
    root: *mut c_void,
    rel: *mut c_void,
) -> Result<Option<*mut c_void>, SiftError> {
    let qpk = pg_op(21, 1, |c| {
        c.i[1] = 0;
        c.p[0] = root;
    })?
    .p[6];
    if qpk.is_null() {
        return Ok(None);
    }
    let pk = list_nth(qpk, 0)?;
    Ok(is_score_key(pk, rel)?.then_some(pk))
}

pub(crate) fn query_limit(root: *mut c_void) -> Result<i64, SiftError> {
    let lt = pg_op(21, 1, |c| {
        c.i[1] = 0;
        c.p[0] = root;
    })?
    .f[0];
    if !(lt > 0.0) {
        return Ok(0);
    }
    if lt >= f64::from(i32::MAX) {
        return Ok(i64::from(i32::MAX));
    }
    Ok(lt.ceil() as i64)
}

pub(crate) fn scan_limit(root: *mut c_void, ranked: bool) -> Result<i64, SiftError> {
    let k = query_limit(root)?;
    let qpk = pg_op(21, 1, |c| {
        c.i[1] = 0;
        c.p[0] = root;
    })?
    .p[6];
    if !ranked {
        return Ok(if qpk.is_null() { k } else { 0 });
    }
    if k > 0 && list_len(qpk)? > 1 {
        let nk = crate::r3_bm25_ffi::rank_search::sift_rank_next_k(k + 1);
        return Ok(nk.min(i64::from(i32::MAX)));
    }
    Ok(k)
}

pub(crate) fn joined_limit(
    root: *mut c_void,
    rel: *mut c_void,
    k: i64,
    kept: f64,
    skip: *mut c_void,
) -> Result<i64, SiftError> {
    if k <= 0 {
        return Ok(k);
    }
    let rinfo = pg_op(21, 1, |c| {
        c.i[1] = 0;
        c.p[0] = root;
    })?;
    let rel_info = pg_op(21, 0, |c| {
        c.i[1] = 0;
        c.p[0] = rel;
    })?;
    let mut pass = kept;
    let mut x = -1i32;
    loop {
        x = bms_next_member(rinfo.p[1], x)?;
        if x < 0 {
            break;
        }
        let other = pg_op(21, 1, |c| {
            c.i[1] = 3;
            c.p[0] = root;
            c.u[0] = x as u64;
        })?;
        if other.p[1].is_null()
            || other.p[1] == rel
            || other.f[0] <= 0.0
            || bms_is_member(x, rel_info.p[5])?
            || bms_is_member(x, skip)?
        {
            continue;
        }
        let mut inner = true;
        let nj = list_len(rinfo.p[2])?;
        for j in 0..nj {
            let sj = pg_op(21, 1, |c| {
                c.i[1] = 4;
                c.p[0] = list_nth(rinfo.p[2], j).unwrap_or(ptr::null_mut());
            })?;
            inner &= !bms_is_member(x, sj.p[1])? && !bms_is_member(x, sj.p[3])?;
        }
        if inner {
            pass *= (other.f[1] / other.f[0]).min(1.0);
        }
    }
    if pass > 0.99 {
        return Ok(k);
    }
    let mean = ((3.0 + (9.0 + 4.0 * (k as f64)).sqrt()) / 2.0).powi(2);
    let est = (mean / pass.max(1.0 / 4096.0)).ceil().min(4096.0) as i64;
    Ok(k.max(est))
}

pub(crate) fn param_limits(root: *mut c_void) -> Result<*mut c_void, SiftError> {
    let q = pg_op(22, 13, |c| c.p[0] = root)?;
    if !q.b[0] || q.p[1].is_null() {
        return Ok(ptr::null_mut());
    }
    let lc = node_inspect(q.p[1])?;
    if lc.i[1] != NT_PARAM || lc.i[2] != PARAM_EXTERN {
        return Ok(ptr::null_mut());
    }
    let mut out = list_append(ptr::null_mut(), q.p[1])?;
    if q.p[2].is_null() {
        return Ok(out);
    }
    let lo = node_inspect(q.p[2])?;
    if lo.i[1] == NT_CONST || (lo.i[1] == NT_PARAM && lo.i[2] == PARAM_EXTERN) {
        out = list_append(out, q.p[2])?;
        return Ok(out);
    }
    Ok(ptr::null_mut())
}

#[derive(Copy, Clone)]
pub(crate) struct KeyedOrder {
    pub pathkeys: *mut c_void,
    pub exprs: *mut c_void,
    pub keyops: *mut c_void,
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
    root: *mut c_void,
    rel: *mut c_void,
) -> Result<Option<KeyedOrder>, SiftError> {
    let mut ko = KeyedOrder::default();
    let qpk = pg_op(21, 1, |c| {
        c.i[1] = 0;
        c.p[0] = root;
    })?
    .p[6];
    let ri = pg_op(21, 0, |c| {
        c.i[1] = 0;
        c.p[0] = rel;
    })?;
    let relid = ri.u[0] as u32;
    let relids = ri.p[7];
    let npk = list_len(qpk)?;
    for i in 0..npk {
        let pk = list_nth(qpk, i)?;
        if is_score_key(pk, rel)? {
            ko.pathkeys = list_append(ko.pathkeys, pk)?;
            break;
        }
        let members = pathkey_members(pk, rel)?;
        let nm = list_len(members)?;
        let mut chosen = ptr::null_mut();
        let mut chosen_expr = ptr::null_mut();
        let mut chosen_dt = 0u32;
        for j in 0..nm {
            let em_ptr = list_nth(members, j)?;
            let em = pg_op(21, 1, |c| {
                c.i[1] = 6;
                c.p[0] = em_ptr;
            })?;
            let varnos = pg_op(22, 14, |c| {
                c.p[0] = root;
                c.p[1] = em.p[1];
            })?
            .p[2];
            if !bms_is_empty(varnos)?
                && bms_is_subset(varnos, relids)?
                && !reads_score_of(em.p[1], relid)?
                && !pg_op(22, 15, |c| c.p[0] = em.p[1])?.b[0]
            {
                chosen = em_ptr;
                chosen_expr = em.p[1];
                chosen_dt = em.u[0] as u32;
                break;
            }
        }
        if chosen.is_null() {
            break;
        }
        ko.pathkeys = list_append(ko.pathkeys, pk)?;
        let sk = pg_op(22, 16, |c| {
            c.p[0] = pk;
            c.u[0] = u64::from(chosen_dt);
        })?;
        let sortop = sk.u[1] as u32;
        if sortop == 0 {
            return Err(SiftError::Invariant {
                msg: format!(
                    "sift: missing ordering operator for type {chosen_dt} in operator family {}",
                    sk.u[2]
                ),
            });
        }
        ko.exprs = list_append(ko.exprs, chosen_expr)?;
        let mut triple = list_append(ptr::null_mut(), make_oid_const(sortop)?)?;
        triple = list_append(triple, make_oid_const(sk.u[3] as u32)?)?;
        triple = list_append(triple, make_bool_const(sk.b[0])?)?;
        ko.keyops = list_concat(ko.keyops, triple)?;
    }
    Ok((!ko.exprs.is_null()).then_some(ko))
}

/* ---- Ties & MergeAppend floor (`bm25_plan_match.c` lines 590-726) ---- */

fn rows_below(mut plan: *mut c_void) -> Result<*mut c_void, SiftError> {
    while !plan.is_null() {
        let pi = node_inspect(plan)?;
        let pass = pi.p[2].is_null()
            && ((pi.i[1] == NT_RESULT && !pi.b[0])
                || pi.i[1] == NT_GATHER
                || pi.i[1] == NT_GATHERMERGE);
        if !pass {
            break;
        }
        plan = pi.p[1];
    }
    Ok(plan)
}

fn private_int(cs_priv: *mut c_void, field: i64) -> Result<i64, SiftError> {
    let ci = node_inspect(list_nth(cs_priv, field as usize)?)?;
    Ok(if ci.u[0] as u32 == INT8OID {
        ci.u[1] as i64
    } else {
        i64::from(ci.u[1] as i32)
    })
}

fn ranked_scan(plan: *mut c_void) -> Result<*mut c_void, SiftError> {
    let pi = node_inspect(plan)?;
    if pi.i[1] != NT_CUSTOMSCAN || pi.i[2] != 1 {
        return Ok(ptr::null_mut());
    }
    let cp = pi.p[3];
    let ok = tie_ranked_scan_ok(
        private_int(cp, SIFT_PRIV_MODE)? as i32,
        private_int(cp, SIFT_PRIV_K)?,
        private_int(cp, SIFT_PRIV_LATE)?,
        !list_nth(cp, SIFT_PRIV_KEYOPS as usize)?.is_null(),
        !pi.p[2].is_null(),
    );
    Ok(if ok { plan } else { ptr::null_mut() })
}

fn tie_scan(plan: *mut c_void, rows: i64) -> Result<(), SiftError> {
    let pi = node_inspect(plan)?;
    if pi.i[1] == NT_CUSTOMSCAN && pi.i[2] == 3 {
        let ints = list_nth(pi.p[3], 0)?;
        if let Some(next_k) = tie_hybrid_k(
            list_nth_int(ints, SIFT_HYBP_DIR)?,
            list_nth_int(ints, SIFT_HYBP_RANKED)? != 0,
            list_nth_int(ints, SIFT_HYBP_K)?,
            rows,
        ) {
            list_set_nth_int(ints, SIFT_HYBP_K, next_k)?;
            list_set_nth_int(ints, SIFT_HYBP_TIES, 1)?;
        }
        return Ok(());
    }
    let cs = ranked_scan(plan)?;
    if cs.is_null() {
        return Ok(());
    }
    let cp = node_inspect(cs)?.p[3];
    list_set_nth(cp, SIFT_PRIV_K as usize, make_int8_const(rows)?)?;
    list_set_nth(cp, SIFT_PRIV_TIES as usize, make_int4_const(1)?)?;
    Ok(())
}

fn floor_scans(stmt: *mut c_void, merge: *mut c_void, rows: i64) -> Result<(), SiftError> {
    let g = planner_globals()?;
    let mplans = node_inspect(merge)?.p[3];
    let n = list_len(mplans)?;
    if !g.parallel_scan || n < 2 {
        return Ok(());
    }
    for i in 0..n {
        let p = list_nth(mplans, i)?;
        let cs = ranked_scan(p)?;
        if cs.is_null() || private_int(node_inspect(cs)?.p[3], SIFT_PRIV_K)? != rows {
            return Ok(());
        }
    }
    let pid = pg_op(22, 17, |c| {
        c.p[0] = stmt;
        c.u[0] = u64::from(INTERNALOID);
    })?
    .i[1] as i32;
    for i in 0..n {
        let cp = node_inspect(list_nth(mplans, i)?)?.p[3];
        list_set_nth(cp, SIFT_PRIV_GROUP as usize, make_int4_const(pid)?)?;
    }
    Ok(())
}

pub(crate) fn tie_node(stmt: *mut c_void, plan: *mut c_void) -> Result<(), SiftError> {
    let pi = node_inspect(plan)?;
    if pi.i[1] != NT_LIMIT || pi.i[2] != LIMIT_OPTION_COUNT {
        return Ok(());
    }
    let cnt = node_inspect(pi.p[3])?;
    if cnt.i[1] != NT_CONST || cnt.b[0] {
        return Ok(());
    }
    let off_val = if !pi.p[4].is_null() {
        let off = node_inspect(pi.p[4])?;
        if off.i[1] != NT_CONST || off.b[0] {
            return Ok(());
        }
        off.u[1] as i64
    } else {
        0
    };
    let max_hint = pg_op(22, 18, |_| {})?.i[1];
    let Some(rows) = tie_limit_rows(cnt.u[1] as i64, off_val, max_hint) else {
        return Ok(());
    };
    let below = rows_below(pi.p[1])?;
    let bi = node_inspect(below)?;
    if bi.i[1] == NT_INCREMENTALSORT {
        tie_scan(rows_below(bi.p[1])?, rows)?;
    } else if bi.i[1] == NT_MERGEAPPEND {
        floor_scans(stmt, below, rows)?;
    }
    Ok(())
}

pub(crate) fn dispatch_entry(id: i32, _c: &mut Bm25PgCall) -> Result<(), SiftError> {
    Err(SiftError::Invariant {
        msg: format!("unknown plan_match entry id {id}"),
    })
}
