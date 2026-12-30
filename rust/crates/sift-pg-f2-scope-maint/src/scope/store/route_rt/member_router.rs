use super::super::INVALID_BLOCK_NUMBER;
use super::super::absorb_rt::sift_pg_f2_store_open;
use super::super::caches::CSiftScopeSpan;
use super::super::cur_rt::{
    SiftF2sPairEditsArgs, sift_f2s_pair_edits, sift_f2s_route_deltas_clear,
};
use super::super::io_api::{
    sift_scope_member_mask_multi, sift_scope_pck2_cursor_lookup, sift_scope_pck2_cursor_open,
    sift_scope_route_members_keys,
};
use super::super::mem_replace::sift_f2s_mem_leaf;
use super::super::pg_leaf::{sift_host_current_mcxt, sift_pg_mcxt_switch};
use super::super::route_members::{CSiftScopePck2Cursor, sift_scope_pck2_cursor_close};
use super::super::route_reader::{
    CSiftScopeRoutePart, sift_rs_f2b_i64_in_sorted, sift_rs_f2b_route_mask_worth,
    sift_rs_f2b_route_sort_parts, sift_rs_f2b_route_time_safe,
};
use super::super::scan_storage::CSiftScopeStorage;
use super::super::scope_open_rt::sift_f2s_storage_cfg;
use super::super::slot_abi::{CPlanSnapshot, CScopeGranSourceFull};
use super::super::twohop_rt::sift_f2s_probe_edited;
use super::*;
use crate::c::sift_host_free;
use crate::f2::cube::abi::{
    SiftScopeMetaC, SiftScopeOwnersC, SiftScopePairMapC, SiftScopePartMapEntryC, SiftScopeReadMaskC,
};
use crate::f2::cube::mask::sift_rmask_want_span;
use crate::f2::cube::pairmap::{
    sift_rs_f2a_spm_free, sift_rs_f2a_spm_next, sift_rs_f2a_spm_owners,
};
use crate::host::sift_scope_router_wants_part;
use crate::scope::store::cfg::api::sift_f2s_cfg;
use crate::scope::store::cfg::maps::{sift_f2s_nscopes, sift_f2s_supported};
use crate::scope::store::cfg::structs::{CF2Store, CScopeCfgFull};
use crate::scope::store::over::rowset::{
    sift_rs_f2b_route_collect_members, sift_rs_f2b_route_probe_members,
};
use crate::scope::store::pg::{
    sift_pg_w4_table_close_nolock, sift_pg_w5b_f2_rel_time_info, sift_pg_w5b_scope_ops_readable,
};
use crate::scope::store::rt::scope_part_at as sift_scope_part_at;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::col::{SIFT_COL_CMP_IN, SIFT_COLS_INT};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::frame::pg_rs_call;
pub(super) unsafe fn router_of(
    rel: *mut HostRel,
    m: &SiftScopeMetaC,
    mask: &SiftScopeReadMaskC,
    plan: &CPlanSnapshot,
) -> *mut CScopeRouter {
    let mut r_ptr: *mut CScopeRouter = ptr::null_mut();
    unsafe {
        pg_rs_call(rel, |eb| {
            r_ptr = crate::f2::scope::store::common::host_alloc_cur(
                size_of::<CScopeRouter>(),
                true,
                eb,
            )
            .cast();
            if r_ptr.is_null() {
                return SiftStatus::ErrOom;
            }
            (*r_ptr).mask = *mask;
            let pts = crate::f2::scope::store::common::host_alloc_cur(
                (m.hdr.nparts.max(1) as usize) * size_of::<CSiftScopeRoutePart>(),
                false,
                eb,
            );
            if pts.is_null() {
                return SiftStatus::ErrOom;
            }
            (*r_ptr).parts = pts.cast();
            SiftStatus::Ok
        });
        let r = &mut *r_ptr;
        let mv = crate::f2::cube::views::MetaView::new(m);
        let route_parts = opt_slice_mut(r.parts, mv.hdr().nparts as usize);
        let direct_parts = mv.parts();
        for e in 0..mv.hdr().nparts {
            let mut pe = SiftScopePartMapEntryC::default();
            let pp = if let Some(entry) = direct_parts.get(e as usize) {
                entry
            } else {
                &*sift_scope_part_at(m, e, &mut pe)
            };
            if pp.part_gen != 0 {
                let idx = r.nparts as usize;
                r.nparts += 1;
                route_parts[idx] = CSiftScopeRoutePart {
                    part_gen: pp.part_gen,
                    base_granule_idx: pp.base_granule_idx,
                    phys_first: sift_v3_part_phys_first_at(m, e),
                    ngranules: pp.ngranules,
                    wanted: sift_rmask_want_span(mask, pp.base_granule_idx, pp.ngranules),
                    pad: [0; 3],
                };
            }
        }
        sift_rs_f2b_route_sort_parts(r.parts, r.nparts);
        let plan_v = crate::f2::preagg::views::PlanSnapshotView::new(plan);
        let partitions = plan_v.partitions();
        for (i, list) in plan_v.partlists().iter().enumerate() {
            if sift_pg_w5b_part_l0_head(rel, core::ptr::from_ref(&partitions[i]).cast())
                != INVALID_BLOCK_NUMBER
            {
                r.parts_touched += 1;
            }
            for pd in crate::f2::preagg::views::PlanSnapshotView::partlist_parts(list) {
                if sift_scope_router_wants_part(r_ptr.cast(), pd.part_gen) {
                    r.parts_touched += 1;
                }
            }
        }
    }
    r_ptr
}
pub(super) unsafe fn build_router_with(
    storage_ptr: *const CSiftScopeStorage,
    ord: i32,
    snap: *mut sift_abi::HostSnap,
    mcxt: *mut sift_abi::HostMemCtx,
    mask_fn: impl FnOnce(
        *const CSiftScopeStorage,
        *mut CF2Store,
        *const CPlanSnapshot,
        *mut RouteMetaSlot,
        *const SiftScopeMetaC,
        &mut SiftScopeReadMaskC,
    ) -> bool,
) -> *mut CScopeRouter {
    let mut out: *mut CScopeRouter = ptr::null_mut();
    unsafe {
        with_scope_meta(
            storage_ptr,
            ord,
            snap,
            mcxt,
            c"sift scope router",
            |st, store, plan, slot, meta| {
                let mut mask = SiftScopeReadMaskC::default();
                if mask_fn(st, store, plan, slot, meta, &mut mask) {
                    let bytes = (u64::from(mask.n).div_ceil(64).max(1) as usize) * 8;
                    let _ = sift_pg_mcxt_switch(mcxt);
                    let mut cp: *mut u64 = ptr::null_mut();
                    pg_rs_call((*st).base.cast(), |eb| {
                        cp = crate::f2::scope::store::common::host_alloc_cur(bytes, false, eb)
                            .cast();
                        if cp.is_null() {
                            return SiftStatus::ErrOom;
                        }
                        if !mask.want.is_null() {
                            sift_pg_base::guard::copy_opt(mask.want.cast::<u8>(), cp.cast(), bytes);
                        }
                        SiftStatus::Ok
                    });
                    mask.want = cp;
                    out = router_of((*st).base.cast(), &*meta, &mask, &*plan);
                }
            },
        );
    }
    out
}
#[derive(Debug)]
pub struct SiftF2ScopeBuildRouterStorageArgs {
    pub storage_ptr: *const CSiftScopeStorage,
    pub ord: i32,
    pub snap: *mut sift_abi::HostSnap,
    pub keys: *const i64,
    pub nkeys: u32,
    pub km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub span_ptr: *const CSiftScopeSpan,
    pub mcxt: *mut sift_abi::HostMemCtx,
}
pub unsafe fn sift_f2_scope_build_router_storage(
    SiftF2ScopeBuildRouterStorageArgs {
        storage_ptr,
        ord,
        snap,
        keys,
        nkeys,
        km,
        span_ptr,
        mcxt,
    }: SiftF2ScopeBuildRouterStorageArgs,
) -> *mut CScopeRouter {
    unsafe {
        build_router_with(
            storage_ptr,
            ord,
            snap,
            mcxt,
            |st, store, plan, _slot, m, mask| {
                let rel = (*st).base;
                let all = CSiftScopeSpan {
                    lo: 0,
                    hi: 0,
                    all: true,
                    hi_open: false,
                    pad: [0; 6],
                };
                let mut span = span_ptr;
                let mut cfg = CScopeCfgFull::default();
                sift_f2s_storage_cfg(st, store, ord, &mut cfg);
                if !(*span).all {
                    let (mut slot, mut unit) = (0i32, 1i64);
                    let safe = if sift_pg_w5b_f2_rel_time_info(rel.cast(), &mut slot, &mut unit) {
                        if unit == 1 {
                            true
                        } else {
                            let flag = if slot == 0 {
                                SIFT_PARTENTRY_HAS_TIME0
                            } else {
                                SIFT_PARTENTRY_HAS_TIME1
                            };
                            let plan_v = crate::f2::preagg::views::PlanSnapshotView::new(&*plan);
                            let parts = plan_v.partitions();
                            let np = parts.len();
                            let mut has = Vec::with_capacity(np.max(1));
                            let mut mins = Vec::with_capacity(np.max(1));
                            let mut maxs = Vec::with_capacity(np.max(1));
                            for e in parts {
                                has.push((e.flags & flag) != 0);
                                mins.push(e.time_min[slot as usize]);
                                maxs.push(e.time_max[slot as usize]);
                            }
                            sift_rs_f2b_route_time_safe(unit, &has, &mins, &maxs, np as u32)
                        }
                    } else {
                        false
                    };
                    if !safe {
                        span = &all;
                    }
                }
                let (mut changed, mut nchanged) = (ptr::null_mut::<i64>(), 0u32);
                if !sift_f2s_route_deltas_clear(
                    rel.cast(),
                    store,
                    &cfg,
                    !(*span).all,
                    (*plan).manifest_version,
                ) || !sift_f2s_pair_edits(SiftF2sPairEditsArgs {
                    rel: (*st).summaries.cast(),
                    ord,
                    m,
                    snap,
                    keys,
                    nkeys,
                    km,
                    out: &mut changed,
                    nout: &mut nchanged,
                }) {
                    return false;
                }
                if nchanged == 0 {
                    sift_scope_rmask_build(m, keys, nkeys, ptr::null(), 0, ptr::null(), span, mask);
                } else {
                    let mut heap = ptr::null_mut();
                    let schema = crate::f2::preagg::views::PreaggSchemaView::new(&*(*store).schema);
                    if schema
                        .col_i32(cfg.member_leaf)
                        .is_some_and(|col| sift_f2s_mem_leaf(core::ptr::from_ref(col).cast()))
                    {
                        return false;
                    }
                    let p = named_parts_open(rel.cast(), store, plan, m, &cfg, snap, &mut heap);
                    if p.is_null() {
                        return false;
                    }
                    sift_f2s_read_mask(p, m, keys, nkeys, changed, nchanged, span, mask);
                    if heap != rel.cast() {
                        sift_pg_w4_table_close_nolock(heap.cast());
                    }
                }
                sift_rs_f2b_route_mask_worth(mask.kept, mask.n)
            },
        )
    }
}
#[derive(Debug)]
pub struct SiftF2ScopeBuildRouterArgs {
    pub rel: *mut HostRel,
    pub ord: i32,
    pub snap: *mut sift_abi::HostSnap,
    pub keys: *const i64,
    pub nkeys: u32,
    pub km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub span: *const CSiftScopeSpan,
    pub mcxt: *mut sift_abi::HostMemCtx,
}
pub unsafe fn sift_f2_scope_build_router(
    SiftF2ScopeBuildRouterArgs {
        rel,
        ord,
        snap,
        keys,
        nkeys,
        km,
        span,
        mcxt,
    }: SiftF2ScopeBuildRouterArgs,
) -> *mut CScopeRouter {
    let st = CSiftScopeStorage::new(rel.cast(), rel.cast());
    unsafe {
        sift_f2_scope_build_router_storage(SiftF2ScopeBuildRouterStorageArgs {
            storage_ptr: &st,
            ord,
            snap,
            keys,
            nkeys,
            km,
            span_ptr: span,
            mcxt,
        })
    }
}
pub(super) struct RouteProbeCtx {
    edits: *mut SiftScopePairMapC,
    pcur: *mut CSiftScopePck2Cursor,
}
pub(super) unsafe fn route_edited_owns_cb(
    ctx: *mut c_void,
    mem: i64,
    skeys: *const i64,
    nkeys: u32,
    hit_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let rc = &*ctx.cast::<RouteProbeCtx>();
        let mut it = SiftScopeOwnersC::default();
        crate::try_status!(crate::status_of(
            &mut *err,
            sift_rs_f2a_spm_owners(rc.edits, mem, &mut it)
        ));
        *hit_out = false;
        loop {
            let (mut kord, mut has) = (0u32, false);
            crate::try_status!(crate::status_of(
                &mut *err,
                sift_rs_f2a_spm_next(&mut it, &mut kord, &mut has)
            ));
            if !has {
                break;
            }
            if sift_rs_f2b_i64_in_sorted(
                opt_slice(skeys, nkeys as usize),
                *(*rc.edits).scope_keys.add(kord as usize),
            ) {
                *hit_out = true;
                break;
            }
        }
        SiftStatus::Ok
    }
}
pub(super) unsafe fn route_ckpt_lookup_cb(
    ctx: *mut c_void,
    mem: i64,
    buf: *mut i64,
    cap: u32,
    got_out: *mut u32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let rc = &*ctx.cast::<RouteProbeCtx>();
        *got_out = sift_scope_pck2_cursor_lookup(&mut *rc.pcur, mem, buf, cap);
        SiftStatus::Ok
    }
}
#[derive(Debug)]
pub struct SiftF2ScopeProbeMembersArgs {
    pub storage_ptr: *const CSiftScopeStorage,
    pub ord: i32,
    pub snap: *mut sift_abi::HostSnap,
    pub keys: *const i64,
    pub nkeys: u32,
    pub members: *const i64,
    pub nmembers: u32,
    pub keep: *mut bool,
}
pub unsafe fn sift_f2_scope_probe_members(
    SiftF2ScopeProbeMembersArgs {
        storage_ptr,
        ord,
        snap,
        keys,
        nkeys,
        members,
        nmembers,
        keep,
    }: SiftF2ScopeProbeMembersArgs,
) -> bool {
    if nkeys == 0 || nmembers == 0 {
        if nmembers > 0 {
            unsafe {
                sift_pg_base::guard::opt_slice_mut(keep.cast::<u8>(), nmembers as usize).fill(0)
            };
        }
        return true;
    }
    let mut ok = false;
    let cur_cx = sift_host_current_mcxt();
    unsafe {
        with_scope_meta(
            storage_ptr,
            ord,
            snap,
            cur_cx,
            c"sift scope probe members",
            |st, store, plan, slot, m| {
                if (*m).pair_ckpt_v2.len == 0 {
                    return;
                }
                let rel = (*st).base;
                let mut cfg = CScopeCfgFull::default();
                sift_f2s_storage_cfg(st, store, ord, &mut cfg);
                let (mut changed, mut nchanged) = (ptr::null_mut::<i64>(), 0u32);
                if !sift_f2s_pair_edits(SiftF2sPairEditsArgs {
                    rel: (*st).summaries.cast(),
                    ord,
                    m,
                    snap,
                    keys,
                    nkeys,
                    km: ptr::null_mut(),
                    out: &mut changed,
                    nout: &mut nchanged,
                }) {
                    return;
                }
                let mut edits: *mut SiftScopePairMapC = ptr::null_mut();
                if nchanged > 0 {
                    let schema = crate::f2::preagg::views::PreaggSchemaView::new(&*(*store).schema);
                    if schema
                        .col_i32(cfg.member_leaf)
                        .is_some_and(|col| sift_f2s_mem_leaf(core::ptr::from_ref(col).cast()))
                    {
                        return;
                    }
                    let mut heap = ptr::null_mut();
                    let p = named_parts_open(rel.cast(), store, plan, m, &cfg, snap, &mut heap);
                    if p.is_null() {
                        return;
                    }
                    (*p).pair_changed = changed;
                    (*p).npair_changed = nchanged;
                    (*p).fkeys = keys;
                    (*p).nfkeys = nkeys;
                    edits = sift_f2s_probe_edited(p);
                    if heap != rel.cast() {
                        sift_pg_w4_table_close_nolock(heap.cast());
                    }
                    if edits.is_null() {
                        return;
                    }
                }
                let mut handled_cached = false;
                let pck2_sec = (&raw const (*m).pair_ckpt_v2).cast();
                crate::pg_result(rel.cast(), || {
                    handled_cached = with_slot_pck2_cache(slot, |cache| {
                        cache.probe_members_clean(
                            pck2_sec,
                            opt_slice(keys, nkeys as usize),
                            opt_slice(members, nmembers as usize),
                            opt_slice_mut(keep, nmembers as usize),
                        )
                    })?;
                    Ok(())
                });
                if handled_cached && nchanged > 0 {
                    let mut skeys = opt_slice(keys, nkeys as usize).to_vec();
                    if skeys.len() > 1 {
                        skeys.sort_unstable();
                        skeys.dedup();
                    }
                    let mut schanged = opt_slice(changed, nchanged as usize).to_vec();
                    if schanged.len() > 1 {
                        schanged.sort_unstable();
                    }
                    let mem_sl = opt_slice(members, nmembers as usize);
                    let keep_sl = opt_slice_mut(keep, nmembers as usize);
                    let mut rctx = RouteProbeCtx {
                        edits,
                        pcur: ptr::null_mut(),
                    };
                    crate::pg_result(rel.cast(), || {
                        let mut eb = SiftErrBuf::default();
                        for (i, &mem) in mem_sl.iter().enumerate() {
                            if schanged.binary_search(&mem).is_ok() {
                                let mut hit = false;
                                let st = route_edited_owns_cb(
                                    (&raw mut rctx).cast(),
                                    mem,
                                    skeys.as_ptr(),
                                    skeys.len() as u32,
                                    &mut hit,
                                    &mut eb,
                                );
                                if !st.is_ok() {
                                    return Err(crate::err_of(st, "route edited probe failed"));
                                }
                                keep_sl[i] = hit;
                            }
                        }
                        Ok(())
                    });
                }
                if !handled_cached {
                    let mut pcur = CSiftScopePck2Cursor::default();
                    sift_scope_pck2_cursor_open(&mut pcur, (&raw const (*m).pair_ckpt_v2).cast());
                    let mut rctx = RouteProbeCtx {
                        edits,
                        pcur: &mut pcur,
                    };
                    crate::pg_result(rel.cast(), || {
                        sift_rs_f2b_route_probe_members(
                            opt_slice(keys, nkeys as usize),
                            opt_slice(changed, nchanged as usize),
                            opt_slice(members, nmembers as usize),
                            (&raw mut rctx).cast(),
                            route_edited_owns_cb,
                            route_ckpt_lookup_cb,
                            opt_slice_mut(keep, nmembers as usize),
                        )
                    });
                    sift_scope_pck2_cursor_close(&mut pcur);
                }
                if !edits.is_null() {
                    let mut eb = SiftErrBuf::default();
                    let _ = crate::status_of(&mut eb, sift_rs_f2a_spm_free(edits));
                }
                ok = true;
            },
        );
    }
    ok
}
pub unsafe fn sift_f2_scope_build_member_router_storage(
    storage_ptr: *const CSiftScopeStorage,
    ord: i32,
    snap: *mut sift_abi::HostSnap,
    members: *const i64,
    nmembers: u32,
    mcxt: *mut sift_abi::HostMemCtx,
) -> *mut CScopeRouter {
    unsafe {
        build_router_with(
            storage_ptr,
            ord,
            snap,
            mcxt,
            |st, store, plan, slot, m, mask| {
                let rel = (*st).base;
                let mut cfg = CScopeCfgFull::default();
                sift_f2s_storage_cfg(st, store, ord, &mut cfg);
                let schema = crate::f2::preagg::views::PreaggSchemaView::new(&*(*store).schema);
                if ((*m).pair_ckpt_v2.len == 0 && (*m).member_keys.len == 0)
                    || ((*m).hdr.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_CODED_MEM)) != 0
                    || schema
                        .col_i32(cfg.member_leaf)
                        .is_none_or(|col| col.store != SIFT_COLS_INT)
                    || !sift_f2s_route_deltas_clear(
                        rel.cast(),
                        store,
                        &cfg,
                        false,
                        (*plan).manifest_version,
                    )
                {
                    return false;
                }
                let (mut keys, mut keyless) = (ptr::null_mut::<i64>(), ptr::null_mut::<i64>());
                let (mut nkeys, mut nkeyless) = (0u32, 0u32);
                let mut multi = [0u64; 5];
                let mut routed_cached = false;
                if (*m).pair_ckpt_v2.len > 0 {
                    let pck2_sec = (&raw const (*m).pair_ckpt_v2).cast();
                    crate::pg_result(rel.cast(), || {
                        routed_cached = with_slot_pck2_cache(slot, |cache| {
                            cache.route_members_keys(
                                pck2_sec,
                                opt_slice(members, nmembers as usize),
                                &mut keys,
                                &mut nkeys,
                                multi.as_mut_ptr().cast(),
                                &mut keyless,
                                &mut nkeyless,
                            )
                        })?;
                        Ok(())
                    });
                }
                if !routed_cached {
                    sift_scope_route_members_keys(
                        m.cast(),
                        members,
                        nmembers,
                        &mut keys,
                        &mut nkeys,
                        multi.as_mut_ptr().cast(),
                        &mut keyless,
                        &mut nkeyless,
                    );
                }
                if nkeyless == 0 {
                    sift_scope_rmask_members(&*m, keys, nkeys, ptr::null(), 0, ptr::null(), mask);
                } else {
                    let mut heap = ptr::null_mut();
                    let p = named_parts_open(rel.cast(), store, plan, m, &cfg, snap, &mut heap);
                    if p.is_null() {
                        return false;
                    }
                    let src = CScopeGranSourceFull {
                        arg: p.cast(),
                        head: (member_head as *const u8).cast(),
                        cube: ptr::null(),
                        tail_ring: ptr::null(),
                        rows: ptr::null(),
                        runs: ptr::null(),
                        member_mask: ptr::null(),
                        part_preagg: ptr::null(),
                    };
                    sift_scope_rmask_members(&*m, keys, nkeys, keyless, nkeyless, &src, mask);
                    if heap != rel.cast() {
                        sift_pg_w4_table_close_nolock(heap.cast());
                    }
                }
                if !sift_rs_f2b_route_mask_worth(mask.kept, mask.n) {
                    return false;
                }
                #[repr(C)]
                struct MultiHdr {
                    _head: [u8; 24],
                    n: u32,
                }
                const _: () = assert!(core::mem::offset_of!(MultiHdr, n) == 24);
                let nmulti =
                    core::ptr::read_unaligned(&raw const (*multi.as_ptr().cast::<MultiHdr>()).n);
                if nmulti > 0 {
                    sift_scope_member_mask_multi(
                        m,
                        keys,
                        nkeys,
                        multi.as_ptr().cast(),
                        (mask as *mut SiftScopeReadMaskC).cast(),
                    );
                }
                sift_rs_f2b_route_mask_worth(mask.kept, mask.n)
            },
        )
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_member_router(
    rel: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    preds: *const CColPred,
    npreds: i32,
    mcxt: *mut sift_abi::HostMemCtx,
) -> *mut CScopeRouter {
    if !unsafe { sift_pg_w5b_scope_ops_readable(rel) } {
        return ptr::null_mut();
    }
    let mut store_raw = ptr::null_mut();
    unsafe { crate::pg_result(rel, || sift_pg_f2_store_open(rel, &mut store_raw)) };
    let nscopes = unsafe { sift_f2s_nscopes(store_raw) };
    let st = CSiftScopeStorage::new(rel.cast(), rel.cast());
    for i in 0..npreds.max(0) as usize {
        let pred = unsafe { &*preds.add(i) };
        if pred.op != SIFT_COL_CMP_IN as i32 {
            continue;
        }
        for ord in 0..nscopes {
            if !unsafe { sift_f2s_supported(rel.cast(), store_raw, ord) } {
                continue;
            }
            let mut cfg = CScopeCfgFull::default();
            unsafe { sift_f2s_cfg(rel, store_raw, ord, (&raw mut cfg).cast()) };
            if cfg.member_leaf != pred.col {
                continue;
            }
            let nv = pred.nvals.max(0) as usize;
            let (mut members, mut nm) = (ptr::null_mut::<i64>(), 0u32);
            let collect_res = {
                let vals: Vec<i64> = (0..nv)
                    .map(|v| unsafe { (*pred.vals.add(v).cast::<CColVal>()).v as i64 })
                    .collect();
                let nulls: Vec<bool> = (0..nv)
                    .map(|v| unsafe { (*pred.vals.add(v).cast::<CColVal>()).isnull })
                    .collect();
                sift_rs_f2b_route_collect_members(
                    vals.as_slice(),
                    nulls.as_slice(),
                    &mut members,
                    &mut nm,
                )
            };
            unsafe {
                crate::pg_result(rel, || collect_res);
            }
            let r = unsafe {
                sift_f2_scope_build_member_router_storage(&st, ord, snap, members, nm, mcxt)
            };
            if !members.is_null() {
                unsafe { sift_host_free(members) };
            }
            if !r.is_null() {
                return r;
            }
        }
    }
    ptr::null_mut()
}
