use super::super::INVALID_BLOCK_NUMBER;
use super::super::absorb_rt::sift_pg_f2_store_open;
use super::super::caches::CSiftScopeSpan;
use super::super::cur_rt::{PairJournal, sift_f2s_route_deltas_clear};
use super::super::mem_replace::sift_f2s_mem_leaf;
use super::super::open::sift_f2s_storage_cfg;
use super::super::pg_leaf::sift_host_current_mcxt;
use super::super::route_members::{CheckpointCursor, RoutedMembers, route_members_keys, sift_rs_f2b_member_mask_multi};
use super::super::route_reader::{
    CSiftScopeRoutePart, sift_rs_f2b_i64_in_sorted, sift_rs_f2b_route_mask_worth, sift_rs_f2b_route_sort_parts,
    sift_rs_f2b_route_time_safe,
};
use super::super::scan_storage::CSiftScopeStorage;
use super::super::slot_abi::CPlanSnapshot;
use super::super::twohop_rt::probe_edited;
use super::*;

use crate::f2::cube::abi::SiftScopeGranSourceC;
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopeOwnersC, SiftScopePairMapC, SiftScopeReadMaskC};
use crate::f2::cube::mask::sift_rmask_want_span;
use crate::f2::cube::pairmap::{sift_rs_f2a_spm_free, sift_rs_f2a_spm_next, sift_rs_f2a_spm_owners};
use crate::host::sift_scope_router_wants_part;
use crate::scope::store::cfg::api::sift_f2s_cfg;
use crate::scope::store::cfg::maps::{sift_f2s_nscopes, sift_f2s_supported};
use crate::scope::store::cfg::structs::{CF2Store, CScopeCfgFull};
use crate::scope::store::pg::{sift_pg_w5b_f2_rel_time_info, sift_pg_w5b_scope_ops_readable};
use crate::scope::store::rt::scope_part_at;
use core::mem::size_of;
use core::ptr;
use sift_abi::col::{SIFT_COL_CMP_IN, SIFT_COLS_INT};
use sift_abi::{HostRel, SiftStatus};
use sift_f2_scope_store::over_exec::probe_members_against_keys;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::frame::pg_rs_call;
pub(super) fn router_of(
    rel: &HostRel,
    m: &SiftScopeMetaC,
    mask: &SiftScopeReadMaskC,
    plan: &CPlanSnapshot,
) -> *mut CScopeRouter {
    let mut r_ptr: *mut CScopeRouter = ptr::null_mut();
    unsafe {
        pg_rs_call(rel.as_ptr(), |eb| {
            r_ptr = crate::f2::scope::store::common::host_alloc_cur(size_of::<CScopeRouter>(), true, eb).cast();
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
        for e in 0..mv.hdr().nparts {
            let pp = scope_part_at(m, e);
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
        sift_rs_f2b_route_sort_parts(sift_pg_base::guard::opt_slice_mut(r.parts, r.nparts as usize));
        let plan_v = crate::f2::preagg::views::PlanSnapshotView::new(plan);
        let partitions = plan_v.partitions();
        for (i, pe) in partitions.iter().enumerate() {
            if sift_pg_w5b_part_l0_head(Some(rel), core::ptr::from_ref(pe).cast()) != INVALID_BLOCK_NUMBER {
                r.parts_touched += 1;
            }
            let _ = crate::pg_result_val(Some(rel), || {
                plan_v.visit_parts(&*rel.as_ptr(), i, |pd| {
                    if sift_scope_router_wants_part(
                        r_ptr.cast::<sift_pg_f2_storage::storage::cube::scope::SiftScopeRouter>().as_ref(),
                        pd.part_gen,
                    ) {
                        r.parts_touched += 1;
                    }
                    core::ops::ControlFlow::Continue::<()>(())
                })
            });
        }
    }
    r_ptr
}
pub(super) fn build_router_with(
    storage_ptr: &CSiftScopeStorage,
    ord: i32,
    snap: Option<&sift_abi::HostSnap>,
    mcxt: &sift_abi::HostMemCtx,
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
            snap.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
            mcxt.as_ptr(),
            c"sift scope router",
            |st, store, plan, slot, meta| {
                let mut mask = SiftScopeReadMaskC::default();
                if mask_fn(st, store, plan, slot, meta, &mut mask) {
                    let bytes = (u64::from(mask.n).div_ceil(64).max(1) as usize) * 8;
                    let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mcxt.as_ptr());
                    let mut cp: *mut u64 = ptr::null_mut();
                    pg_rs_call((*st).base.cast(), |eb| {
                        cp = crate::f2::scope::store::common::host_alloc_cur(bytes, false, eb).cast();
                        if cp.is_null() {
                            return SiftStatus::ErrOom;
                        }
                        if !mask.want.is_null() {
                            sift_pg_base::guard::copy_opt(mask.want.cast::<u8>(), cp.cast(), bytes);
                        }
                        SiftStatus::Ok
                    });
                    mask.want = cp;
                    out = router_of(
                        sift_pg_base::pg::held((*st).base.cast::<sift_abi::HostRel>()),
                        &*meta,
                        &mask,
                        &*plan,
                    );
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
crate::scope::store::pg::pg_safe_fns! {
    pub sift_f2_scope_build_router_storage(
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
) -> *mut CScopeRouter => {
        build_router_with(
            &*storage_ptr,
            ord,
            snap.cast::<sift_abi::HostSnap>().as_ref(),
            sift_pg_base::pg::context(mcxt),
            |st, store, plan, _slot, m, mask| {
                let rel = (*st).base;
                let all = CSiftScopeSpan { lo: 0, hi: 0, all: true, hi_open: false, pad: [0; 6] };
                let mut span = span_ptr;
                let mut cfg = CScopeCfgFull::default();
                sift_f2s_storage_cfg(&*st, &*store, ord, &mut cfg);
                if !(*span).all {
                    let (mut slot, mut unit) = (0i32, 1i64);
                    let safe = if sift_pg_w5b_f2_rel_time_info(
                        sift_pg_base::pg::held(rel.cast::<sift_abi::HostRel>()),
                        &mut slot,
                        &mut unit,
                    ) {
                        if unit == 1 {
                            true
                        } else {
                            let flag = if slot == 0 { SIFT_PARTENTRY_HAS_TIME0 } else { SIFT_PARTENTRY_HAS_TIME1 };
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
                if !sift_f2s_route_deltas_clear(
                    sift_pg_base::pg::held(rel.cast::<sift_abi::HostRel>()),
                    &*store,
                    &cfg,
                    !(*span).all,
                    (*plan).manifest_version,
                ) {
                    return false;
                }
                let journal = PairJournal::new(&*(*st).summaries.cast(), ord, &*m, &*snap);
                let Some((changed, nchanged)) = journal.edits(opt_slice(keys, nkeys as usize), km.as_mut()) else {
                    return false;
                };
                if nchanged == 0 {
                    sift_scope_rmask_build(&*m, opt_slice(keys, nkeys as usize), None, span.cast(), mask);
                } else {
                    let schema = crate::f2::preagg::views::PreaggSchemaView::new(&*(*store).schema);
                    if schema.col_i32(cfg.member_leaf).is_some_and(|col| sift_f2s_mem_leaf(col)) {
                        return false;
                    }
                    let Some((p, _fact)) = named_parts_open(&*rel, &mut *store, &*plan, &*m, &cfg, &*snap) else {
                        return false;
                    };
                    sift_f2s_read_mask(
                        &*p,
                        &*m,
                        opt_slice(keys, nkeys as usize),
                        opt_slice(changed, nchanged as usize),
                        &*span,
                        mask,
                    );
                }
                sift_rs_f2b_route_mask_worth(mask.kept, mask.n)
            },
        )
    };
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
crate::scope::store::pg::pg_safe_fns! {
    pub sift_f2_scope_build_router(
    SiftF2ScopeBuildRouterArgs { rel, ord, snap, keys, nkeys, km, span, mcxt }: SiftF2ScopeBuildRouterArgs,
) -> *mut CScopeRouter => {
        let st = CSiftScopeStorage::new(&*rel, &*rel);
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
    };
}
crate::scope::store::pg::pg_safe_fns! {
    edited_owns(edits: Option<&SiftScopePairMapC>, mem: i64, keys: &[i64]) -> Result<bool, sift_host::SiftError> => { let edits = edits.ok_or_else(|| sift_host::SiftError::invariant("changed member without pair edits"))?; let mut it = SiftScopeOwnersC::default(); { sift_rs_f2a_spm_owners(edits, mem, &mut it)?; loop { let (mut ord, mut has) = (0, false); sift_rs_f2a_spm_next(&mut it, &mut ord, &mut has)?; if !has { return Ok(false); } if sift_rs_f2b_i64_in_sorted(keys, *edits.scope_keys.add(ord as usize)) { return Ok(true); } } } };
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
crate::scope::store::pg::pg_safe_fns! {
    pub sift_f2_scope_probe_members(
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
) -> bool => {
        if nkeys == 0 || nmembers == 0 {
            if nmembers > 0 {
                {
                    sift_pg_base::guard::opt_slice_mut(keep.cast::<u8>(), nmembers as usize).fill(0)
                };
            }
            return true;
        }
        let mut ok = false;
        let cur_cx = sift_host_current_mcxt();
        {
            with_scope_meta(
                &*storage_ptr,
                ord,
                snap,
                cur_cx,
                c"sift scope probe members",
                |st, store, plan, slot, m| {
                    if (*m).pair_ckpt_v2.len() == 0 {
                        return;
                    }
                    let rel = (*st).base;
                    let mut cfg = CScopeCfgFull::default();
                    sift_f2s_storage_cfg(&*st, &*store, ord, &mut cfg);
                    let journal = PairJournal::new(&*(*st).summaries.cast(), ord, &*m, &*snap);
                    let Some((changed, nchanged)) = journal.edits(opt_slice(keys, nkeys as usize), None) else {
                        return;
                    };
                    let mut edits: *mut SiftScopePairMapC = ptr::null_mut();
                    if nchanged > 0 {
                        let schema = crate::f2::preagg::views::PreaggSchemaView::new(&*(*store).schema);
                        if schema.col_i32(cfg.member_leaf).is_some_and(|col| sift_f2s_mem_leaf(col)) {
                            return;
                        }
                        let Some((p, _fact)) =
                            named_parts_open(&*rel, &mut *store, &*plan, &*m, &cfg, sift_pg_base::pg::held(snap))
                        else {
                            return;
                        };
                        (*p).pair_changed.set(changed, nchanged);
                        edits = crate::pg_result_val(rel.cast::<sift_abi::HostRel>().as_ref(), || {
                            (*p).read_keys(opt_slice(keys, nkeys as usize))?;
                            probe_edited(&*p)
                        });
                        if edits.is_null() {
                            return;
                        }
                    }
                    let mut handled_cached = false;
                    let pck2_sec = (*m).pair_ckpt_v2.get();
                    crate::pg_result(rel.cast(), || {
                        handled_cached = with_slot_pck2_cache(slot.as_mut(), |cache| {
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

                        crate::pg_result(rel.cast(), || {
                            for (i, &mem) in mem_sl.iter().enumerate() {
                                if schanged.binary_search(&mem).is_ok() {
                                    keep_sl[i] = edited_owns(edits.as_ref(), mem, &skeys)?;
                                }
                            }
                            Ok(())
                        });
                    }
                    if !handled_cached {
                        crate::pg_result(rel.cast(), || {
                            let mut cursor = CheckpointCursor::open(pck2_sec)?;
                            let mut buf = vec![0i64; 64];
                            let hits = probe_members_against_keys(
                                opt_slice(keys, nkeys as usize),
                                opt_slice(changed, nchanged as usize),
                                opt_slice(members, nmembers as usize),
                                |mem, ks| edited_owns(edits.as_ref(), mem, ks),
                                |mem, ks| {
                                    Ok(cursor.keys(mem, &mut buf)?.iter().any(|key| ks.binary_search(key).is_ok()))
                                },
                            )?;
                            opt_slice_mut(keep, nmembers as usize).copy_from_slice(&hits);
                            Ok(())
                        });
                    }
                    if !edits.is_null() {
                        crate::pg_result(rel.cast(), || sift_rs_f2a_spm_free(edits));
                    }
                    ok = true;
                },
            );
        }
        ok
    };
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
            &*storage_ptr,
            ord,
            snap.cast::<sift_abi::HostSnap>().as_ref(),
            sift_pg_base::pg::context(mcxt),
            |st, store, plan, slot, m, mask| {
                let rel = (*st).base;
                let mut cfg = CScopeCfgFull::default();
                sift_f2s_storage_cfg(&*st, &*store, ord, &mut cfg);
                let schema = crate::f2::preagg::views::PreaggSchemaView::new(&*(*store).schema);
                if ((*m).pair_ckpt_v2.len() == 0 && (*m).member_keys.len() == 0)
                    || ((*m).hdr.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_CODED_MEM)) != 0
                    || schema.col_i32(cfg.member_leaf).is_none_or(|col| col.store != SIFT_COLS_INT)
                    || !sift_f2s_route_deltas_clear(
                        sift_pg_base::pg::held(rel.cast::<sift_abi::HostRel>()),
                        &*store,
                        &cfg,
                        false,
                        (*plan).manifest_version,
                    )
                {
                    return false;
                }
                let members = opt_slice(members, nmembers as usize);
                let RoutedMembers { keys, nkeys, keyless, nkeyless, multi } =
                    crate::pg_result_val(rel.cast::<sift_abi::HostRel>().as_ref(), || {
                        let mut routed = None;
                        if (*m).pair_ckpt_v2.len() > 0 {
                            let sec = (*m).pair_ckpt_v2.get();
                            with_slot_pck2_cache(slot.as_mut(), |cache| {
                                routed = Some(cache.route_members_keys(sec, members)?);
                                Ok(())
                            })?;
                        }
                        routed.map_or_else(|| route_members_keys(&*m, members), Ok)
                    });
                if nkeyless == 0 {
                    sift_scope_rmask_members(&*m, opt_slice(keys, nkeys as usize), None, mask);
                } else {
                    let Some((p, _fact)) = named_parts_open(&*rel, &mut *store, &*plan, &*m, &cfg, &*snap) else {
                        return false;
                    };
                    let src = SiftScopeGranSourceC::new(&*p, &MEMBER_ZONES);
                    sift_scope_rmask_members(
                        &*m,
                        opt_slice(keys, nkeys as usize),
                        Some((opt_slice(keyless, nkeyless as usize), &src)),
                        mask,
                    );
                }
                if !sift_rs_f2b_route_mask_worth(mask.kept, mask.n) {
                    return false;
                }
                if multi.nmulti > 0 {
                    crate::pg_result(rel.cast(), || {
                        sift_rs_f2b_member_mask_multi(&*m, opt_slice(keys, nkeys as usize), &multi, mask)
                    });
                }
                sift_rs_f2b_route_mask_worth(mask.kept, mask.n)
            },
        )
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_scope_member_router(
    rel: Option<&HostRel>,
    snap: Option<&sift_abi::HostSnap>,
    preds: Option<&CColPred>,
    npreds: i32,
    mcxt: Option<&sift_abi::HostMemCtx>,
) -> *mut CScopeRouter {
    let (Some(rel), Some(snap), Some(mcxt)) = (rel, snap, mcxt) else {
        return ptr::null_mut();
    };
    let rel = rel.as_ptr();
    let snap = snap.as_ptr();
    let preds = preds.map_or(ptr::null(), ptr::from_ref);
    let mcxt = mcxt.as_ptr();
    unsafe {
        if !sift_pg_w5b_scope_ops_readable(rel) {
            return ptr::null_mut();
        }
        let mut store_raw = ptr::null_mut();
        crate::pg_result(rel, || sift_pg_f2_store_open(rel.cast::<sift_abi::HostRel>().as_ref(), &mut store_raw));
        let (nscopes, st) = (sift_f2s_nscopes(&*store_raw.cast()), CSiftScopeStorage::new(&*rel, &*rel));
        for i in 0..npreds.max(0) as usize {
            let pred = &*preds.add(i);
            if pred.op != SIFT_COL_CMP_IN as i32 {
                continue;
            }
            for ord in 0..nscopes {
                if !sift_f2s_supported(&*store_raw.cast(), ord) {
                    continue;
                }
                let mut cfg = CScopeCfgFull::default();
                sift_f2s_cfg(&*rel, &*store_raw.cast(), ord, &mut cfg);
                if cfg.member_leaf != pred.col {
                    continue;
                }
                let nv = pred.nvals.max(0) as usize;
                let mut members: Vec<i64> = (0..nv)
                    .filter_map(|i| {
                        let cell = &*pred.vals.add(i).cast::<CColVal>();
                        (!cell.isnull).then_some(cell.v as i64)
                    })
                    .collect();
                members.sort_unstable();
                members.dedup();
                let r = sift_f2_scope_build_member_router_storage(
                    &st,
                    ord,
                    snap,
                    members.as_ptr(),
                    members.len() as u32,
                    mcxt,
                );
                if !r.is_null() {
                    return r;
                }
            }
        }
        ptr::null_mut()
    }
}
