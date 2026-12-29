#[cfg(feature = "host-pg")]
pub mod exec;
use crate::guard;
use crate::plan::abi::scope::{CSiftScopeLeg, CSiftScopeUnionProbe};
use crate::plan::consts::{OID_INT2, OID_INT4, OID_INT8};
use crate::plan::host::scope::summary;
use crate::plan::join::lookup_found::CSiftConnKeys;
use crate::plan::scope::match_driver::sift_agg_scope_match_two_paths;
use crate::plan::scope::matching::{key_clause, scope_quals};
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::cat;
use crate::plan::scope::pg::nodes;
use crate::plan::scope::pg_leaf::{
    PG_LOCK_ACCESS_SHARE, bms_is_member, bms_is_subset, copy_obj, cost_snapshot, expr_eq,
    expr_type_mod_coll, guc_snapshot, lappend, list_free, list_len, list_make1, list_nth,
    list_nth_oid, rte_fetch, scope_pg_call, sift_agg_scope_union_path_methods,
    sift_agg_scope_union_semi_probe_methods, tag, u2p,
};
use crate::plan::scope::union_probe::{
    sift_agg_scope_match_union_probe, sift_agg_scope_union_probe_close,
    sift_agg_scope_union_probe_has_member, sift_agg_scope_union_probe_open, union_ix_cache_inval,
};
use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::ffi::CSiftConnStamp;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_col_api::SIFT_SCOPE_JOURNALS;
use sift_host::SiftError;
use sift_scope_plan::union_probe::{
    Membership, check_union_probe_cost, estimate_union_probe_rows, find_index_attno, i64_eq_func,
    i64_fits_type, member_lookup, orient_union_semi_join, plan_pair_probe, probes_before_load,
};
const OID_OID: u32 = 26;
use crate::abi::consts::BTREE_AM_OID;
const DEPEND_REL_ID: u64 = 2608;
const OPCLASS_REL_ID: u64 = 2616;
const OPFAMILY_REL_ID: u64 = 2753;
const RELATION_REL_ID: u64 = 1259;
const UNION_MEMO_N: usize = 8;
/// C-ABI mirror of `UnionMemberMemo` in `agg_plan_pg_scope.c`.
#[repr(C)]
#[derive(Debug)]
pub struct CUnionMemberMemo {
    cx: *mut sift_abi::HostMemCtx,
    used: u64,
    index: u32,
    ord: i32,
    key: i64,
    legs: [CSiftScopeLeg; 2],
    stamp: [CSiftConnStamp; SIFT_SCOPE_JOURNALS],
    n: u32,
    members: *mut i64,
}
#[derive(Debug)]
pub struct UnionSemiProbeRt {
    outer_ps: *mut sift_abi::PgNode,
    outer_expr_state: u64,
    probe: CSiftScopeUnionProbe,
    scope_ix: *mut sift_abi::PgNode,
    outer_natts: usize,
    has_inner_col: bool,
    members: *mut i64,
    nmembers: u32,
    changed: CSiftConnKeys,
    load_after: u64,
    probed: u64,
    recalled: bool,
    last_valid: bool,
    last_member: i64,
    last_hit: bool,
}
unsafe extern "C" fn drop_union_probe_rt(ptr: *mut c_void) {
    if !ptr.is_null() {
        drop(unsafe { Box::from_raw(ptr.cast::<UnionSemiProbeRt>()) });
    }
}
pub extern "C" fn sift_rs_union_ix_cache_inval_cb() {
    union_ix_cache_inval();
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
    match typid {
        OID_INT2 => (v as i16) as u16 as u64,
        OID_INT4 => (v as i32) as u32 as u64,
        OID_INT8 => v as u64,
        _ => 0,
    }
}
/* ---- Direct helpers called by `scope_union_probe.rs` ---- */
pub fn union_open_scope_ix(scope_ix: u32) -> Result<*mut sift_abi::PgNode, SiftError> {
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
pub fn union_find_rev_idx(
    relid: u32,
    lead_attno: i16,
    via_pred: *mut sift_abi::PgNode,
) -> Result<u32, SiftError> {
    let rel = cat::relation_open(u64::from(relid))?;
    let idxlist = cat::tail::relation_indexes(rel)? as usize as u64;
    let mut best = 0u32;
    for i in 0..list_len(idxlist)? {
        let ixoid = list_nth_oid(idxlist, i)?;
        let ix = cat::index_open(u64::from(ixoid))?;
        let meta = cat::tail::relation_shape(ix)?;
        let nkey = ((meta.2 >> 8) & 0xFFFF) as u16;
        let k0 = if nkey >= 1 && meta.3 != 0 {
            unsafe { *u2p::<i16>(meta.3) }
        } else {
            0
        };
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
pub fn union_init_qual(pred: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(crate::plan::scope::pg::exec::init_qual(pred)?)
}
#[derive(Debug)]
pub struct UnionProbePairArgs {
    pub heap: *mut HostRel,
    pub idx: *mut sift_abi::PgNode,
    pub a1: i16,
    pub v1: i64,
    pub t1: u32,
    pub a2: i16,
    pub v2: i64,
    pub t2: u32,
    pub snap: *mut sift_abi::HostSnap,
}
pub fn union_probe_pair(
    UnionProbePairArgs {
        heap,
        idx,
        a1,
        v1,
        t1,
        a2,
        v2,
        t2,
        snap,
    }: UnionProbePairArgs,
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
        heap.cast(),
        idx,
        plan.att0 as u64,
        u64::from(plan.eq0),
        i64_to_datum(plan.val0, plan.typ0),
        plan.att1 as u64,
        u64::from(plan.eq1),
        i64_to_datum(plan.val1, plan.typ1),
        snap.cast(),
    )?;
    Ok(found != 0)
}
pub fn union_probe_twohop(
    pr: *const CSiftScopeUnionProbe,
    member: i64,
    econtext: *mut sift_abi::PgExprContext,
    snap: *mut sift_abi::HostSnap,
) -> Result<bool, SiftError> {
    unsafe {
        let p = &*pr;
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
            p.via_rel.cast(),
            p.via_idx.cast(),
            imem as u64,
            u64::from(eq_fn),
            i64_to_datum(member, p.via_mtype),
            snap.cast(),
        )?;
        let (sc, slot) = (r.0, r.1);
        let mut found = false;
        while crate::plan::scope::pg::exec::exec_ap_scope_exec_0_24(sc, slot, 1)? != 0 {
            if !p.via_pred_state.is_null() && !econtext.is_null() {
                let ok = crate::plan::scope::pg::exec::exec_qual(
                    p.via_pred_state.cast(),
                    econtext.cast(),
                    slot,
                )?;
                if ok == 0 {
                    continue;
                }
            }
            let ga = crate::plan::scope::pg::exec::slot_attr(slot, leg.via_join as u64)?;
            if ga.1 != 0 {
                continue;
            }
            let Some(via_val) = datum_to_i64(ga.0, p.via_vtype) else {
                continue;
            };
            if union_probe_pair(UnionProbePairArgs {
                heap: p.leg1_rel.cast(),
                idx: p.leg1_idx.cast(),
                a1: leg.member,
                v1: via_val,
                t1: p.l1_vtype,
                a2: leg.key,
                v2: p.target_key,
                t2: p.l1_ktype,
                snap,
            })? {
                found = true;
                break;
            }
        }
        let _ = crate::plan::scope::pg::exec::exec_ap_scope_exec_0_24(sc, slot, 2)?;
        Ok(found)
    }
}
pub fn union_match_precheck(
    subq: *const sift_abi::PgNode,
) -> Result<Option<(u32, bool, u64, u64, u32)>, SiftError> {
    let _ = cat::tail::watched_snapshot()?;
    let ci = cat::tail::catalog_state()?;
    let scope_am = ci.0 as u32;
    if subq.is_null() || scope_am == 0 {
        return Ok(None);
    }
    let q0 = scope_pg::query_shape(subq.cast_mut())?;
    let so = scope_pg::query_clauses(subq.cast_mut())?.0;
    if so.is_null()
        || tag(so as usize as u64)? != 48
        || (nodes::setoperationstmt_op_fields(so)?[0] & 1) == 0
        || list_len(q0[3])? != 1
    {
        return Ok(None);
    }
    let memo = cat::tail::plan_memo_state()?;
    Ok(Some((scope_am, memo.0 != 0, memo.1, ci.2, ci.3 as u32)))
}
fn depend_refs_step(
    drel: *mut sift_abi::PgNode,
    ref_class: u64,
    in_list: u64,
    obj_class: u64,
) -> Result<u64, SiftError> {
    let mut out = 0u64;
    for i in 0..list_len(in_list)? {
        out = cat::tail::dependent_objects(
            drel,
            ref_class,
            u64::from(list_nth_oid(in_list, i)?),
            obj_class,
            out,
        )?;
    }
    Ok(out)
}
pub fn union_collect_scope_ix(scope_am: u32) -> Result<Vec<u32>, SiftError> {
    let drel = cat::table_open(DEPEND_REL_ID)?;
    let opfams = cat::tail::access_method_dependents(drel, u64::from(scope_am))?;
    let opcls = depend_refs_step(drel, OPFAMILY_REL_ID, opfams, OPCLASS_REL_ID)?;
    let cands = depend_refs_step(drel, OPCLASS_REL_ID, opcls, RELATION_REL_ID)?;
    let _ = cat::table_close(drel, PG_LOCK_ACCESS_SHARE)?;
    let mut verified = Vec::new();
    for i in 0..list_len(cands)? {
        let oid = list_nth_oid(cands, i)?;
        if cat::tail::lookup_class(u64::from(oid))? as u32 == scope_am {
            verified.push(oid);
        }
    }
    list_free(opfams)?;
    list_free(opcls)?;
    list_free(cands)?;
    Ok(verified)
}
fn extract_union_key_const(
    matched: *mut sift_abi::PgNode,
    leg: &CSiftScopeLeg,
) -> Result<Option<(i64, u32)>, SiftError> {
    let jt = scope_pg::query_shape(matched)?[2];
    let quals = scope_quals(nodes::fromexpr_fromlist_fields(jt)?.1)?;
    let (mut kexpr, mut found) = (0u64, false);
    for i in 0..list_len(quals)? {
        let mut k = 0u64;
        if !key_clause(list_nth(quals, i)?, 1, leg.key, &mut k)? {
            continue;
        }
        if found {
            return Ok(None);
        }
        kexpr = k;
        found = true;
    }
    if !found || kexpr == 0 || tag(kexpr)? != 2 {
        return Ok(None);
    }
    let kc = scope_pg::constant(kexpr, 0)?;
    if kc[0] != 0 {
        return Ok(None);
    }
    let ty = kc[1] as u32;
    Ok(datum_to_i64(kc[2], ty).map(|v| (v, ty)))
}
pub fn union_try_match_ix(
    subq: *const sift_abi::PgNode,
    scope_am: u32,
    ix_oid: u32,
) -> Result<Option<(i32, i64, u32, u32)>, SiftError> {
    unsafe {
        let ix = cat::cat_ap_relation_open(u64::from(ix_oid))?;
        if ix.is_null() {
            return Ok(None);
        }
        let meta = cat::tail::relation_shape(ix)?;
        let mut out = None;
        if (meta.1 as u8) == b'i' && meta.0 as u32 == scope_am && (meta.2 & 1) != 0 {
            let nspecs = summary::spec_count(ix)? as i32;
            let mut legs: [CSiftScopeLeg; 2] = MaybeUninit::zeroed().assume_init();
            for ord in 0..nspecs {
                let nlegs = summary::scope_legs(ix, ord as u64, legs.as_mut_ptr().cast())? as i32;
                if nlegs != 2 {
                    continue;
                }
                let mut why = ptr::null();
                let matched =
                    sift_agg_scope_match_two_paths(subq.cast(), legs.as_ptr(), true, &mut why);
                if matched.is_null() {
                    continue;
                }
                let Some((kv, kty)) = extract_union_key_const(matched.cast(), &legs[0])? else {
                    continue;
                };
                if legs[0].btree == 0
                    || legs[1].btree == 0
                    || legs[1].via_rel == 0
                    || union_find_rev_idx(
                        legs[1].via_rel,
                        legs[1].via_member,
                        legs[1].via_pred.cast(),
                    )? == 0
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
}
