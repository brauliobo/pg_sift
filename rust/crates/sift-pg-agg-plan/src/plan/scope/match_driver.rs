use crate::guard::opt_slice_mut;
use crate::plan::abi::scope::{
    CScopeLookupJoin, CScopeLookupKey, CScopeLookupRel, CScopePlan, CSiftScopeLeg, CSiftScopeOpsPrefix,
    SCOPE_LOOKUP_MAX_KEYS_C,
};
use crate::plan::host::scope::summary;
use crate::plan::pb::core::scope_legs_rs;
use crate::plan::scope::matching::arms::{match_mat_cte, nested_arm};
use crate::plan::scope::matching::pairs::{
    joined_by_member, match_covers, match_folded_semi_target, match_left_paths, match_pairs_table_oid, match_planned,
    match_refuse_flags, match_set_join_why,
};
use crate::plan::scope::matching::{match_union_build_one_path, match_union_eval_arms, match_union_inspect};
use crate::plan::scope::periods::cover::{attach_cover_semi, reads_rel};
use crate::plan::scope::periods::is_int_type;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::cat::tail;
use crate::plan::scope::pg_leaf::{bms_is_member, expr_eq, list_len, pg_alloc_typed, rel_at, relids, strip_relabel};
use crate::plan::scope::plan_path::fact_attno;
use crate::plan::scope::refusals::sift_rs_scope_match_why;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
use sift_scope_plan::match_core::{
    check_scope_matches_shape, check_union_arms_why, check_union_header_why, classify_refuse_form, decide_union_arms,
};
fn set_why(plan: &mut CScopePlan, why: impl FnOnce() -> Result<*const c_char, SiftError>) -> Result<(), SiftError> {
    if plan.why.is_null() {
        plan.why = why()?;
    }
    Ok(())
}
fn match_written_pairs(plan: &mut CScopePlan, legs: &[CSiftScopeLeg; 2], count: i32) -> Result<(), SiftError> {
    plan.pairs_query = if count == 2 { match_planned(plan, legs)? } else { ptr::null_mut() };
    if plan.pairs_query.is_null() {
        plan.pairs_query = match_mat_cte(plan, legs, count)?.unwrap_or(ptr::null_mut()).cast();
    }
    Ok(())
}
fn refuse_form(plan: &mut CScopePlan, leg: &CSiftScopeLeg, legs: i32) -> Result<(), SiftError> {
    let (is_pairs, only_bad) = match_refuse_flags(plan, leg.rel)?;
    let raw = plan.pairs_raw;
    let reads_leg = !raw.is_null() && reads_rel(raw.cast(), leg.rel)?;
    match classify_refuse_form(!raw.is_null(), legs, is_pairs, only_bad, reads_leg) {
        1 => set_why(plan, || Ok(sift_rs_scope_match_why(4))),
        2 => set_why(plan, || Ok(sift_rs_scope_match_why(5))),
        3 => set_why(plan, || Ok(summary::why_subselect()?.cast_const().cast())),
        _ => Ok(()),
    }
}
/// The two ends of scope `ord` that `plan` has open, and how many it has.
pub fn open_legs(plan: &CScopePlan, ord: c_int) -> Result<([CSiftScopeLeg; 2], i32), SiftError> {
    let mut legs: [CSiftScopeLeg; 2] = FromZeros::new_zeroed();
    let count = scope_legs_rs(plan.owner().cast(), ord, legs.as_mut_ptr().cast())?;
    Ok((legs, count))
}
pub fn read_layout(plan: &mut CScopePlan, ord: c_int) -> bool {
    let layout = &raw mut plan.layout;
    unsafe {
        let ops = &*plan.scope.cast::<CSiftScopeOpsPrefix>();
        if plan.summary.is_null() {
            ops.layout.is_some_and(|read| read(plan.irel.cast(), ord, layout))
        } else {
            ops.derived_layout.is_some_and(|read| read(plan.irel.cast(), plan.summary.cast(), layout))
        }
    }
}
pub fn single_pairs(plan: &CScopePlan, ord: c_int) -> Result<bool, SiftError> {
    Ok(unsafe { summary::spec_pairs_multiset(plan.owner().cast(), ord as u64) }? == 0)
}
/// Reads scope `ord` as the one that `leg` lists. False when the scope cannot hold keys of that type.
pub fn bind_leg(plan: &mut CScopePlan, leg: &CSiftScopeLeg, ord: c_int) -> Result<bool, SiftError> {
    if !read_layout(plan, ord) {
        return Ok(false);
    }
    let key = tail::attribute_type(u64::from(leg.rel), leg.key as u64)?[0] as u32;
    plan.spec.summary_gen = plan.layout.summary_gen;
    plan.leg = *leg;
    plan.spec.key_type = key;
    Ok(unsafe { (*plan.scope.cast::<CSiftScopeOpsPrefix>()).key_codes.is_some_and(|known| known(key, key)) })
}
/// Whether scope `ord` of the open index holds the pairs of the query.
pub fn scope_matches(plan: &mut CScopePlan, ord: c_int) -> Result<bool, SiftError> {
    let (legs, count) = open_legs(plan, ord)?;
    plan.once = plan.written_once;
    plan.pairs_member_att = 0;
    plan.member_cover_path = ptr::null_mut();
    plan.spec.has_member_rel = false;
    plan.spec.has_cover_probe = false;
    let raw = plan.pairs_raw;
    let outputs = if raw.is_null() {
        0
    } else {
        match_written_pairs(plan, &legs, count)?;
        list_len(scope_pg::query_shape(raw.cast())?[3])?
    };
    let (shape_ok, once, outer) = check_scope_matches_shape(
        count,
        !raw.is_null(),
        !plan.pairs_query.is_null(),
        plan.spec.has_member_rel || plan.pairs_member_att != 0,
        legs[0].rel == match_pairs_table_oid(plan)?,
        plan.outer,
        outputs,
        plan.written_once,
    );
    plan.once = once;
    if !shape_ok {
        if outer {
            set_why(plan, || Ok(sift_rs_scope_match_why(6)))?;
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
fn attach_mat_cte_member_lookup(pl: &mut CScopePlan, fk: i16) -> Result<bool, SiftError> {
    if !pl.layout.has_entity_month
        || !pl.layout.has_dsets
        || !pl.leaf.is_null()
        || pl.pairs.is_null()
        || pl.pairs_raw.is_null()
    {
        return Ok(false);
    }
    let pr_id = scope_pg::relation_base(pl.pairs.cast())?.0;
    let ecs = scope_pg::planner_join_info(pl.root.cast())?.0;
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
    let old_n = pl.nlookup_rels.max(0) as usize;
    let existing_2hop = unsafe {
        if old_n > 0 && !pl.lookup_rels.is_null() {
            crate::guard::opt_slice(pl.lookup_rels, old_n).iter().position(|lr| lr.nkeys == 0 && !lr.rel.is_null())
        } else {
            None
        }
    };
    let new_n = if existing_2hop.is_some() { old_n } else { old_n + 1 };
    let new_rels = pg_alloc_typed::<CScopeLookupRel>(new_n, true)?;
    let new_lookups = pg_alloc_typed::<CScopeLookupJoin>(new_n, true)?;
    unsafe {
        if old_n > 0 && !pl.lookup_rels.is_null() {
            let src = crate::guard::opt_slice(pl.lookup_rels, old_n);
            opt_slice_mut(new_rels, new_n)[..old_n].copy_from_slice(src);
        }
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
        if let Some(slot) = existing_2hop {
            let dst = &mut opt_slice_mut(new_rels, new_n)[slot];
            dst.nkeys = 1;
            dst.keys = keys;
        } else {
            opt_slice_mut(new_rels, new_n)[old_n] = CScopeLookupRel { rel: pl.pairs, left: false, nkeys: 1, keys };
        }
    }
    pl.lookup_rels = new_rels;
    pl.nlookup_rels = new_n as i32;
    pl.spec.lookups = new_lookups;
    Ok(true)
}
/// The semi join of `rels` that the pairs make redundant, 0 when there is none.
pub fn folded_semi(root: *mut sift_abi::HostPlannerInfo, rels: *mut sift_abi::PgNode) -> Result<u32, SiftError> {
    let (semi, member) = match_folded_semi_target(root, rels)?;
    if semi.is_null() {
        return Ok(0);
    }
    for rti in relids(rels).filter(|&rti| rti != member) {
        let rel = rel_at(root.cast(), rti)?;
        if !rel.is_null() && match_covers(root.cast(), semi, rel)? {
            return Ok(member as u32);
        }
    }
    Ok(0)
}
fn match_why_cstr(s: &'static str) -> *const c_char {
    use sift_scope_plan::match_core::*;
    match s {
        x if x == WHY_COLUMNS => sift_rs_scope_match_why(0),
        x if x == WHY_JOIN => sift_rs_scope_match_why(1),
        x if x == WHY_NOT_PLAIN_ARM => sift_rs_scope_match_why(2),
        x if x == WHY_ARM_KEY_TWICE => sift_rs_scope_match_why(3),
        x if x == WHY_NOT_TWO_PATHS => c"the union is not the two paths of a scope: one select reads only the pairs relation, the other its joined relation and the relation that lists the member of each group".as_ptr(),
        x if x == WHY_NOT_UNION_TWO => c"the sub-select is not a union of two selects".as_ptr(),
        x if x == WHY_UNION_ALL_TWICE => c"a join to a UNION ALL of the two paths of the scope counts a member that both paths reach twice: the pairs are the distinct rows of a UNION".as_ptr(),
        x if x == WHY_ARM_NO_KEY => c"an arm of the union does not bind the scope key".as_ptr(),
        x if x == WHY_ARMS_DIFF_KEYS => c"the arms of the union bind different keys".as_ptr(),
        _ => c"the scope key is not bound by an equality or an IN list of constants or parameters".as_ptr(),
    }
}
/// The pairs that both paths of a scope give when `query` is their union, or why it is not.
pub fn match_two_paths(
    query: *mut sift_abi::PgNode,
    legs: &[CSiftScopeLeg; 2],
    once: bool,
) -> Result<Result<*mut sift_abi::PgNode, *const c_char>, SiftError> {
    if scope_pg::query_clauses(query)?.0.is_null() {
        let matched = match_left_paths(query, legs)?;
        return Ok(if matched.is_null() { Err(ptr::null()) } else { Ok(matched) });
    }
    let (ok_u, both_rt, no_ex, is_all, mut arm_ctx, pa, pb, af, bf, a2, b2) = match_union_inspect(query, legs)?;
    if let Some(why) = check_union_header_why(ok_u, both_rt, no_ex, is_all, once) {
        return Ok(Err(match_why_cstr(why)));
    }
    let arms = decide_union_arms(pa, pb, af, bf, a2, b2);
    if !arms.ok {
        return Ok(Err(arms.why.map_or(ptr::null(), match_why_cstr)));
    }
    let (mut ra, mut rb) = (0u8, 0u8);
    let (mut ka, mut kb, mut bq) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    let mut why = ptr::null();
    if !match_union_eval_arms(
        &mut arm_ctx,
        legs,
        arms.swapped,
        arms.nested,
        &mut ra,
        &mut rb,
        &mut ka,
        &mut kb,
        &mut bq,
        &mut why,
    )? {
        return Ok(Err(why));
    }
    if arms.nested {
        let Some(key) = nested_arm(bq.cast(), &legs[1])? else {
            return Ok(Err(sift_rs_scope_match_why(2)));
        };
        kb = key.cast();
        rb = 1;
    }
    let same_key = !ka.is_null() && !kb.is_null() && expr_eq(ka.cast(), kb.cast())?;
    if let Some(why) = check_union_arms_why(ra, rb, !ka.is_null(), !kb.is_null(), same_key) {
        return Ok(Err(match_why_cstr(why)));
    }
    let matched = match_union_build_one_path(&arm_ctx, legs)?;
    Ok(if matched.is_null() { Err(ptr::null()) } else { Ok(matched) })
}
