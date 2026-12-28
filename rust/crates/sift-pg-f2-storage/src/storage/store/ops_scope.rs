use super::store_open_impl;
use super::types::{
    CScopeMemberArrays, CSiftScopePlanSynopsis, CSiftScopeRouter, CSiftScopeSpan, PG_USECS_PER_DAY,
    SIFT_COLT_DATE, SIFT_DERIVED_READY, SIFT_SSYN_CLUSTERED, SIFT_SSYN_HAS_SUMMARY, run_store,
};
use crate::host::{sift_keymap_same_kind, sift_scope_word_type};
use crate::storage::store::pg::{
    pg_close_rel, pg_errctx_pop, pg_errctx_push, pg_fresh_snap, pg_scope_l2_find,
    pg_synopsis_find_key, pg_synopsis_may_have_key, pg_unreg_snap,
};
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::handles::SiftScopeLayout;
use sift_f2_part::store::ops::StoreStateArgs;
use sift_f2_part::store::ops::{
    ScopeMemoKey, ScopePlanMemo, merge_scope_time_windows, twohop_dirty_lookup_pages_cost,
};
use sift_host::SiftError;
const SCOPE_LAYOUT_BYTES: usize = 13216;
use crate::f2::consts::SCOPE_META_BYTES;
sift_pg_base::pg_backend_local! {
    static SCOPE_MEMO: RefCell<ScopePlanMemo> = RefCell::new(ScopePlanMemo::new());
}
fn scope_layout_storage(
    rel: *mut sift_abi::HostRel,
    summary: *mut sift_abi::HostRel,
    ord: c_int,
    out: *mut c_void,
) -> Result<bool, SiftError> {
    let _ = SCOPE_LAYOUT_BYTES;
    super::op_dispatch_meta::scope_layout(rel, summary.cast(), out, ord)
}
fn scope_time_span(
    rel: *mut sift_abi::HostRel,
    quals: *const sift_abi::handles::ScanKeyData,
    nquals: c_int,
) -> Result<CSiftScopeSpan, SiftError> {
    unsafe {
        let s = store_open_impl(rel)?;
        let leaf = c_int::from((*s).spec.time_cols[0]) - 1;
        if leaf < 0 {
            return Ok(CSiftScopeSpan {
                all: true,
                ..Default::default()
            });
        }
        let (attno, col_type) = {
            let d = &*(*(*s).schema).cols.add(leaf as usize);
            (c_int::from(d.attno), c_int::from(d.r#type))
        };
        let unit = if col_type == c_int::from(SIFT_COLT_DATE) {
            PG_USECS_PER_DAY
        } else {
            1
        };
        let cap = nquals.max(1) as usize;
        let mut los = vec![0i64; cap];
        let mut his = vec![0i64; cap];
        let (op_valid, op_windows) =
            super::op_dispatch_meta::windows(super::op_dispatch_meta::WindowsArgs {
                rel,
                store: s,
                quals: quals.cast_mut(),
                att: attno,
                count: nquals,
                leaf: leaf as u64,
                los: los.as_mut_ptr().cast(),
                his: his.as_mut_ptr().cast(),
            })?;
        if !op_valid {
            return Ok(CSiftScopeSpan::default());
        }
        let nw = op_windows as usize;
        let wins: Vec<(i64, i64)> = los[..nw]
            .iter()
            .copied()
            .zip(his[..nw].iter().copied())
            .collect();
        let (lo, hi, hi_open, all) = merge_scope_time_windows(&wins, unit);
        Ok(CSiftScopeSpan {
            lo,
            hi,
            hi_open,
            all,
            pad: [0; 6],
        })
    }
}
fn with_scope_meta<F>(base_oid: u32, summary_oid: u32, ord: c_int, f: F) -> Result<bool, SiftError>
where
    F: FnOnce(*mut c_void, *const c_void) -> Result<bool, SiftError>,
{
    let base = crate::storage::store::pg::pg_try_rel(base_oid)?;
    let summary = if summary_oid != 0 {
        match crate::storage::store::pg::pg_try_index(summary_oid) {
            Ok(index) => index,
            Err(e) => {
                if !base.is_null() {
                    pg_close_rel(base.cast(), false);
                }
                return Err(e);
            }
        }
    } else {
        ptr::null_mut()
    };
    let owner = if !summary.is_null() { summary } else { base };
    let mut ok = false;
    let mut err_out = None;
    if !base.is_null() && (summary_oid == 0 || !summary.is_null()) {
        let mut meta = vec![0u8; SCOPE_META_BYTES];
        match super::op_dispatch_meta::open_scope(owner, base.cast(), meta.as_mut_ptr().cast(), ord)
        {
            Ok(opened) => {
                if opened {
                    match f(owner, meta.as_ptr().cast()) {
                        Ok(v) => ok = v,
                        Err(e) => err_out = Some(e),
                    }
                }
                let _ =
                    super::op_dispatch_meta::close_scope(owner, meta.as_mut_ptr().cast(), opened);
            }
            Err(e) => err_out = Some(e),
        }
    }
    if !summary.is_null() {
        crate::storage::store::pg::pg_close_index(summary.cast());
    }
    if !base.is_null() {
        pg_close_rel(base.cast(), false);
    }
    if let Some(e) = err_out {
        return Err(e);
    }
    Ok(ok)
}
fn load_fresh_scope_synopsis(
    summary_oid: u32,
    ord: c_int,
    syn: &mut CSiftScopePlanSynopsis,
) -> Result<bool, SiftError> {
    if summary_oid == 0 {
        return Ok(false);
    }
    let summary = crate::storage::store::pg::pg_try_index(summary_oid)?;
    if summary.is_null() {
        return Ok(false);
    }
    let res = (|| -> Result<bool, SiftError> {
        let rd_present = super::op_dispatch_meta::read_synopsis(
            summary.cast(),
            core::ptr::from_mut(syn).cast(),
        )?;
        if !rd_present
            || (syn.flags & SIFT_SSYN_HAS_SUMMARY) == 0
            || syn.derived_state != SIFT_DERIVED_READY
        {
            return Ok(false);
        }
        let snap = pg_fresh_snap()?;
        if snap.is_null() {
            return Ok(false);
        }
        let r = super::op_dispatch_meta::stamps_unchanged(
            summary.cast(),
            core::ptr::from_mut(syn).cast(),
            snap,
            ord,
        );
        pg_unreg_snap(snap);
        let unch_unchanged = r?;
        Ok(unch_unchanged)
    })();
    crate::storage::store::pg::pg_close_index(summary.cast());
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
    let (ri_generation, ri_command) = unsafe {
        (
            super::types::sift_store_invalidations(),
            super::types::sift_store_command(),
        )
    };
    Ok(Some((mp_plan, ri_generation as u64, ri_command as u32)))
}
fn memo_key(base_oid: u32, summary_oid: u32, ord: c_int, ks: &[i64]) -> ScopeMemoKey {
    ScopeMemoKey {
        base_oid,
        summary_oid,
        ord,
        keys: ks.to_vec(),
    }
}
pub unsafe extern "C" fn sift_rs_scope_readable(rel: *mut sift_abi::HostRel) -> bool {
    run_store(rel, false, || {
        let op_scoped = super::op_dispatch_meta::scoped(rel)?;
        Ok(op_scoped)
    })
}
pub unsafe extern "C" fn sift_rs_scope_layout(
    rel: *mut sift_abi::HostRel,
    ord: c_int,
    out: *mut SiftScopeLayout,
) -> bool {
    run_store(rel, false, || {
        scope_layout_storage(rel, rel.cast(), ord, out.cast())
    })
}
pub unsafe extern "C" fn sift_rs_scope_derived_layout(
    base: *mut sift_abi::HostRel,
    summary: *mut sift_abi::HostRel,
    out: *mut SiftScopeLayout,
) -> bool {
    run_store(base.cast(), false, || {
        scope_layout_storage(base.cast(), summary.cast(), 0, out.cast())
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
    quals: *const sift_abi::handles::ScanKeyData,
    nquals: c_int,
    cx: *mut sift_abi::HostMemCtx,
    by_key: bool,
    out: *mut CScopeMemberArrays,
    router: *mut *const sift_abi::handles::SiftScopeRouter,
) {
    unsafe {
        run_store(rel, (), || {
            let mut errctx = [0u8; super::types::SIFT_ERRCTX_BYTES];
            pg_errctx_push(&mut errctx, rel)?;
            let res = (|| -> Result<(), SiftError> {
                let (kc_distinct, kc_map, kc_values) = super::op_dispatch_meta::scope_codes(
                    rel.cast(),
                    keys.cast_mut().cast(),
                    ord,
                    nkeys,
                    u64::from(key_type),
                )?;
                let (km, codes, n) = (kc_map, kc_values.cast::<i64>(), kc_distinct as u32);
                super::op_dispatch_meta::key_members(super::op_dispatch_meta::KeyMembersArgs {
                    heap,
                    rel,
                    snap,
                    map: km,
                    codes: codes.cast(),
                    out: out.cast(),
                    ord,
                    count: u64::from(n),
                    member_type: u64::from(member_type),
                    by_key,
                })?;
                let count = if by_key { n as usize } else { 1 };
                for i in 0..count {
                    router.add(i).write(ptr::null());
                    let (on, om) = ((*out.add(i)).n, (*out.add(i)).member);
                    if on > 0 && !om.is_null() {
                        let span = scope_time_span(rel, quals, nquals)?;
                        let br_router = super::op_dispatch_meta::build_router(
                            super::op_dispatch_meta::BuildRouterArgs {
                                rel: rel,
                                snap: snap,
                                codes: codes.add(i).cast(),
                                map: km,
                                span: (&raw const span).cast_mut().cast(),
                                ord: ord,
                                count: if by_key { 1 } else { u64::from(n) },
                                context: cx.cast(),
                            },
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
pub unsafe extern "C" fn sift_rs_scope_upper_paths(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    extra: *mut sift_abi::PgGroupPathExtra,
) {
    run_store(ptr::null_mut(), (), || {
        super::op_dispatch_meta::upper_paths(
            root.cast(),
            input_rel.cast(),
            output_rel.cast(),
            extra,
        )
    });
}
pub unsafe extern "C" fn sift_rs_scope_topk_paths(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
) {
    run_store(ptr::null_mut(), (), || {
        super::op_dispatch_meta::topk_paths(root.cast(), input_rel.cast(), output_rel.cast())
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
    keys: *mut *mut sift_abi::handles::Expr,
    summary: *mut u32,
) -> bool {
    run_store(ptr::null_mut(), false, || {
        super::op_dispatch_meta::route_key(super::op_dispatch_meta::RouteKeyArgs {
            root,
            fact: fact.cast(),
            pairs: pairs.cast(),
            index: ix.cast(),
            ord: ord.cast(),
            keys: keys.cast(),
            fact_att: fact_att.into(),
            pairs_att: pairs_att.into(),
            summary_out: summary,
        })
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
    run_store(ptr::null_mut(), false, || {
        super::op_dispatch_meta::route_member(
            root,
            fact.cast(),
            dim.cast(),
            ix.cast(),
            ord.cast(),
            summary.cast(),
            fact_att.into(),
        )
    })
}
pub unsafe extern "C" fn sift_rs_scope_key_rows(
    base_oid: u32,
    summary_oid: u32,
    ord: c_int,
    keys: *const i64,
    nkeys: c_int,
    rows: *mut u64,
) -> bool {
    unsafe {
        run_store(ptr::null_mut(), false, || {
            rows.write(0);
            if summary_oid == 0 {
                return Ok(false);
            }
            let ks = crate::guard::opt_slice(keys, nkeys.max(0) as usize);
            let mut syn = MaybeUninit::<CSiftScopePlanSynopsis>::zeroed();
            let syn_ref = syn.assume_init_mut();
            if load_fresh_scope_synopsis(summary_oid, ord, syn_ref)? {
                let mut total = 0u64;
                for &k in ks {
                    let fk_p = pg_synopsis_find_key(syn_ref, k)?;
                    if !fk_p.is_null() {
                        total += (*fk_p).row_count;
                    } else {
                        if pg_synopsis_may_have_key(syn_ref, k)? {
                            total += syn_ref.median_key_rows;
                        }
                    }
                }
                rows.write(total);
                return Ok(true);
            }
            let stamp = scope_memo_stamp(nkeys)?;
            if let Some((epoch, inval, cid)) = stamp {
                let mk = memo_key(base_oid, summary_oid, ord, ks);
                if let Some((ok, r)) =
                    SCOPE_MEMO.with(|m| m.borrow_mut().lookup_rows(epoch, &mk, inval, cid))
                {
                    rows.write(r);
                    return Ok(ok);
                }
            }
            let mut total = 0u64;
            let ok = with_scope_meta(base_oid, summary_oid, ord, |owner, meta| {
                let snap = pg_fresh_snap()?;
                if snap.is_null() {
                    return Ok(false);
                }
                let res = (|| -> Result<bool, SiftError> {
                    let unch_unchanged = super::op_dispatch_meta::pairs_unchanged(
                        owner,
                        meta.cast_mut(),
                        snap,
                        ord,
                    )?;
                    if !unch_unchanged {
                        return Ok(false);
                    }
                    for &k in ks {
                        if let Some(rc) = pg_scope_l2_find(meta, k)? {
                            total += rc;
                        }
                    }
                    Ok(true)
                })();
                pg_unreg_snap(snap);
                res
            })?;
            rows.write(total);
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
            let op_reachable = super::op_dispatch_meta::topk_reachable(
                meta.cast_mut(),
                keys.cast_mut().cast(),
                nkeys,
                hi,
                want,
            )?;
            in_reach = op_reachable;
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
            let mut syn = MaybeUninit::<CSiftScopePlanSynopsis>::zeroed();
            let syn_ref = syn.assume_init_mut();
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
                if let Some(v) =
                    SCOPE_MEMO.with(|m| m.borrow_mut().lookup_state(epoch, &mk, inval, cid))
                {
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
                        let (ed_valid, ed_changed) = super::op_dispatch_meta::pair_edits(
                            owner,
                            meta.cast_mut(),
                            snap,
                            keys.cast_mut().cast(),
                            ord,
                            nkeys,
                        )?;
                        if !ed_valid {
                            dm_v = -1;
                        } else {
                            dm_v = ed_changed as c_int;
                            if dm_v > 0 && !dirty_lookup_pages.is_null() {
                                let (th_joined, th_pages, th_rows, th_via) =
                                    super::op_dispatch_meta::join_stats(owner, ord)?;
                                if th_joined {
                                    let ri_pages = super::types::sift_store_pages(owner.cast());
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
                    m.borrow_mut().store_state(StoreStateArgs {
                        epoch,
                        key: mk,
                        inval,
                        cid,
                        ok,
                        published: pub_v,
                        dirty_members: dm_v,
                        dirty_lookup_pages: pages_v,
                    });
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
            let mut syn = MaybeUninit::<CSiftScopePlanSynopsis>::zeroed();
            let syn_ref = syn.assume_init_mut();
            if !load_fresh_scope_synopsis(summary_oid, ord, syn_ref)? {
                return Ok(false);
            }
            if (syn_ref.flags & SIFT_SSYN_CLUSTERED) == 0 || syn_ref.total_granules == 0 {
                return Ok(false);
            }
            let ks = crate::guard::opt_slice(keys, nkeys as usize);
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
struct BuildRouterCommonArgs {
    index: *mut sift_abi::HostRel,
    summary: *mut c_void,
    ord: c_int,
    snap: *mut sift_abi::HostSnap,
    keys: *const i64,
    nkeys: c_int,
    cx: *mut sift_abi::HostMemCtx,
    member: bool,
}
fn build_router_common(
    BuildRouterCommonArgs {
        index,
        summary,
        ord,
        snap,
        keys,
        nkeys,
        cx,
        member,
    }: BuildRouterCommonArgs,
) -> Result<*const c_void, SiftError> {
    let mut errctx = [0u8; super::types::SIFT_ERRCTX_BYTES];
    pg_errctx_push(&mut errctx, index)?;
    let r = super::op_dispatch_meta::build_storage_router(
        super::op_dispatch_meta::BuildStorageRouterArgs {
            index,
            summary,
            snap,
            keys: keys.cast_mut().cast(),
            ord,
            count: nkeys,
            context: cx.cast(),
            member,
        },
    );
    pg_errctx_pop(&mut errctx);
    let op_router = r?;
    Ok(op_router.cast_const())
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
    run_store(index, ptr::null(), || {
        build_router_common(BuildRouterCommonArgs {
            index,
            summary: summary.cast(),
            ord,
            snap,
            keys,
            nkeys,
            cx,
            member: false,
        })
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
    run_store(index, ptr::null(), || {
        build_router_common(BuildRouterCommonArgs {
            index,
            summary: summary.cast(),
            ord,
            snap,
            keys: members,
            nkeys: nmembers,
            cx,
            member: true,
        })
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
    run_store(index, false, || {
        let op_found =
            super::op_dispatch_meta::probe_members(super::op_dispatch_meta::ProbeMembersArgs {
                index,
                summary: summary.cast(),
                snap,
                keys: keys.cast_mut().cast(),
                members: members.cast_mut().cast(),
                keep: keep.cast(),
                ord,
                nkeys: nkeys.max(0) as u64,
                nmembers: nmembers.max(0) as u64,
            })?;
        Ok(op_found)
    })
}
pub unsafe extern "C" fn sift_rs_scope_router_counts(
    r: *const CSiftScopeRouter,
    kept: *mut i64,
    total: *mut i64,
) {
    unsafe {
        kept.write((*r).kept as i64);
        total.write(i64::from((*r).n));
    }
}
