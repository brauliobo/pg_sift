use crate::pg::NodeOpt;
use sift_abi::{PgBitmapset, PgNode};
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt, PgSet};
#[cfg(feature = "host-pg")]
pub mod document;
#[cfg(feature = "host-pg")]
pub mod map_each;
use crate::plan::abi::scope::{CScopeLookupKey, CScopeLookupRel, CSiftScopeSemi, SCOPE_LOOKUP_MAX_KEYS_C, ScopePlan};
use crate::plan::consts::{
    BOOL_BTREE_FAM_OID_WORD as BOOL_BTREE_FAM_OID, DEFAULT_COLLATION_OID_WORD as DEFAULT_COLLATION_OID, F_FLOAT4_JSONB,
    F_FLOAT8_JSONB, F_INT2_JSONB, F_INT4_JSONB, F_INT8_JSONB, F_NUMERIC_JSONB,
    INTEGER_BTREE_FAM_OID_WORD as INTEGER_BTREE_FAM_OID, OID_BOOL, OID_FLOAT8, OID_INT2, OID_INT4, OID_TEXT,
    TEXT_BTREE_FAM_OID_WORD as TEXT_BTREE_FAM_OID,
};
use crate::plan::scope::dim_compose::dimension_groups::{expr_hashable_det, null_expr};
use crate::plan::scope::dim_compose::{
    attach_member_2hop_jrel, empty_lookup_rel, expr_quiet_or_lookup_subplan, is_int_or_bool, is_text_oid,
    lookup_map_key_idx, make_lookup_key_var, pack_special_joins, rewrite_lookup_subplans, scope_ec_equality,
};
use crate::plan::scope::lookup_graph::sift_rs_scope_lookup_register_out;
use crate::plan::scope::map_summary::SiftRsMapMeasCand;
use crate::plan::scope::matching::pairs::plain_table;
use crate::plan::scope::periods::PlannedRel;
use crate::plan::scope::periods::cover::outer_join;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::{cat, nodes};
use crate::plan::scope::pg_leaf::{
    TryAuxCtx, bms_add, bms_copy, bms_count, bms_del, bms_free, bms_intersect, bms_is_empty, bms_is_member,
    bms_is_subset, bms_singleton, bms_singleton_member, expr_eq, expr_type_mod_coll, extract_plain_var_op2,
    guc_snapshot, lappend, list_first, list_len, list_make1, list_member_oid, make_text_const_cstr, p2u, raw, rel_at,
    rte_fetch, strip_relabel, tag, u2p,
};
use crate::plan::scope::plan_path::index_col;
use core::ffi::{c_char, c_int};
use core::ptr;
use document::{has_placeholder, reads_column, reads_rel};
use sift_host::SiftError;
use sift_pg_sys::Node;
use sift_pg_sys::pg::{EquivalenceClass, EquivalenceMember, IndexOptInfo, PlannerInfo, RelOptInfo, RestrictInfo};
use sift_scope_plan::join_graph::{
    RelLeftJoin, RtiSpan, SpecialJoinDesc, classify_rel_left_join, map_each_fact_joininfo_ok, rel_sjs_isolated,
};
use sift_scope_plan::lookup::{classify_new_lookup_key, op_matches_key_types};
use sift_scope_plan::map_each::{const_to_double_exact, map_leaf_cast_ok};
const OID_FLOAT4: u32 = 700;
use sift_f2_agg::scope::merge_lookup::LOOKUP_FILTER_COLL_TAG;
const OID_TEXTARRAY: u32 = 1009;
const OID_CSTRING: u32 = 2275;
/* ---- Lookup engine (`agg_plan_scope_lookup.c`) ---- */
/// Whether `expr` reads a value of the relation that lists the members of a document.
fn reads_member_value(expr: Option<PgRef<'_, Node>>, members: u32) -> Result<bool, SiftError> {
    reads_column(expr, members, |attno| attno != 1)
}
pub(crate) fn lookup_unique_covered(lrel: PgRef<'_, RelOptInfo>, lr: &CScopeLookupRel) -> Result<bool, SiftError> {
    for index in lrel.indexlist().of::<IndexOptInfo>() {
        if !super::plan_path::unique_index(index) || !(1..=lr.nkeys).contains(&index.nkeycolumns()) {
            continue;
        }
        let mut all_covered = true;
        let keys = index.key_columns().iter().zip(index.key_opfamilies().iter()).zip(index.key_collations().iter());
        for ((att, opf), ix_coll) in keys {
            if att <= 0 {
                all_covered = false;
                break;
            }
            let mut found = false;
            for j in 0..lr.nkeys as usize {
                let k = &lr.keys[j];
                let op_ok = if lr.left {
                    nodes::operator_strategy(u64::from(k.opno), opf.into())? == 3
                } else {
                    !k.ec.is_null() && list_member_oid(scope_pg::equivalence(p2u(k.ec), 1)?[0], opf)?
                };
                let coll_ok = ix_coll == 0 || ix_coll == k.coll;
                if i32::from(k.pk_att) == att && op_ok && coll_ok {
                    found = true;
                    break;
                }
            }
            if !found {
                all_covered = false;
                break;
            }
        }
        if all_covered {
            return Ok(true);
        }
    }
    Ok(false)
}
fn add_lookup_key(
    lr: &mut CScopeLookupRel,
    dv: u64,
    rv: u64,
    map_rel: NodeOpt<'_>,
    opno: u32,
    ec: Option<PgRef<'_, sift_pg_sys::pg::EquivalenceClass>>,
    coll: u32,
    is_text: bool,
) -> Result<bool, SiftError> {
    let mut ex = [0i16; SCOPE_LOOKUP_MAX_KEYS_C];
    for i in 0..lr.nkeys as usize {
        ex[i] = lr.keys[i].pk_att;
    }
    let dv0 = scope_pg::variable(dv, 0)?;
    let dv1 = scope_pg::variable(dv, 1)?;
    let rv0 = scope_pg::variable(rv, 0)?;
    let rhs_is_map = map_rel.is_some() && rv0[0] == scope_pg::relation_base(map_rel.as_ptr())?.0;
    let Some(kind) =
        classify_new_lookup_key(&ex[..lr.nkeys as usize], dv0[1] as i16, rv0[1] as i16, rhs_is_map, is_text)
    else {
        return Ok(false);
    };
    let idx = lr.nkeys as usize;
    lr.keys[idx] = CScopeLookupKey {
        kind,
        dim: -1,
        r#type: dv1[0] as u32,
        coll,
        pk_att: dv0[1] as i16,
        fk_att: if kind == 2 { 0 } else { rv0[1] as i16 },
        opno,
        ec: ec.as_ptr().cast_const().cast(),
    };
    lr.nkeys += 1;
    Ok(true)
}
fn extract_left_key(
    p: &ScopePlan<'_>,
    lrel: NodeOpt<'_>,
    map_rel: NodeOpt<'_>,
    ojrelid: u32,
    ri: u64,
    lr: &mut CScopeLookupRel,
) -> Result<bool, SiftError> {
    let rinfo = nodes::restrict_info_fields(ri)?;
    if tag(rinfo.0)? != 3
        || bms_is_member(ojrelid as i32, rinfo.2)?
        || nodes::volatile(crate::pg::node_ptr(rinfo.0))? != 0
    {
        return Ok(false);
    }
    let Some((op, a0, a1, a0_v0, a1_v0)) = extract_plain_var_op2(rinfo.0)? else {
        return Ok(false);
    };
    let l_id = scope_pg::relation_base(lrel.as_ptr())?.0;
    let f_id = scope_pg::relation_base(p.fact.as_ptr().cast())?.0;
    let m_id = if map_rel.is_some() { scope_pg::relation_base(map_rel.as_ptr())?.0 } else { 0 };
    let (dv, rv, dv0, rv0) = if a1_v0[0] == l_id { (a1, a0, a1_v0, a0_v0) } else { (a0, a1, a0_v0, a1_v0) };
    if dv0[2] != 0
        || rv0[2] != 0
        || !bms_is_empty(dv0[3])?
        || !bms_is_empty(rv0[3])?
        || dv0[0] != l_id
        || (rv0[0] != f_id && (map_rel.is_none() || rv0[0] != m_id))
    {
        return Ok(false);
    }
    let opno = op[1] as u32;
    let incoll = (op[3] >> 32) as u32;
    let Some(is_text) = op_matches_key_types(
        nodes::operator_strict(u64::from(opno))? != 0,
        nodes::collation_deterministic(u64::from(incoll))? != 0,
        scope_pg::variable(dv, 1)?[0] as u32,
        scope_pg::variable(rv, 1)?[0] as u32,
        nodes::operator_strategy(u64::from(opno), INTEGER_BTREE_FAM_OID)? == 3,
        nodes::operator_strategy(u64::from(opno), BOOL_BTREE_FAM_OID)? == 3,
        nodes::operator_strategy(u64::from(opno), TEXT_BTREE_FAM_OID)? == 3,
    ) else {
        return Ok(false);
    };
    add_lookup_key(lr, dv, rv, map_rel, opno, None, incoll, is_text)
}
fn extract_ec_key(
    p: &ScopePlan<'_>,
    lrel: NodeOpt<'_>,
    map_rel: NodeOpt<'_>,
    ec: u64,
    lr: &mut CScopeLookupRel,
) -> Result<bool, SiftError> {
    let e0 = scope_pg::equivalence(ec, 0)?;
    if (e0[0] & (1 | 4)) != 0 || nodes::collation_deterministic(e0[3])? == 0 {
        return Ok(false);
    }
    let l_id = scope_pg::relation_base(lrel.as_ptr())?.0;
    let f_id = scope_pg::relation_base(p.fact.as_ptr().cast())?.0;
    let p_id = scope_pg::relation_base(raw(p.pairs))?.0;
    let m_id = if map_rel.is_some() { scope_pg::relation_base(map_rel.as_ptr())?.0 } else { 0 };
    let mems = scope_pg::equivalence(ec, 1)?[1];
    let (mut dv, mut rv) = (0u64, 0u64);
    for item in crate::plan::scope::pg_leaf::list_ptrs(mems) {
        let em = scope_pg::equivalence(item, 3)?;
        if (em[1] & 3) != 0 {
            continue;
        }
        let (vt, v) = strip_relabel(em[0])?;
        if vt != 1 {
            return Ok(false);
        }
        let v0 = scope_pg::variable(v, 0)?;
        if v0[2] != 0 {
            return Ok(false);
        }
        if v0[0] == l_id && dv == 0 {
            dv = v;
        } else if (v0[0] == f_id || (map_rel.is_some() && v0[0] == m_id)) && rv == 0 {
            rv = v;
        } else if v0[0] == p_id || (p.folded != 0 && v0[0] == u64::from(p.folded)) {
            continue;
        } else {
            return Ok(false);
        }
    }
    if dv == 0 || rv == 0 {
        return Ok(false);
    }
    let d_ty = scope_pg::variable(dv, 1)?[0] as u32;
    let r_ty = scope_pg::variable(rv, 1)?[0] as u32;
    let is_text = if is_int_or_bool(d_ty) && is_int_or_bool(r_ty) {
        if !scope_ec_equality(ec, d_ty)? {
            return Ok(false);
        }
        false
    } else if is_text_oid(d_ty) && is_text_oid(r_ty) {
        if !scope_ec_equality(ec, OID_TEXT)? {
            return Ok(false);
        }
        true
    } else {
        return Ok(false);
    };
    add_lookup_key(lr, dv, rv, map_rel, 0, unsafe { PgRef::from_raw(u2p(ec)) }, e0[3] as u32, is_text)
}
pub(crate) fn rel_joininfo_subset(root: *mut PgNode, rel: *mut PgNode, allowed: u64) -> Result<bool, SiftError> {
    let all_base = scope_pg::planner_query(root)?.1;
    let ji = scope_pg::relation_shape(rel)?.2;
    for item in crate::plan::scope::pg_leaf::list_ptrs(ji) {
        let req0 = nodes::restrict_info_fields(item)?.2;
        let req = bms_intersect(req0, all_base)?;
        let ok = bms_is_subset(req, allowed)?;
        bms_free(req)?;
        if !ok {
            return Ok(false);
        }
    }
    Ok(true)
}
fn post_oj_lookup_filter_info(
    root: *mut PgNode,
    fact: *mut PgNode,
    lrel: *mut PgNode,
    map_rel: *mut PgNode,
    ojrelid: u32,
    ri: u64,
) -> Result<Option<(u64, bool)>, SiftError> {
    let rinfo = nodes::restrict_info_fields(ri)?;
    let cl = rinfo.0;
    if cl == 0 || rinfo.1 != 0 || nodes::node_quiet(cl)? == 0 || expr_type_mod_coll(cl)?.0 != OID_BOOL {
        return Ok(None);
    }
    let all_base = scope_pg::planner_query(root)?.1;
    let req = bms_intersect(rinfo.2, all_base)?;
    let is_post_oj =
        if ojrelid != 0 { bms_is_member(ojrelid as i32, rinfo.2)? } else { bms_count(rinfo.2)? > bms_count(req)? };
    if !is_post_oj {
        bms_free(req)?;
        return Ok(None);
    }
    let (l_id, f_id) = (scope_pg::relation_base(lrel)?.0 as u32, scope_pg::relation_base(fact)?.0 as u32);
    let m_id = if map_rel.is_null() { 0 } else { scope_pg::relation_base(map_rel)?.0 as u32 };
    let mut rem = bms_del(req, l_id as i32)?;
    if m_id != 0 {
        rem = bms_del(bms_del(rem, m_id as i32)?, f_id as i32)?;
    }
    let req_ok = bms_is_empty(rem)?;
    bms_free(rem)?;
    if !req_ok {
        return Ok(None);
    }
    let mut vnos = nodes::base_expression_relids(root, cl)?;
    let mut has_map = false;
    if m_id != 0 && bms_is_member(m_id as i32, vnos)? {
        // SAFETY: the clause is a live part of the query.
        if reads_member_value(unsafe { PgRef::from_raw(u2p(cl)) }, m_id)? {
            bms_free(vnos)?;
            return Ok(None);
        }
        vnos = bms_del(vnos, m_id as i32)?;
        has_map = true;
    }
    let ok = bms_count(vnos)? == 1 && bms_singleton_member(vnos)? as u32 == l_id;
    bms_free(vnos)?;
    Ok(ok.then_some((cl, has_map)))
}
fn add_lookup_rel(
    p: &mut ScopePlan<'_>,
    lrel: NodeOpt<'_>,
    map_rel: NodeOpt<'_>,
    lookup_relids: &mut u64,
    pool: &[u32],
    sjs: &[SpecialJoinDesc],
) -> Result<bool, SiftError> {
    if lrel.is_none() {
        return Ok(false);
    }
    let root = p.root.as_ptr().cast::<sift_abi::HostPlannerInfo>();
    let l0 = scope_pg::relation_base(lrel.as_ptr())?;
    let l3 = scope_pg::relation_shape(lrel.as_ptr())?;
    let l_id = l0.0 as u32;
    if (l3.0 & 1) == 0
        || l0.2 != 0
        || l3.3 == 0
        || !plain_table(rte_fetch(root.cast(), l_id)?)?
        || nodes::rel_security_ok(root.cast(), lrel.as_ptr())? == 0
        || nodes::rel_has_placeholder(root.cast(), u64::from(l_id))? != 0
    {
        return Ok(false);
    }
    for item in crate::plan::scope::pg_leaf::list_ptrs(l0.1) {
        let ri = nodes::restrict_info_fields(item)?;
        if ri.1 != 0 || nodes::node_alone(ri.0)? == 0 || nodes::planned_dim_may_raise(root.cast(), ri.0)? != 0 {
            return Ok(false);
        }
    }
    let f_id = scope_pg::relation_base(p.fact.as_ptr().cast())?.0 as u32;
    let (is_left, ojrelid) = match classify_rel_left_join(pool, l_id, f_id, true, sjs) {
        RelLeftJoin::Inner => (false, 0),
        RelLeftJoin::Left(oj) => (true, oj),
        RelLeftJoin::Invalid => return Ok(false),
    };
    let mut lr = empty_lookup_rel(lrel, is_left);
    let ecs = scope_pg::planner_join_info(root.cast())?.0;
    if is_left {
        let all_base = scope_pg::planner_query(root.cast())?.1;
        let m_id = if map_rel.is_some() { scope_pg::relation_base(map_rel.as_ptr())?.0 as i32 } else { 0 };
        let mut saw_post_oj_ec = false;
        for ec in crate::plan::scope::pg_leaf::list_ptrs(ecs) {
            let e0 = scope_pg::equivalence(ec, 0)?;
            let mut ec_base = bms_del(bms_intersect(e0[2], all_base)?, l_id as i32)?;
            if map_rel.is_some() {
                ec_base = bms_del(ec_base, m_id)?;
            }
            let other = !bms_is_empty(ec_base)?;
            bms_free(ec_base)?;
            if bms_is_member(l_id as i32, e0[2])? && (other || list_len(scope_pg::equivalence(ec, 1)?[1])? > 1) {
                let post_oj_const =
                    !other && (e0[0] & 2) != 0 && (e0[0] & (1 | 4)) == 0 && bms_is_member(ojrelid as i32, e0[2])?;
                if !post_oj_const {
                    return Ok(false);
                }
                saw_post_oj_ec = true;
            }
        }
        if l3.2 == 0 {
            return Ok(false);
        }
        let mut has_map_filter = false;
        let mut has_post_oj_filter = false;
        for item in crate::plan::scope::pg_leaf::list_ptrs(l3.2) {
            if extract_left_key(p, lrel, map_rel, ojrelid, item, &mut lr)? {
                continue;
            }
            let Some((_, has_map)) = post_oj_lookup_filter_info(
                root.cast(),
                p.fact.as_ptr().cast(),
                lrel.as_ptr(),
                map_rel.as_ptr(),
                ojrelid,
                item,
            )?
            else {
                return Ok(false);
            };
            has_map_filter |= has_map;
            has_post_oj_filter = true;
        }
        if (saw_post_oj_ec && !has_post_oj_filter) || (has_map_filter && lookup_map_key_idx(&lr) < 0) {
            return Ok(false);
        }
    } else {
        if l3.2 != 0 {
            return Ok(false);
        }
        for ec in crate::plan::scope::pg_leaf::list_ptrs(ecs) {
            let e_relids = scope_pg::equivalence(ec, 0)?[2];
            if bms_is_member(l_id as i32, e_relids)?
                && bms_count(e_relids)? > 1
                && list_len(scope_pg::equivalence(ec, 1)?[1])? > 1
                && !extract_ec_key(p, lrel, map_rel, ec, &mut lr)?
            {
                return Ok(false);
            }
        }
    }
    if lr.nkeys == 0
        || (!lookup_unique_covered(unsafe { sift_pg_base::pg::planner::live(lrel.as_ptr())? }, &lr)?
            && (map_rel.is_none() || f64::from_bits(scope_pg::relation_size(lrel.as_ptr())?[0]) > 4096.0))
    {
        return Ok(false);
    }
    unsafe {
        let slot = p.nlookup_rels as usize;
        crate::guard::opt_slice_mut(p.lookup_rels, slot + 1)[slot] = lr;
        p.nlookup_rels += 1;
    }
    *lookup_relids = bms_add(*lookup_relids, l_id as i32)?;
    Ok(true)
}
/// Whether only the fact table and the lookups depend on the rows of `members`, and only on their keys.
fn lookup_map_isolated(
    root: PgRef<'_, PlannerInfo>,
    members: PgRef<'_, RelOptInfo>,
    fact: u32,
    rels: PgSet<'_>,
    lookups: PgSet<'_>,
    sj: &LookupSjCtx,
) -> Result<bool, SiftError> {
    let (rti, base) = (members.relid(), root.all_baserels());
    if has_placeholder(root, rti) || !rel_sjs_isolated(&sj.pool, rti, &sj.sjs) {
        return Ok(false);
    }
    let within = |relids: PgSet<'_>, allowed: &dyn Fn(u32) -> bool| {
        relids.iter().filter(|&other| other != rti && base.contains(other)).all(allowed)
    };
    for class in root.eq_classes().of::<EquivalenceClass>().filter(|class| class.ec_relids().contains(rti)) {
        if class.ec_broken() || class.ec_has_volatile() || !within(class.ec_relids(), &|other| lookups.contains(other))
        {
            return Ok(false);
        }
        for member in class.ec_members().of::<EquivalenceMember>() {
            if !member.em_is_const() && !member.em_is_child() && reads_member_value(member.em_expr(), rti)? {
                return Ok(false);
            }
        }
    }
    for clause in members.joininfo().of::<RestrictInfo>() {
        if !within(clause.required_relids(), &|other| other == fact || lookups.contains(other))
            || reads_member_value(clause.clause(), rti)?
        {
            return Ok(false);
        }
    }
    for other in rels.iter().filter(|&other| other != rti).filter_map(|other| root.rel(other)) {
        for clause in other.baserestrictinfo().of::<RestrictInfo>() {
            if reads_rel(clause.clause(), rti)? {
                return Ok(false);
            }
        }
        if lookups.contains(other.relid()) {
            continue;
        }
        for clause in other.joininfo().of::<RestrictInfo>() {
            if reads_rel(clause.clause(), rti)?
                && (!clause.required_relids().overlaps(lookups) || reads_member_value(clause.clause(), rti)?)
            {
                return Ok(false);
            }
        }
    }
    Ok(true)
}
pub(crate) fn period_rel_ok_lookup(
    root: *mut PgNode,
    period_rel: *mut PgNode,
    fact_relid: u32,
    pool: &[u32],
    sjs: &[SpecialJoinDesc],
) -> Result<bool, SiftError> {
    let p0 = scope_pg::relation_base(period_rel)?;
    let p_ji = scope_pg::relation_shape(period_rel)?.2;
    let pid = p0.0 as u32;
    if p0.1 != 0
        || p0.3 != 0
        || p0.2 != 0
        || p_ji == 0
        || nodes::rel_has_placeholder(root, u64::from(pid))? != 0
        || !rel_sjs_isolated(pool, pid, sjs)
    {
        return Ok(false);
    }
    let two = bms_add(bms_singleton(pid as i32)? as usize as u64, fact_relid as i32)?;
    let ok = rel_joininfo_subset(root, period_rel, two)?;
    bms_free(two)?;
    Ok(ok)
}
#[derive(Debug)]
pub struct LookupSjCtx {
    pub pool: Vec<u32>,
    pub sjs: Vec<SpecialJoinDesc>,
}
pub fn lookup_setup<'p>(tc: &TryAuxCtx<'p>) -> Result<Option<(map_each::MappedRels<'p>, LookupSjCtx)>, SiftError> {
    let Some(found) = map_each::MappedRels::of(tc, true)?.filter(|found| found.others.len() >= 3) else {
        return Ok(None);
    };
    let (pool, sjs) = pack_special_joins(tc.query.root());
    Ok(Some((found, LookupSjCtx { pool, sjs })))
}
pub fn lookup_try_pair_rels(
    p: &mut ScopePlan<'_>,
    semi: *const CSiftScopeSemi,
    rtis: &[i32],
    sj: &LookupSjCtx,
) -> Result<bool, SiftError> {
    let pl = &mut *p;
    let (root, map_rel, period_rel) = (
        pl.root.as_ptr().cast::<sift_abi::HostPlannerInfo>(),
        raw::<_, PgNode>(pl.map_rel),
        raw::<_, PgNode>(pl.period_rel),
    );
    let f_id = scope_pg::relation_base(pl.fact.as_ptr().cast())?.0 as u32;
    let p_id = scope_pg::relation_base(raw(pl.pairs))?.0 as u32;
    let mut lookup_relids = 0u64;
    let mut ok = period_rel.is_null() || period_rel_ok_lookup(root.cast(), period_rel, f_id, &sj.pool, &sj.sjs)?;
    let mut unmatched = Vec::new();
    if ok {
        for &rti in rtis.iter().filter(|&&rti| rti as u32 != f_id && rti as u32 != p_id) {
            let lrel = rel_at(root.cast(), rti)?;
            if !unsafe {
                add_lookup_rel(
                    pl,
                    PgRef::from_raw(lrel),
                    PgRef::from_raw(map_rel),
                    &mut lookup_relids,
                    &sj.pool,
                    &sj.sjs,
                )
            }? {
                unmatched.push(lrel);
            }
        }
        ok = if unmatched.is_empty() {
            scope_pg::relation_shape(raw(pl.pairs))?.2 == 0
        } else {
            attach_member_2hop_jrel(pl, &unmatched, &sj.pool, &sj.sjs)?
        };
    }
    let mut allowed = bms_add(bms_add(bms_copy(lookup_relids)?, f_id as i32)?, p_id as i32)?;
    if !map_rel.is_null() {
        allowed = bms_add(allowed, scope_pg::relation_base(map_rel)?.0 as i32)?;
    }
    if !period_rel.is_null() {
        allowed = bms_add(allowed, scope_pg::relation_base(period_rel)?.0 as i32)?;
    }
    // SAFETY: both sets live until the end of this call.
    let (rels, lookups) =
        unsafe { (PgSet::from_raw((*semi).rels.cast()), PgSet::from_raw(u2p::<PgBitmapset>(lookup_relids).cast())) };
    let isolated = |members| lookup_map_isolated(pl.root, members, f_id, rels, lookups, sj);
    let res = ok
        && pl.nlookup_rels > 0
        && pl.map_rel.map_or(Ok(true), isolated)?
        && rel_joininfo_subset(root.cast(), pl.fact.as_ptr().cast(), allowed)?;
    bms_free(allowed)?;
    bms_free(lookup_relids)?;
    Ok(res)
}
fn replace_map_key<'a>(
    expr: PgRef<'a, sift_pg_sys::Node>,
    relation: u32,
    key: *mut PgNode,
) -> Result<PgRef<'a, sift_pg_sys::Node>, SiftError> {
    let value = unsafe { sift_pg_base::pg::planner::live(key)? };
    let rewrite = cat::Rewrite::Column { relation, attribute: 1, value };
    rewrite.apply(expr)
}
pub fn lookup_append_nulls(pl: &mut ScopePlan<'_>, k: i32, e: NodeOpt<'_>, has_map_key: bool) -> Result<(), SiftError> {
    let lrel = pl.lookup_rels()[k as usize].rel;
    let l_id = scope_pg::relation_base(lrel.cast())?.0 as u32;
    let ne = null_expr(l_id, e)?;
    if has_map_key {
        let ne = unsafe { sift_pg_base::pg::planner::live(crate::pg::node_ptr(ne))? };
        let m_id = scope_pg::relation_base(raw(pl.map_rel))?.0;
        for s in 0..pl.spec.nmap_active.max(0) as usize {
            let slot = pl.spec.map_slots[s] as usize;
            let kd = cat::tail::text_datum(pl.layout.meas_key[slot].as_ptr().cast())?;
            let kc = cat::make_const(u64::from(OID_TEXT), DEFAULT_COLLATION_OID, u64::MAX, kd, 0, u64::MAX)?;
            let sub = replace_map_key(ne, m_id as u32, kc)?;
            pl.lookup_null_exprs =
                crate::plan::host::pg::append(pl.lookup_null_exprs.cast(), sub.as_ptr().cast())?.cast();
        }
    } else {
        pl.lookup_null_exprs =
            crate::plan::host::pg::append(pl.lookup_null_exprs.cast(), crate::pg::node_ptr(ne))?.cast();
    }
    Ok(())
}
fn find_lookup_for_expr(p: &ScopePlan<'_>, n: u64) -> Result<(i32, bool), SiftError> {
    let t = tag(n)?;
    if p.nlookup_rels == 0 || n == 0 || t == 28 || t == 29 || t == 49 {
        return Ok((-1, false));
    }
    let mut vnos = nodes::base_expression_relids(p.root.as_ptr().cast(), n)?;
    let mut has_map = false;
    if p.map_rel.is_some() && p.spec.map_each {
        let m_id = scope_pg::relation_base(raw(p.map_rel))?.0 as u32;
        if bms_is_member(m_id as i32, vnos)? && bms_count(vnos)? == 2 {
            // SAFETY: the expression is a live part of the query.
            if reads_member_value(unsafe { PgRef::from_raw(u2p(n)) }, m_id)? {
                bms_free(vnos)?;
                return Ok((-1, false));
            }
            vnos = bms_del(vnos, m_id as i32)?;
            has_map = true;
        }
    }
    if bms_is_empty(vnos)? {
        bms_free(vnos)?;
        return Ok((-1, false));
    }
    for (k, lr) in p.lookup_rels().iter().enumerate() {
        let lr_relids = scope_pg::relation_shape(lr.rel.cast())?.1;
        if bms_is_subset(vnos, lr_relids)? {
            bms_free(vnos)?;
            if has_map && lookup_map_key_idx(lr) < 0 {
                return Ok((-1, false));
            }
            return Ok((k as i32, has_map));
        }
    }
    bms_free(vnos)?;
    Ok((-1, false))
}
pub fn lookup_find_and_reg_group(p: &mut ScopePlan<'_>, g: NodeOpt<'_>, slot_out: &mut i32) -> Result<bool, SiftError> {
    let (k, has_map_key) = find_lookup_for_expr(&*p, (g.as_ptr()) as usize as u64)?;
    if k < 0 || !expr_quiet_or_lookup_subplan(p.root.as_ptr().cast(), g.as_ptr())? || !expr_hashable_det(g.as_ptr())? {
        return Ok(false);
    }
    let slot = unsafe { sift_rs_scope_lookup_register_out(p, k, g, true, has_map_key) };
    if slot >= 0 {
        *slot_out = slot;
        return Ok(true);
    }
    Ok(false)
}
fn register_lookup_out(p: &mut ScopePlan<'_>, k: c_int, expr: u64, is_key: bool, has_map_key: bool) -> c_int {
    unsafe { sift_rs_scope_lookup_register_out(p, k, PgRef::from_raw(u2p(expr)), is_key, has_map_key) }
}
fn add_lookup_out_walk(pl: &mut ScopePlan<'_>, n: u64, ok: &mut bool) -> Result<(), SiftError> {
    if n == 0 || !*ok || tag(n)? == 21 {
        return Ok(());
    }
    let np = crate::pg::node_ptr(n);
    for lg in pl.spec.lookup_groups() {
        if expr_eq(lg.expr.cast(), np)? {
            return Ok(());
        }
    }
    let (k, has_map_key) = find_lookup_for_expr(pl, n)?;
    if k >= 0 {
        if !expr_quiet_or_lookup_subplan(pl.root.as_ptr().cast(), np)?
            || unsafe { sift_rs_scope_lookup_register_out(pl, k, PgRef::from_raw(np), false, has_map_key) } < 0
        {
            *ok = false;
        }
        return Ok(());
    }
    let kids = cat::walk_expr_children(n)?;
    for item in crate::plan::scope::pg_leaf::list_ptrs(kids) {
        add_lookup_out_walk(pl, item, ok)?;
    }
    Ok(())
}
pub(crate) fn walk_output_expressions(
    out: *mut PgNode,
    extra: *mut sift_abi::PgGroupPathExtra,
    mut walk: impl FnMut(u64) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    walk(nodes::pathtarget_exprs(scope_pg::relation_paths(out)?.0)?)?;
    if extra.is_null() {
        return Ok(());
    }
    match nodes::grouppathextradata_havingqual(extra.cast())? {
        0 => Ok(()),
        having => walk(having),
    }
}
fn add_post_oj_lookup_filters(pl: &mut ScopePlan<'_>) -> Result<bool, SiftError> {
    let root = pl.root.as_ptr().cast();
    let map_rel = if pl.spec.map_each { raw(pl.map_rel) } else { ptr::null_mut() };
    for k in 0..pl.nlookup_rels.max(0) as usize {
        let lr = pl.lookup_rels()[k];
        if !lr.left {
            continue;
        }
        let l3 = scope_pg::relation_shape(lr.rel.cast())?;
        for item in crate::plan::scope::pg_leaf::list_ptrs(l3.2) {
            let Some((cl, has_map_key)) =
                post_oj_lookup_filter_info(root, pl.fact.as_ptr().cast(), lr.rel.cast(), map_rel, 0, item)?
            else {
                continue;
            };
            if has_map_key && lookup_map_key_idx(&lr) < 0 {
                return Ok(false);
            }
            let slot = register_lookup_out(pl, k as c_int, cl, false, has_map_key);
            if slot < 0 {
                return Ok(false);
            }
            unsafe {
                let spec = &mut pl.spec;
                let lg =
                    &mut crate::guard::opt_slice_mut(spec.lookup_groups, spec.nlookup_groups as usize)[slot as usize];
                if lg.r#type != OID_BOOL {
                    return Ok(false);
                }
                lg.coll = LOOKUP_FILTER_COLL_TAG;
            }
        }
    }
    Ok(true)
}
pub fn lookup_walk_outs(
    p: &mut ScopePlan<'_>,
    out: *mut PgNode,
    extra: *mut sift_abi::PgGroupPathExtra,
) -> Result<bool, SiftError> {
    let mut ok = true;
    walk_output_expressions(out, extra, |expr| add_lookup_out_walk(p, expr, &mut ok))?;
    if !ok {
        return Ok(false);
    }
    add_post_oj_lookup_filters(p)
}
pub fn lookup_fk_col(p: &ScopePlan<'_>, fk_att: i16) -> Result<i32, SiftError> {
    let f_id = scope_pg::relation_base(p.fact.as_ptr().cast())?.0;
    index_col(p, cat::make_var(f_id, 0, 0, 0, fk_att as u64)?)
}
pub fn lookup_rel_cost_rows(pl: &ScopePlan<'_>, k: i32) -> Result<(f64, f64), SiftError> {
    let lrel = pl.lookup_rels()[k as usize].rel;
    let ch = crate::pg::node_ptr(scope_pg::relation_shape(lrel.cast())?.3);
    // SAFETY: the shape of the lookup names its live path.
    let path = unsafe { PgRef::from_raw(ch.cast()) };
    let dim_cost = crate::plan::pb::read_plan::enabled_dim_price(Some(pl.root), path, false, 0, Some(pl.fact))?;
    let rows = f64::from_bits(scope_pg::relation_size(lrel.cast())?[0]);
    Ok((dim_cost, rows))
}
pub fn lookup_est_groups(pl: &ScopePlan<'_>, k: i32, expr: NodeOpt<'_>) -> Result<f64, SiftError> {
    let lrel = pl.lookup_rels()[k as usize].rel;
    let rows = scope_pg::relation_size(lrel.cast())?[0];
    Ok(f64::from_bits(cat::tail::estimate_groups(
        pl.root.as_ptr().cast(),
        list_make1((expr.as_ptr()) as usize as u64)?,
        rows,
    )?))
}
pub fn lookup_build_path(pl: &ScopePlan<'_>, k: i32) -> Result<*mut PgNode, SiftError> {
    let lr = &pl.lookup_rels()[k as usize];
    let lrel = lr.rel;
    let l_id = scope_pg::relation_base(lrel.cast())?.0;
    let key_id = if l_id != 0 { l_id } else { scope_pg::relation_base(raw(pl.pairs))?.0 };
    let pt = cat::empty_target()?;
    for j in 0..lr.nkeys as usize {
        let v = make_lookup_key_var(key_id, &lr.keys[j])?;
        let _ = cat::add_column(pt, v)?;
    }
    let mk_idx = lookup_map_key_idx(lr);
    let out_exprs = unsafe { PgListRef::<Node>::from_raw(pl.spec.lookups()[k as usize].out_exprs.cast()) };
    let m_id = if pl.map_rel.is_some() { scope_pg::relation_base(raw(pl.map_rel))?.0 as u32 } else { 0 };
    for item in out_exprs.iter().flatten() {
        let mut pe =
            if l_id != 0 { cat::Rewrite::StripNullingRels.apply(item)? } else { sift_pg_base::pg::exprs::copy(item)? };
        if pl.map_rel.is_some() && mk_idx >= 0 && reads_rel(Some(pe), m_id)? {
            let mk = &lr.keys[mk_idx as usize];
            let dv = make_lookup_key_var(l_id, mk)?;
            let repl = if mk.r#type != OID_TEXT || mk.coll != DEFAULT_COLLATION_OID as u32 {
                cat::relabel(unsafe { PgRef::from_raw(dv) }, u64::MAX)?
            } else {
                dv
            };
            let value = unsafe { sift_pg_base::pg::planner::live(repl)? };
            pe = cat::Rewrite::Column { relation: m_id, attribute: 1, value }.apply(pe)?;
        }
        let col_expr = rewrite_lookup_subplans(pl.root, pe)?;
        cat::add_column(pt, col_expr.as_ptr().cast())?;
    }
    let _ = cat::cost_target(pl.root.as_ptr().cast(), pt)?;
    let ch = scope_pg::relation_shape(lrel.cast())?.3;
    Ok(cat::project_path(pl.root.as_ptr().cast(), lrel.cast(), ch, pt)?)
}
pub use crate::plan::scope::lookup_map::map_each::*;
