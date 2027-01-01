use super::list_cube::text_column;
use super::two_level::{AP_RTE_RELATION, RTE_KIND_SUBQUERY, ST_OPEXPR, ST_VAR, addr_ptr};
use crate::pg::opt_abi;
use crate::pg::{NodeOpt, PlanRootOpt};
use crate::plan::abi::scope::{CScopeLookupKey, CScopeLookupRel, SCOPE_LOOKUP_MAX_KEYS_C, ScopePlan};
use crate::plan::consts::{F_JSONB_EXISTS, OID_TEXT};
use crate::plan::pb::sys_ref;
use crate::plan::scope::periods::cover::table_col_is_unique;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::nodes;
use crate::plan::scope::pg_leaf::{bms_count, bms_is_member, list_len, raw, strip_relabel};
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::abi::consts::{JOIN_LEFT, JOIN_SEMI};
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::exprs;
use sift_pg_sys::Node;
use sift_pg_sys::pg::{CaseExpr, CaseWhen, Const, FuncExpr, NullTest, NullTestType, RelOptInfo, RestrictInfo, Var};

#[derive(Copy, Clone)]
pub(super) struct LookupRels {
    pub(super) entity_rel: *mut PgNode,
    pub(super) lmap_rel: *mut PgNode,
    pub(super) entity_rti: i32,
    pub(super) lmap_rti: i32,
}

pub(super) fn outer_join_ok_for_lookup_ex(
    subroot: PlanRootOpt<'_>,
    lmap_rti: i32,
    extra_left_relids: u64,
) -> Result<bool, SiftError> {
    let jinfo = scope_pg::planner_join_info(subroot.as_ptr().cast())?.1;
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

pub(super) fn outer_join_ok_for_lookup(subroot: PlanRootOpt<'_>, lmap_rti: i32) -> Result<bool, SiftError> {
    outer_join_ok_for_lookup_ex(subroot, lmap_rti, 0)
}

pub(super) fn make_lookup_rel_slot(entity_rel: NodeOpt<'_>) -> CScopeLookupRel {
    let empty_key =
        CScopeLookupKey { kind: 0, dim: 0, r#type: 0, coll: 0, pk_att: 0, fk_att: 0, opno: 0, ec: ptr::null() };
    CScopeLookupRel {
        rel: entity_rel.as_ptr().cast(),
        left: false,
        nkeys: 0,
        keys: [empty_key; SCOPE_LOOKUP_MAX_KEYS_C],
    }
}

pub(super) fn find_lmap_subquery(
    subroot: PlanRootOpt<'_>,
    lc_rti: i32,
    rem: u64,
) -> Result<Option<(*mut PgNode, i32, u64)>, SiftError> {
    let mut found: Option<(*mut PgNode, i32, u64)> = None;
    for r in unsafe { sift_pg_base::pg::ast::bms_iter(rem as *const _) } {
        let rel = opt_abi(sys_ref(subroot).and_then(|root| root.rel(r as u32))).as_ptr();
        if rel.is_null() {
            continue;
        }
        let rte = opt_abi(sys_ref(subroot).and_then(|root| root.rte(r as u32))).as_ptr();
        let r0 = scope_pg::range_entry(rte)?;
        if (r0.0 & 0xF) != RTE_KIND_SUBQUERY || (r0.0 & 16) == 0 || (r0.0 & (32 | 256)) != 0 {
            continue;
        }
        let rb = scope_pg::relation_base(rel)?;
        if !bms_is_member(lc_rti, rb.2)? {
            continue;
        }
        let sr: *mut PgNode = addr_ptr(scope_pg::relation_size(rel)?[3]);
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
    subroot: PlanRootOpt<'_>,
    lc_rel: NodeOpt<'_>,
    rem: u64,
) -> Result<Option<LookupRels>, SiftError> {
    let lc_base = scope_pg::relation_base(lc_rel.as_ptr())?;
    let lc_rti = lc_base.0 as i32;
    let lc_lat = lc_base.2;

    let Some((lmap_rel, lmap_rti, lmap_lat)) = find_lmap_subquery(subroot, lc_rti, rem)? else {
        return Ok(None);
    };
    if !outer_join_ok_for_lookup(subroot, lmap_rti)? {
        return Ok(None);
    }

    // 2. Find plain entity table (`entity_rel`) referenced by `lmap_rel` but not by `lc_rel`.
    let mut entity_rel: *mut PgNode = ptr::null_mut();
    let mut entity_rti = 0i32;
    for r in unsafe { sift_pg_base::pg::ast::bms_iter(rem as *const _) } {
        if r == lmap_rti || !bms_is_member(r, lmap_lat)? || bms_is_member(r, lc_lat)? {
            continue;
        }
        let rel = opt_abi(sys_ref(subroot).and_then(|root| root.rel(r as u32))).as_ptr();
        if rel.is_null() {
            continue;
        }
        let rte = opt_abi(sys_ref(subroot).and_then(|root| root.rte(r as u32))).as_ptr();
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
    subroot: PlanRootOpt<'_>,
    fact_rti: i32,
    lk: LookupRels,
) -> Result<bool, SiftError> {
    if list_len(scope_pg::relation_base(lk.entity_rel)?.1)? != 0 {
        return Ok(false);
    }
    let ent_relid = sys_ref(subroot).and_then(|root| root.rte(lk.entity_rti as u32)).map_or(0, |rte| rte.relid());
    // Check EquivalenceClasses first (standard inner equi-join `m.member_id = f.member_id`).
    let ecs = scope_pg::planner_join_info(subroot.as_ptr().cast())?.0;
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

/// The text column of the mapped lists that `expr` gives, 0 or 1. The form is
/// `CASE WHEN jsonb_exists(fact.document, 'bypass') THEN lists.column ELSE lookup.column END`.
pub(super) fn mapped_text_column(plan: &ScopePlan<'_>, expr: Option<PgRef<'_, Node>>, lookup: u32) -> Option<u8> {
    let choice = expr.and_then(exprs::unrelabeled)?.cast::<CaseExpr>()?;
    let branch = choice.args().get(0).filter(|_| choice.arg().is_none() && choice.args().len() == 1)?;
    let branch = branch.cast::<CaseWhen>()?;
    let test = branch.expr().and_then(exprs::unrelabeled)?.cast::<FuncExpr>()?;
    let args = test.args();
    if test.funcid() != F_JSONB_EXISTS || args.len() != 2 {
        return None;
    }
    let document = args.get(0).and_then(exprs::unrelabeled)?.cast::<Var>()?;
    let key = args.get(1).and_then(exprs::unrelabeled)?.cast::<Const>()?;
    let found = text_column(plan, branch.result())?;
    let mapped = choice.defresult().and_then(exprs::unrelabeled)?.cast::<Var>()?;
    let reads = |column: PgRef<'_, Var>, rti: u32| column.varno() as u32 == rti && column.varlevelsup() == 0;
    (reads(document, plan.fact.relid())
        && !key.constisnull()
        && key.consttype() == OID_TEXT
        && found < 2
        && reads(mapped, lookup)
        && i32::from(mapped.varattno()) == found + 1)
        .then_some(found as u8)
}

/// The text columns of the mapped lists that a join clause of `lookup` tests with `IS NOT NULL`, one bit for each.
pub(super) fn not_null_texts(plan: &ScopePlan<'_>, lookup: PgRef<'_, RelOptInfo>) -> u8 {
    let clauses = lookup.joininfo().of::<RestrictInfo>();
    let tests = clauses.filter_map(|clause| clause.clause().and_then(exprs::unrelabeled)?.cast::<NullTest>());
    tests
        .filter(|test| test.nulltesttype() == NullTestType::IS_NOT_NULL && !test.argisrow())
        .filter_map(|test| mapped_text_column(plan, test.arg(), lookup.relid()))
        .fold(0, |mask, column| mask | (1 << column))
}

pub(super) fn pairs_joined_for_lmap_rti(
    pl: &mut ScopePlan<'_>,
    lmap_rti: i32,
    require_semi: bool,
) -> Result<bool, SiftError> {
    let p_id = scope_pg::relation_base(raw(pl.pairs))?.0 as i32;
    let jinfo = scope_pg::planner_join_info(pl.root.as_ptr().cast())?.1;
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
    let jt = scope_pg::query_shape(scope_pg::planner_query(pl.root.as_ptr().cast())?.0)?[2];
    let ws = crate::plan::scope::matching::pairs::written_semi(jt, p_id as u32)?;
    pl.semi = has_semi;
    pl.written_once = has_semi || ws;
    Ok(!require_semi || has_semi || ws)
}

/// Verify that `p.pairs` is semi-joined to `p.fact` when `subroot` also carries
/// the `JOIN_LEFT` to `lk.lmap_rti` (which `join_pairs` rejects).
pub(super) fn pairs_joined_for_lookup(p: &mut ScopePlan<'_>, lk: LookupRels) -> Result<bool, SiftError> {
    pairs_joined_for_lmap_rti(p, lk.lmap_rti, true)
}
