use crate::abi::consts::BTREE_AM_OID;
use crate::guard;
use crate::pg::NodeOpt;
use crate::plan::abi::scope::{CSiftScopeLeg, CSiftScopeUnionProbe};
use crate::plan::consts::{OID_INT2, OID_INT4, OID_INT8};
use crate::plan::host::scope::summary;
use crate::plan::scope::match_driver::match_two_paths;
use crate::plan::scope::matching::{Query, key_clause};
use sift_abi::{HostRel, PgNode};
use sift_pg_base::pg::borrow::PgRef;

use crate::plan::scope::pg::cat;
use crate::plan::scope::pg_leaf::{PG_LOCK_ACCESS_SHARE, expr_eq, list_free, u2p};
use core::cell::RefCell;
use core::ptr;
use sift_host::SiftError;
use sift_pg_sys::pg::{SetOperation, SetOperationStmt};
use sift_scope_plan::union_probe::{
    ScopeIndexOidCache, UnionProbeMemoCache, UnionProbeMemoEntry, find_index_attno, i64_eq_func, i64_fits_type,
    plan_pair_probe,
};
#[cfg(feature = "host-pg")]
pub(super) mod members;
#[cfg(feature = "host-pg")]
pub(super) mod node;
#[cfg(feature = "host-pg")]
pub mod paths;
const DEPEND_REL_ID: u64 = 2608;
const OPCLASS_REL_ID: u64 = 2616;
const OPFAMILY_REL_ID: u64 = 2753;
const RELATION_REL_ID: u64 = 1259;
sift_pg_base::pg_backend_local! {
    static SCOPE_INDEXES: RefCell<ScopeIndexOidCache> = RefCell::new(ScopeIndexOidCache::new());
    static MATCHES: RefCell<UnionProbeMemoCache> = RefCell::new(UnionProbeMemoCache::new());
}
pub extern "C" fn sift_rs_union_ix_cache_inval_cb() {
    SCOPE_INDEXES.with(|indexes| indexes.borrow_mut().invalidate());
}
/// The scope with two lists of members whose union `query` selects.
pub(crate) fn find_union_scope(query: Query<'_>) -> Result<Option<UnionProbeMemoEntry>, SiftError> {
    let Some((scope_am, has_memo, plan, inval, cid)) = union_match_precheck(query)? else {
        return Ok(None);
    };
    let address = query.as_ptr() as usize;
    if has_memo && let Some(known) = MATCHES.with(|memo| memo.borrow_mut().get(plan, address, inval, cid)) {
        return Ok(known.matched.then_some(known));
    }
    let cached = SCOPE_INDEXES.with(|indexes| indexes.borrow().get(scope_am).map(<[u32]>::to_vec));
    let indexes = match cached {
        Some(indexes) => indexes,
        None => {
            let indexes = union_collect_scope_ix(scope_am)?;
            SCOPE_INDEXES.with(|cache| cache.borrow_mut().set(scope_am, &indexes));
            indexes
        }
    };
    let mut found = UnionProbeMemoEntry {
        inval,
        cid,
        matched: false,
        scope_ix: 0,
        scope_ord: 0,
        target_key: 0,
        key_type: 0,
        via_rel: 0,
    };
    for scope_ix in indexes {
        if let Some((scope_ord, target_key, key_type, via_rel)) = union_try_match_ix(query, scope_am, scope_ix)? {
            found = UnionProbeMemoEntry { matched: true, scope_ix, scope_ord, target_key, key_type, via_rel, ..found };
            break;
        }
    }
    if has_memo {
        MATCHES.with(|memo| memo.borrow_mut().put(plan, address, found));
    }
    Ok(found.matched.then_some(found))
}
#[inline]
fn datum_to_i64(val: u64, typid: u32) -> Option<i64> {
    match typid {
        OID_INT2 => Some(i64::from(val as i16)),
        OID_INT4 => Some(i64::from(val as i32)),
        OID_INT8 => Some(val as i64),
        _ => None,
    }
}
#[inline]
fn i64_to_datum(v: i64, typid: u32) -> u64 {
    if matches!(typid, OID_INT2 | OID_INT4 | OID_INT8) { sift_abi::datum::from_int(typid, v) as u64 } else { 0 }
}
pub fn union_open_scope_ix(scope_ix: u32) -> Result<*mut PgNode, SiftError> {
    let ix = cat::rel_misc_try_index_open(u64::from(scope_ix))?;
    if ix.is_null() {
        return Ok(ptr::null_mut());
    }
    let meta = cat::tail::relation_shape(ix)?;
    if (meta.2 & 1) == 0 {
        let _ = cat::index_close(ix, PG_LOCK_ACCESS_SHARE)?;
        return Ok(ptr::null_mut());
    }
    Ok(ix)
}
pub fn union_find_rev_idx(relid: u32, lead_attno: i16, via_pred: *mut PgNode) -> Result<u32, SiftError> {
    let rel = cat::relation_open(u64::from(relid))?;
    let idxlist = cat::tail::relation_indexes(rel)? as usize as u64;
    let mut best = 0u32;
    for i_item in crate::plan::host::client::list_oids(crate::pg::u64_const(idxlist)) {
        let ixoid = i_item;
        let ix = cat::index_open(u64::from(ixoid))?;
        let meta = cat::tail::relation_shape(ix)?;
        let nkey = ((meta.2 >> 8) & 0xFFFF) as u16;
        let k0 = if nkey >= 1 && meta.3 != 0 { unsafe { *u2p::<i16>(meta.3) } } else { 0 };
        if meta.0 as u32 == BTREE_AM_OID && (meta.2 & 3) == 3 && nkey >= 1 && k0 == lead_attno {
            let pred = cat::tail::index_predicate(ix)?;
            if !pred.is_null() && !via_pred.is_null() && expr_eq(pred, via_pred)? {
                best = ixoid;
                let _ = cat::index_close(ix, PG_LOCK_ACCESS_SHARE)?;
                break;
            }
            if pred.is_null() && best == 0 {
                best = ixoid;
            }
        }
        let _ = cat::index_close(ix, PG_LOCK_ACCESS_SHARE)?;
    }
    list_free(idxlist)?;
    let _ = cat::relation_close(rel)?;
    Ok(best)
}
pub fn union_probe_pair(
    heap: &HostRel,
    idx: *mut PgNode,
    a1: i16,
    v1: i64,
    t1: u32,
    a2: i16,
    v2: i64,
    t2: u32,
    snap: Option<&sift_abi::HostSnap>,
) -> Result<bool, SiftError> {
    if idx.is_null() {
        return Ok(false);
    }
    let meta = cat::tail::relation_shape(idx)?;
    let nkey = ((meta.2 >> 8) & 0xFFFF) as usize;
    if meta.3 == 0 {
        return Ok(false);
    }
    let indkeys = unsafe { guard::opt_slice(u2p::<i16>(meta.3), nkey) };
    let plan = plan_pair_probe(indkeys, a1, v1, t1, a2, v2, t2);
    if !plan.ok {
        return Ok(false);
    }
    let found = crate::plan::scope::pg::exec::exec_ap_scope_exec_2_24(
        heap.as_ptr().cast(),
        idx,
        plan.att0 as u64,
        u64::from(plan.eq0),
        i64_to_datum(plan.val0, plan.typ0),
        plan.att1 as u64,
        u64::from(plan.eq1),
        i64_to_datum(plan.val1, plan.typ1),
        snap.map_or(ptr::null_mut(), sift_abi::HostSnap::as_ptr).cast(),
    )?;
    Ok(found != 0)
}
pub fn union_probe_twohop(
    p: &CSiftScopeUnionProbe,
    member: i64,
    econtext: Option<&sift_abi::PgExprContext>,
    snap: Option<&sift_abi::HostSnap>,
) -> Result<bool, SiftError> {
    unsafe {
        if p.via_idx.is_null() {
            return Ok(false);
        }
        let leg = &p.legs[1];
        let meta = cat::tail::relation_shape(p.via_idx.cast())?;
        let nkey = ((meta.2 >> 8) & 0xFFFF) as usize;
        let imem = if meta.3 != 0 {
            let ik = guard::opt_slice(u2p::<i16>(meta.3), nkey);
            find_index_attno(ik, leg.via_member)
        } else {
            0
        };
        let eq_fn = i64_eq_func(p.via_mtype);
        if imem != 1 || eq_fn == 0 || !i64_fits_type(member, p.via_mtype) {
            return Ok(false);
        }
        let r = crate::plan::scope::pg::exec::exec_ap_scope_exec_1_24(
            PgRef::from_raw(p.via_rel.cast()),
            PgRef::from_raw(p.via_idx.cast()),
            imem as u64,
            u64::from(eq_fn),
            i64_to_datum(member, p.via_mtype),
            PgRef::from_raw(snap.map_or(ptr::null_mut(), sift_abi::HostSnap::as_ptr).cast()),
        )?;
        let (sc, slot) = (r.0, r.1);
        let mut found = false;
        while crate::plan::scope::pg::exec::exec_ap_scope_exec_0_24(PgRef::from_raw(sc), PgRef::from_raw(slot), 1)? != 0
        {
            if !p.via_pred_state.is_null()
                && let Some(econtext) = econtext
            {
                let ok = crate::plan::scope::pg::exec::exec_qual(
                    PgRef::from_raw(p.via_pred_state.cast()),
                    PgRef::from_raw(econtext.as_ptr().cast()),
                    PgRef::from_raw(slot),
                )?;
                if ok == 0 {
                    continue;
                }
            }
            let ga = crate::plan::scope::pg::exec::slot_attr(PgRef::from_raw(slot), leg.via_join as u64)?;
            if ga.1 != 0 {
                continue;
            }
            let Some(via_val) = datum_to_i64(ga.0, p.via_vtype) else {
                continue;
            };
            if union_probe_pair(
                &*p.leg1_rel,
                p.leg1_idx.cast(),
                leg.member,
                via_val,
                p.l1_vtype,
                leg.key,
                p.target_key,
                p.l1_ktype,
                snap,
            )? {
                found = true;
                break;
            }
        }
        let _ = crate::plan::scope::pg::exec::exec_ap_scope_exec_0_24(PgRef::from_raw(sc), PgRef::from_raw(slot), 2)?;
        Ok(found)
    }
}
fn union_match_precheck(subq: Query<'_>) -> Result<Option<(u32, bool, u64, u64, u32)>, SiftError> {
    let _ = cat::tail::watched_snapshot()?;
    let ci = cat::tail::catalog_state()?;
    let scope_am = ci.0 as u32;
    if scope_am == 0
        || subq.target_list().len() != 1
        || !subq
            .set_operations()
            .and_then(|op| op.cast::<SetOperationStmt>())
            .is_some_and(|op| op.op() == SetOperation::SETOP_UNION)
    {
        return Ok(None);
    }
    let memo = cat::tail::plan_memo_state()?;
    Ok(Some((scope_am, memo.0 != 0, memo.1, ci.2, ci.3 as u32)))
}
fn depend_refs_step(drel: NodeOpt<'_>, ref_class: u64, in_list: u64, obj_class: u64) -> Result<u64, SiftError> {
    let mut out = 0u64;
    for i_item in crate::plan::host::client::list_oids(crate::pg::u64_const(in_list)) {
        out = cat::tail::dependent_objects(drel, ref_class, u64::from(i_item), obj_class, out)?;
    }
    Ok(out)
}
pub fn union_collect_scope_ix(scope_am: u32) -> Result<Vec<u32>, SiftError> {
    let drel = cat::table_open(DEPEND_REL_ID)?;
    let opfams = cat::tail::access_method_dependents(unsafe { PgRef::from_raw(drel) }, u64::from(scope_am))?;
    let opcls = depend_refs_step(unsafe { PgRef::from_raw(drel) }, OPFAMILY_REL_ID, opfams, OPCLASS_REL_ID)?;
    let cands = depend_refs_step(unsafe { PgRef::from_raw(drel) }, OPCLASS_REL_ID, opcls, RELATION_REL_ID)?;
    let _ = cat::table_close(drel, PG_LOCK_ACCESS_SHARE)?;
    let mut verified = Vec::new();
    for i_item in crate::plan::host::client::list_oids(crate::pg::u64_const(cands)) {
        let oid = i_item;
        if cat::tail::lookup_class(u64::from(oid))? as u32 == scope_am {
            verified.push(oid);
        }
    }
    list_free(opfams)?;
    list_free(opcls)?;
    list_free(cands)?;
    Ok(verified)
}
fn extract_union_key_const(matched: Query<'_>, leg: &CSiftScopeLeg) -> Result<Option<(i64, u32)>, SiftError> {
    let quals = matched.jointree().and_then(|jt| jt.quals());
    let mut key = None;
    for item in quals.into_iter().flat_map(sift_pg_base::pg::exprs::implicit_ands) {
        if let Some(value) = key_clause(item, 1, leg.key)?
            && key.replace(value).is_some()
        {
            return Ok(None);
        }
    }
    let Some(c) = key.and_then(|v| v.cast::<sift_pg_sys::pg::Const>()) else { return Ok(None) };
    let ty = c.consttype();
    Ok(c.value().and_then(|d| datum_to_i64(d as u64, ty)).map(|v| (v, ty)))
}
pub fn union_try_match_ix(
    subq: Query<'_>,
    scope_am: u32,
    ix_oid: u32,
) -> Result<Option<(i32, i64, u32, u32)>, SiftError> {
    let ix = cat::cat_ap_relation_open(u64::from(ix_oid))?;
    if ix.is_null() {
        return Ok(None);
    }
    let meta = cat::tail::relation_shape(ix)?;
    let mut out = None;
    if (meta.1 as u8) == b'i' && meta.0 as u32 == scope_am && (meta.2 & 1) != 0 {
        let nspecs = summary::spec_count(ix)? as i32;
        let mut legs: [CSiftScopeLeg; 2] = sift_pg_base::zero::FromZeros::new_zeroed();
        for ord in 0..nspecs {
            let nlegs = summary::scope_legs(ix, ord as u64, legs.as_mut_ptr().cast())? as i32;
            if nlegs != 2 {
                continue;
            }
            let Ok(matched) = match_two_paths(subq, &legs, true)? else {
                continue;
            };
            let Some((kv, kty)) = extract_union_key_const(matched, &legs[0])? else {
                continue;
            };
            if legs[0].btree == 0
                || legs[1].btree == 0
                || legs[1].via_rel == 0
                || union_find_rev_idx(legs[1].via_rel, legs[1].via_member, legs[1].via_pred.cast())? == 0
            {
                continue;
            }
            out = Some((ord, kv, kty, legs[1].via_rel));
            break;
        }
    }
    let _ = cat::relation_close(ix)?;
    Ok(out)
}
