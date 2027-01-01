use crate::pg::{NodeOpt, PlanRootOpt};
use crate::plan::abi::scope::{
    CScopeLookupJoin, CScopeLookupKey, CSiftScopeLeg, LookupRelation, SCOPE_LOOKUP_MAX_KEYS_C, ScopePlan,
};
use crate::plan::host::scope::summary;
use crate::plan::pb::core::scope_legs_rs;
use crate::plan::pb::sys_ref;
use crate::plan::scope::matching::arms::match_mat_cte;
use crate::plan::scope::matching::pairs::{
    joined_by_member, match_covers, match_folded_semi_target, match_left_paths, match_pairs_table_oid, match_planned,
    match_refuse_flags, match_set_join_why,
};
use crate::plan::scope::matching::{Query, Refusal, match_union};
use crate::plan::scope::periods::cover::{attach_cover_semi, reads_rel};
use crate::plan::scope::periods::is_int_type;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::cat::tail;
use crate::plan::scope::pg_leaf::{bms_is_member, pg_alloc_typed, strip_relabel};
use crate::plan::scope::plan_path::fact_attno;
use core::ffi::c_int;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_scope_plan::match_core::{WHY_NOT_INNER_OR_SEMI, WHY_ONE_OF_TWO, WHY_VIEW_CHILD_SAMPLE};

use sift_pg_base::zero::FromZeros;
use sift_scope_plan::match_core::{check_scope_matches_shape, classify_refuse_form};
fn match_written_pairs(plan: &mut ScopePlan<'_>, legs: &[CSiftScopeLeg; 2], count: i32) -> Result<(), SiftError> {
    let planned = if count == 2 { match_planned(plan, legs)? } else { None };
    plan.pairs_query = match planned {
        Some(query) => Some(query),
        None => match_mat_cte(plan, legs, count)?,
    };
    Ok(())
}
fn refuse_form(plan: &mut ScopePlan<'_>, leg: &CSiftScopeLeg, legs: i32) -> Result<(), SiftError> {
    let (is_pairs, only_bad) = match_refuse_flags(plan, leg.rel)?;
    let written = plan.pairs_raw;
    let reads_leg = reads_rel(written, leg.rel)?;
    if plan.why.is_none() {
        plan.why = match classify_refuse_form(written.is_some(), legs, is_pairs, only_bad, reads_leg) {
            1 => Some(WHY_ONE_OF_TWO.into()),
            2 => Some(WHY_VIEW_CHILD_SAMPLE.into()),
            3 => Some(summary::why_subselect().into()),
            _ => None,
        };
    }
    Ok(())
}
/// The two ends of scope `ord` that `plan` has open, and how many it has.
pub fn open_legs(plan: &ScopePlan<'_>, ord: c_int) -> Result<([CSiftScopeLeg; 2], i32), SiftError> {
    let mut legs: [CSiftScopeLeg; 2] = FromZeros::new_zeroed();
    let count = scope_legs_rs(plan.owner()?, ord, &mut legs)?;
    Ok((legs, count))
}
pub fn single_pairs(plan: &ScopePlan<'_>, ord: c_int) -> Result<bool, SiftError> {
    Ok(!crate::hooks::scope_pairs_multiset(plan.owner()?, ord)?)
}
/// Reads scope `ord` as the one that `leg` lists. False when the scope cannot hold keys of that type.
pub fn bind_leg(plan: &mut ScopePlan<'_>, leg: &CSiftScopeLeg, ord: c_int) -> Result<bool, SiftError> {
    if !plan.read_layout(ord)? {
        return Ok(false);
    }
    let key = tail::attribute_type(u64::from(leg.rel), leg.key as u64)?[0] as u32;
    plan.spec.summary_gen = plan.layout.summary_gen;
    plan.leg = *leg;
    plan.spec.key_type = key;
    plan.finds_key(key, key)
}
/// Whether scope `ord` of the open index holds the pairs of the query.
pub fn scope_matches(plan: &mut ScopePlan<'_>, ord: c_int) -> Result<bool, SiftError> {
    let (legs, count) = open_legs(plan, ord)?;
    plan.once = plan.written_once;
    plan.pairs_member_att = 0;
    plan.member_cover_path = None;
    plan.spec.has_member_rel = false;
    plan.spec.has_cover_probe = false;
    let written = plan.pairs_raw;
    if written.is_some() {
        match_written_pairs(plan, &legs, count)?;
    }
    let outputs = written.map_or(0, |written| written.target_list().len() as i32);
    let (shape_ok, once, outer) = check_scope_matches_shape(
        count,
        written.is_some(),
        plan.pairs_query.is_some(),
        plan.spec.has_member_rel || plan.pairs_member_att != 0,
        legs[0].rel == match_pairs_table_oid(plan)?,
        plan.outer,
        outputs,
        plan.written_once,
    );
    plan.once = once;
    if !shape_ok {
        if outer {
            if plan.why.is_none() {
                plan.why = Some(WHY_NOT_INNER_OR_SEMI.into());
            }
        } else {
            refuse_form(plan, &legs[0], count)?;
        }
        return Ok(false);
    }
    if !single_pairs(plan, ord)? || !bind_leg(plan, &legs[0], ord)? {
        return Ok(false);
    }
    let member = fact_attno(plan, plan.layout.member_col)?;
    let joined = joined_by_member(plan, member)?
        && attach_cover_semi(plan)?
        && (plan.pairs_member_att == 0 || plan.spec.has_member_rel || attach_mat_cte_member_lookup(plan, member)?);
    if !joined {
        match_set_join_why(plan, member)?;
    }
    Ok(joined)
}
fn attach_mat_cte_member_lookup(pl: &mut ScopePlan<'_>, fk: i16) -> Result<bool, SiftError> {
    if !pl.layout.has_entity_month || !pl.layout.has_dsets || pl.leaf.is_some() || pl.pairs_raw.is_none() {
        return Ok(false);
    }
    let Some(pairs) = pl.pairs else { return Ok(false) };
    let pr_id = u64::from(pairs.relid());
    let ecs = scope_pg::planner_join_info(Some(pl.root)).0;
    let mut typid = 0u32;
    for ec in crate::plan::scope::pg_leaf::list_ptrs(ecs) {
        let e0 = scope_pg::equivalence(ec, 0)?;
        if !bms_is_member(pr_id as i32, e0[2])? {
            continue;
        }
        let mems = scope_pg::equivalence(ec, 1)?[1];
        for item in crate::plan::scope::pg_leaf::list_ptrs(mems) {
            let em = scope_pg::equivalence(item, 3)?;
            if (em[1] & 3) != 0 {
                continue;
            }
            let (vt, v) = strip_relabel(em[0])?;
            if vt == 1 {
                let v0 = scope_pg::variable(v, 0)?;
                if v0[0] == pr_id && v0[1] as i16 == pl.pairs_member_att && v0[2] == 0 {
                    typid = scope_pg::variable(v, 1)?[0] as u32;
                    break;
                }
            }
        }
        if typid != 0 {
            break;
        }
    }
    if !is_int_type(typid) {
        return Ok(false);
    }
    let existing = pl.lookup_rels.iter().position(|lr| lr.nkeys == 0);
    let mut keys =
        [CScopeLookupKey { kind: 0, dim: 0, r#type: 0, coll: 0, pk_att: 0, fk_att: 0, opno: 0, ec: ptr::null() };
            SCOPE_LOOKUP_MAX_KEYS_C];
    keys[0] = CScopeLookupKey {
        kind: 0,
        dim: -1,
        r#type: typid,
        coll: 0,
        pk_att: pl.pairs_member_att,
        fk_att: fk,
        opno: 0,
        ec: ptr::null(),
    };
    if let Some(slot) = existing {
        let dst = &mut pl.lookup_rels[slot];
        dst.nkeys = 1;
        dst.keys = keys;
    } else {
        pl.lookup_rels.push(LookupRelation { rel: pairs, left: false, nkeys: 1, keys });
    }
    pl.spec.lookups = pg_alloc_typed::<CScopeLookupJoin>(pl.lookup_rels.len(), true)?;
    Ok(true)
}
/// The semi join of `rels` that the pairs make redundant, 0 when there is none.
pub fn folded_semi(root: PlanRootOpt<'_>, rels: NodeOpt<'_>) -> Result<u32, SiftError> {
    let (semi, member) = match_folded_semi_target(root, rels)?;
    if semi.is_null() {
        return Ok(0);
    }
    let Some(root) = sys_ref(root) else { return Ok(0) };
    for rti in unsafe { sift_pg_base::pg::borrow::PgSet::from_raw(rels.as_ptr().cast()) }
        .iter()
        .map(|r| r as i32)
        .filter(|&rti| rti != member)
    {
        if let Some(rel) = root.rel(rti as u32)
            && match_covers(root, semi, rel.as_ptr().cast())?
        {
            return Ok(member as u32);
        }
    }
    Ok(0)
}
/// The pairs that both paths of a scope give when `query` is their union, or why it is not.
pub fn match_two_paths<'p>(
    query: Query<'p>,
    legs: &[CSiftScopeLeg; 2],
    once: bool,
) -> Result<Result<Query<'p>, Option<Refusal>>, SiftError> {
    if query.set_operations().is_some() {
        return match_union(query, legs, once);
    }
    Ok(match_left_paths(query, legs)?.ok_or(None))
}
