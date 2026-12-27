//! Rust planner & executor replacing `src/host_pg/agg_plan_scope_union_semi_probe.c`.
//!
//! Owns `UnionSemiProbeRt` inside PG's `es_query_cxt` via `sift_rs_own`, ensuring
//! zero memory leaks even on query abort (`ereport(ERROR)`).
#![allow(dead_code)]

#[cfg(feature = "host-pg")]
pub mod exec;

use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_col_api::SIFT_SCOPE_JOURNALS;
use sift_host::SiftError;
use sift_scope_plan::union_probe::Membership;
use sift_scope_plan::union_probe::check_union_probe_cost;
use sift_scope_plan::union_probe::estimate_union_probe_rows;
use sift_scope_plan::union_probe::find_index_attno;
use sift_scope_plan::union_probe::i64_eq_func;
use sift_scope_plan::union_probe::i64_fits_type;
use sift_scope_plan::union_probe::member_lookup;
use sift_scope_plan::union_probe::orient_union_semi_join;
use sift_scope_plan::union_probe::plan_pair_probe;
use sift_scope_plan::union_probe::probes_before_load;

use crate::plan::abi::scope::{CSiftScopeLeg, CSiftScopeUnionProbe};
use crate::plan::join::lookup_found::CSiftConnKeys;
use crate::plan::scope::match_driver::sift_agg_scope_match_two_paths;
use crate::plan::scope::matching::{key_clause, scope_quals};
use crate::plan::scope::pg_leaf::{
    PG_LOCK_ACCESS_SHARE, bms_is_member, bms_is_subset, cat, copy_obj, cost_snapshot, exec,
    expr_eq, expr_type_mod_coll, guc_snapshot, lappend, list_free, list_len, list_make1, list_nth,
    list_nth_oid, p2u, pg, rte_fetch, scope_pg_call, sift_agg_scope_union_path_methods,
    sift_agg_scope_union_semi_probe_methods, tag, u2p,
};
use crate::plan::scope::union_probe::{
    sift_agg_scope_match_union_probe, sift_agg_scope_union_probe_close,
    sift_agg_scope_union_probe_has_member, sift_agg_scope_union_probe_open, union_ix_cache_inval,
};
use sift_abi::ffi::CSiftConnStamp;

use crate::plan::consts::OID_INT2;
use crate::plan::consts::OID_INT4;
use crate::plan::consts::OID_INT8;
const OID_OID: u32 = 26;
use crate::abi::consts::BTREE_AM_OID;
const ACCESS_METHOD_REL_ID: u64 = 2601;
const DEPEND_REL_ID: u64 = 2608;
const OPCLASS_REL_ID: u64 = 2616;
const OPFAMILY_REL_ID: u64 = 2753;
const RELATION_REL_ID: u64 = 1259;
const UNION_MEMO_N: usize = 8;

/// C-ABI mirror of `UnionMemberMemo` in `agg_plan_pg_scope.c`.
#[repr(C)]
#[derive(Debug)]
pub struct CUnionMemberMemo {
    cx: *mut c_void,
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
    outer_ps: u64,
    outer_expr_state: u64,
    probe: CSiftScopeUnionProbe,
    scope_ix: u64,
    outer_natts: usize,
    has_inner_col: bool,
    members: *mut i64,
    nmembers: u32,
    changed: CSiftConnKeys,
    load_after: u64,
    probed: u64,
    recalled: bool,
}

unsafe extern "C" fn drop_union_probe_rt(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: allocated by `Box::into_raw` in `union_begin`.
        drop(unsafe { Box::from_raw(ptr.cast::<UnionSemiProbeRt>()) });
    }
}

/// Callback invoked from `agg_plan_pg_scope.c::union_ix_inval_cb`.
#[unsafe(no_mangle)]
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

pub fn union_open_scope_ix(scope_ix: u32) -> Result<*mut c_void, SiftError> {
    let ix = cat(3, u64::from(scope_ix), 2, 0, &[PG_LOCK_ACCESS_SHARE])?[0];
    if ix == 0 {
        return Ok(ptr::null_mut());
    }
    let meta = cat(3, ix, 4, 2, &[])?;
    if (meta[2] & 1) == 0 {
        let _ = cat(3, ix, 7, 0, &[PG_LOCK_ACCESS_SHARE])?;
        return Ok(ptr::null_mut());
    }
    Ok(u2p(ix))
}

pub fn union_find_rev_idx(
    relid: u32,
    lead_attno: i16,
    via_pred: *mut c_void,
) -> Result<u32, SiftError> {
    let rel = cat(3, u64::from(relid), 3, 0, &[PG_LOCK_ACCESS_SHARE])?[0];
    let idxlist = cat(3, rel, 0, 2, &[])?[0];
    let mut best = 0u32;
    for i in 0..list_len(idxlist)? {
        let ixoid = list_nth_oid(idxlist, i)?;
        let ix = cat(3, u64::from(ixoid), 1, 0, &[PG_LOCK_ACCESS_SHARE])?[0];
        let meta = cat(3, ix, 4, 2, &[])?;
        let nkey = ((meta[2] >> 8) & 0xFFFF) as u16;
        let k0 = if nkey >= 1 && meta[3] != 0 {
            unsafe { *u2p::<i16>(meta[3]) }
        } else {
            0
        };
        if meta[0] as u32 == BTREE_AM_OID && (meta[2] & 3) == 3 && nkey >= 1 && k0 == lead_attno {
            let pred = cat(3, ix, 1, 2, &[])?[0];
            if pred != 0 && !via_pred.is_null() && expr_eq(pred, p2u(via_pred))? {
                best = ixoid;
                let _ = cat(3, ix, 7, 0, &[PG_LOCK_ACCESS_SHARE])?;
                break;
            }
            if pred == 0 && best == 0 {
                best = ixoid;
            }
        }
        let _ = cat(3, ix, 7, 0, &[PG_LOCK_ACCESS_SHARE])?;
    }
    list_free(idxlist)?;
    let _ = cat(3, rel, 8, 0, &[PG_LOCK_ACCESS_SHARE])?;
    Ok(best)
}

pub fn union_init_qual(pred: *mut c_void) -> Result<*mut c_void, SiftError> {
    Ok(u2p(exec(2, p2u(pred), 0, 0, &[0, 0, 0, 0, 0, 0, 0, 5])?[0]))
}

#[allow(clippy::too_many_arguments)]
pub fn union_probe_pair(
    heap: *mut HostRel,
    idx: *mut c_void,
    a1: i16,
    v1: i64,
    t1: u32,
    a2: i16,
    v2: i64,
    t2: u32,
    snap: *mut sift_abi::HostSnap,
) -> Result<bool, SiftError> {
    if idx.is_null() {
        return Ok(false);
    }
    let meta = cat(3, p2u(idx), 4, 2, &[])?;
    let nkey = ((meta[2] >> 8) & 0xFFFF) as usize;
    if meta[3] == 0 {
        return Ok(false);
    }
    let indkeys = unsafe { crate::guard::opt_slice(u2p::<i16>(meta[3]), nkey) };
    let plan = plan_pair_probe(indkeys, a1, v1, t1, a2, v2, t2);
    if !plan.ok {
        return Ok(false);
    }
    let found = exec(
        3,
        p2u(heap),
        p2u(idx),
        0,
        &[
            2,
            plan.att0 as u64,
            u64::from(plan.eq0),
            i64_to_datum(plan.val0, plan.typ0),
            plan.att1 as u64,
            u64::from(plan.eq1),
            i64_to_datum(plan.val1, plan.typ1),
            p2u(snap),
        ],
    )?[0];
    Ok(found != 0)
}

pub fn union_probe_twohop(
    pr: *const CSiftScopeUnionProbe,
    member: i64,
    econtext: *mut sift_abi::PgExprContext,
    snap: *mut sift_abi::HostSnap,
) -> Result<bool, SiftError> {
    // SAFETY: `pr` is valid readable `CSiftScopeUnionProbe`.
    let p = unsafe { &*pr };
    if p.via_idx.is_null() {
        return Ok(false);
    }
    let leg = &p.legs[1];
    let meta = cat(3, p2u(p.via_idx), 4, 2, &[])?;
    let nkey = ((meta[2] >> 8) & 0xFFFF) as usize;
    let imem = if meta[3] != 0 {
        let ik = unsafe { crate::guard::opt_slice(u2p::<i16>(meta[3]), nkey) };
        find_index_attno(ik, leg.via_member)
    } else {
        0
    };
    let eq_fn = i64_eq_func(p.via_mtype);
    if imem != 1 || eq_fn == 0 || !i64_fits_type(member, p.via_mtype) {
        return Ok(false);
    }
    let r = exec(
        3,
        p2u(p.via_rel),
        p2u(p.via_idx),
        0,
        &[
            1,
            imem as u64,
            u64::from(eq_fn),
            i64_to_datum(member, p.via_mtype),
            0,
            0,
            0,
            p2u(snap),
        ],
    )?;
    let (sc, slot) = (r[0], r[1]);
    let mut found = false;
    while exec(3, sc, slot, 0, &[0, 0, 0, 0, 0, 0, 0, 1])?[0] != 0 {
        if !p.via_pred_state.is_null() && !econtext.is_null() {
            let ok = exec(
                2,
                p2u(p.via_pred_state),
                p2u(econtext),
                0,
                &[slot, 0, 0, 0, 0, 0, 0, 7],
            )?[0];
            if ok == 0 {
                continue;
            }
        }
        let ga = exec(2, slot, 6, 2, &[leg.via_join as u64])?;
        if ga[1] != 0 {
            continue;
        }
        let Some(via_val) = datum_to_i64(ga[0], p.via_vtype) else {
            continue;
        };
        if union_probe_pair(
            p.leg1_rel.cast(),
            p.leg1_idx,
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
    let _ = exec(3, sc, slot, 0, &[0, 0, 0, 0, 0, 0, 0, 2])?;
    Ok(found)
}

pub fn union_match_precheck(
    subq: *const c_void,
) -> Result<Option<(u32, bool, u64, u64, u32)>, SiftError> {
    // Register syscache invalidation callbacks once and read catalog/inval state.
    let _ = cat(3, 0, 101, 4, &[])?;
    let ci = cat(3, 0, 100, 4, &[])?;
    let scope_am = ci[0] as u32;
    if subq.is_null() || scope_am == 0 {
        return Ok(None);
    }
    let q0 = pg(8, p2u(subq), 0, 0)?;
    let so = pg(8, p2u(subq), 0, 1)?[0];
    if so == 0 || tag(so)? != 48 || (pg(7, so, 0, 23)?[0] & 1) == 0 || list_len(q0[3])? != 1 {
        return Ok(None);
    }
    let memo = cat(5, 0, 3, 2, &[])?;
    Ok(Some((scope_am, memo[0] != 0, memo[1], ci[2], ci[3] as u32)))
}

fn depend_refs_step(
    drel: u64,
    ref_class: u64,
    in_list: u64,
    obj_class: u64,
) -> Result<u64, SiftError> {
    let mut out = 0u64;
    for i in 0..list_len(in_list)? {
        out = cat(
            3,
            drel,
            ref_class,
            4,
            &[u64::from(list_nth_oid(in_list, i)?), obj_class, out],
        )?[0];
    }
    Ok(out)
}

pub fn union_collect_scope_ix(scope_am: u32) -> Result<Vec<u32>, SiftError> {
    let drel = cat(3, DEPEND_REL_ID, 0, 0, &[PG_LOCK_ACCESS_SHARE])?[0];
    let opfams = cat(
        3,
        drel,
        ACCESS_METHOD_REL_ID,
        4,
        &[u64::from(scope_am), OPFAMILY_REL_ID, 0],
    )?[0];
    let opcls = depend_refs_step(drel, OPFAMILY_REL_ID, opfams, OPCLASS_REL_ID)?;
    let cands = depend_refs_step(drel, OPCLASS_REL_ID, opcls, RELATION_REL_ID)?;
    let _ = cat(3, drel, 6, 0, &[PG_LOCK_ACCESS_SHARE])?;
    let mut verified = Vec::new();
    for i in 0..list_len(cands)? {
        let oid = list_nth_oid(cands, i)?;
        if cat(3, u64::from(oid), 2, 3, &[])?[0] as u32 == scope_am {
            verified.push(oid);
        }
    }
    list_free(opfams)?;
    list_free(opcls)?;
    list_free(cands)?;
    Ok(verified)
}

fn extract_union_key_const(
    matched: u64,
    leg: &CSiftScopeLeg,
) -> Result<Option<(i64, u32)>, SiftError> {
    let jt = pg(8, matched, 0, 0)?[2];
    let quals = scope_quals(pg(7, jt, 0, 13)?[1])?;
    let mut kexpr = 0u64;
    let mut found = false;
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
    let kc = pg(5, kexpr, 0, 0)?;
    if kc[0] != 0 {
        return Ok(None);
    }
    let ty = kc[1] as u32;
    Ok(datum_to_i64(kc[2], ty).map(|v| (v, ty)))
}

pub fn union_try_match_ix(
    subq: *const c_void,
    scope_am: u32,
    ix_oid: u32,
) -> Result<Option<(i32, i64, u32, u32)>, SiftError> {
    let ix = cat(3, u64::from(ix_oid), 4, 0, &[PG_LOCK_ACCESS_SHARE])?[0];
    if ix == 0 {
        return Ok(None);
    }
    let meta = cat(3, ix, 4, 2, &[])?;
    let mut out = None;
    if (meta[1] as u8) == b'i' && meta[0] as u32 == scope_am && (meta[2] & 1) != 0 {
        let nspecs = cat(5, ix, 19, 4, &[])?[0] as i32;
        let mut legs: [CSiftScopeLeg; 2] = unsafe { MaybeUninit::zeroed().assume_init() };
        for ord in 0..nspecs {
            let nlegs = cat(5, ix, 17, 4, &[ord as u64, p2u(legs.as_mut_ptr())])?[0] as i32;
            if nlegs != 2 {
                continue;
            }
            let mut why = ptr::null();
            let matched =
                unsafe { sift_agg_scope_match_two_paths(subq, legs.as_ptr(), true, &mut why) };
            if matched.is_null() {
                continue;
            }
            let Some((kv, kty)) = extract_union_key_const(p2u(matched), &legs[0])? else {
                continue;
            };
            if legs[0].btree == 0
                || legs[1].btree == 0
                || legs[1].via_rel == 0
                || union_find_rev_idx(legs[1].via_rel, legs[1].via_member, legs[1].via_pred)? == 0
            {
                continue;
            }
            out = Some((ord, kv, kty, legs[1].via_rel));
            break;
        }
    }
    let _ = cat(3, ix, 8, 0, &[PG_LOCK_ACCESS_SHARE])?;
    Ok(out)
}
