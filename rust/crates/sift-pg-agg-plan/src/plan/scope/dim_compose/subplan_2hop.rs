use super::*;
use crate::ile::safety_pred::{lut_subplan_ok, node_quiet_impl, planned_dim_may_raise_impl};
use crate::plan::abi::rewrite::{
    REWRITE_TAG_ALT_SUBPLAN as TAG_ALT_SUBPLAN, REWRITE_TAG_SUBLINK as TAG_SUBLINK,
    REWRITE_TAG_SUBPLAN as TAG_SUBPLAN,
};
use crate::plan::abi::scope::{CScopeLookupKey, CScopeLookupRel, SCOPE_LOOKUP_MAX_KEYS_C};
use crate::plan::bridge::pg::tag_of;
use crate::plan::consts::{
    BOOL_BTREE_FAM_OID_WORD as BOOL_BTREE_FAM_OID,
    INTEGER_BTREE_FAM_OID_WORD as INTEGER_BTREE_FAM_OID,
    TEXT_BTREE_FAM_OID_WORD as TEXT_BTREE_FAM_OID,
};
use crate::plan::host::client::{fd_get, fd_ptr};
use crate::plan::host::fields::{
    FD_ALTERNATIVESUBPLAN_SUBPLANS, FD_PLANNERINFO_JOIN_INFO_LIST, FD_RESTRICTINFO_CLAUSE,
    FD_SPECIALJOININFO_JOINTYPE, FD_SPECIALJOININFO_OJRELID,
};
use crate::plan::host::pg as host_pg;
use crate::plan::pb::{list_len as pg_list_len, list_nth as pg_list_nth};
use crate::plan::scope::lookup_map::lookup_unique_covered;
use crate::plan::scope::pg_leaf::{bms_del, bms_is_empty};
use sift_abi::PgNode;
use sift_scope_plan::lookup::op_matches_key_types;

fn lookup_subplans_ok(root: *mut PgNode, n: *mut PgNode) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(true);
    }
    let t = tag_of(n);
    if t == TAG_SUBLINK {
        return Ok(false);
    }
    if t == TAG_SUBPLAN {
        if !unsafe { lut_subplan_ok(root.cast(), n) } {
            return Ok(false);
        }
        let kids = host_pg::walk_expr_children(n)?;
        for i in 0..pg_list_len(kids) {
            if !lookup_subplans_ok(root, pg_list_nth(kids, i))? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    if t == TAG_ALT_SUBPLAN {
        let sps = fd_ptr(n, FD_ALTERNATIVESUBPLAN_SUBPLANS);
        for i in 0..pg_list_len(sps) {
            let sp = pg_list_nth(sps, i);
            if unsafe { lut_subplan_ok(root.cast(), sp) } {
                let kids = host_pg::walk_expr_children(sp)?;
                for j in 0..pg_list_len(kids) {
                    if !lookup_subplans_ok(root, pg_list_nth(kids, j))? {
                        return Ok(false);
                    }
                }
                return Ok(true);
            }
        }
        return Ok(false);
    }
    let kids = host_pg::walk_expr_children(n)?;
    for i in 0..pg_list_len(kids) {
        if !lookup_subplans_ok(root, pg_list_nth(kids, i))? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Like `nodes::node_quiet(n) != 0`, but also permits pure read-only lookup
/// `SubPlan` / `AlternativeSubPlan` nodes verified by `lut_subplan_ok`.
pub fn expr_quiet_or_lookup_subplan(root: *mut PgNode, n: *mut PgNode) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(true);
    }
    if node_quiet_impl(n)? {
        return Ok(true);
    }
    if root.is_null()
        || host_pg::ast_volatile(n)? != 0
        || planned_dim_may_raise_impl(root.cast(), n)?
    {
        return Ok(false);
    }
    lookup_subplans_ok(root, n)
}

fn collect_alt_subplan_rewrites(
    root: *mut PgNode,
    n: *mut PgNode,
    origs: &mut Vec<*mut PgNode>,
    vals: &mut Vec<*mut PgNode>,
) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(true);
    }
    if tag_of(n) == TAG_ALT_SUBPLAN {
        let sps = fd_ptr(n, FD_ALTERNATIVESUBPLAN_SUBPLANS);
        for i in 0..pg_list_len(sps) {
            let sp = pg_list_nth(sps, i);
            if unsafe { lut_subplan_ok(root.cast(), sp) } {
                let cp = host_pg::make_or_copy(0, sp)?;
                let (mut o2, mut v2) = (Vec::new(), Vec::new());
                if !collect_alt_subplan_rewrites(root, cp, &mut o2, &mut v2)? {
                    return Ok(false);
                }
                let repl = cat::rewrite_expr_pairs(cp, &o2, &v2)?;
                origs.push(n);
                vals.push(repl);
                return Ok(true);
            }
        }
        return Ok(false);
    }
    let kids = host_pg::walk_expr_children(n)?;
    for i in 0..pg_list_len(kids) {
        if !collect_alt_subplan_rewrites(root, pg_list_nth(kids, i), origs, vals)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Replaces any `AlternativeSubPlan` in `expr` with its `lut_subplan_ok` `SubPlan`.
pub fn rewrite_lookup_subplans(root: *mut PgNode, expr: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    if expr.is_null() || root.is_null() || host_pg::ast_subplans(expr)? == 0 {
        return Ok(expr);
    }
    let (mut origs, mut vals) = (Vec::new(), Vec::new());
    if !collect_alt_subplan_rewrites(root, expr, &mut origs, &mut vals)? || origs.is_empty() {
        return Ok(expr);
    }
    let out = cat::rewrite_expr_pairs(expr, &origs, &vals)?;
    let _ = host_pg::ast_fix_ops(out)?;
    Ok(out)
}

use crate::plan::scope::periods::PG_CATALOG_NS;

fn is_member_lateral_unnest(
    root: *mut PgNode,
    p_id: u32,
    d_id: u32,
    d_lat: u64,
    d_ji: u64,
) -> Result<bool, SiftError> {
    if d_ji != 0 || bms_count(d_lat)? != 1 || !bms_is_member(p_id as i32, d_lat)? {
        eprintln!("TRACE_UNNEST step1 d_ji={} lat_cnt={} lat_mem={}", d_ji, bms_count(d_lat)?, bms_is_member(p_id as i32, d_lat)?);
        return Ok(false);
    }
    let rte = rte_fetch(root, d_id)?;
    let re0 = scope_pg::range_entry(rte)?;
    let re2 = scope_pg::range_details(rte)?;
    if (re0.0 & 0xF) != 4
        || (re2.0 & 4) != 0
        || (re0.0 & 32) != 0
        || list_len(re2.1)? != 1
    {
        eprintln!("TRACE_UNNEST step2 rkind={} re2_0={:#x} re0={:#x} flen={}", re0.0 & 0xF, re2.0, re0.0, list_len(re2.1)?);
        return Ok(false);
    }
    let rtf = list_nth(re2.1, 0)? as usize as *mut PgNode;
    let ri = nodes::rangetblfunction_funcexpr_fields(rtf)?;
    if ri.0 == 0 || tag(ri.0)? != 4 || ri.2 != 0 {
        eprintln!("TRACE_UNNEST step3 ri0={} tag={} ri2={}", ri.0, if ri.0 != 0 { tag(ri.0)? } else { 0 }, ri.2);
        return Ok(false);
    }
    let fe = nodes::func_expr_fields(ri.0)?;
    let fname = unsafe { guard::cstr_or_empty(cat::tail::function_name(fe.1)?.cast::<c_char>()) };
    if list_len(fe.0)? != 1
        || cat::tail::function_info(fe.1)? as u32 != PG_CATALOG_NS
        || fname != "unnest"
    {
        eprintln!("TRACE_UNNEST step4 nargs={} ns={} fname={}", list_len(fe.0)?, cat::tail::function_info(fe.1)?, fname);
        return Ok(false);
    }
    let (at, arg) = strip_relabel(list_nth(fe.0, 0)?)?;
    if at != 1 {
        eprintln!("TRACE_UNNEST step5 at={}", at);
        return Ok(false);
    }
    let v0 = scope_pg::variable(arg, 0)?;
    let ok = v0[0] == u64::from(p_id)
        && v0[2] == 0
        && (v0[1] as i16) > 0
        && bms_is_empty(v0[3])?;
    eprintln!("TRACE_UNNEST step6 ok={} v0={:?} p_id={}", ok, v0, p_id);
    Ok(ok)
}

fn validate_member_2hop_rel(
    root: *mut PgNode,
    p_id: u32,
    drel: *mut PgNode,
    pool: &[u32],
    sjs: &[SpecialJoinDesc],
) -> Result<Option<(u32, u32)>, SiftError> {
    if drel.is_null() {
        return Ok(None);
    }
    let d0 = scope_pg::relation_base(drel)?;
    let d3 = scope_pg::relation_shape(drel)?;
    let d_id = d0.0 as u32;
    if (d3.0 & 1) == 0
        || nodes::rel_security_ok(root, drel)? == 0
        || nodes::rel_has_placeholder(root, u64::from(d_id))? != 0
    {
        return Ok(None);
    }
    for item in crate::plan::scope::pg_leaf::list_ptrs(d0.1) {
        let ri = nodes::restrict_info_fields(item)?;
        if ri.1 != 0
            || nodes::node_alone(ri.0)? == 0
            || nodes::planned_dim_may_raise(root, ri.0)? != 0
        {
            return Ok(None);
        }
    }
    let RelLeftJoin::Left(ojrelid) = classify_rel_left_join(pool, d_id, p_id, true, sjs) else {
        return Ok(None);
    };
    let all_base = scope_pg::planner_query(root)?.1;
    let ecs = scope_pg::planner_join_info(root)?.0;
    for ec in crate::plan::scope::pg_leaf::list_ptrs(ecs) {
        let e0 = scope_pg::equivalence(ec, 0)?;
        if !bms_is_member(d_id as i32, e0[2])? {
            continue;
        }
        let ec_base = bms_del(bms_intersect(e0[2], all_base)?, d_id as i32)?;
        let other = !bms_is_empty(ec_base)?;
        bms_free(ec_base)?;
        if other || list_len(scope_pg::equivalence(ec, 1)?[1])? > 1 {
            return Ok(None);
        }
    }
    if is_member_lateral_unnest(root, p_id, d_id, d0.2, d3.2)? {
        return Ok(Some((d_id, ojrelid)));
    }
    if d0.2 != 0 || d3.3 == 0 || !plain_table(rte_fetch(root, d_id)?)? || d3.2 == 0 {
        return Ok(None);
    }
    let mut tmp = empty_lookup_rel(drel, true);
    let ji_list = fd_ptr(drel, crate::plan::host::fields::FD_RELOPTINFO_JOININFO);
    for idx in 0..pg_list_len(ji_list) {
        let item_ptr = pg_list_nth(ji_list, idx);
        let clause_ptr = fd_ptr(item_ptr, FD_RESTRICTINFO_CLAUSE);
        let item = list_nth(d3.2, idx)?;
        let ri = nodes::restrict_info_fields(item)?;
        if tag(ri.0)? != 3
            || bms_is_member(ojrelid as i32, ri.2)?
            || host_pg::ast_volatile(clause_ptr)? != 0
        {
            return Ok(None);
        }
        let Some((op, a0, a1, a0_v0, a1_v0)) = extract_plain_var_op2(ri.0)? else {
            return Ok(None);
        };
        let (dv, rv, dv0, rv0) = if a1_v0[0] == u64::from(d_id) {
            (a1, a0, a1_v0, a0_v0)
        } else {
            (a0, a1, a0_v0, a1_v0)
        };
        if dv0[2] != 0
            || rv0[2] != 0
            || !bms_is_empty(dv0[3])?
            || !bms_is_empty(rv0[3])?
            || dv0[0] != u64::from(d_id)
            || rv0[0] != u64::from(p_id)
        {
            return Ok(None);
        }
        let opno = op[1] as u32;
        let incoll = (op[3] >> 32) as u32;
        if op_matches_key_types(
            nodes::operator_strict(u64::from(opno))? != 0,
            nodes::collation_deterministic(u64::from(incoll))? != 0,
            scope_pg::variable(dv, 1)?[0] as u32,
            scope_pg::variable(rv, 1)?[0] as u32,
            nodes::operator_strategy(u64::from(opno), INTEGER_BTREE_FAM_OID)? == 3,
            nodes::operator_strategy(u64::from(opno), BOOL_BTREE_FAM_OID)? == 3,
            nodes::operator_strategy(u64::from(opno), TEXT_BTREE_FAM_OID)? == 3,
        )
        .is_none()
        {
            return Ok(None);
        }
        let pk_att = dv0[1] as i16;
        let fk_att = rv0[1] as i16;
        let nkeys = tmp.nkeys as usize;
        if nkeys >= SCOPE_LOOKUP_MAX_KEYS_C
            || pk_att <= 0
            || fk_att <= 0
            || tmp.keys[..nkeys].iter().any(|k| k.pk_att == pk_att)
        {
            return Ok(None);
        }
        tmp.keys[nkeys] = CScopeLookupKey {
            kind: 0,
            dim: -1,
            r#type: scope_pg::variable(dv, 1)?[0] as u32,
            coll: incoll,
            pk_att,
            fk_att,
            opno,
            ec: ptr::null(),
        };
        tmp.nkeys += 1;
    }
    if tmp.nkeys == 0 || !lookup_unique_covered(drel, &tmp)? {
        return Ok(None);
    }
    Ok(Some((d_id, ojrelid)))
}

fn find_left_sj_by_ojrelid(root: *mut PgNode, ojrelid: u32) -> *mut PgNode {
    let sj_list = fd_ptr(root, FD_PLANNERINFO_JOIN_INFO_LIST);
    for i in 0..pg_list_len(sj_list) {
        let sj = pg_list_nth(sj_list, i);
        if fd_get(sj, FD_SPECIALJOININFO_JOINTYPE) == 1
            && fd_get(sj, FD_SPECIALJOININFO_OJRELID) as u32 == ojrelid
        {
            return sj;
        }
    }
    ptr::null_mut()
}

/// Folds 2-hop `LEFT JOIN` dimension table(s) onto a materialized member CTE
/// (`pl.pairs`) into a single pending `CScopeLookupRel` pointing at PG's
/// join `RelOptInfo` (`{pairs, dim..., oj...}`).
pub fn attach_member_2hop_jrel(
    pl: &mut CScopePlan,
    unmatched: &[*mut PgNode],
    pool: &[u32],
    sjs: &[SpecialJoinDesc],
) -> Result<bool, SiftError> {
    if unmatched.is_empty() || pl.pairs.is_null() || pl.pairs_raw.is_null() {
        return Ok(false);
    }
    let root = pl.root.cast();
    let p_id = scope_pg::relation_base(pl.pairs.cast())?.0 as u32;
    let mut allowed_pairs = Vec::with_capacity(unmatched.len() + 1);
    allowed_pairs.push(p_id as i32);
    let mut steps = Vec::with_capacity(unmatched.len());
    for &drel in unmatched {
        let Some((d_id, ojrelid)) = validate_member_2hop_rel(root, p_id, drel, pool, sjs)? else {
            eprintln!("TRACE_2HOP validate_member_2hop_rel=None p_id={p_id}");
            return Ok(false);
        };
        let sj_ptr = find_left_sj_by_ojrelid(root, ojrelid);
        if sj_ptr.is_null() {
            eprintln!("TRACE_2HOP sj_ptr=null oj={ojrelid}");
            return Ok(false);
        }
        allowed_pairs.push(d_id as i32);
        steps.push((drel, d_id, ojrelid, sj_ptr));
    }
    let all_base = scope_pg::planner_query(root)?.1;
    let p_ji = scope_pg::relation_shape(pl.pairs.cast())?.2;
    for item in crate::plan::scope::pg_leaf::list_ptrs(p_ji) {
        let req0 = nodes::restrict_info_fields(item)?.2;
        let req = bms_intersect(req0, all_base)?;
        let ok = crate::plan::scope::pg_leaf::bms_members(req)
            .all(|r| allowed_pairs.contains(&r));
        bms_free(req)?;
        if !ok {
            return Ok(false);
        }
    }
    let mut outer = pl.pairs.cast::<PgNode>();
    let mut jids = host_pg::bms_singleton(i64::from(p_id))?;
    for (drel, d_id, ojrelid, sj_ptr) in steps {
        jids = host_pg::bms_add_member(jids, i64::from(d_id))?;
        jids = host_pg::bms_add_member(jids, i64::from(ojrelid))?;
        let mut next = host_pg::join_rel(root, jids)?;
        if next.is_null() {
            host_pg::left_join_paths(root, outer, drel, sj_ptr, jids)?;
            next = host_pg::join_rel(root, jids)?;
        }
        if next.is_null() || scope_pg::relation_shape(next)?.3 == 0 {
            eprintln!("TRACE_2HOP join_rel_fail next_null={} ch={}", next.is_null(), if !next.is_null() { scope_pg::relation_shape(next)?.3 } else { 0 });
            let _ = host_pg::bms_free(jids);
            return Ok(false);
        }
        outer = next;
    }
    eprintln!("TRACE_2HOP SUCCESS p_id={p_id}");
    let _ = host_pg::bms_free(jids);
    unsafe {
        *pl.lookup_rels.add(pl.nlookup_rels as usize) = empty_lookup_rel(outer, false);
        pl.nlookup_rels += 1;
    }
    Ok(true)
}

pub(crate) fn empty_lookup_rel(rel: *mut PgNode, left: bool) -> CScopeLookupRel {
    CScopeLookupRel {
        rel: rel.cast(),
        left,
        nkeys: 0,
        keys: [CScopeLookupKey {
            kind: 0,
            dim: 0,
            r#type: 0,
            coll: 0,
            pk_att: 0,
            fk_att: 0,
            opno: 0,
            ec: ptr::null(),
        }; SCOPE_LOOKUP_MAX_KEYS_C],
    }
}

pub(crate) fn is_int_or_bool(t: u32) -> bool {
    t == OID_BOOL || t == OID_INT2 || t == OID_INT4 || t == OID_INT8
}

pub(crate) fn is_text_oid(t: u32) -> bool {
    t == OID_TEXT || t == OID_VARCHAR
}

pub(crate) fn lookup_map_key_idx(lr: &CScopeLookupRel) -> i32 {
    for j in 0..lr.nkeys as usize {
        if lr.keys[j].kind == 2 {
            return j as i32;
        }
    }
    -1
}

pub(crate) fn make_lookup_key_var(
    l_id: u64,
    key: &CScopeLookupKey,
) -> Result<*mut PgNode, SiftError> {
    cat::make_var(
        l_id,
        u64::from(key.r#type),
        u64::MAX,
        u64::from(key.coll),
        key.pk_att as u64,
    )
}

