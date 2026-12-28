mod args;
use super::INVALID_BLOCK_NUMBER;
use super::added_rows::CSiftF2ScopeAdded;
use super::caches::CSiftScopeSpan;
use super::map_cells::{SiftRsF2bGranuleCellsArgs, sift_rs_f2b_granule_cells};
use super::pg_leaf::sift_pg_mcxt_switch;
use super::structs::{CScopeHandle, CScopeParts, CScopeRowSet};
use crate::f2::cube::abi::{
    SiftMeasMaskC, SiftScopeCubeAccC, SiftScopeDeltaStatsC, SiftScopeDirtyC, SiftScopeEditC,
    SiftScopeL2RootC, SiftScopeNeedMaskC, SiftScopePairMapC, SiftScopeQueryNeedsC, SiftScopeSpanC,
};
use crate::f2::cube::cube::{
    sift_rs_f2a_scube_init, sift_rs_f2a_scube_merge, sift_scube_dset_ids, sift_scube_free,
};
use crate::f2::cube::dayblock::sift_scube_flatten_leaves;
use crate::f2::cube::delta::{
    SiftRsF2aScopeObjectCubeLiveArgs, sift_rs_f2a_scope_months_live,
    sift_rs_f2a_scope_object_cube_live,
};
use crate::f2::cube::ent_month_day::{
    SiftRsF2aScopeEntityMonthDayPresenceArgs, sift_rs_f2a_scope_entity_month_day_presence,
};
use crate::f2::cube::object::{
    sift_rs_f2a_scope_key_cube_mask_stored, sift_rs_f2a_scope_key_dayrange_cube_stored,
    sift_rs_f2a_scope_key_year_cube_mask_stored, sift_rs_f2a_scope_l2_find_ord,
    sift_rs_f2a_scope_root_ordinal,
};
use crate::f2::cube::object_excl::{
    sift_rs_f2a_scope_excl_cube_mask_stored, sift_rs_f2a_scope_excl_dayrange_cube_stored,
    sift_rs_f2a_scope_excl_year_cube_mask_stored,
};
use crate::f2::cube::overlay::{
    SiftRsF2aScopeOverlayClassifyArgs, SiftRsF2aScopeOverlayKeyCubeArgs,
    SiftRsF2aScopeOverlaySliceArgs, sift_rs_f2a_scope_overlay_classify,
    sift_rs_f2a_scope_overlay_key_cube, sift_rs_f2a_scope_overlay_slice, sift_scope_edit_free,
};
use crate::scope::store::delta::rt::{
    SIFT_F2S_SRC_CACHED_SLAB, SIFT_F2S_SRC_PART, SIFT_SMETA_EM_DAY_MASKS, SIFT_SMETA_ENTITY_MONTH,
    SiftPgF2KeySetBoundsArgs, SiftPgF2KeySetInArgs, SiftPgOverCachedSlabCellsArgs,
    SiftPgOverLiveCubeLookupArgs, sift_host_pg_mcxt_reset, sift_pg_call_added_cube,
    sift_pg_f2_key_set_bounds, sift_pg_f2_key_set_in, sift_pg_f2_rel_key_info,
    sift_pg_over_cached_slab_cells, sift_pg_over_live_cube_lookup, sift_pg_over_live_cube_store,
    sift_pg_over_pairs_get, sift_pg_rowbuf_copy_cells,
};
use crate::scope::store::delta::serve::CSiftScopeQueryNeeds;
use crate::scope::store::over::core::{
    CSiftF2ScopeCell, CSiftMeasMask, CSiftScopeNewest, CSiftScopeShape,
};
pub(crate) use args::{
    SiftF2bHookAddedCellsGroupArgs, SiftF2bHookAddedKeysetInfoArgs,
    SiftF2bHookAddedKeysetMemberApplyArgs, SiftF2bHookAddedKeysetTimeArgs,
    SiftF2bHookAddedTopRingInfoArgs, SiftF2bHookDeltaEmDayPresenceArgs, SiftF2bHookDeltaKeyCtxArgs,
    SiftF2bHookDeltaKeyCubeChangedArgs, SiftF2bHookDeltaKeyCubeUnchangedArgs,
    SiftF2bHookDeltaRangeMetaInfoArgs, SiftF2bHookDeltaReadPeriodCubeArgs,
    SiftF2bHookDeltaSliceCubeArgs,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_pg_base::zero::FromZeros;
unsafe fn merge_added_cube_opt(
    sc: &CScopeHandle,
    key: i64,
    span: CSiftScopeSpan,
    out_ptr: *mut SiftScopeCubeAccC,
    hv: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if sc.entity.added_cube.is_null() {
            return SiftStatus::Ok;
        }
        let (mut a, mut has_a) = (SiftScopeCubeAccC::default(), false);
        let st = sift_pg_call_added_cube(
            sc.entity.added_cube,
            sc.entity.arg,
            key,
            span,
            (&raw mut a).cast(),
            &mut has_a,
            err,
        );
        if st != SiftStatus::Ok || !has_a {
            return st;
        }
        if *hv {
            let st = sift_rs_f2a_scube_merge(out_ptr, &a, ptr::null(), err);
            sift_scube_free(&mut a);
            return st;
        }
        ptr::write(out_ptr, a);
        *hv = true;
        SiftStatus::Ok
    }
}
/* ---- 3. delta_serve & delta_range (100% pure Rust calling f2a_cube_ffi!) ---- */
pub(crate) unsafe fn sift_f2b_hook_delta_key_ctx(
    SiftF2bHookDeltaKeyCtxArgs {
        sc_ptr,
        key,
        sh,
        ue,
        ch,
        nch,
        ha,
        hr,
        rb,
        err,
    }: SiftF2bHookDeltaKeyCtxArgs<'_, '_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let sc = &*sc_ptr;
        let p = &*sc.entity.arg;
        let (rs, mut r) = (rb, ptr::null());
        let st = sift_rs_f2a_scope_l2_find_ord(&sc.meta, key, rs, ptr::null_mut(), &mut r, err);
        sift_pg_base::try_status!(st);
        *ch = sc.changed;
        *nch = sc.nchanged;
        if !p.key_edits.is_null() && p.nkey_edits > 0 {
            let edits =
                slice::from_raw_parts(p.key_edits.cast::<SiftScopeDirtyC>(), p.nkey_edits as usize);
            if let Ok(idx) = edits.binary_search_by_key(&key, |e| e.key) {
                *ch = edits[idx].members;
                *nch = edits[idx].nmembers;
            } else {
                *ch = ptr::null();
                *nch = 0;
            }
        }
        ptr::write(sh, (*p.sc).shape);
        *ue = p.meta_dual_excl && !p.meta_excl_covered;
        *ha = !sc.entity.added_cube.is_null();
        *hr = !r.is_null();
        if !r.is_null() && r != rs {
            *rs = *r;
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_f2b_hook_delta_key_cube_unchanged(
    sc_ptr: *mut CScopeHandle,
    rb: *const SiftScopeL2RootC,
    hr: bool,
    key: i64,
    qq_ptr: *const CSiftScopeQueryNeeds,
    out_ptr: *mut c_void,
    SiftF2bHookDeltaKeyCubeUnchangedArgs { ex, have, err }: SiftF2bHookDeltaKeyCubeUnchangedArgs<
        '_,
        '_,
        '_,
    >,
) -> SiftStatus {
    let (sc, qq) = unsafe { (&*sc_ptr, &*qq_ptr) };
    *ex = true;
    let span = crate::scope::store::over::core::span_month(qq.month);
    if !hr {
        if sc.entity.added_cube.is_null() {
            *have = false;
            return SiftStatus::Ok;
        }
        return unsafe {
            sift_pg_call_added_cube(
                sc.entity.added_cube,
                sc.entity.arg,
                key,
                span,
                out_ptr,
                have,
                err,
            )
        };
    }
    let mp = sc.entity.arg;
    let mut hv = false;
    let mut hit = false;
    crate::try_status!(unsafe {
        sift_pg_over_live_cube_lookup(SiftPgOverLiveCubeLookupArgs {
            p: mp,
            key,
            month: qq.month,
            ue: qq.unfiltered_excl,
            dist: qq.distinct,
            out: out_ptr,
            have: &mut hv,
            hit: &mut hit,
            err,
        })
    });
    if !hit {
        unsafe {
            let mut dstats = SiftScopeDeltaStatsC::default();
            crate::try_status!(sift_rs_f2a_scope_object_cube_live(
                SiftRsF2aScopeObjectCubeLiveArgs {
                    m: &sc.meta,
                    r: rb,
                    q: qq_ptr.cast::<SiftScopeQueryNeedsC>(),
                    e: (&raw const sc.entity).cast(),
                    out: out_ptr.cast::<SiftScopeCubeAccC>(),
                    st_out: &mut dstats,
                    has_out: &mut hv,
                    err
                }
            ));
            let is_exact = !dstats.aborted;
            *ex = is_exact;
            if is_exact
                && (dstats.node_descents > 0 || dstats.granule_scans > 0 || dstats.surgical > 0)
            {
                let store_p = if hv { out_ptr } else { ptr::null() };
                crate::try_status!(sift_pg_over_live_cube_store(
                    mp,
                    key,
                    qq.month,
                    qq.unfiltered_excl,
                    qq.distinct,
                    store_p,
                    err,
                ));
            }
        }
    }
    if !(*ex) {
        *have = false;
        return SiftStatus::Ok;
    }
    crate::try_status!(unsafe {
        merge_added_cube_opt(sc, key, span, out_ptr.cast(), &mut hv, err)
    });
    *have = hv;
    SiftStatus::Ok
}
pub(crate) unsafe fn sift_f2b_hook_delta_key_cube_changed(
    sc_ptr: *mut CScopeHandle,
    rb: *const SiftScopeL2RootC,
    hr: bool,
    key: i64,
    qq_ptr: *const CSiftScopeQueryNeeds,
    ch: *const i64,
    SiftF2bHookDeltaKeyCubeChangedArgs {
        nch,
        out_ptr,
        ex,
        have,
        err,
    }: SiftF2bHookDeltaKeyCubeChangedArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let sc = &*sc_ptr;
        let sh = (*(*sc.entity.arg).sc).shape;
        let r_ptr = if hr { rb } else { ptr::null() };
        let mut ed = SiftScopeEditC::default();
        crate::try_status!(sift_rs_f2a_scope_overlay_classify(
            SiftRsF2aScopeOverlayClassifyArgs {
                m: (&raw const sc.meta),
                r: r_ptr,
                key,
                e: (&raw const sc.entity).cast(),
                changed: ch,
                kept: ptr::null(),
                n: nch,
                out: &mut ed,
                err
            }
        ));
        let mut has = false;
        let st = sift_rs_f2a_scope_overlay_key_cube(SiftRsF2aScopeOverlayKeyCubeArgs {
            m: (&raw const sc.meta),
            r: r_ptr,
            shape: sh,
            q: &*qq_ptr.cast::<SiftScopeQueryNeedsC>(),
            e: (&raw const sc.entity).cast(),
            ed: &ed,
            out: out_ptr.cast(),
            exact: ex,
            have_out: &mut has,
            err,
        });
        sift_scope_edit_free(&mut ed);
        sift_pg_base::try_status!(st);
        if !*ex {
            if has {
                sift_scube_free(out_ptr.cast());
            }
            *have = false;
            return SiftStatus::Ok;
        }
        if !has {
            crate::try_status!(sift_rs_f2a_scube_init(out_ptr.cast(), sh, err));
        }
        let mut hv_inited = true;
        crate::try_status!(merge_added_cube_opt(
            sc,
            key,
            crate::scope::store::over::core::span_month((*qq_ptr).month),
            out_ptr.cast(),
            &mut hv_inited,
            err,
        ));
        if (*out_ptr.cast::<SiftScopeCubeAccC>()).row_count > 0 {
            *have = true;
        } else {
            sift_scube_free(out_ptr.cast());
            *have = false;
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_f2b_hook_delta_slice_cube(
    SiftF2bHookDeltaSliceCubeArgs {
        sc_ptr,
        key,
        q_ptr,
        lo,
        hi,
        out_ptr,
        has,
        err,
    }: SiftF2bHookDeltaSliceCubeArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let sc = &*sc_ptr;
        let sh = (*(*sc.entity.arg).sc).shape;
        crate::try_status!(sift_rs_f2a_scube_init(out_ptr, sh, err));
        let (mut s_buf, mut r) = (SiftScopeL2RootC::default(), ptr::null());
        crate::try_status!(sift_rs_f2a_scope_l2_find_ord(
            &sc.meta,
            key,
            &mut s_buf,
            ptr::null_mut(),
            &mut r,
            err
        ));
        let span = SiftScopeSpanC {
            lo,
            hi,
            all: false,
            hi_open: false,
        };
        let mut read_n = 0u32;
        crate::try_status!(sift_rs_f2a_scope_overlay_slice(
            SiftRsF2aScopeOverlaySliceArgs {
                m: (&raw const sc.meta),
                r,
                key,
                q: q_ptr.cast::<SiftScopeQueryNeedsC>(),
                e: (&raw const sc.entity).cast(),
                changed: sc.changed,
                nchanged: sc.nchanged,
                span,
                acc: out_ptr,
                read_out: &mut read_n,
                err
            }
        ));
        let got = (*out_ptr).row_count > 0;
        *has = got;
        if !got {
            sift_scube_free(out_ptr);
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_f2b_hook_delta_months_live(
    sc_ptr: *mut CScopeHandle,
    key: i64,
    nch: &mut u32,
    ms: &mut *mut i32,
    nm: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sc = &*sc_ptr;
        *nch = sc.nchanged;
        *ms = ptr::null_mut();
        *nm = 0;
        if sc.nchanged != 0 {
            return SiftStatus::Ok;
        }
        let (mut s_buf, mut fb) = (SiftScopeL2RootC::default(), SiftScopeL2RootC::default());
        fb.scope_key = key;
        let mut r = ptr::null();
        crate::try_status!(sift_rs_f2a_scope_l2_find_ord(
            &sc.meta,
            key,
            &mut s_buf,
            ptr::null_mut(),
            &mut r,
            err
        ));
        let r_use = if r.is_null() { &fb } else { r };
        sift_rs_f2a_scope_months_live(&sc.meta, r_use, (&raw const sc.entity).cast(), ms, nm, err)
    }
}
pub(crate) unsafe fn sift_f2b_hook_delta_range_meta_info(
    SiftF2bHookDeltaRangeMetaInfoArgs {
        sc_ptr,
        ue,
        tl,
        hdb,
        wdd,
        nch,
        nse,
        ad,
        hly,
        hex,
        ha,
    }: SiftF2bHookDeltaRangeMetaInfoArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_, '_>,
) {
    unsafe {
        let sc = &*sc_ptr;
        let (p, m) = (&*sc.entity.arg, &sc.meta);
        *ue = p.meta_dual_excl && !p.meta_excl_covered;
        *tl = i32::from(m.hdr.time_leaf);
        *hdb = m.dayblocks.len > 0;
        *wdd = (m.hdr.flags & SIFT_SMETA_EM_DAY_MASKS) != 0
            && (m.hdr.flags & SIFT_SMETA_ENTITY_MONTH) != 0
            && m.entity_month.len > 0
            && !p.any_dirty
            && p.added.is_null()
            && (*p.sc).shape.ndsets > 0;
        *nch = sc.nchanged;
        *nse = p.need_summary_excl;
        *ad = p.any_dirty;
        *hly = m.l2_year.len > 0;
        *hex = m.excl.len > 0;
        *ha = !sc.entity.added_cube.is_null();
    }
}
pub(crate) unsafe fn sift_f2b_hook_delta_find_root_ord(
    sc_ptr: *mut CScopeHandle,
    key: i64,
    found: &mut bool,
    ord: &mut u32,
    rb: *mut SiftScopeL2RootC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sc = &*sc_ptr;
        let (rs, mut r_out) = (rb, ptr::null());
        crate::try_status!(sift_rs_f2a_scope_l2_find_ord(
            &sc.meta,
            key,
            rs,
            ptr::null_mut(),
            &mut r_out,
            err
        ));
        *found = !r_out.is_null();
        if !r_out.is_null() {
            if r_out != rs {
                *rs = *r_out;
            }
            return sift_rs_f2a_scope_root_ordinal(&sc.meta, rs, ord, err);
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_f2b_hook_delta_read_period_cube(
    SiftF2bHookDeltaReadPeriodCubeArgs {
        sc_ptr,
        kind,
        rb,
        ord,
        a,
        b,
        need,
        ue,
        hex,
        out_ptr,
        have,
        err,
    }: SiftF2bHookDeltaReadPeriodCubeArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let sc = &*sc_ptr;
        let m = &sc.meta;
        let m_v: *const crate::cube::abi::SiftScopeMetaC = (&raw const sc.meta);
        let need_c: SiftScopeNeedMaskC = ptr::read((&raw const need).cast());
        let mut ex = SiftScopeCubeAccC::default();
        let (mut hv, mut ge) = (false, false);
        let st = if kind == 0 {
            let s1 = sift_rs_f2a_scope_key_year_cube_mask_stored(
                m, ord, a, need_c, out_ptr, &mut hv, err,
            );
            if s1 == SiftStatus::Ok && ue && hex {
                sift_rs_f2a_scope_excl_year_cube_mask_stored(
                    m_v, ord, a, need_c, &mut ex, &mut ge, err,
                )
            } else {
                s1
            }
        } else if kind == 1 {
            let s1 =
                sift_rs_f2a_scope_key_cube_mask_stored(m, rb, a, need_c, out_ptr, &mut hv, err);
            if s1 == SiftStatus::Ok && ue && hex {
                sift_rs_f2a_scope_excl_cube_mask_stored(m_v, ord, a, need_c, &mut ex, &mut ge, err)
            } else {
                s1
            }
        } else {
            let s1 =
                sift_rs_f2a_scope_key_dayrange_cube_stored(m, ord, a, b, out_ptr, &mut hv, err);
            if s1 == SiftStatus::Ok && ue && hex {
                sift_rs_f2a_scope_excl_dayrange_cube_stored(m_v, ord, a, b, &mut ex, &mut ge, err)
            } else {
                s1
            }
        };
        sift_pg_base::try_status!(st);
        if hv {
            sift_scube_flatten_leaves(out_ptr);
        }
        if ge {
            sift_scube_flatten_leaves(&mut ex);
            if hv {
                let st = sift_rs_f2a_scube_merge(out_ptr, &ex, ptr::null(), err);
                sift_scube_free(&mut ex);
                sift_pg_base::try_status!(st);
            } else {
                ptr::write(out_ptr, ex);
                hv = true;
            }
        }
        *have = hv;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_f2b_hook_delta_dset_cand_ids(
    sc_ptr: *const CScopeHandle,
    cand_ptr: *const SiftScopeCubeAccC,
    out_ptr: *mut SiftScopeCubeAccC,
    ids: &mut *const i64,
    nent: &mut u32,
    d1m: &mut i32,
    ok: &mut bool,
) {
    unsafe {
        let sc = &*sc_ptr;
        let (p, cand) = (&*sc.entity.arg, &*cand_ptr);
        let d0 = cand.dset[0];
        let can_use =
            !(cand.shape.ndsets == 0 || d0.is_null() || { (*d0).overflow || (*d0).n > 512 });
        *ok = can_use;
        if !can_use {
            return;
        }
        let out = &mut *out_ptr;
        *ids = sift_scube_dset_ids(cand, 0, nent);
        out.shape.ndsets = (*p.sc).shape.ndsets;
        *d1m = if out.shape.ndsets >= 2 && sc.dset_filter_meas >= 0 {
            sc.dset_filter_meas
        } else {
            -1
        };
    }
}
pub(crate) unsafe fn sift_f2b_hook_delta_em_day_presence(
    SiftF2bHookDeltaEmDayPresenceArgs {
        sc_ptr,
        eid,
        d0,
        d1,
        ue,
        mm,
        ar,
        pr,
        sk,
        un,
        err,
    }: SiftF2bHookDeltaEmDayPresenceArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let sc = &*sc_ptr;
        let mm_c = SiftMeasMaskC { w: mm.w };
        let mut found = false;
        sift_rs_f2a_scope_entity_month_day_presence(SiftRsF2aScopeEntityMonthDayPresenceArgs {
            m: (&raw const sc.meta).cast(),
            entity_id: eid,
            day_lo: d0,
            day_hi: d1,
            include_live: true,
            include_excl: ue,
            meas_mask: mm_c,
            grp_masks: ptr::null(),
            ngrps: 0,
            any_row_out: ar,
            present_mask_out: pr.cast::<SiftMeasMaskC>(),
            skip_mask_out: sk.cast::<SiftMeasMaskC>(),
            unknown_out: un,
            ret_out: &mut found,
            err,
        })
    }
}
/* ---- 4. added_rows pure-Rust hooks ---- */
pub(crate) unsafe fn sift_f2b_hook_added_keyset_info(
    SiftF2bHookAddedKeysetInfoArgs {
        p_ptr,
        f,
        nk,
        kc0,
        tl,
        tu,
        ml,
        sp,
        cmp,
    }: SiftF2bHookAddedKeysetInfoArgs<'_, '_, '_, '_, '_, '_, '_>,
) {
    unsafe {
        let p = &*p_ptr;
        let sc = &*p.sc;
        let (mut nkey, mut col0) = (0i32, -1i32);
        sift_pg_f2_rel_key_info(f.cast(), &mut nkey, &mut col0);
        *nk = nkey;
        *kc0 = col0;
        *tl = sc.time_leaf;
        *tu = sc.time_unit;
        *ml = sc.member_leaf;
        *sp = p.added_span;
        *cmp = nkey > 0
            && col0 == sc.member_leaf
            && p.nfkeys > 0
            && p.nchanged == 0
            && sc.mem.is_null();
    }
}
pub(crate) unsafe fn sift_f2b_hook_added_keyset_time(
    SiftF2bHookAddedKeysetTimeArgs {
        p_ptr,
        f,
        tl,
        hlo,
        lo,
        hhi,
        hi,
        ks,
        ok,
        err,
    }: SiftF2bHookAddedKeysetTimeArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let rel = (*p_ptr).rel;
        sift_pg_f2_key_set_bounds(SiftPgF2KeySetBoundsArgs {
            rel,
            f: f.cast(),
            col: tl,
            hlo,
            lo,
            hhi,
            hi,
            ks: ks.cast(),
            ok_out: ok,
            err,
        })
    }
}
pub(crate) unsafe fn sift_f2b_hook_added_keyset_member_pm(
    p_ptr: *mut c_void,
    mr_ptr: *const c_void,
    nm: &mut u32,
    mids: &mut *const i64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *nm = 0;
        *mids = ptr::null();
        let p = &*p_ptr.cast::<CScopeParts>();
        let mut need =
            p.nadd > 0 || { super::query_rt::sift_f2b_hook_pend_need_mask(p_ptr.cast(), mr_ptr) };
        if !need {
            let mr_n = *mr_ptr.cast::<u8>().add(8).cast::<i32>();
            for tv in sift_pg_base::guard::opt_slice(p.tails, mr_n.max(0) as usize) {
                if tv.has_col_delta || tv.l0_head != INVALID_BLOCK_NUMBER {
                    need = true;
                    break;
                }
            }
        }
        let pm = if need {
            let mut pm_out = ptr::null_mut();
            crate::try_status!(sift_pg_over_pairs_get(p_ptr, &mut pm_out, err));
            pm_out.cast_const()
        } else {
            p.pm.cast::<SiftScopePairMapC>().cast_const()
        };
        if !pm.is_null() {
            let pmr = &*pm;
            if pmr.probe.is_null() && pmr.base.is_null() {
                *nm = pmr.nmembers;
                *mids = pmr.member_ids;
            }
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_f2b_hook_added_keyset_member_apply(
    SiftF2bHookAddedKeysetMemberApplyArgs {
        p_ptr,
        f,
        ml,
        use_in,
        vals,
        nvals,
        lo,
        hi,
        ks,
        any,
        err,
    }: SiftF2bHookAddedKeysetMemberApplyArgs<'_, '_>,
) -> SiftStatus {
    let rel = unsafe { (*p_ptr).rel };
    if use_in {
        let mut cv = Vec::with_capacity(nvals as usize);
        for i in 0..nvals as usize {
            cv.push(super::members_scan_rt::CColVal {
                v: unsafe { *vals.add(i) } as u64,
                len: 0,
                ..FromZeros::new_zeroed()
            });
        }
        unsafe {
            sift_pg_f2_key_set_in(SiftPgF2KeySetInArgs {
                rel,
                f: f.cast(),
                col: ml,
                vals: cv.as_ptr(),
                nvals,
                ks: ks.cast(),
                ok_out: any,
                err,
            })
        }
    } else {
        unsafe {
            sift_pg_f2_key_set_bounds(SiftPgF2KeySetBoundsArgs {
                rel,
                f: f.cast(),
                col: ml,
                hlo: true,
                lo,
                hhi: true,
                hi,
                ks: ks.cast(),
                ok_out: any,
                err,
            })
        }
    }
}
pub(crate) unsafe fn sift_f2b_hook_added_run_time_null(
    a_ptr: *const CScopeRowSet,
    r: u32,
    f: &mut u32,
    l: &mut u32,
    tn: &mut *const u8,
) {
    unsafe {
        let a = &*a_ptr;
        *f = *a.run_first.add(r as usize);
        *l = *a.run_first.add(r as usize + 1);
        *tn = a.time_null;
    }
}
pub(crate) unsafe fn sift_f2b_hook_added_keys_info(
    p: &CScopeParts,
    nke: &mut u32,
    st: &mut usize,
    ep: &mut *const u8,
    ank: &mut u32,
    kv: &mut *const i64,
    ko: &mut *const u32,
) {
    unsafe {
        *nke = p.nkey_edits;
        *st = size_of::<SiftScopeDirtyC>();
        *ep = p.key_edits.cast::<u8>();
        if p.added.is_null() {
            *ank = 0;
            *kv = ptr::null();
            *ko = ptr::null();
        } else {
            let a = &*p.added;
            *ank = a.nkeys;
            *kv = a.key_val;
            *ko = a.key_off;
        }
    }
}
pub(crate) unsafe fn sift_f2b_hook_added_top_ring_info(
    SiftF2bHookAddedTopRingInfoArgs {
        p,
        ring,
        nr,
        v,
        vn,
        rf,
        src,
        g,
        row,
    }: SiftF2bHookAddedTopRingInfoArgs<'_, '_, '_, '_, '_, '_, '_, '_>,
) {
    unsafe {
        let (a, nrings) = (&*p.added, (*p.sc).nrings);
        *nr = nrings;
        *v = ptr::null();
        *vn = ptr::null();
        if ring == 0 {
            *v = a.time;
            *vn = a.time_null;
        } else if ring > 0 && ring < nrings {
            *v = a.ring[(ring - 1) as usize];
            *vn = a.ring_null[(ring - 1) as usize];
        }
        *rf = a.run_first;
        *src = a.src;
        *g = a.g;
        *row = a.row;
    }
}
pub(crate) unsafe fn sift_f2b_hook_added_cells_group(
    SiftF2bHookAddedCellsGroupArgs {
        p_ptr,
        cx,
        out_cx,
        grp,
        cnt,
        rows,
        as_rows,
        leaves,
        nl,
        cells,
        err,
    }: SiftF2bHookAddedCellsGroupArgs<'_>,
) -> SiftStatus {
    unsafe {
        let (p, g0) = (&*p_ptr, &**grp);
        if (g0.src & SIFT_F2S_SRC_CACHED_SLAB) != 0 {
            let old = sift_pg_mcxt_switch(cx);
            let st = sift_pg_over_cached_slab_cells(SiftPgOverCachedSlabCellsArgs {
                p: p_ptr,
                cslab_idx: g0.src & !SIFT_F2S_SRC_CACHED_SLAB,
                grp,
                cnt,
                rows,
                leaves,
                nl,
                cells,
                out_cx,
                err,
            });
            let _ = sift_pg_mcxt_switch(old);
            let st2 = sift_host_pg_mcxt_reset(cx, err);
            return if st != SiftStatus::Ok { st } else { st2 };
        }
        if (g0.src & SIFT_F2S_SRC_PART) == 0 {
            let a = &*p.added;
            for &gq in sift_pg_base::guard::opt_slice(grp, cnt as usize) {
                let rb = *a.bufs.add((*gq).src as usize);
                let off = (gq.offset_from(rows) as usize) * (nl as usize);
                let dst = cells.add(off);
                let st = sift_pg_rowbuf_copy_cells(rb, (*gq).row as i32, leaves, nl, dst, err);
                sift_pg_base::try_status!(st);
            }
            return SiftStatus::Ok;
        }
        let mut pk: Vec<*const CSiftScopeNewest> = Vec::with_capacity(cnt as usize);
        for q in 0..(cnt as usize) {
            let idx = (*grp.add(q)).offset_from(rows) as usize;
            pk.push(as_rows.add(idx));
        }
        let slot_idx = (g0.src & !SIFT_F2S_SRC_PART) as usize;
        let slot_ptr = p.s.add(slot_idx);
        let old = sift_pg_mcxt_switch(cx);
        let st = crate::guard::run_ffi(err, || {
            sift_rs_f2b_granule_cells(SiftRsF2bGranuleCellsArgs {
                p: p_ptr,
                s: slot_ptr.cast(),
                g: g0.g,
                rows: pk.as_ptr(),
                nrows: cnt,
                base: as_rows,
                leaves,
                nleaves: nl,
                cells,
                out_cx,
            })
        });
        let _ = sift_pg_mcxt_switch(old);
        let st2 = sift_host_pg_mcxt_reset(cx, err);
        if st != SiftStatus::Ok { st } else { st2 }
    }
}
