use super::store_open_impl;
use super::types::{
    CScopeMemberArrays, CSiftScopePlanSynopsis, CSiftScopeRouter, CSiftScopeSpan, PG_USECS_PER_DAY, SIFT_COLT_DATE,
    SIFT_DERIVED_READY, SIFT_SSYN_CLUSTERED, SIFT_SSYN_HAS_SUMMARY, run_store,
};
use crate::host::{SiftScopeMetaC, sift_keymap_same_kind, sift_scope_word_type};
use crate::storage::store::pg::{
    pg_errctx_pop, pg_errctx_push, pg_fresh_snap, pg_scope_l2_find, pg_synopsis_find_key, pg_synopsis_may_have_key,
    pg_unreg_snap,
};
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::handles::{SiftScopeLayout, SiftScopeOps};
use sift_f2_part::store::ops::{ScopeMemoKey, ScopePlanMemo, merge_scope_time_windows, twohop_dirty_lookup_pages_cost};
use sift_f2_wire::store_abi_types::ScopeKeyStats;
use sift_host::SiftError;
use sift_pg_base::pg::{LockMode, OpenRel, xact};
use sift_pg_base::zero::FromZeros;
sift_pg_base::pg_backend_local! {
    static SCOPE_MEMO: RefCell<ScopePlanMemo> = RefCell::new(ScopePlanMemo::new());
}
unsafe fn scope_time_span(
    rel: &sift_abi::HostRel,
    quals: *const sift_pg_sys::pg::ScanKeyData,
    nquals: c_int,
) -> Result<CSiftScopeSpan, SiftError> {
    unsafe {
        let s = store_open_impl(rel.as_ptr())?;
        let leaf = c_int::from((*s).spec.time_cols[0]) - 1;
        if leaf < 0 {
            return Ok(CSiftScopeSpan { all: true, ..Default::default() });
        }
        let Some(d) = crate::f2::storage::abi::ColSchemaRef::from_ptr((*s).schema).and_then(|sv| sv.col(leaf as usize))
        else {
            return Ok(CSiftScopeSpan { all: true, ..Default::default() });
        };
        let (attno, col_type) = (c_int::from(d.attno), c_int::from(d.r#type));
        let unit = if col_type == c_int::from(SIFT_COLT_DATE) { PG_USECS_PER_DAY } else { 1 };
        let cap = nquals.max(1) as usize;
        let mut los = vec![0i64; cap];
        let mut his = vec![0i64; cap];
        let (op_valid, op_windows) = super::op_dispatch_meta::windows(
            rel.as_ptr(),
            s,
            quals.cast_mut(),
            attno,
            nquals,
            leaf as u64,
            los.as_mut_ptr().cast(),
            his.as_mut_ptr().cast(),
        )?;
        if !op_valid {
            return Ok(CSiftScopeSpan::default());
        }
        let nw = op_windows as usize;
        let wins: Vec<(i64, i64)> = los[..nw].iter().copied().zip(his[..nw].iter().copied()).collect();
        let (lo, hi, hi_open, all) = merge_scope_time_windows(&wins, unit);
        Ok(CSiftScopeSpan { lo, hi, hi_open, all, pad: [0; 6] })
    }
}
fn with_scope_meta<F>(base_oid: u32, summary_oid: u32, ord: c_int, f: F) -> Result<bool, SiftError>
where
    F: FnOnce(&HostRel, *const SiftScopeMetaC) -> Result<bool, SiftError>,
{
    let Some(base) = OpenRel::<sift_abi::HostRel>::existing(base_oid, LockMode::ACCESS_SHARE)? else {
        return Ok(false);
    };
    let summary = if summary_oid != 0 {
        let Some(idx) = OpenRel::<sift_abi::HostRel>::existing(summary_oid, LockMode::ACCESS_SHARE)? else {
            base.keep_lock();
            return Ok(false);
        };
        Some(idx)
    } else {
        None
    };
    let owner: &HostRel = summary.as_deref().unwrap_or(&base);
    let mut meta = Box::new(SiftScopeMetaC::new_zeroed());
    let meta = &raw mut *meta;
    let res = match unsafe { super::op_dispatch_meta::open_scope(owner.as_ptr(), base.as_ptr(), meta, ord) } {
        Ok(opened) => {
            let out = if opened { f(owner, meta) } else { Ok(false) };
            let _ = unsafe { super::op_dispatch_meta::close_scope(owner.as_ptr(), meta, opened) };
            out
        }
        Err(e) => Err(e),
    };
    if let Some(idx) = summary {
        idx.keep_lock();
    }
    base.keep_lock();
    res
}
fn load_fresh_scope_synopsis(
    summary_oid: u32,
    ord: c_int,
    syn: &mut CSiftScopePlanSynopsis,
) -> Result<bool, SiftError> {
    if summary_oid == 0 {
        return Ok(false);
    }
    let Some(summary) = OpenRel::<sift_abi::HostRel>::existing(summary_oid, LockMode::ACCESS_SHARE)? else {
        return Ok(false);
    };
    let res = (|| -> Result<bool, SiftError> {
        let rd_present = unsafe {
            super::op_dispatch_meta::read_synopsis(summary.as_ptr().cast(), core::ptr::from_mut(syn).cast())?
        };
        if !rd_present || (syn.flags & SIFT_SSYN_HAS_SUMMARY) == 0 || syn.derived_state != SIFT_DERIVED_READY {
            return Ok(false);
        }
        let snap = pg_fresh_snap()?;
        if snap.is_null() {
            return Ok(false);
        }
        let r =
            unsafe { super::op_dispatch_meta::stamps_unchanged(&summary, core::ptr::from_mut(syn).cast(), snap, ord) };
        unsafe { pg_unreg_snap(snap) };
        r
    })();
    summary.keep_lock();
    res
}
fn scope_memo_stamp(nkeys: c_int) -> Result<Option<(u64, u64, u32)>, SiftError> {
    if nkeys < 0 {
        return Ok(None);
    }
    let (mp_memo, mp_plan) = super::op_dispatch_meta::plan_memo()?;
    if mp_memo.is_null() {
        return Ok(None);
    }
    let (ri_generation, ri_command) = (xact::invalidation_count(), xact::current_command_id());
    Ok(Some((mp_plan, ri_generation, ri_command)))
}
fn memo_key(base_oid: u32, summary_oid: u32, ord: c_int, ks: &[i64]) -> ScopeMemoKey {
    ScopeMemoKey { base_oid, summary_oid, ord, keys: ks.to_vec() }
}
pub unsafe extern "C" fn sift_rs_scope_readable(rel: *mut sift_abi::HostRel) -> bool {
    run_store(rel, false, || unsafe { super::op_dispatch_meta::scoped(&*rel) })
}
pub unsafe extern "C" fn sift_rs_scope_layout(
    rel: *mut sift_abi::HostRel,
    ord: c_int,
    out: *mut SiftScopeLayout,
) -> bool {
    run_store(rel, false, || unsafe { super::op_dispatch_meta::scope_layout(rel, rel.cast(), out.cast(), ord) })
}
pub unsafe extern "C" fn sift_rs_scope_derived_layout(
    base: *mut sift_abi::HostRel,
    summary: *mut sift_abi::HostRel,
    out: *mut SiftScopeLayout,
) -> bool {
    run_store(base.cast(), false, || unsafe {
        super::op_dispatch_meta::scope_layout(base, summary.cast(), out.cast(), 0)
    })
}
pub unsafe extern "C" fn sift_rs_scope_key_codes(key_type: u32, typid: u32) -> bool {
    sift_keymap_same_kind(key_type, typid) || (sift_scope_word_type(key_type) && typid == key_type)
}
pub unsafe extern "C" fn sift_rs_scope_key_members(
    heap: *mut sift_abi::HostRel,
    rel: *mut sift_abi::HostRel,
    ord: c_int,
    snap: *mut sift_abi::HostSnap,
    key_type: u32,
    keys: *const u64,
    nkeys: c_int,
    member_type: u32,
    quals: *const sift_pg_sys::pg::ScanKeyData,
    nquals: c_int,
    cx: *mut sift_abi::HostMemCtx,
    by_key: bool,
    out: *mut CScopeMemberArrays,
    router: *mut *const sift_abi::handles::SiftScopeRouter,
) {
    unsafe {
        run_store(rel, (), || {
            let mut errctx = [0u8; super::types::SIFT_ERRCTX_BYTES];
            pg_errctx_push(&mut errctx, &*rel)?;
            let res = (|| -> Result<(), SiftError> {
                let (kc_distinct, kc_map, kc_values) = super::op_dispatch_meta::scope_codes(
                    rel.cast(),
                    keys.cast_mut().cast(),
                    ord,
                    nkeys,
                    u64::from(key_type),
                )?;
                let (km, codes, n) = (kc_map, kc_values.cast::<i64>(), kc_distinct as u32);
                super::op_dispatch_meta::key_members(
                    &*heap,
                    &*rel,
                    snap,
                    km,
                    codes.cast(),
                    out.cast(),
                    ord,
                    u64::from(n),
                    u64::from(member_type),
                    by_key,
                )?;
                let count = if by_key { n as usize } else { 1 };
                for i in 0..count {
                    router.add(i).write(ptr::null());
                    let (on, om) = ((*out.add(i)).n, (*out.add(i)).member);
                    if on > 0 && !om.is_null() {
                        let span = scope_time_span(&*rel, quals, nquals)?;
                        let br_router = super::op_dispatch_meta::build_router(
                            &*rel,
                            snap,
                            codes.add(i).cast(),
                            km,
                            (&raw const span).cast_mut().cast(),
                            ord,
                            if by_key { 1 } else { u64::from(n) },
                            cx.cast(),
                        )?;
                        router.add(i).write(br_router.cast_const().cast());
                    }
                }
                Ok(())
            })();
            pg_errctx_pop(&mut errctx);
            res
        });
    }
}
fn scope_ops() -> *const SiftScopeOps {
    (&raw const super::op_dispatch::sift_f2_scope_ops).cast()
}
pub unsafe extern "C" fn sift_rs_scope_upper_paths(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    extra: *mut sift_abi::PgGroupPathExtra,
) {
    // SAFETY: PostgreSQL gives the relations of the query that it plans.
    run_store(ptr::null_mut(), (), || unsafe {
        crate::host::scope_upper_paths(scope_ops(), root, input_rel, output_rel, extra)
    });
}
pub unsafe extern "C" fn sift_rs_scope_topk_paths(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
) {
    // SAFETY: PostgreSQL gives the relations of the query that it plans.
    run_store(ptr::null_mut(), (), || unsafe {
        crate::host::scope_topk_paths(scope_ops(), root, input_rel, output_rel)
    });
}
pub unsafe extern "C" fn sift_rs_scope_route_key(
    root: *mut sift_abi::HostPlannerInfo,
    fact: *mut sift_abi::HostRelOptInfo,
    pairs: *mut sift_abi::HostRelOptInfo,
    ix: *mut sift_abi::HostIndexOptInfo,
    fact_att: i16,
    pairs_att: i16,
    ord: *mut c_int,
    keys: *mut *mut sift_pg_sys::pg::Expr,
    summary: *mut u32,
) -> bool {
    // SAFETY: the planner gives relations of its query, and where the route goes; `summary` may be null.
    run_store(ptr::null_mut(), false, || unsafe {
        let atts = [fact_att, pairs_att];
        let route = crate::host::scope_route_key(scope_ops(), root, [fact, pairs], ix, atts, !summary.is_null())?;
        if let Some((found, given, index)) = route {
            (*ord, *keys) = (found, given);
            sift_pg_base::guard::write_opt(summary, index);
        }
        Ok(route.is_some())
    })
}
pub unsafe extern "C" fn sift_rs_scope_route_member(
    root: *mut sift_abi::HostPlannerInfo,
    fact: *mut sift_abi::HostRelOptInfo,
    dim: *mut sift_abi::HostRelOptInfo,
    ix: *mut sift_abi::HostIndexOptInfo,
    fact_att: i16,
    ord: *mut c_int,
    summary: *mut u32,
) -> bool {
    // SAFETY: the planner gives relations of its query, and where the route goes.
    run_store(ptr::null_mut(), false, || unsafe {
        let route = crate::host::scope_route_member(scope_ops(), root, [fact, dim], ix, fact_att)?;
        if let Some(found) = route {
            (*ord, *summary) = found;
        }
        Ok(route.is_some())
    })
}
pub unsafe extern "C" fn sift_rs_scope_key_rows(
    base_oid: u32,
    summary_oid: u32,
    ord: c_int,
    keys: *const i64,
    nkeys: c_int,
    stats: &mut ScopeKeyStats,
) -> bool {
    unsafe {
        run_store(ptr::null_mut(), false, || {
            *stats = ScopeKeyStats::default();
            if summary_oid == 0 {
                return Ok(false);
            }
            let ks = crate::guard::opt_slice(keys, nkeys.max(0) as usize);
            let mut syn: CSiftScopePlanSynopsis = sift_pg_base::zero::FromZeros::new_zeroed();
            let syn_ref = &mut syn;
            if load_fresh_scope_synopsis(summary_oid, ord, syn_ref)? {
                let mut total = ScopeKeyStats::default();
                for &k in ks {
                    let fk_p = pg_synopsis_find_key(syn_ref, k)?;
                    if !fk_p.is_null() {
                        total.rows += (*fk_p).row_count;
                        total.members += u64::from((*fk_p).member_count);
                        total.granules += u64::from((*fk_p).granule_count);
                    } else if pg_synopsis_may_have_key(syn_ref, k)? {
                        total.rows += syn_ref.median_key_rows;
                        total.members += syn_ref.mean_top_members();
                    }
                }
                if syn_ref.covered_base_rows > 0 {
                    // One L1 node can reference several granules of a clustered key.
                    let share = (total.rows as f64 / syn_ref.covered_base_rows as f64).min(1.0);
                    total.granules = total.granules.max((share * syn_ref.total_granules as f64).ceil() as u64);
                }
                *stats = total;
                return Ok(true);
            }
            let stamp = scope_memo_stamp(nkeys)?;
            if let Some((epoch, inval, cid)) = stamp {
                let mk = memo_key(base_oid, summary_oid, ord, ks);
                if let Some((ok, r)) = SCOPE_MEMO.with(|m| m.borrow_mut().lookup_rows(epoch, &mk, inval, cid)) {
                    *stats = r;
                    return Ok(ok);
                }
            }
            let mut total = ScopeKeyStats::default();
            let ok = with_scope_meta(base_oid, summary_oid, ord, |owner, meta| {
                let snap = pg_fresh_snap()?;
                if snap.is_null() {
                    return Ok(false);
                }
                let res = (|| -> Result<bool, SiftError> {
                    let unch_unchanged = super::op_dispatch_meta::pairs_unchanged(owner, meta, snap, ord)?;
                    if !unch_unchanged {
                        return Ok(false);
                    }
                    for &k in ks {
                        if let Some(rc) = pg_scope_l2_find(meta, k)? {
                            total.rows += rc.rows;
                            total.members += rc.members;
                            total.granules += rc.granules;
                        }
                    }
                    Ok(true)
                })();
                pg_unreg_snap(snap);
                res
            })?;
            *stats = total;
            if let Some((epoch, inval, cid)) = stamp {
                let mk = memo_key(base_oid, summary_oid, ord, ks);
                SCOPE_MEMO.with(|m| m.borrow_mut().store_rows(epoch, mk, inval, cid, ok, total));
            }
            Ok(ok)
        })
    }
}
pub unsafe extern "C" fn sift_rs_scope_topk_window_in_reach(
    base_oid: u32,
    summary_oid: u32,
    ord: c_int,
    keys: *const i64,
    nkeys: c_int,
    hi: i64,
    want: c_int,
) -> bool {
    run_store(ptr::null_mut(), true, || {
        let mut in_reach = true;
        let _ = with_scope_meta(base_oid, summary_oid, ord, |_owner, meta| {
            in_reach = unsafe { super::op_dispatch_meta::topk_reachable(meta, keys, nkeys, hi, want)? };
            Ok(true)
        })?;
        Ok(in_reach)
    })
}
pub unsafe extern "C" fn sift_rs_scope_key_summary_state(
    base_oid: u32,
    summary_oid: u32,
    ord: c_int,
    keys: *const i64,
    nkeys: c_int,
    published: *mut bool,
    dirty_members: *mut c_int,
    dirty_lookup_pages: *mut f64,
) -> bool {
    unsafe {
        run_store(ptr::null_mut(), false, || {
            let ks = crate::guard::opt_slice(keys, nkeys.max(0) as usize);
            let mut syn: CSiftScopePlanSynopsis = sift_pg_base::zero::FromZeros::new_zeroed();
            let syn_ref = &mut syn;
            if load_fresh_scope_synopsis(summary_oid, ord, syn_ref)? {
                let mut pub_v = false;
                for &k in ks {
                    if pg_synopsis_may_have_key(syn_ref, k)? {
                        pub_v = true;
                        break;
                    }
                }
                published.write(pub_v);
                dirty_members.write(0);
                if !dirty_lookup_pages.is_null() {
                    dirty_lookup_pages.write(0.0);
                }
                return Ok(true);
            }
            let stamp = scope_memo_stamp(nkeys)?;
            if let Some((epoch, inval, cid)) = stamp {
                let mk = memo_key(base_oid, summary_oid, ord, ks);
                if let Some(v) = SCOPE_MEMO.with(|m| m.borrow_mut().lookup_state(epoch, &mk, inval, cid)) {
                    published.write(v.published);
                    dirty_members.write(v.dirty_members);
                    if !dirty_lookup_pages.is_null() {
                        dirty_lookup_pages.write(v.dirty_lookup_pages);
                    }
                    return Ok(v.ok);
                }
            }
            let mut pub_v = false;
            let mut dm_v: c_int = 0;
            let mut pages_v = 0.0f64;
            let ok = with_scope_meta(base_oid, summary_oid, ord, |owner, meta| {
                let snap = pg_fresh_snap()?;
                pub_v = false;
                dm_v = 0;
                pages_v = 0.0;
                let res = (|| -> Result<bool, SiftError> {
                    for &k in ks {
                        if pg_scope_l2_find(meta, k)?.is_some() {
                            pub_v = true;
                            break;
                        }
                    }
                    if !snap.is_null() {
                        let (ed_valid, ed_changed) =
                            super::op_dispatch_meta::pair_edits(owner.as_ptr(), meta, snap, keys, ord, nkeys)?;
                        if !ed_valid {
                            dm_v = -1;
                        } else {
                            dm_v = ed_changed as c_int;
                            if dm_v > 0 && !dirty_lookup_pages.is_null() {
                                let (th_joined, th_pages, th_rows, th_via) =
                                    super::op_dispatch_meta::join_stats(owner, ord)?;
                                if th_joined {
                                    let ri_pages = super::types::sift_store_pages(owner);
                                    pages_v = twohop_dirty_lookup_pages_cost(
                                        ri_pages as f64,
                                        th_pages,
                                        th_rows,
                                        th_via as f64,
                                        dm_v,
                                    );
                                }
                            }
                        }
                    }
                    Ok(true)
                })();
                if !snap.is_null() {
                    pg_unreg_snap(snap);
                }
                res
            })?;
            published.write(pub_v);
            dirty_members.write(dm_v);
            if !dirty_lookup_pages.is_null() {
                dirty_lookup_pages.write(pages_v);
            }
            if let Some((epoch, inval, cid)) = stamp {
                let mk = memo_key(base_oid, summary_oid, ord, ks);
                SCOPE_MEMO.with(|m| {
                    m.borrow_mut().store_state(epoch, mk, inval, cid, ok, pub_v, dm_v, pages_v);
                });
            }
            Ok(ok)
        })
    }
}
pub unsafe extern "C" fn sift_rs_scope_route_share_est(
    summary_oid: u32,
    ord: c_int,
    keys: *const i64,
    nkeys: c_int,
    share_out: *mut f64,
) -> bool {
    unsafe {
        if nkeys <= 0 {
            return false;
        }
        run_store(ptr::null_mut(), false, || {
            let mut syn: CSiftScopePlanSynopsis = sift_pg_base::zero::FromZeros::new_zeroed();
            let syn_ref = &mut syn;
            if !load_fresh_scope_synopsis(summary_oid, ord, syn_ref)? {
                return Ok(false);
            }
            if (syn_ref.flags & SIFT_SSYN_CLUSTERED) == 0 || syn_ref.total_granules == 0 {
                return Ok(false);
            }
            let ks = crate::guard::opt_slice(keys, nkeys.max(0) as usize);
            let mut grans = 0u64;
            for &k in ks {
                let fk_p = pg_synopsis_find_key(syn_ref, k)?;
                if !fk_p.is_null() {
                    grans += u64::from((*fk_p).granule_count);
                } else {
                    if pg_synopsis_may_have_key(syn_ref, k)? {
                        return Ok(false);
                    }
                }
            }
            let share = ((grans as f64) / (syn_ref.total_granules as f64)).min(1.0);
            share_out.write(share);
            Ok(true)
        })
    }
}

unsafe fn build_router_common(
    index: &sift_abi::HostRel,
    summary: *mut c_void,
    ord: c_int,
    snap: *mut sift_abi::HostSnap,
    keys: *const i64,
    nkeys: c_int,
    cx: *mut sift_abi::HostMemCtx,
    member: bool,
) -> Result<*const c_void, SiftError> {
    let mut errctx = [0u8; super::types::SIFT_ERRCTX_BYTES];
    pg_errctx_push(&mut errctx, index)?;
    let r = unsafe {
        super::op_dispatch_meta::build_storage_router(
            index.as_ptr(),
            summary,
            snap,
            keys.cast_mut().cast(),
            ord,
            nkeys,
            cx.cast(),
            member,
        )
    };
    pg_errctx_pop(&mut errctx);
    Ok(r?.cast_const())
}
pub unsafe extern "C" fn sift_rs_scope_build_router(
    index: *mut sift_abi::HostRel,
    summary: *mut sift_abi::HostRel,
    ord: c_int,
    snap: *mut sift_abi::HostSnap,
    keys: *const i64,
    nkeys: c_int,
    cx: *mut sift_abi::HostMemCtx,
) -> *const c_void {
    run_store(index, ptr::null(), || unsafe {
        build_router_common(&*index, summary.cast(), ord, snap, keys, nkeys, cx, false)
    })
}
pub unsafe extern "C" fn sift_rs_scope_build_member_router(
    index: *mut sift_abi::HostRel,
    summary: *mut sift_abi::HostRel,
    ord: c_int,
    snap: *mut sift_abi::HostSnap,
    members: *const i64,
    nmembers: c_int,
    cx: *mut sift_abi::HostMemCtx,
) -> *const c_void {
    run_store(index, ptr::null(), || unsafe {
        build_router_common(&*index, summary.cast(), ord, snap, members, nmembers, cx, true)
    })
}
pub unsafe extern "C" fn sift_rs_scope_probe_members(
    index: *mut sift_abi::HostRel,
    summary: *mut sift_abi::HostRel,
    ord: c_int,
    snap: *mut sift_abi::HostSnap,
    keys: *const i64,
    nkeys: c_int,
    members: *const i64,
    nmembers: c_int,
    keep: *mut bool,
) -> bool {
    run_store(index, false, || unsafe {
        super::op_dispatch_meta::probe_members(
            index,
            summary.cast(),
            snap,
            keys.cast_mut().cast(),
            members.cast_mut().cast(),
            keep.cast(),
            ord,
            nkeys.max(0) as u64,
            nmembers.max(0) as u64,
        )
    })
}
pub unsafe extern "C" fn sift_rs_scope_router_counts(r: *const CSiftScopeRouter, kept: *mut i64, total: *mut i64) {
    unsafe {
        kept.write((*r).kept as i64);
        total.write(i64::from((*r).n));
    }
}
