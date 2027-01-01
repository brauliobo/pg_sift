use super::backend;
use super::backend::query;
use super::pg_pstrdup;
use crate::plan::consts::{RELKIND_FOREIGN_TABLE, RELKIND_VIEW};
use crate::plan::consts::{RELKIND_MATVIEW_WORD as RELKIND_MATVIEW, RELKIND_RELATION_WORD as RELKIND_RELATION};
use crate::plan::cte::decisions::sift_rs_f6_scope_shape_reason;
use crate::plan::host::pg;
use core::ffi::{CStr, c_char};
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgIntList, PgListRef, PgRef, PgSet};
use sift_pg_sys::pg as sys;

type NodeOpt<'a> = Option<PgRef<'a, PgNode>>;

pub fn scope_compile_member_rollup_rs(p: NodeOpt<'_>, tlist: PgListRef<'_, sys::Node>) -> Result<bool, SiftError> {
    let Some((root, member_col)) = backend::win_scope::simple_scope(p) else {
        return Ok(false);
    };
    let Some(parse) = root.parse() else {
        return Ok(false);
    };
    let gsets = parse.grouping_sets();
    if gsets.len() != 2 {
        return Ok(false);
    }
    let mut member_ref = 0u32;
    let mut period_refs = sift_host::StackVec::<i32, 32>::new();
    for sgc in root.processed_group_clause().of::<sys::SortGroupClause>() {
        let ge = pg::sort_expression(sgc.as_ptr().cast(), tlist.as_ptr().cast())?;
        // SAFETY: `ge` is null or a live grouping expression.
        let (is_var, col, period_col) =
            backend::win_scope::scope_summary::member_column(p, unsafe { PgRef::from_raw(ge) })?;
        if is_var && col == member_col {
            member_ref = sgc.tle_sort_group_ref();
        } else if period_col != 0 {
            let r = sgc.tle_sort_group_ref() as i32;
            if !period_refs.contains(&r) {
                period_refs.push(r);
            }
        } else {
            return Ok(false);
        }
    }
    if member_ref == 0 {
        return Ok(false);
    }
    period_refs.sort_unstable();
    let (mut has_member, mut has_total) = (false, false);
    let mut refs = sift_host::StackVec::<i32, 32>::new();
    for set in gsets.iter() {
        refs.clear();
        // SAFETY: each element of `groupingSets` in a planned query is an `IntList`.
        for r in unsafe { PgIntList::from_raw(set.map_or(ptr::null_mut(), |s| s.as_ptr().cast())) } {
            refs.push(r);
        }
        refs.sort_unstable();
        let mut ulen = 0usize;
        for k in 0..refs.len() {
            if ulen == 0 || refs[k] != refs[ulen - 1] {
                refs[ulen] = refs[k];
                ulen += 1;
            }
        }
        let uniq = &mut refs[..ulen];
        if uniq == period_refs.as_slice() {
            has_total = true;
        } else if let Some(pos) = uniq.iter().position(|&r| r == member_ref as i32) {
            uniq.copy_within(pos + 1..ulen, pos);
            if &uniq[..ulen - 1] == period_refs.as_slice() {
                has_member = true;
            }
        }
    }
    if !has_member || !has_total {
        return Ok(false);
    }
    backend::win_scope::scope_summary::member_rollup(p);
    Ok(true)
}
fn read_through_view(root: PgRef<'_, sys::PlannerInfo>, relid: u32) -> bool {
    let Some(parse) = root.parse() else {
        return false;
    };
    for rte in parse.rtable().of::<sys::RangeTblEntry>() {
        if rte.rtekind() == sys::RTEKind::RTE_SUBQUERY
            && rte.relkind() as u64 == RELKIND_VIEW
            && let Some(sub) = rte.subquery()
        {
            for irte in sub.rtable().of::<sys::RangeTblEntry>() {
                if irte.rtekind() == sys::RTEKind::RTE_RELATION && irte.relid() == relid {
                    return true;
                }
            }
        }
    }
    false
}
pub fn scope_shape_why_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rels: *mut sift_abi::PgBitmapset,
) -> Result<*const c_char, SiftError> {
    // SAFETY: `root` and `rels` are live planner objects passed by `plan/scope`.
    let (Some(root), rels) =
        (unsafe { PgRef::<sys::PlannerInfo>::from_raw(root.cast()) }, unsafe { PgSet::from_raw(rels.cast()) })
    else {
        return Ok(ptr::null());
    };
    let cat = query::catalog_oids();
    let (col_am, scope_am) = (cat.col_am as u32, cat.scope_am as u32);
    let mut legs: Vec<(u32, u32, i16)> = Vec::new();
    let mut facts: Vec<u32> = Vec::new();
    for r in rels.iter() {
        let Some(pr) = root.rel(r) else {
            continue;
        };
        for ix in pr.indexlist().of::<sys::IndexOptInfo>() {
            let relam = ix.relam();
            if relam != col_am && (relam != scope_am || !ix.pred_ok()) {
                continue;
            }
            let (valid, raw_legs) = backend::win_scope::scope_summary::index_legs(u64::from(ix.indexoid()))?;
            if valid && !facts.contains(&r) {
                facts.push(r);
            }
            for [lr, vr, key] in raw_legs {
                legs.push((lr as u32, vr as u32, key as i16));
            }
        }
    }
    let leg_of = |rt_idx: u32| -> Option<(u32, u32, i16)> {
        let rte = root.rte(rt_idx)?;
        if rte.rtekind() != sys::RTEKind::RTE_RELATION {
            return None;
        }
        let oid = rte.relid();
        legs.iter().copied().find(|&(lr, vr, _)| oid == lr || oid == vr)
    };
    let mut scoped: Vec<u32> = Vec::new();
    let mut all_rels: Vec<u32> = Vec::new();
    for r in rels.iter() {
        all_rels.push(r);
        if leg_of(r).is_some() {
            scoped.push(r);
        }
        if let Some(pr) = root.rel(r) {
            for ri in pr.baserestrictinfo().of::<sys::RestrictInfo>() {
                if let Some(cl) = ri.clause()
                    && pg::ast_volatile(cl.as_ptr().cast())? != 0
                {
                    return Ok(ptr::null());
                }
            }
        }
    }
    if scoped.is_empty() {
        return Ok(ptr::null());
    }
    let key_table_why = |leg: (u32, u32, i16), s: u32, k: u32| -> Result<*const c_char, SiftError> {
        let Some(rte) = root.rte(k) else {
            return Ok(sift_rs_f6_scope_shape_reason(1));
        };
        if rte.rtekind() != sys::RTEKind::RTE_RELATION {
            return Ok(sift_rs_f6_scope_shape_reason(1));
        }
        let relkind = rte.relkind() as u64;
        if relkind == RELKIND_MATVIEW || relkind == RELKIND_FOREIGN_TABLE {
            return Ok(sift_rs_f6_scope_shape_reason(2));
        }
        if rte.tablesample().is_some()
            || (rte.inh()
                && relkind == RELKIND_RELATION
                && backend::win_scope::scope_summary::has_subclass(u64::from(rte.relid()))?)
        {
            return Ok(sift_rs_f6_scope_shape_reason(3));
        }
        if read_through_view(root, rte.relid()) {
            return Ok(sift_rs_f6_scope_shape_reason(4));
        }
        if let Some(pr) = root.rel(k) {
            for ri in pr.baserestrictinfo().of::<sys::RestrictInfo>() {
                if let Some(cl) = ri.clause() {
                    if pg::ast_subplans(cl.as_ptr().cast())? != 0 {
                        return Ok(sift_rs_f6_scope_shape_reason(5));
                    }
                    if crate::ile::safety::node_may_raise_impl(cl.as_ptr().cast())? {
                        return Ok(sift_rs_f6_scope_shape_reason(5));
                    }
                }
            }
        }
        if let Some(expr) =
            backend::win_scope::scope_summary::join_equivalence(root, leg.2 as i64, i64::from(s), i64::from(k))?
        {
            return Ok(pg_pstrdup(&format!(
                "a condition reads the scope relation and another table (not the equality of its key to the key column of a table): {expr}"
            ))?);
        }
        Ok(ptr::null())
    };
    let keys_why = |leg: (u32, u32, i16), s: u32, others: &[u32], semi: bool| -> Result<*const c_char, SiftError> {
        if others.len() > 1 {
            return Ok(sift_rs_f6_scope_shape_reason(if semi { 1 } else { 6 }));
        }
        if others.len() == 1 {
            return key_table_why(leg, s, others[0]);
        }
        Ok(ptr::null())
    };
    let (jlist, all_base) = backend::win_scope::scope_summary::join_list(root);
    for sj in jlist.of::<sys::SpecialJoinInfo>() {
        let (sji_rel, sji_kind) = backend::win_scope::scope_summary::join_kind(sj);
        if sji_kind != sys::JoinType::JOIN_SEMI {
            continue;
        }
        let rhs: Vec<u32> = sji_rel.iter().filter(|&b| all_base.contains(b)).collect();
        if rhs.len() < 2 || !rhs.iter().any(|x| scoped.contains(x)) {
            continue;
        }
        if rhs.iter().all(|x| scoped.contains(x)) {
            return Ok(sift_rs_f6_scope_shape_reason(0));
        }
        let rhs_scoped: Vec<u32> = rhs.iter().copied().filter(|x| scoped.contains(x)).collect();
        let rhs_other: Vec<u32> = rhs.iter().copied().filter(|x| !scoped.contains(x)).collect();
        if rhs_scoped.len() == 1
            && let Some(leg) = leg_of(rhs_scoped[0])
        {
            let w = keys_why(leg, rhs_scoped[0], &rhs_other, true)?;
            if !w.is_null() {
                return Ok(w);
            }
        }
        return Ok(sift_rs_f6_scope_shape_reason(7));
    }
    if scoped.len() > 1 {
        return Ok(sift_rs_f6_scope_shape_reason(8));
    }
    let s = scoped[0];
    let Some(leg) = leg_of(s) else {
        return Ok(ptr::null());
    };
    let others: Vec<u32> = all_rels.into_iter().filter(|x| *x != s && !facts.contains(x)).collect();
    let w = keys_why(leg, s, &others, false)?;
    if !w.is_null() {
        return Ok(w);
    }
    if let Some(rte) = root.rte(s)
        && rte.relid() == leg.0
        && backend::win_scope::scope_summary::join_keys(root, leg.2 as i64, i64::from(s))
    {
        return Ok(sift_rs_f6_scope_shape_reason(9));
    }
    Ok(ptr::null())
}
pub fn marker_take_rs(p: NodeOpt<'_>, ri: Option<PgRef<'_, sys::RestrictInfo>>) -> Result<bool, SiftError> {
    let cl = ri.and_then(|ri| ri.clause()).and_then(|c| unsafe { PgRef::from_raw(c.as_ptr().cast()) });
    let (has_marker, is_top) = backend::win_scope::scope_summary::marker_flags(cl)?;
    if !has_marker {
        return Ok(false);
    }
    let gf = query::guc_flags();
    let scope_en = (gf.flags & (1 << 3)) != 0;
    let why: &'static CStr = if !scope_en {
        c"disabled"
    } else {
        match backend::win_scope::scope_summary::marker_keys(p, cl, is_top)? {
            backend::win_scope::scope_summary::MarkerKeysResult::Taken => return Ok(true),
            backend::win_scope::scope_summary::MarkerKeysResult::Skip => return Ok(false),
            backend::win_scope::scope_summary::MarkerKeysResult::Reason(w) => w,
        }
    };
    backend::win_scope::scope_summary::marker_note(p, Some(why))?;
    Ok(false)
}
pub fn marker_pack_rs<'a>(m: NodeOpt<'a>) -> Result<NodeOpt<'a>, SiftError> {
    if m.is_none() {
        return Ok(None);
    }
    backend::win_scope::scope_summary::marker_order(m)
}
pub fn marker_unpack_rs<'a>(l: PgListRef<'a, sys::Node>) -> Result<NodeOpt<'a>, SiftError> {
    if l.is_empty() {
        return Ok(None);
    }
    backend::win_scope::scope_summary::new_marker(l)
}
