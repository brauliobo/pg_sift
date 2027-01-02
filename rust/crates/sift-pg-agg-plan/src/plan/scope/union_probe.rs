use crate::plan::abi::scope::CSiftScopeUnionProbe;
use crate::plan::scope::pg_leaf::{PG_LOCK_ACCESS_SHARE, get_atttype};
use crate::plan::scope::union::members::KeyMembers;
use crate::plan::scope::union::node::sets_answer;
use crate::plan::scope::union::{union_find_rev_idx, union_open_scope_ix, union_probe_pair, union_probe_twohop};
use core::ptr;
use sift_abi::{HostMemCtx, HostSnap, PgExprContext};
use sift_host::SiftError;
use sift_pg_base::pg::{IndexRel, McxtOps, McxtRef, OpenRel};

/// The live members of a key from which reading the whole set of the other scope is worth it.
const SET_MIN_LIVE: usize = 32;

#[repr(transparent)]
#[derive(Debug)]
pub struct OpenProbe(pub(crate) CSiftScopeUnionProbe);

/// Opens the relations of a scope with two lists of members. `None` when it is not such a scope or has lost an index.
pub fn open_probe(scope_ix: u32, scope_ord: i32, target_key: i64) -> Result<Option<OpenProbe>, SiftError> {
    let Some(index) = union_open_scope_ix(scope_ix)? else {
        return Ok(None);
    };
    let mut p = CSiftScopeUnionProbe { scope_ix, scope_ord, target_key, ..Default::default() };
    let count = crate::plan::pb::core::scope_legs_rs(&index, scope_ord, &mut p.legs)?;
    drop(index);
    let [direct, via] = p.legs;
    if count != 2 || direct.btree == 0 || via.btree == 0 || via.via_rel == 0 {
        return Ok(None);
    }
    let via_index = union_find_rev_idx(via.via_rel, via.via_member, via.via_predicates())?;
    if via_index == 0 {
        return Ok(None);
    }
    let table = |oid| OpenRel::<sift_abi::HostRel>::open(oid, PG_LOCK_ACCESS_SHARE);
    let index = |oid| OpenRel::<IndexRel>::open(oid, PG_LOCK_ACCESS_SHARE);
    let direct_table = table(direct.rel)?;
    let direct_index = index(direct.btree)?;
    let via_table = table(via.rel)?;
    let via_key = index(via.btree)?;
    let member_table = table(via.via_rel)?;
    let member_index = index(via_index)?;
    if !via.via_predicates().is_empty() {
        p.via_pred_state = crate::plan::host::pg::init_qual(via.via_pred.cast(), ptr::null_mut())?.cast();
    }
    (p.l0_mtype, p.l0_ktype) = (get_atttype(direct.rel, direct.member)?, get_atttype(direct.rel, direct.key)?);
    (p.l1_vtype, p.l1_ktype) = (get_atttype(via.rel, via.member)?, get_atttype(via.rel, via.key)?);
    p.via_mtype = get_atttype(via.via_rel, via.via_member)?;
    p.via_vtype = get_atttype(via.via_rel, via.via_join)?;
    (p.leg0_rel, p.leg0_idx) = (direct_table.into_raw(), direct_index.into_raw());
    (p.leg1_rel, p.leg1_idx) = (via_table.into_raw(), via_key.into_raw());
    (p.via_rel, p.via_idx) = (member_table.into_raw(), member_index.into_raw());
    (p.leg0_ok, p.leg1_ok) = (true, true);
    Ok(Some(OpenProbe(p)))
}

pub fn sift_agg_scope_union_probe_close(probe: &mut OpenProbe) {
    let p = &mut probe.0;
    for rel in [&mut p.via_idx, &mut p.leg1_idx, &mut p.leg0_idx, &mut p.via_rel, &mut p.leg1_rel, &mut p.leg0_rel] {
        let raw = core::mem::replace(rel, ptr::null_mut());
        drop(unsafe { OpenRel::from_raw(raw, PG_LOCK_ACCESS_SHARE) });
    }
    (p.leg0_ok, p.leg1_ok) = (false, false);
}

fn probe_leg(
    p: &CSiftScopeUnionProbe,
    leg_idx: usize,
    val: i64,
    snapshot: Option<&HostSnap>,
) -> Result<bool, SiftError> {
    let (ok, rel, idx, mtype, ktype) = if leg_idx == 0 {
        (p.leg0_ok, p.leg0_rel, p.leg0_idx, p.l0_mtype, p.l0_ktype)
    } else {
        (p.leg1_ok, p.leg1_rel, p.leg1_idx, p.l1_vtype, p.l1_ktype)
    };
    if !ok {
        return Ok(false);
    }
    let leg = &p.legs[leg_idx];
    union_probe_pair(
        unsafe { &*rel },
        unsafe { idx.as_ref() },
        leg.member,
        val,
        mtype,
        leg.key,
        p.target_key,
        ktype,
        snapshot,
    )
}

/// Whether `via_key` of the second path belongs to the key of the scope.
pub fn has_via_key(probe: &OpenProbe, via_key: i64, snapshot: Option<&HostSnap>) -> Result<bool, SiftError> {
    probe_leg(&probe.0, 1, via_key, snapshot)
}

pub(crate) fn has_member(
    p: &CSiftScopeUnionProbe,
    member: i64,
    expressions: Option<&PgExprContext>,
    snapshot: Option<&HostSnap>,
) -> Result<bool, SiftError> {
    let direct = probe_leg(p, 0, member, snapshot)?;
    Ok(direct || (p.leg1_ok && union_probe_twohop(p, member, expressions, snapshot)?))
}

/// Whether every one of the sorted `live` is a member of the key.
pub fn covers_sorted(
    opened: &OpenProbe,
    live: &[i64],
    expressions: Option<&PgExprContext>,
    snapshot: Option<&HostSnap>,
) -> Result<bool, SiftError> {
    let p = &opened.0;
    let probe = |member| has_member(p, member, expressions, snapshot);
    if live.len() > SET_MIN_LIVE && p.leg0_ok && sets_answer(snapshot)? {
        if let Some(index) = union_open_scope_ix(p.scope_ix)? {
            let memory = unsafe { McxtRef::from_raw(ptr::null_mut::<HostMemCtx>()) };
            let members = match KeyMembers::recall(p, &index, snapshot, memory)? {
                Some(members) => members,
                None => KeyMembers::load(p, &index, snapshot, memory)?,
            };
            drop(index);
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
