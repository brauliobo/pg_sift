//! Union semi-probe caches and C-ABI executor probe entrypoints
//! (`sift_agg_scope_union_probe_{open,close,has_via_key,has_member}`),
//! backed by `sift_scope_plan::union_probe_core` and `scope_union_rt`.

use core::cell::RefCell;
use core::ffi::c_void;
use core::ptr;

use sift_scope_plan::union_probe_core::{
    ScopeIndexOidCache, UnionProbeMemoCache, UnionProbeMemoEntry,
};

use crate::agg_plan_ffi::scope_abi::CSiftScopeUnionProbe;
use crate::agg_plan_ffi::scope_pg_leaf::{
    PG_LOCK_ACCESS_SHARE, cat, get_atttype, index_close, index_open, p2u, scope_pg_call,
    table_close, table_open,
};
use crate::agg_plan_ffi::scope_union_rt::{
    union_collect_scope_ix, union_find_rev_idx, union_init_qual, union_match_precheck,
    union_open_scope_ix, union_probe_pair, union_probe_twohop, union_try_match_ix,
};
use crate::agg_plan_ffi::write_opt;

thread_local! {
    static SCOPE_IX_CACHE_TLS: RefCell<ScopeIndexOidCache> = RefCell::new(ScopeIndexOidCache::new());
    static UNION_MEMO_TLS: RefCell<UnionProbeMemoCache> = RefCell::new(UnionProbeMemoCache::new());
}

/// Invalidates the per-backend cached `sift_scope` index OID list.
pub(crate) fn union_ix_cache_inval() {
    SCOPE_IX_CACHE_TLS.with(|c| c.borrow_mut().invalidate());
}

unsafe fn write_union_match_outs(
    e: &UnionProbeMemoEntry,
    scope_ix_out: *mut u32,
    scope_ord_out: *mut i32,
    key_out: *mut i64,
    key_type_out: *mut u32,
    via_rel_out: *mut u32,
) {
    // SAFETY: caller guarantees output pointers are null or valid writable.
    unsafe {
        write_opt(scope_ix_out, e.scope_ix);
        write_opt(scope_ord_out, e.scope_ord);
        write_opt(key_out, e.target_key);
        write_opt(key_type_out, e.key_type);
        write_opt(via_rel_out, e.via_rel);
    }
}

/// Rust-internal helper `sift_agg_scope_match_union_probe`.
///
/// # Safety
/// All non-null pointers must be valid PG planner/output pointers.
pub(crate) unsafe fn sift_agg_scope_match_union_probe(
    subq: *const c_void,
    scope_ix_out: *mut u32,
    scope_ord_out: *mut i32,
    key_out: *mut i64,
    key_type_out: *mut u32,
    via_rel_out: *mut u32,
) -> bool {
    // SAFETY: `scope_pg_call` propagates any PG error only after Rust locals drop.
    unsafe {
        scope_pg_call(false, || {
            let Some((scope_am, has_memo, plan, inval, cid)) = union_match_precheck(subq)? else {
                return Ok(false);
            };
            let subq_addr = subq as usize;
            if has_memo
                && let Some(e) =
                    UNION_MEMO_TLS.with(|c| c.borrow_mut().get(plan, subq_addr, inval, cid))
            {
                if e.matched {
                    write_union_match_outs(
                        &e,
                        scope_ix_out,
                        scope_ord_out,
                        key_out,
                        key_type_out,
                        via_rel_out,
                    );
                    return Ok(true);
                }
                return Ok(false);
            }
            let cached: Option<Vec<u32>> =
                SCOPE_IX_CACHE_TLS.with(|c| c.borrow().get(scope_am).map(|s| s.to_vec()));
            let oids = match cached {
                Some(v) => v,
                None => {
                    let v = union_collect_scope_ix(scope_am)?;
                    SCOPE_IX_CACHE_TLS.with(|c| c.borrow_mut().set(scope_am, &v));
                    v
                }
            };
            let mut entry = UnionProbeMemoEntry {
                inval,
                cid,
                matched: false,
                scope_ix: 0,
                scope_ord: 0,
                target_key: 0,
                key_type: 0,
                via_rel: 0,
            };
            for &ix_oid in &oids {
                if let Some((ord, key, kt, via_rel)) = union_try_match_ix(subq, scope_am, ix_oid)? {
                    entry.scope_ix = ix_oid;
                    entry.scope_ord = ord;
                    entry.target_key = key;
                    entry.key_type = kt;
                    entry.via_rel = via_rel;
                    entry.matched = true;
                    break;
                }
            }
            if has_memo {
                UNION_MEMO_TLS.with(|c| c.borrow_mut().put(plan, subq_addr, entry));
            }
            if entry.matched {
                write_union_match_outs(
                    &entry,
                    scope_ix_out,
                    scope_ord_out,
                    key_out,
                    key_type_out,
                    via_rel_out,
                );
                return Ok(true);
            }
            Ok(false)
        })
    }
}

fn close_probe_handles(p: &mut CSiftScopeUnionProbe) -> Result<(), sift_host::SiftError> {
    for idx in [p.via_idx, p.leg1_idx, p.leg0_idx] {
        index_close(idx, PG_LOCK_ACCESS_SHARE)?;
    }
    for rel in [p.via_rel, p.leg1_rel, p.leg0_rel] {
        table_close(rel, PG_LOCK_ACCESS_SHARE)?;
    }
    p.via_idx = ptr::null_mut();
    p.via_rel = ptr::null_mut();
    p.leg1_idx = ptr::null_mut();
    p.leg1_rel = ptr::null_mut();
    p.leg0_idx = ptr::null_mut();
    p.leg0_rel = ptr::null_mut();
    p.leg0_ok = false;
    p.leg1_ok = false;
    Ok(())
}

/// Direct C-ABI export of `sift_agg_scope_union_probe_close` (`src/agg/scope/scope.h`).
///
/// # Safety
/// `pr` must be a valid writable `SiftScopeUnionProbe`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_union_probe_close(pr: *mut CSiftScopeUnionProbe) {
    // SAFETY: `scope_pg_call` propagates any PG error only after Rust locals drop.
    unsafe {
        scope_pg_call((), || {
            let Some(p) = pr.as_mut() else {
                return Ok(());
            };
            close_probe_handles(p)
        });
    }
}

/// Direct C-ABI export of `sift_agg_scope_union_probe_open` (`src/agg/scope/scope.h`).
///
/// # Safety
/// `pr` must be a valid writable `SiftScopeUnionProbe`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_union_probe_open(
    pr: *mut CSiftScopeUnionProbe,
    scope_ix: u32,
    scope_ord: i32,
    target_key: i64,
) -> bool {
    // SAFETY: `scope_pg_call` propagates any PG error only after Rust locals drop.
    unsafe {
        scope_pg_call(false, || {
            if pr.is_null() {
                return Ok(false);
            }
            ptr::write_bytes(pr, 0, 1);
            let p = &mut *pr;
            p.scope_ix = scope_ix;
            p.scope_ord = scope_ord;
            p.target_key = target_key;
            let ix = union_open_scope_ix(scope_ix)?;
            if ix.is_null() {
                return Ok(false);
            }
            let nlegs = crate::flip6_planner::pb::core_bridge::scope_legs_rs(
                ix,
                scope_ord,
                p.legs.as_mut_ptr().cast(),
            )
            .unwrap_or(0);
            index_close(ix, PG_LOCK_ACCESS_SHARE)?;
            if nlegs != 2 || p.legs[0].btree == 0 || p.legs[1].btree == 0 || p.legs[1].via_rel == 0
            {
                return Ok(false);
            }
            p.leg0_rel = table_open(p.legs[0].rel, PG_LOCK_ACCESS_SHARE)?;
            p.leg0_idx = index_open(p.legs[0].btree, PG_LOCK_ACCESS_SHARE)?;
            p.leg1_rel = table_open(p.legs[1].rel, PG_LOCK_ACCESS_SHARE)?;
            p.leg1_idx = index_open(p.legs[1].btree, PG_LOCK_ACCESS_SHARE)?;
            p.via_rel = table_open(p.legs[1].via_rel, PG_LOCK_ACCESS_SHARE)?;
            let via_oid =
                union_find_rev_idx(p.legs[1].via_rel, p.legs[1].via_member, p.legs[1].via_pred)?;
            p.via_idx = if via_oid != 0 {
                index_open(via_oid, PG_LOCK_ACCESS_SHARE)?
            } else {
                ptr::null_mut()
            };
            p.via_pred_state = if !p.legs[1].via_pred.is_null() {
                union_init_qual(p.legs[1].via_pred)?
            } else {
                ptr::null_mut()
            };
            p.l0_mtype = get_atttype(p.legs[0].rel, p.legs[0].member)?;
            p.l0_ktype = get_atttype(p.legs[0].rel, p.legs[0].key)?;
            p.l1_vtype = get_atttype(p.legs[1].rel, p.legs[1].member)?;
            p.l1_ktype = get_atttype(p.legs[1].rel, p.legs[1].key)?;
            p.via_mtype = get_atttype(p.legs[1].via_rel, p.legs[1].via_member)?;
            p.via_vtype = get_atttype(p.legs[1].via_rel, p.legs[1].via_join)?;
            p.leg0_ok = !p.leg0_idx.is_null();
            p.leg1_ok = !p.leg1_idx.is_null() && !p.via_idx.is_null();
            if !p.leg0_ok || !p.leg1_ok {
                close_probe_handles(p)?;
                return Ok(false);
            }
            Ok(true)
        })
    }
}

/// Direct C-ABI export of `sift_agg_scope_union_probe_has_via_key` (`src/agg/scope/scope.h`).
///
/// # Safety
/// `pr` and `snap` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_union_probe_has_via_key(
    pr: *const CSiftScopeUnionProbe,
    via_key: i64,
    snap: *mut c_void,
) -> bool {
    // SAFETY: `scope_pg_call` propagates any PG error only after Rust locals drop.
    unsafe {
        scope_pg_call(false, || {
            let Some(p) = pr.as_ref() else {
                return Ok(false);
            };
            if p.leg1_ok {
                return union_probe_pair(
                    p.leg1_rel,
                    p.leg1_idx,
                    p.legs[1].member,
                    via_key,
                    p.l1_vtype,
                    p.legs[1].key,
                    p.target_key,
                    p.l1_ktype,
                    snap,
                );
            }
            Ok(false)
        })
    }
}

/// Direct C-ABI export of `sift_agg_scope_union_probe_has_member` (`src/agg/scope/scope.h`).
///
/// # Safety
/// `pr`, `econtext`, and `snap` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_union_probe_has_member(
    pr: *const CSiftScopeUnionProbe,
    member: i64,
    econtext: *mut c_void,
    snap: *mut c_void,
) -> bool {
    // SAFETY: `scope_pg_call` propagates any PG error only after Rust locals drop.
    unsafe {
        scope_pg_call(false, || {
            let Some(p) = pr.as_ref() else {
                return Ok(false);
            };
            if p.leg0_ok
                && union_probe_pair(
                    p.leg0_rel,
                    p.leg0_idx,
                    p.legs[0].member,
                    member,
                    p.l0_mtype,
                    p.legs[0].key,
                    p.target_key,
                    p.l0_ktype,
                    snap,
                )?
            {
                return Ok(true);
            }
            if p.leg1_ok {
                return union_probe_twohop(pr, member, econtext, snap);
            }
            Ok(false)
        })
    }
}
