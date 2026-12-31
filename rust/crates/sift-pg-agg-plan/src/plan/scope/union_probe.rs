use crate::guard::opt_slice;
use crate::plan::abi::scope::CSiftScopeUnionProbe;
use crate::plan::scope::pg_leaf::{
    PG_LOCK_ACCESS_SHARE, get_atttype, index_close, index_open, scope_pg_call, table_close, table_open,
};
use crate::plan::scope::union::members::KeyMembers;
use crate::plan::scope::union::node::sets_answer;
use crate::plan::scope::union::{union_find_rev_idx, union_open_scope_ix, union_probe_pair, union_probe_twohop};
use core::ptr;
use sift_abi::{HostMemCtx, HostSnap, PgExprContext};
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef};

/// The live members of a key from which reading the whole set of the other scope is worth it.
const SET_MIN_LIVE: usize = 32;

/// Opens the relations of a scope with two lists of members. `None` when it is not such a scope or has lost an index.
pub(crate) fn open_probe(
    scope_ix: u32,
    scope_ord: i32,
    target_key: i64,
) -> Result<Option<CSiftScopeUnionProbe>, SiftError> {
    let index = union_open_scope_ix(scope_ix)?;
    if index.is_null() {
        return Ok(None);
    }
    let mut p = CSiftScopeUnionProbe { scope_ix, scope_ord, target_key, ..Default::default() };
    let count = crate::plan::pb::core::scope_legs_rs(index.cast(), scope_ord, p.legs.as_mut_ptr().cast())?;
    index_close(index.cast(), PG_LOCK_ACCESS_SHARE)?;
    let [direct, via] = p.legs;
    if count != 2 || direct.btree == 0 || via.btree == 0 || via.via_rel == 0 {
        return Ok(None);
    }
    let via_index = union_find_rev_idx(via.via_rel, via.via_member, via.via_pred.cast())?;
    if via_index == 0 {
        return Ok(None);
    }
    p.leg0_rel = table_open(direct.rel, PG_LOCK_ACCESS_SHARE)?;
    p.leg0_idx = index_open(direct.btree, PG_LOCK_ACCESS_SHARE)?;
    p.leg1_rel = table_open(via.rel, PG_LOCK_ACCESS_SHARE)?;
    p.leg1_idx = index_open(via.btree, PG_LOCK_ACCESS_SHARE)?;
    p.via_rel = table_open(via.via_rel, PG_LOCK_ACCESS_SHARE)?;
    p.via_idx = index_open(via_index, PG_LOCK_ACCESS_SHARE)?;
    if !via.via_pred.is_null() {
        p.via_pred_state = crate::plan::scope::pg::exec::init_qual(via.via_pred.cast())?.cast();
    }
    (p.l0_mtype, p.l0_ktype) = (get_atttype(direct.rel, direct.member)?, get_atttype(direct.rel, direct.key)?);
    (p.l1_vtype, p.l1_ktype) = (get_atttype(via.rel, via.member)?, get_atttype(via.rel, via.key)?);
    p.via_mtype = get_atttype(via.via_rel, via.via_member)?;
    p.via_vtype = get_atttype(via.via_rel, via.via_join)?;
    (p.leg0_ok, p.leg1_ok) = (true, true);
    Ok(Some(p))
}

pub(crate) fn close_probe(p: &mut CSiftScopeUnionProbe) -> Result<(), SiftError> {
    for index in [&mut p.via_idx, &mut p.leg1_idx, &mut p.leg0_idx] {
        index_close(core::mem::replace(index, ptr::null_mut()), PG_LOCK_ACCESS_SHARE)?;
    }
    for table in [&mut p.via_rel, &mut p.leg1_rel, &mut p.leg0_rel] {
        table_close(core::mem::replace(table, ptr::null_mut()), PG_LOCK_ACCESS_SHARE)?;
    }
    (p.leg0_ok, p.leg1_ok) = (false, false);
    Ok(())
}

/// Whether `via_key` of the second path belongs to the key of the scope.
pub(crate) fn has_via_key(p: &CSiftScopeUnionProbe, via_key: i64, snapshot: *mut HostSnap) -> Result<bool, SiftError> {
    let (leg, key) = (&p.legs[1], p.target_key);
    Ok(p.leg1_ok
        && union_probe_pair(
            p.leg1_rel,
            p.leg1_idx.cast(),
            leg.member,
            via_key,
            p.l1_vtype,
            leg.key,
            key,
            p.l1_ktype,
            snapshot,
        )?)
}

pub(crate) fn has_member(
    p: &CSiftScopeUnionProbe,
    member: i64,
    expressions: *mut PgExprContext,
    snapshot: *mut HostSnap,
) -> Result<bool, SiftError> {
    let (leg, key) = (&p.legs[0], p.target_key);
    let direct = p.leg0_ok
        && union_probe_pair(
            p.leg0_rel,
            p.leg0_idx.cast(),
            leg.member,
            member,
            p.l0_mtype,
            leg.key,
            key,
            p.l0_ktype,
            snapshot,
        )?;
    Ok(direct || (p.leg1_ok && union_probe_twohop(p, member, expressions, snapshot)?))
}

/// Whether every one of the sorted `live` is a member of the key.
fn covers_sorted(
    p: &CSiftScopeUnionProbe,
    live: &[i64],
    expressions: *mut PgExprContext,
    snapshot: *mut HostSnap,
    memory: McxtRef<'_>,
) -> Result<bool, SiftError> {
    let probe = |member| has_member(p, member, expressions, snapshot);
    if live.len() > SET_MIN_LIVE && p.leg0_ok && sets_answer(snapshot)? {
        let index = union_open_scope_ix(p.scope_ix)?;
        if !index.is_null() {
            let members = match KeyMembers::recall(p, index, snapshot.cast(), memory)? {
                Some(members) => members,
                None => KeyMembers::load(p, index, snapshot.cast(), memory)?,
            };
            index_close(index.cast(), PG_LOCK_ACCESS_SHARE)?;
            return members.cover(live, probe);
        }
    }
    for &member in live {
        if !probe(member)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// # Safety
/// `pr` is null or a probe that `sift_agg_scope_union_probe_open` filled.
pub unsafe fn sift_agg_scope_union_probe_close(pr: *mut CSiftScopeUnionProbe) {
    // SAFETY: the caller upholds it.
    unsafe { scope_pg_call((), || pr.as_mut().map_or(Ok(()), close_probe)) }
}

/// # Safety
/// `pr` is null or writable.
pub unsafe fn sift_agg_scope_union_probe_open(
    pr: *mut CSiftScopeUnionProbe,
    scope_ix: u32,
    scope_ord: i32,
    target_key: i64,
) -> bool {
    // SAFETY: the caller upholds it.
    unsafe {
        scope_pg_call(false, || {
            let (Some(probe), Some(opened)) = (pr.as_mut(), open_probe(scope_ix, scope_ord, target_key)?) else {
                return Ok(false);
            };
            *probe = opened;
            Ok(true)
        })
    }
}

/// # Safety
/// As for `sift_agg_scope_union_probe_close`, with a live snapshot.
pub unsafe fn sift_agg_scope_union_probe_has_via_key(
    pr: *const CSiftScopeUnionProbe,
    via_key: i64,
    snap: *mut HostSnap,
) -> bool {
    // SAFETY: the caller upholds it.
    unsafe { scope_pg_call(false, || pr.as_ref().map_or(Ok(false), |probe| has_via_key(probe, via_key, snap))) }
}

/// # Safety
/// As for `sift_agg_scope_union_probe_has_via_key`, with a live expression context or null.
pub unsafe fn sift_agg_scope_union_probe_has_member(
    pr: *const CSiftScopeUnionProbe,
    member: i64,
    econtext: *mut PgExprContext,
    snap: *mut HostSnap,
) -> bool {
    // SAFETY: the caller upholds it.
    unsafe { scope_pg_call(false, || pr.as_ref().map_or(Ok(false), |probe| has_member(probe, member, econtext, snap))) }
}

/// # Safety
/// As for `sift_agg_scope_union_probe_has_member`; `live` has `nlive` sorted members.
pub unsafe fn sift_agg_scope_union_probe_covers_sorted(
    pr: *const CSiftScopeUnionProbe,
    live: *const i64,
    nlive: i32,
    econtext: *mut PgExprContext,
    snap: *mut HostSnap,
) -> bool {
    // SAFETY: the caller upholds it, and the current memory outlives the call.
    unsafe {
        scope_pg_call(false, || {
            let live = opt_slice(live, nlive.max(0) as usize);
            let memory = McxtRef::from_raw(ptr::null_mut::<HostMemCtx>());
            pr.as_ref().map_or(Ok(live.is_empty()), |probe| covers_sorted(probe, live, econtext, snap, memory))
        })
    }
}
