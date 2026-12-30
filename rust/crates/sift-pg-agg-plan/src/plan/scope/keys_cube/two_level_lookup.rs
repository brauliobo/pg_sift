use super::lc_var_col_idx;
use super::two_level::{AP_RTE_RELATION, RTE_KIND_SUBQUERY, ST_CONST, ST_NULLTEST, ST_OPEXPR, ST_VAR, addr_ptr};
use crate::plan::abi::scope::{CScopeLookupKey, CScopeLookupRel, CScopePlan, SCOPE_LOOKUP_MAX_KEYS_C};
use crate::plan::consts::{F_JSONB_EXISTS, OID_TEXT};
use crate::plan::scope::periods::cover::table_col_is_unique;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::nodes;
use crate::plan::scope::pg_leaf::{
    bms_count, bms_is_member, list_first, list_len, list_nth, rel_at, rte_fetch, strip_relabel,
};
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::abi::consts::{JOIN_LEFT, JOIN_SEMI};

const ST_FUNCEXPR: u64 = 4;
const ST_CASEEXPR: u64 = 10;

#[derive(Copy, Clone)]
pub(super) struct LookupRels {
    pub(super) entity_rel: *mut sift_abi::PgNode,
    pub(super) lmap_rel: *mut sift_abi::PgNode,
    pub(super) entity_rti: i32,
    pub(super) lmap_rti: i32,
}

pub(super) fn outer_join_ok_for_lookup_ex(
    subroot: *mut sift_abi::HostPlannerInfo,
    lmap_rti: i32,
    extra_left_relids: u64,
) -> Result<bool, SiftError> {
    let jinfo = scope_pg::planner_join_info(subroot.cast())?.1;
    let mut saw_lmap_left = lmap_rti <= 0;
    for item in crate::plan::scope::pg_leaf::list_ptrs(jinfo) {
        let sj = nodes::specialjoininfo_jointype_fields(item)?;
        if sj.0 == JOIN_SEMI {
            continue;
        }
        if sj.0 == JOIN_LEFT && lmap_rti > 0 && bms_count(sj.2)? == 1 && bms_is_member(lmap_rti, sj.2)? {
            saw_lmap_left = true;
            continue;
        }
        if sj.0 == JOIN_LEFT
            && extra_left_relids != 0
            && crate::plan::scope::pg_leaf::bms_is_subset(sj.1, extra_left_relids)?
            && crate::plan::scope::pg_leaf::bms_is_subset(sj.2, extra_left_relids)?
        {
            continue;
        }
        return Ok(false);
    }
    Ok(saw_lmap_left)
}

pub(super) fn outer_join_ok_for_lookup(
    subroot: *mut sift_abi::HostPlannerInfo,
    lmap_rti: i32,
) -> Result<bool, SiftError> {
    outer_join_ok_for_lookup_ex(subroot, lmap_rti, 0)
}

pub(super) fn make_lookup_rel_slot(entity_rel: *mut sift_abi::PgNode) -> CScopeLookupRel {
    let empty_key =
        CScopeLookupKey { kind: 0, dim: 0, r#type: 0, coll: 0, pk_att: 0, fk_att: 0, opno: 0, ec: ptr::null() };
    CScopeLookupRel { rel: entity_rel.cast(), left: false, nkeys: 0, keys: [empty_key; SCOPE_LOOKUP_MAX_KEYS_C] }
}

pub(super) fn find_lmap_subquery(
    subroot: *mut sift_abi::HostPlannerInfo,
    lc_rti: i32,
    rem: u64,
) -> Result<Option<(*mut sift_abi::PgNode, i32, u64)>, SiftError> {
    let mut found: Option<(*mut sift_abi::PgNode, i32, u64)> = None;
    for r in unsafe { sift_pg_base::pg::ast::bms_iter(rem as *const _) } {
        let rel = rel_at(subroot.cast(), r)?;
        if rel.is_null() {
            continue;
        }
        let rte = rte_fetch(subroot.cast(), r as u32)?;
        let r0 = scope_pg::range_entry(rte)?;
        if (r0.0 & 0xF) != RTE_KIND_SUBQUERY || (r0.0 & 16) == 0 || (r0.0 & (32 | 256)) != 0 {
            continue;
        }
        let rb = scope_pg::relation_base(rel)?;
        if !bms_is_member(lc_rti, rb.2)? {
            continue;
        }
        let sr: *mut sift_abi::PgNode = addr_ptr(scope_pg::relation_size(rel)?[3]);
        let q = if !sr.is_null() { scope_pg::planner_query(sr)?.0 } else { addr_ptr(r0.1) };
        if q.is_null() || scope_pg::query_limits(q)?.0 == 0 {
            continue;
        }
        if found.is_some() {
            return Ok(None);
        }
        found = Some((rel, r, rb.2));
    }
    Ok(found)
}

/// Detect `(entity_rel, lmap_rel)` for a `list_lookup` two-level query inside `subroot`.
pub(super) fn detect_lookup_rels(
    subroot: *mut sift_abi::HostPlannerInfo,
    lc_rel: *mut sift_abi::PgNode,
    rem: u64,
) -> Result<Option<LookupRels>, SiftError> {
    let lc_base = scope_pg::relation_base(lc_rel)?;
    let lc_rti = lc_base.0 as i32;
    let lc_lat = lc_base.2;

    let Some((lmap_rel, lmap_rti, lmap_lat)) = find_lmap_subquery(subroot, lc_rti, rem)? else {
        return Ok(None);
    };
    if !outer_join_ok_for_lookup(subroot, lmap_rti)? {
        return Ok(None);
    }

    // 2. Find plain entity table (`entity_rel`) referenced by `lmap_rel` but not by `lc_rel`.
    let mut entity_rel: *mut sift_abi::PgNode = ptr::null_mut();
    let mut entity_rti = 0i32;
    for r in unsafe { sift_pg_base::pg::ast::bms_iter(rem as *const _) } {
        if r == lmap_rti || !bms_is_member(r, lmap_lat)? || bms_is_member(r, lc_lat)? {
            continue;
        }
        let rel = rel_at(subroot.cast(), r)?;
        if rel.is_null() {
            continue;
        }
        let rte = rte_fetch(subroot.cast(), r as u32)?;
        let r0 = scope_pg::range_entry(rte)?;
        if (r0.0 & 0xF) != AP_RTE_RELATION || (r0.0 & (16 | 32 | 256)) != 0 {
            continue;
        }
        if !entity_rel.is_null() {
            return Ok(None);
        }
        entity_rel = rel;
        entity_rti = r;
    }
    if entity_rel.is_null() {
        return Ok(None);
    }
    Ok(Some(LookupRels { entity_rel, lmap_rel, entity_rti, lmap_rti }))
}

/// Verify that `entity_rel` has no local filter and is joined to `fact_rti` on
/// a unique column of `entity_rel`.
pub(super) fn verify_lookup_entity_join(
    subroot: *mut sift_abi::HostPlannerInfo,
    fact_rti: i32,
    lk: LookupRels,
) -> Result<bool, SiftError> {
    if list_len(scope_pg::relation_base(lk.entity_rel)?.1)? != 0 {
        return Ok(false);
    }
    let ent_relid = scope_pg::range_relation(rte_fetch(subroot.cast(), lk.entity_rti as u32)?)?.0 as u32;
    // Check EquivalenceClasses first (standard inner equi-join `m.member_id = f.member_id`).
    let ecs = scope_pg::planner_join_info(subroot.cast())?.0;
    for ec in crate::plan::scope::pg_leaf::list_ptrs(ecs) {
        let e0 = scope_pg::equivalence(ec, 0)?;
        if (e0[0] & 1) != 0 {
            continue;
        }
        let mems = scope_pg::equivalence(ec, 1)?[1];
        let (mut has_fact, mut has_ent_unique) = (false, false);
        for em in crate::plan::scope::pg_leaf::list_ptrs(mems) {
            let em_expr = scope_pg::equivalence(em, 2)?[0];
            let (at, abare) = strip_relabel(em_expr)?;
            if at != ST_VAR {
                continue;
            }
            let v = scope_pg::variable(abare, 0)?;
            if v[2] != 0 {
                continue;
            }
            if v[0] as i32 == fact_rti {
                has_fact = true;
            } else if v[0] as i32 == lk.entity_rti && table_col_is_unique(ent_relid, v[1] as i16)? {
                has_ent_unique = true;
            }
        }
        if has_fact && has_ent_unique {
            return Ok(true);
        }
    }
    let e_ji = scope_pg::relation_shape(lk.entity_rel)?.2;
    for ri in crate::plan::scope::pg_leaf::list_ptrs(e_ji) {
        let rinfo = nodes::restrict_info_fields(ri)?;
        if !bms_is_member(fact_rti, rinfo.2)? {
            continue;
        }
        let (t, bare) = strip_relabel(rinfo.0)?;
        if t != ST_OPEXPR {
            continue;
        }
        let op = nodes::op_expr_fields(bare)?;
        if list_len(op.0)? != 2 {
            continue;
        }
        for arg in crate::plan::scope::pg_leaf::list_ptrs(op.0) {
            let (at, abare) = strip_relabel(arg)?;
            if at == ST_VAR {
                let v = scope_pg::variable(abare, 0)?;
                let att = v[1] as i16;
                if v[0] as i32 == lk.entity_rti && v[2] == 0 && table_col_is_unique(ent_relid, att)? {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

/// Match `CASE WHEN jsonb_exists(fact.doc, 'bypass') THEN lc.col ELSE lmap.out_col END`
/// and return the corresponding `str_idx` (`0` or `1`) on the mapped list-cube group.
pub(super) fn match_lookup_case_str(
    p: *const CScopePlan,
    expr: u64,
    fact_rti: u64,
    lmap_rti: u64,
) -> Result<Option<u8>, SiftError> {
    let (t, bare) = strip_relabel(expr)?;
    if t != ST_CASEEXPR {
        return Ok(None);
    }
    let ce = scope_pg::node_fields(bare, 0, 4)?;
    // Require searched CASE (arg == 0) with 1 WHEN arm and a non-null ELSE.
    if ce[0] != 0 || ce[2] == 0 || list_len(ce[1])? != 1 {
        return Ok(None);
    }
    let cw = scope_pg::node_fields(list_first(ce[1])?, 0, 5)?;
    // Verify WHEN condition is `jsonb_exists(fact_var, text_const)`.
    let (wt, wbare) = strip_relabel(cw[0])?;
    if wt != ST_FUNCEXPR {
        return Ok(None);
    }
    let fe = scope_pg::node_fields(wbare, 0, 2)?;
    if fe[1] as u32 != F_JSONB_EXISTS || list_len(fe[0])? != 2 {
        return Ok(None);
    }
    let (a0t, a0b) = strip_relabel(list_first(fe[0])?)?;
    let (a1t, a1b) = strip_relabel(list_nth(fe[0], 1)?)?;
    if a0t != ST_VAR || a1t != ST_CONST {
        return Ok(None);
    }
    let v_doc = scope_pg::variable(a0b, 0)?;
    if v_doc[0] != fact_rti || v_doc[2] != 0 {
        return Ok(None);
    }
    let c_key = scope_pg::constant(a1b, 0)?;
    if c_key[0] != 0 || c_key[1] as u32 != OID_TEXT {
        return Ok(None);
    }
    // THEN result must be a list-cube string column (`cat` -> 0 or `sub` -> 1).
    let Some(sidx) = lc_var_col_idx(p, addr_ptr(cw[1]), false)? else {
        return Ok(None);
    };
    if !(0..2).contains(&sidx) {
        return Ok(None);
    }
    // ELSE result must be `lmap.att` with `att == sidx + 1`.
    let (dt, dbare) = strip_relabel(ce[2])?;
    if dt != ST_VAR {
        return Ok(None);
    }
    let v_else = scope_pg::variable(dbare, 0)?;
    let att = v_else[1] as i16 as i32;
    if v_else[0] != lmap_rti || v_else[2] != 0 || att != sidx + 1 {
        return Ok(None);
    }
    Ok(Some(sidx as u8))
}

pub(super) fn pairs_joined_for_lmap_rti(
    p: *mut CScopePlan,
    lmap_rti: i32,
    require_semi: bool,
) -> Result<bool, SiftError> {
    let pl = unsafe { &mut *p };
    let p_id = scope_pg::relation_base(pl.pairs.cast())?.0 as i32;
    let jinfo = scope_pg::planner_join_info(pl.root.cast())?.1;
    let mut has_semi = false;
    for item in crate::plan::scope::pg_leaf::list_ptrs(jinfo) {
        let sj = nodes::specialjoininfo_jointype_fields(item)?;
        if sj.0 == JOIN_LEFT && bms_count(sj.2)? == 1 && bms_is_member(lmap_rti, sj.2)? {
            continue;
        }
        if sj.0 == JOIN_SEMI && bms_is_member(p_id, sj.1)? {
            has_semi = true;
            continue;
        }
        if sj.0 == JOIN_SEMI && pl.folded != 0 && bms_is_member(pl.folded as i32, sj.1)? {
            continue;
        }
        return Ok(false);
    }
    let jt = scope_pg::query_shape(scope_pg::planner_query(pl.root.cast())?.0)?[2];
    let ws = crate::plan::scope::matching::pairs::written_semi(jt, p_id as u32)?;
    pl.semi = has_semi;
    pl.written_once = has_semi || ws;
    Ok(!require_semi || has_semi || ws)
}

/// Verify that `p.pairs` is semi-joined to `p.fact` when `subroot` also carries
/// the `JOIN_LEFT` to `lk.lmap_rti` (which `sift_agg_scope_pairs_joined` rejects).
pub(super) fn pairs_joined_for_lookup(p: *mut CScopePlan, lk: LookupRels) -> Result<bool, SiftError> {
    pairs_joined_for_lmap_rti(p, lk.lmap_rti, true)
}

pub(super) fn verify_lmap_not_null_filter(
    p: *const CScopePlan,
    fact_rti: u64,
    lmap_rel: *mut sift_abi::PgNode,
    lmap_rti: u64,
) -> Result<bool, SiftError> {
    let lji = scope_pg::relation_shape(lmap_rel)?.2;
    for ri in crate::plan::scope::pg_leaf::list_ptrs(lji) {
        let rinfo = nodes::restrict_info_fields(ri)?;
        let (t, bare) = strip_relabel(rinfo.0)?;
        if t == ST_NULLTEST {
            let nt = nodes::nulltest_arg_fields(bare)?;
            // IS_NOT_NULL == 1, !argisrow
            if nt.1 == 1 && nt.2 == 0 && match_lookup_case_str(p, nt.0, fact_rti, lmap_rti)? == Some(0) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Verify that `lmap_rel->joininfo` carries `CASE(...) IS NOT NULL` on slot 0
/// (`mi.cat IS NOT NULL`), matching the mapped list-cube's NULL-cat filter.
pub(super) fn verify_lookup_not_null_filter(
    p: *const CScopePlan,
    fact_rti: u64,
    lk: LookupRels,
) -> Result<bool, SiftError> {
    verify_lmap_not_null_filter(p, fact_rti, lk.lmap_rel, lk.lmap_rti as u64)
}
