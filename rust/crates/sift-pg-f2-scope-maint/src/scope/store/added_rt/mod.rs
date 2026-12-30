mod range_edits;
pub(crate) use self::range_edits::*;
use super::INVALID_BLOCK_NUMBER;
use super::added_rows::CSiftF2ScopeAdded;
use super::caches::CSiftScopeSpan;
use super::map_cells::sift_rs_f2b_granule_cells;
use super::pg_leaf::{sift_pg_mcxt_switch, sift_pg_rel_locator_hash};
use super::structs::{CScopeHandle, CScopeParts, CScopeRowSet};
use crate::f2::cube::abi::{
    SIFT_L2_PART_LOCAL, SIFT_SCOPE_META_VER_V3, SIFT_SMETA_NATIVE_V3, SiftMeasMaskC,
    SiftScopeCubeAccC, SiftScopeDeltaStatsC, SiftScopeDirtyC, SiftScopeEditC, SiftScopeL2RootC,
    SiftScopeNeedMaskC, SiftScopePairMapC, SiftScopeQueryNeedsC, SiftScopeSpanC,
};
use crate::f2::cube::cube::{
    sift_rs_f2a_scube_init, sift_rs_f2a_scube_merge, sift_scube_dset_ids, sift_scube_free,
};
use crate::f2::cube::dayblock::sift_scube_flatten_leaves;
use crate::f2::cube::delta::{sift_rs_f2a_scope_months_live, sift_rs_f2a_scope_object_cube_live};
use crate::f2::cube::ent_month_day::sift_rs_f2a_scope_entity_month_day_presence;
use crate::f2::cube::extrema::mm_or;
use crate::f2::cube::native_v3_read::query::{
    read_excl_month_range_stored, read_l2_month_range_stored, sift_rs_f2a_v3_excl_cube,
};
use crate::f2::cube::native_v3_read::{
    sift_rs_f2a_v3_dayrange_cube_with_root, sift_rs_f2a_v3_key_cube_needs,
};
use crate::f2::cube::object::query::{
    sift_rs_f2a_scope_key_dayrange_cube_mask_with_root,
    sift_rs_f2a_scope_key_year_cube_mask_with_root,
};
use crate::f2::cube::object::{
    sift_rs_f2a_scope_key_cube_mask_stored, sift_rs_f2a_scope_l2_find_ord,
};
use crate::f2::cube::object_excl::{
    sift_rs_f2a_scope_excl_cube_mask_stored, sift_rs_f2a_scope_excl_dayrange_cube_mask_stored,
    sift_rs_f2a_scope_excl_year_cube_mask_stored,
};
use crate::f2::cube::overlay::{
    sift_rs_f2a_scope_overlay_classify, sift_rs_f2a_scope_overlay_key_cube,
    sift_rs_f2a_scope_overlay_slice, sift_scope_edit_free,
};
use crate::scope::store::delta::rt::{
    SIFT_F2S_SRC_CACHED_SLAB, SIFT_F2S_SRC_PART, SIFT_SMETA_EM_DAY_MASKS, SIFT_SMETA_ENTITY_MONTH,
    sift_host_pg_mcxt_reset, sift_pg_call_added_cube, sift_pg_f2_key_set_bounds,
    sift_pg_f2_key_set_in, sift_pg_f2_rel_key_info, sift_pg_over_cached_slab_cells,
    sift_pg_over_live_cube_lookup, sift_pg_over_live_cube_store, sift_pg_over_pairs_get,
    sift_pg_rowbuf_copy_cells,
};
use crate::scope::store::delta::serve::CSiftScopeQueryNeeds;
use crate::scope::store::over::core::{
    CSiftF2ScopeCell, CSiftMeasMask, CSiftScopeNewest, CSiftScopeShape,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::{HostMemCtx, SiftStatus};
use sift_pg_base::zero::FromZeros;
unsafe fn merge_added_cube_opt(
    sc: &CScopeHandle,
    key: i64,
    span: CSiftScopeSpan,
    out_ptr: *mut SiftScopeCubeAccC,
    hv: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if sc.entity.added_cube.is_null() {
            return Ok(());
        }
        let (mut a, mut has_a) = (SiftScopeCubeAccC::default(), false);
        let st = sift_pg_call_added_cube(
            sc.entity.added_cube,
            sc.entity.arg,
            key,
            span,
            (&raw mut a).cast(),
            &mut has_a,
        );
        if st.is_err() || !has_a {
            return st;
        }
        if *hv {
            let st = sift_rs_f2a_scube_merge(out_ptr, &a, ptr::null());
            sift_scube_free(&mut a);
            return st;
        }
        ptr::write(out_ptr, a);
        *hv = true;
        Ok(())
    }
}
/* ---- 3. delta_serve & delta_range (100% pure Rust calling f2a_cube_ffi!) ---- */
pub(crate) unsafe fn sift_f2b_hook_delta_key_ctx(
    sc_ptr: *mut CScopeHandle,
    key: i64,
    sh: *mut CSiftScopeShape,
    ue: &mut bool,
    ch: &mut *const i64,
    nch: &mut u32,
    ha: &mut bool,
    hr: &mut bool,
    rb: *mut SiftScopeL2RootC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let sc = &*sc_ptr;
        let p = &*sc.entity.arg;
        let (rs, mut r) = (rb, ptr::null());
        let st = sift_rs_f2a_scope_l2_find_ord(&sc.meta, key, rs, ptr::null_mut(), &mut r);
        st?;
        *ch = sc.changed;
        *nch = sc.nchanged;
        if !p.key_edits.is_null() && p.nkey_edits > 0 {
            let edits = {
                let ptr: *const SiftScopeDirtyC = p.key_edits.cast();
                sift_pg_base::guard::opt_slice(ptr, p.nkey_edits as usize)
            };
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
        Ok(())
    }
}
pub(crate) unsafe fn sift_f2b_hook_delta_key_cube_unchanged(
    sc_ptr: *mut CScopeHandle,
    rb: *const SiftScopeL2RootC,
    hr: bool,
    key: i64,
    qq_ptr: *const CSiftScopeQueryNeeds,
    out_ptr: *mut c_void,
    ex: &mut bool,
    have: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let (sc, qq) = unsafe { (&*sc_ptr, &*qq_ptr) };
    *ex = true;
    let span = crate::scope::store::over::core::span_month(qq.month);
    if !hr {
        if sc.entity.added_cube.is_null() {
            *have = false;
            return Ok(());
        }
        return unsafe {
            sift_pg_call_added_cube(
                sc.entity.added_cube,
                sc.entity.arg,
                key,
                span,
                out_ptr,
                have,
            )
        };
    }
    let mp = sc.entity.arg;
    let mut hv = false;
    let mut hit = false;
    unsafe {
        sift_pg_over_live_cube_lookup(
            mp,
            key,
            qq.month,
            qq.unfiltered_excl,
            qq.distinct,
            out_ptr,
            &mut hv,
            &mut hit,
        )
    }?;
    if !hit {
        unsafe {
            let mut dstats = SiftScopeDeltaStatsC::default();
            sift_rs_f2a_scope_object_cube_live(
                &sc.meta,
                rb,
                qq_ptr.cast::<SiftScopeQueryNeedsC>(),
                (&raw const sc.entity).cast(),
                out_ptr.cast::<SiftScopeCubeAccC>(),
                &mut dstats,
                &mut hv,
            )?;
            let is_exact = !dstats.aborted;
            *ex = is_exact;
            if is_exact
                && (dstats.node_descents > 0 || dstats.granule_scans > 0 || dstats.surgical > 0)
            {
                let store_p = if hv { out_ptr } else { ptr::null() };
                sift_pg_over_live_cube_store(
                    mp,
                    key,
                    qq.month,
                    qq.unfiltered_excl,
                    qq.distinct,
                    store_p,
                )?;
            }
        }
    }
    if !(*ex) {
        *have = false;
        return Ok(());
    }
    unsafe { merge_added_cube_opt(sc, key, span, out_ptr.cast(), &mut hv) }?;
    *have = hv;
    Ok(())
}
pub(crate) unsafe fn sift_f2b_hook_delta_key_cube_changed(
    sc_ptr: *mut CScopeHandle,
    rb: *const SiftScopeL2RootC,
    hr: bool,
    key: i64,
    qq_ptr: *const CSiftScopeQueryNeeds,
    ch: *const i64,
    nch: u32,
    out_ptr: *mut u8,
    ex: &mut bool,
    have: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let sc = &*sc_ptr;
        let sh = (*(*sc.entity.arg).sc).shape;
        let r_ptr = if hr { rb } else { ptr::null() };
        let mut ed = SiftScopeEditC::default();
        sift_rs_f2a_scope_overlay_classify(
            (&raw const sc.meta),
            r_ptr,
            key,
            (&raw const sc.entity).cast(),
            ch,
            ptr::null(),
            nch,
            &mut ed,
        )?;
        let mut has = false;
        let st = sift_rs_f2a_scope_overlay_key_cube(
            (&raw const sc.meta),
            r_ptr,
            sh,
            &*qq_ptr.cast::<SiftScopeQueryNeedsC>(),
            (&raw const sc.entity).cast(),
            &ed,
            out_ptr.cast(),
            ex,
            &mut has,
        );
        sift_scope_edit_free(&mut ed);
        st?;
        if !*ex {
            if has {
                sift_scube_free(out_ptr.cast());
            }
            *have = false;
            return Ok(());
        }
        if !has {
            sift_rs_f2a_scube_init(out_ptr.cast(), sh)?;
        }
        let mut hv_inited = true;
        merge_added_cube_opt(
            sc,
            key,
            crate::scope::store::over::core::span_month((*qq_ptr).month),
            out_ptr.cast(),
            &mut hv_inited,
        )?;
        if (*out_ptr.cast::<SiftScopeCubeAccC>()).row_count > 0 {
            *have = true;
        } else {
            sift_scube_free(out_ptr.cast());
            *have = false;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_f2b_hook_delta_slice_cube(
    sc_ptr: *mut CScopeHandle,
    key: i64,
    q_ptr: *const CSiftScopeQueryNeeds,
    lo: i64,
    hi: i64,
    out_ptr: *mut SiftScopeCubeAccC,
    has: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let sc = &*sc_ptr;
        let sh = (*(*sc.entity.arg).sc).shape;
        sift_rs_f2a_scube_init(out_ptr, sh)?;
        let (mut s_buf, mut r) = (SiftScopeL2RootC::default(), ptr::null());
        sift_rs_f2a_scope_l2_find_ord(&sc.meta, key, &mut s_buf, ptr::null_mut(), &mut r)?;
        let span = SiftScopeSpanC {
            lo,
            hi,
            all: false,
            hi_open: false,
        };
        let mut read_n = 0u32;
        sift_rs_f2a_scope_overlay_slice(
            (&raw const sc.meta),
            r,
            key,
            q_ptr.cast::<SiftScopeQueryNeedsC>(),
            (&raw const sc.entity).cast(),
            sc.changed,
            sc.nchanged,
            span,
            out_ptr,
            &mut read_n,
        )?;
        let got = (*out_ptr).row_count > 0;
        *has = got;
        if !got {
            sift_scube_free(out_ptr);
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_f2b_hook_delta_months_live(
    sc_ptr: *mut CScopeHandle,
    key: i64,
    nch: &mut u32,
    ms: &mut *mut i32,
    nm: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let sc = &*sc_ptr;
        *nch = sc.nchanged;
        *ms = ptr::null_mut();
        *nm = 0;
        if sc.nchanged != 0 {
            return Ok(());
        }
        let (mut s_buf, mut fb) = (SiftScopeL2RootC::default(), SiftScopeL2RootC::default());
        fb.scope_key = key;
        let mut r = ptr::null();
        sift_rs_f2a_scope_l2_find_ord(&sc.meta, key, &mut s_buf, ptr::null_mut(), &mut r)?;
        let r_use = if r.is_null() { &fb } else { r };
        sift_rs_f2a_scope_months_live(&sc.meta, r_use, (&raw const sc.entity).cast(), ms, nm)
    }
}
pub(crate) unsafe fn sift_f2b_hook_delta_range_meta_info(
    sc_ptr: *const CScopeHandle,
    ue: &mut bool,
    tl: &mut i32,
    hdb: &mut bool,
    wdd: &mut bool,
    nch: &mut u32,
    nse: &mut bool,
    ad: &mut bool,
    hly: &mut bool,
    hex: &mut bool,
    ha: &mut bool,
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
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let sc = &*sc_ptr;
        let (rs, mut r_out) = (rb, ptr::null());
        sift_rs_f2a_scope_l2_find_ord(&sc.meta, key, rs, ord, &mut r_out)?;
        *found = !r_out.is_null();
        if !r_out.is_null() && r_out != rs {
            *rs = *r_out;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_f2b_hook_delta_read_period_cube(
    sc_ptr: *mut CScopeHandle,
    kind: i32,
    rb: *const SiftScopeL2RootC,
    ord: u32,
    a: i32,
    b: i32,
    need: super::hot_cache::CSiftScopeNeedMask,
    ue: bool,
    hex: bool,
    out_ptr: *mut SiftScopeCubeAccC,
    have: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let sc = &*sc_ptr;
        let m = &sc.meta;
        let m_v: *const crate::cube::abi::SiftScopeMetaC = (&raw const sc.meta);
        let need_c: SiftScopeNeedMaskC = ptr::read((&raw const need).cast());
        let is_pl = !rb.is_null()
            && m.hdr.version == SIFT_SCOPE_META_VER_V3
            && (m.hdr.flags & SIFT_SMETA_NATIVE_V3) != 0
            && ord < m.hdr.nkeys
            && ((*rb).flags & SIFT_L2_PART_LOCAL) != 0;
        let mut ex = SiftScopeCubeAccC::default();
        let (mut hv, mut ge) = (false, false);
        let st = if kind == 0 {
            let s1 = sift_rs_f2a_scope_key_year_cube_mask_with_root(
                m, rb, ord, a, need_c, out_ptr, &mut hv,
            );
            if s1.is_ok() && ue && hex {
                sift_rs_f2a_scope_excl_year_cube_mask_stored(m_v, ord, a, need_c, &mut ex, &mut ge)
            } else {
                s1
            }
        } else if kind == 1 {
            let s1 = if is_pl && m.delta_overlay.is_null() {
                sift_rs_f2a_v3_key_cube_needs(
                    m,
                    ord,
                    a,
                    need_c.distinct,
                    need_c.dim_bins,
                    out_ptr,
                    &mut hv,
                )
            } else {
                sift_rs_f2a_scope_key_cube_mask_stored(m, rb, a, need_c, out_ptr, &mut hv)
            };
            if s1.is_ok() && ue && hex {
                if is_pl {
                    sift_rs_f2a_v3_excl_cube(m_v, ord, a, need_c.distinct, &mut ex, &mut ge)
                } else {
                    sift_rs_f2a_scope_excl_cube_mask_stored(m_v, ord, a, need_c, &mut ex, &mut ge)
                }
            } else {
                s1
            }
        } else if kind == 3 {
            let s1 = read_l2_month_range_stored(m, rb, ord, a, b, need_c, out_ptr, &mut hv);
            if s1.is_ok() && ue && hex {
                read_excl_month_range_stored(m, is_pl, ord, a, b, need_c, &mut ex, &mut ge)
            } else {
                s1
            }
        } else {
            let s1 = sift_rs_f2a_scope_key_dayrange_cube_mask_with_root(
                m, rb, ord, a, b, need_c, out_ptr, &mut hv,
            );
            if s1.is_ok() && ue && hex {
                if is_pl {
                    sift_rs_f2a_v3_dayrange_cube_with_root(
                        m_v,
                        rb,
                        true,
                        a,
                        b,
                        mm_or(need_c.meas_mask, need_c.map_mask),
                        &mut ex,
                        &mut ge,
                    )
                } else {
                    sift_rs_f2a_scope_excl_dayrange_cube_mask_stored(
                        m_v, ord, a, b, need_c, &mut ex, &mut ge,
                    )
                }
            } else {
                s1
            }
        };
        st?;
        let flatten = !need.distinct && need.dset_mask == 0;
        if hv && flatten {
            sift_scube_flatten_leaves(out_ptr);
        }
        if ge {
            if flatten {
                sift_scube_flatten_leaves(&mut ex);
            }
            if hv {
                let st = sift_rs_f2a_scube_merge(out_ptr, &ex, ptr::null());
                sift_scube_free(&mut ex);
                st?;
            } else {
                ptr::write(out_ptr, ex);
                hv = true;
            }
        }
        *have = hv;
        Ok(())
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
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct EmDayMemoKey {
    pub rel_locator: CRelFileLocator,
    pub summary_locator: CRelFileLocator,
    pub ord: i32,
    pub meta_epoch: u64,
    pub max_part_gen: u64,
    pub sc_max_part_gen: u64,
    pub em_off: u64,
    pub em_len: u64,
    pub delta_base_gen: u64,
    pub has_delta_overlay: bool,
    pub ov_meta_epoch: u64,
    pub ov_max_part_gen: u64,
    pub ov_em_off: u64,
    pub ov_em_len: u64,
    pub w_dlo: i32,
    pub w_dhi: i32,
    pub ue: bool,
    pub meas_mask: [u64; 2],
}
pub(crate) unsafe fn sift_f2b_hook_delta_em_scope_key(
    sc_ptr: *const CScopeHandle,
    d0: i32,
    d1: i32,
    ue: bool,
    mm: CSiftMeasMask,
) -> (EmDayMemoKey, u32) {
    unsafe {
        let sc = &*sc_ptr;
        let m = &sc.meta;
        let mut rel_locator = CRelFileLocator::default();
        let mut relhash = 0u32;
        if !sc.rel.is_null() {
            sift_pg_rel_locator_hash(sc.rel, &mut rel_locator, &mut relhash);
        }
        let summary_locator = if !sc.entity.arg.is_null() && !(*sc.entity.arg).sc.is_null() {
            (*(*sc.entity.arg).sc).summary
        } else {
            CRelFileLocator::default()
        };
        let (has_delta_overlay, ov_meta_epoch, ov_max_part_gen, ov_em_off, ov_em_len) =
            if !m.delta_overlay.is_null() {
                let ov = &*m.delta_overlay;
                (
                    true,
                    ov.hdr.meta_epoch,
                    ov.hdr.max_part_gen,
                    ov.entity_month.off,
                    ov.entity_month.len,
                )
            } else {
                (false, 0, 0, 0, 0)
            };
        (
            EmDayMemoKey {
                rel_locator,
                summary_locator,
                ord: sc.ord,
                meta_epoch: m.hdr.meta_epoch,
                max_part_gen: m.hdr.max_part_gen,
                sc_max_part_gen: sc.max_part_gen,
                em_off: m.entity_month.off,
                em_len: m.entity_month.len,
                delta_base_gen: m.delta_base_gen,
                has_delta_overlay,
                ov_meta_epoch,
                ov_max_part_gen,
                ov_em_off,
                ov_em_len,
                w_dlo: d0,
                w_dhi: d1,
                ue,
                meas_mask: mm.w,
            },
            relhash,
        )
    }
}
pub(crate) unsafe fn sift_f2b_hook_delta_em_day_presence(
    sc_ptr: *const CScopeHandle,
    eid: i64,
    d0: i32,
    d1: i32,
    ue: bool,
    mm: CSiftMeasMask,
    ar: &mut bool,
    pr: *mut CSiftMeasMask,
    sk: *mut CSiftMeasMask,
    un: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let sc = &*sc_ptr;
        let mm_c = SiftMeasMaskC { w: mm.w };
        let mut found = false;
        sift_rs_f2a_scope_entity_month_day_presence(
            (&raw const sc.meta).cast(),
            eid,
            d0,
            d1,
            true,
            ue,
            mm_c,
            ptr::null(),
            0,
            ar,
            pr.cast::<SiftMeasMaskC>(),
            sk.cast::<SiftMeasMaskC>(),
            un,
            &mut found,
        )
    }
}
/* ---- 4. added_rows pure-Rust hooks ---- */
pub(crate) unsafe fn sift_f2b_hook_added_keyset_info(
    p_ptr: *const CScopeParts,
    f: *const u8,
    nk: &mut i32,
    kc0: &mut i32,
    tl: &mut i32,
    tu: &mut i64,
    ml: &mut i32,
    sp: &mut CSiftScopeSpan,
    cmp: &mut bool,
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
    p_ptr: *mut CScopeParts,
    f: *const u8,
    tl: i32,
    hlo: bool,
    lo: i64,
    hhi: bool,
    hi: i64,
    ks: *mut u8,
    ok: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let rel = (*p_ptr).rel;
        sift_pg_f2_key_set_bounds(rel, f.cast(), tl, hlo, lo, hhi, hi, ks.cast(), ok)
    }
}
pub(crate) unsafe fn sift_f2b_hook_added_keyset_member_pm(
    p_ptr: *mut c_void,
    mr_ptr: *const c_void,
    nm: &mut u32,
    mids: &mut *const i64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *nm = 0;
        *mids = ptr::null();
        let p = &*p_ptr.cast::<CScopeParts>();
        let mut need =
            p.nadd > 0 || { super::query_rt::sift_f2b_hook_pend_need_mask(p_ptr.cast(), mr_ptr) };
        if !need {
            let mr_n = core::ptr::read_unaligned(mr_ptr.cast::<u8>().add(8).cast::<i32>());
            for tv in sift_pg_base::guard::opt_slice(p.tails, mr_n.max(0) as usize) {
                if tv.has_col_delta || tv.l0_head != INVALID_BLOCK_NUMBER {
                    need = true;
                    break;
                }
            }
        }
        let pm = if need {
            let mut pm_out = ptr::null_mut();
            sift_pg_over_pairs_get(p_ptr, &mut pm_out)?;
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
        Ok(())
    }
}
pub(crate) unsafe fn sift_f2b_hook_added_keyset_member_apply(
    p_ptr: *mut CScopeParts,
    f: *const u8,
    ml: i32,
    use_in: bool,
    vals: *const i64,
    nvals: u32,
    lo: i64,
    hi: i64,
    ks: *mut u8,
    any: &mut bool,
) -> Result<(), sift_host::SiftError> {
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
        unsafe { sift_pg_f2_key_set_in(rel, f.cast(), ml, cv.as_ptr(), nvals, ks.cast(), any) }
    } else {
        unsafe { sift_pg_f2_key_set_bounds(rel, f.cast(), ml, true, lo, true, hi, ks.cast(), any) }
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
    p: &CScopeParts,
    ring: i32,
    nr: &mut i32,
    v: &mut *const i64,
    vn: &mut *const u8,
    rf: &mut *const u32,
    src: &mut *const u32,
    g: &mut *const u32,
    row: &mut *const u32,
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
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    cx: *mut HostMemCtx,
    out_cx: *mut HostMemCtx,
    grp: *const *const CSiftF2ScopeAdded,
    cnt: i32,
    rows: *const CSiftF2ScopeAdded,
    as_rows: *const CSiftScopeNewest,
    leaves: *const i32,
    nl: i32,
    cells: *mut CSiftF2ScopeCell,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let (p, g0) = (&*p_ptr, &**grp);
        if (g0.src & SIFT_F2S_SRC_CACHED_SLAB) != 0 {
            let old = sift_pg_mcxt_switch(cx);
            let st = crate::status_of(
                err,
                sift_pg_over_cached_slab_cells(
                    p_ptr,
                    g0.src & !SIFT_F2S_SRC_CACHED_SLAB,
                    grp,
                    cnt,
                    rows,
                    leaves,
                    nl,
                    cells,
                    out_cx,
                ),
            );
            let _ = sift_pg_mcxt_switch(old);
            let st2 = sift_host_pg_mcxt_reset(cx, err);
            return if st != SiftStatus::Ok { st } else { st2 };
        }
        if (g0.src & SIFT_F2S_SRC_PART) == 0 {
            let a = &*p.added;
            for &gq in sift_pg_base::guard::opt_slice(grp, cnt.max(0) as usize) {
                let rb = *a.bufs.add((*gq).src as usize);
                let off = (gq.offset_from(rows) as usize) * (nl as usize);
                let dst = cells.add(off);
                let st = crate::status_of(
                    err,
                    sift_pg_rowbuf_copy_cells(rb, (*gq).row as i32, leaves, nl, dst),
                );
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
            sift_rs_f2b_granule_cells(
                p_ptr,
                slot_ptr.cast(),
                g0.g,
                pk.as_ptr(),
                cnt,
                as_rows,
                leaves,
                nl,
                cells,
                out_cx,
            )
        });
        let _ = sift_pg_mcxt_switch(old);
        let st2 = sift_host_pg_mcxt_reset(cx, err);
        if st != SiftStatus::Ok { st } else { st2 }
    })
}
