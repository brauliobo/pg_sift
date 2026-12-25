//! Pure-Rust delta-serve, delta-range, and added-rows runtime hooks
//! (split from `delta_rt.rs`).

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::f2a_cube_ffi::abi::{
    SiftMeasMaskC, SiftScopeCubeAccC, SiftScopeDeltaStatsC, SiftScopeDirtyC, SiftScopeEditC,
    SiftScopeL2RootC, SiftScopeNeedMaskC, SiftScopePairMapC, SiftScopeQueryNeedsC, SiftScopeShapeC,
    SiftScopeSpanC,
};
use crate::f2a_cube_ffi::cube::{
    sift_rs_f2a_scube_init, sift_rs_f2a_scube_merge, sift_scube_dset_ids, sift_scube_free,
};
use crate::f2a_cube_ffi::dayblock::sift_scube_flatten_leaves;
use crate::f2a_cube_ffi::delta::{
    sift_rs_f2a_scope_months_live, sift_rs_f2a_scope_object_cube_live,
};
use crate::f2a_cube_ffi::ent_month_day::sift_rs_f2a_scope_entity_month_day_presence;
use crate::f2a_cube_ffi::object::{
    sift_rs_f2a_scope_key_cube_mask_stored, sift_rs_f2a_scope_key_dayrange_cube_stored,
    sift_rs_f2a_scope_key_year_cube_mask_stored, sift_rs_f2a_scope_l2_find_ord,
    sift_rs_f2a_scope_root_ordinal,
};
use crate::f2a_cube_ffi::object_excl::{
    sift_rs_f2a_scope_excl_cube_mask_stored, sift_rs_f2a_scope_excl_dayrange_cube_stored,
    sift_rs_f2a_scope_excl_year_cube_mask_stored,
};
use crate::f2a_cube_ffi::overlay::{
    sift_rs_f2a_scope_overlay_classify, sift_rs_f2a_scope_overlay_key_cube,
    sift_rs_f2a_scope_overlay_slice, sift_scope_edit_free,
};

use super::INVALID_BLOCK_NUMBER;
use super::added_rows::CSiftF2ScopeAdded;
use super::delta_rt::{
    SIFT_F2S_SRC_CACHED_SLAB, SIFT_F2S_SRC_PART, SIFT_SMETA_EM_DAY_MASKS, SIFT_SMETA_ENTITY_MONTH,
    sift_host_pg_mcxt_reset, sift_pg_call_added_cube, sift_pg_f2_key_set_bounds,
    sift_pg_f2_key_set_in, sift_pg_f2_rel_key_info, sift_pg_over_cached_slab_cells,
    sift_pg_over_live_cube_lookup, sift_pg_over_live_cube_store, sift_pg_over_pairs_get,
    sift_pg_rowbuf_copy_cells, span_month_c,
};
use super::delta_serve::CSiftScopeQueryNeeds;
use super::map_cells::sift_rs_f2b_granule_cells;
use super::over_core::{CSiftF2ScopeCell, CSiftMeasMask, CSiftScopeNewest, CSiftScopeShape};
use super::pg_leaf::sift_pg_mcxt_switch;
use super::scope_caches::CSiftScopeSpan;
use super::scope_structs::{CScopeHandle, CScopeParts, CScopeRowSet};

unsafe fn merge_added_cube_opt(
    sc: &CScopeHandle,
    key: i64,
    span: CSiftScopeSpan,
    out_ptr: *mut c_void,
    hv: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if sc.entity.added_cube.is_null() {
        return SiftStatus::Ok;
    }
    let mut a: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
    let mut has_a = false;
    let st = unsafe {
        sift_pg_call_added_cube(
            sc.entity.added_cube,
            sc.entity.arg,
            key,
            span,
            (&raw mut a).cast(),
            &mut has_a,
            err,
        )
    };
    if st != SiftStatus::Ok || !has_a {
        return st;
    }
    if *hv {
        let st = unsafe { sift_rs_f2a_scube_merge(out_ptr.cast(), &a, ptr::null(), err) };
        unsafe { sift_scube_free(&mut a) };
        return st;
    }
    unsafe { ptr::write(out_ptr.cast::<SiftScopeCubeAccC>(), a) };
    *hv = true;
    SiftStatus::Ok
}

/* ---- 3. delta_serve & delta_range (100% pure Rust calling f2a_cube_ffi!) ---- */

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_delta_key_ctx(
    sc_ptr: *mut c_void,
    key: i64,
    sh: *mut CSiftScopeShape,
    ue: *mut bool,
    ch: *mut *const i64,
    nch: *mut u32,
    ha: *mut bool,
    hr: *mut bool,
    rb: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sc = unsafe { &*sc_ptr.cast::<CScopeHandle>() };
    let p = unsafe { &*sc.entity.arg.cast::<CScopeParts>() };
    let rs = rb.cast::<SiftScopeL2RootC>();
    let mut r: *const SiftScopeL2RootC = ptr::null();
    let st =
        unsafe { sift_rs_f2a_scope_l2_find_ord(&sc.meta, key, rs, ptr::null_mut(), &mut r, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe {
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
        ptr::write(sh.cast::<SiftScopeShapeC>(), (*p.sc).shape);
        *ue = p.meta_dual_excl && !p.meta_excl_covered;
        *ha = !sc.entity.added_cube.is_null();
        *hr = !r.is_null();
        if !r.is_null() && r != rs {
            *rs = *r;
        }
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_delta_key_cube_unchanged(
    sc_ptr: *mut c_void,
    rb: *const c_void,
    hr: bool,
    key: i64,
    qq_ptr: *const CSiftScopeQueryNeeds,
    out_ptr: *mut c_void,
    ex: *mut bool,
    have: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sc = unsafe { &*sc_ptr.cast::<CScopeHandle>() };
    let qq = unsafe { &*qq_ptr };
    unsafe { *ex = true };
    let span = span_month_c(qq.month);
    if !hr {
        if sc.entity.added_cube.is_null() {
            unsafe { *have = false };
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
    let st = unsafe {
        sift_pg_over_live_cube_lookup(
            mp,
            key,
            qq.month,
            qq.unfiltered_excl,
            qq.distinct,
            out_ptr,
            &mut hv,
            &mut hit,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    if !hit {
        let mut dstats = SiftScopeDeltaStatsC::default();
        let st = unsafe {
            sift_rs_f2a_scope_object_cube_live(
                &sc.meta,
                rb.cast::<SiftScopeL2RootC>(),
                qq_ptr.cast::<SiftScopeQueryNeedsC>(),
                (&raw const sc.entity).cast(),
                out_ptr.cast::<SiftScopeCubeAccC>(),
                &mut dstats,
                &mut hv,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
        let is_exact = !dstats.aborted;
        unsafe { *ex = is_exact };
        if is_exact && (dstats.node_descents > 0 || dstats.granule_scans > 0 || dstats.surgical > 0)
        {
            let store_p = if hv { out_ptr } else { ptr::null() };
            let st = unsafe {
                sift_pg_over_live_cube_store(
                    mp,
                    key,
                    qq.month,
                    qq.unfiltered_excl,
                    qq.distinct,
                    store_p,
                    err,
                )
            };
            if st != SiftStatus::Ok {
                return st;
            }
        }
    }
    if !unsafe { *ex } {
        unsafe { *have = false };
        return SiftStatus::Ok;
    }
    let st = unsafe { merge_added_cube_opt(sc, key, span, out_ptr, &mut hv, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe { *have = hv };
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_delta_key_cube_changed(
    sc_ptr: *mut c_void,
    rb: *const c_void,
    hr: bool,
    key: i64,
    qq_ptr: *const CSiftScopeQueryNeeds,
    ch: *const i64,
    nch: u32,
    out_ptr: *mut c_void,
    ex: *mut bool,
    have: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sc = unsafe { &*sc_ptr.cast::<CScopeHandle>() };
    let sh = unsafe { (*(*sc.entity.arg.cast::<CScopeParts>()).sc).shape };
    let r_ptr = if hr {
        rb.cast::<SiftScopeL2RootC>()
    } else {
        ptr::null()
    };
    let mut ed: SiftScopeEditC = unsafe { core::mem::zeroed() };
    let st = unsafe {
        sift_rs_f2a_scope_overlay_classify(
            (&raw const sc.meta).cast(),
            r_ptr,
            key,
            (&raw const sc.entity).cast(),
            ch,
            ptr::null(),
            nch,
            &mut ed,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut has = false;
    let st = unsafe {
        sift_rs_f2a_scope_overlay_key_cube(
            (&raw const sc.meta).cast(),
            r_ptr,
            sh,
            qq_ptr.cast::<SiftScopeQueryNeedsC>(),
            (&raw const sc.entity).cast(),
            &ed,
            out_ptr.cast(),
            ex,
            &mut has,
            err,
        )
    };
    unsafe { sift_scope_edit_free(&mut ed) };
    if st != SiftStatus::Ok {
        return st;
    }
    if !unsafe { *ex } {
        if has {
            unsafe { sift_scube_free(out_ptr.cast()) };
        }
        unsafe { *have = false };
        return SiftStatus::Ok;
    }
    if !has {
        let st = unsafe { sift_rs_f2a_scube_init(out_ptr.cast(), sh, err) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    let mut hv_inited = true;
    let st = unsafe {
        merge_added_cube_opt(
            sc,
            key,
            span_month_c((*qq_ptr).month),
            out_ptr,
            &mut hv_inited,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    if unsafe { (*out_ptr.cast::<SiftScopeCubeAccC>()).row_count > 0 } {
        unsafe { *have = true };
    } else {
        unsafe {
            sift_scube_free(out_ptr.cast());
            *have = false;
        }
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_delta_slice_cube(
    sc_ptr: *mut c_void,
    key: i64,
    q_ptr: *const CSiftScopeQueryNeeds,
    lo: i64,
    hi: i64,
    out_ptr: *mut c_void,
    has: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sc = unsafe { &*sc_ptr.cast::<CScopeHandle>() };
    let sh = unsafe { (*(*sc.entity.arg.cast::<CScopeParts>()).sc).shape };
    let st = unsafe { sift_rs_f2a_scube_init(out_ptr.cast(), sh, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut s_buf: SiftScopeL2RootC = unsafe { core::mem::zeroed() };
    let mut r: *const SiftScopeL2RootC = ptr::null();
    let st = unsafe {
        sift_rs_f2a_scope_l2_find_ord(&sc.meta, key, &mut s_buf, ptr::null_mut(), &mut r, err)
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let span = SiftScopeSpanC {
        lo,
        hi,
        all: false,
        hi_open: false,
    };
    let mut read_n = 0u32;
    let st = unsafe {
        sift_rs_f2a_scope_overlay_slice(
            (&raw const sc.meta).cast(),
            r,
            key,
            q_ptr.cast::<SiftScopeQueryNeedsC>(),
            (&raw const sc.entity).cast(),
            sc.changed,
            sc.nchanged,
            span,
            out_ptr.cast(),
            &mut read_n,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let got = unsafe { (*out_ptr.cast::<SiftScopeCubeAccC>()).row_count > 0 };
    unsafe { *has = got };
    if !got {
        unsafe { sift_scube_free(out_ptr.cast()) };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_delta_months_live(
    sc_ptr: *mut c_void,
    key: i64,
    nch: *mut u32,
    ms: *mut *mut i32,
    nm: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sc = unsafe { &*sc_ptr.cast::<CScopeHandle>() };
    unsafe {
        *nch = sc.nchanged;
        *ms = ptr::null_mut();
        *nm = 0;
    }
    if sc.nchanged != 0 {
        return SiftStatus::Ok;
    }
    let mut s_buf: SiftScopeL2RootC = unsafe { core::mem::zeroed() };
    let mut fb: SiftScopeL2RootC = unsafe { core::mem::zeroed() };
    fb.scope_key = key;
    let mut r: *const SiftScopeL2RootC = ptr::null();
    let st = unsafe {
        sift_rs_f2a_scope_l2_find_ord(&sc.meta, key, &mut s_buf, ptr::null_mut(), &mut r, err)
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let r_use = if r.is_null() { &fb } else { r };
    unsafe {
        sift_rs_f2a_scope_months_live(&sc.meta, r_use, (&raw const sc.entity).cast(), ms, nm, err)
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_delta_range_meta_info(
    sc_ptr: *const c_void,
    ue: *mut bool,
    tl: *mut i32,
    hdb: *mut bool,
    wdd: *mut bool,
    nch: *mut u32,
    nse: *mut bool,
    ad: *mut bool,
    hly: *mut bool,
    hex: *mut bool,
    ha: *mut bool,
) {
    let sc = unsafe { &*sc_ptr.cast::<CScopeHandle>() };
    let p = unsafe { &*sc.entity.arg.cast::<CScopeParts>() };
    let m = &sc.meta;
    unsafe {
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
    sc_ptr: *mut c_void,
    key: i64,
    found: *mut bool,
    ord: *mut u32,
    rb: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sc = unsafe { &*sc_ptr.cast::<CScopeHandle>() };
    let rs = rb.cast::<SiftScopeL2RootC>();
    let mut r_out: *const SiftScopeL2RootC = ptr::null();
    let st = unsafe {
        sift_rs_f2a_scope_l2_find_ord(&sc.meta, key, rs, ptr::null_mut(), &mut r_out, err)
    };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe { *found = !r_out.is_null() };
    if !r_out.is_null() {
        if r_out != rs {
            unsafe { *rs = *r_out };
        }
        return unsafe { sift_rs_f2a_scope_root_ordinal(&sc.meta, rs, ord, err) };
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_delta_read_period_cube(
    sc_ptr: *mut c_void,
    kind: i32,
    rb: *const c_void,
    ord: u32,
    a: i32,
    b: i32,
    need: super::hot_cache_ffi::CSiftScopeNeedMask,
    ue: bool,
    hex: bool,
    out_ptr: *mut c_void,
    have: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sc = unsafe { &*sc_ptr.cast::<CScopeHandle>() };
    let m = &sc.meta;
    let m_v: *const c_void = (&raw const sc.meta).cast();
    let need_c: SiftScopeNeedMaskC = unsafe { ptr::read((&raw const need).cast()) };
    let mut ex: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
    let (mut hv, mut ge) = (false, false);
    let st = if kind == 0 {
        let s1 = unsafe {
            sift_rs_f2a_scope_key_year_cube_mask_stored(
                m,
                ord,
                a,
                need_c,
                out_ptr.cast(),
                &mut hv,
                err,
            )
        };
        if s1 == SiftStatus::Ok && ue && hex {
            unsafe {
                sift_rs_f2a_scope_excl_year_cube_mask_stored(
                    m_v, ord, a, need_c, &mut ex, &mut ge, err,
                )
            }
        } else {
            s1
        }
    } else if kind == 1 {
        let s1 = unsafe {
            sift_rs_f2a_scope_key_cube_mask_stored(
                m,
                rb.cast::<SiftScopeL2RootC>(),
                a,
                need_c,
                out_ptr.cast(),
                &mut hv,
                err,
            )
        };
        if s1 == SiftStatus::Ok && ue && hex {
            unsafe {
                sift_rs_f2a_scope_excl_cube_mask_stored(m_v, ord, a, need_c, &mut ex, &mut ge, err)
            }
        } else {
            s1
        }
    } else {
        let s1 = unsafe {
            sift_rs_f2a_scope_key_dayrange_cube_stored(m, ord, a, b, out_ptr.cast(), &mut hv, err)
        };
        if s1 == SiftStatus::Ok && ue && hex {
            unsafe {
                sift_rs_f2a_scope_excl_dayrange_cube_stored(m_v, ord, a, b, &mut ex, &mut ge, err)
            }
        } else {
            s1
        }
    };
    if st != SiftStatus::Ok {
        return st;
    }
    if hv {
        unsafe { sift_scube_flatten_leaves(out_ptr.cast()) };
    }
    if ge {
        unsafe { sift_scube_flatten_leaves(&mut ex) };
        if hv {
            let st = unsafe { sift_rs_f2a_scube_merge(out_ptr.cast(), &ex, ptr::null(), err) };
            unsafe { sift_scube_free(&mut ex) };
            if st != SiftStatus::Ok {
                return st;
            }
        } else {
            unsafe { ptr::write(out_ptr.cast::<SiftScopeCubeAccC>(), ex) };
            hv = true;
        }
    }
    unsafe { *have = hv };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_delta_dset_cand_ids(
    sc_ptr: *const c_void,
    cand_ptr: *const c_void,
    out_ptr: *mut c_void,
    ids: *mut *const i64,
    nent: *mut u32,
    d1m: *mut i32,
    ok: *mut bool,
) {
    let sc = unsafe { &*sc_ptr.cast::<CScopeHandle>() };
    let p = unsafe { &*sc.entity.arg.cast::<CScopeParts>() };
    let cand = unsafe { &*cand_ptr.cast::<SiftScopeCubeAccC>() };
    let d0 = cand.dset[0];
    let can_use =
        !(cand.shape.ndsets == 0 || d0.is_null() || unsafe { (*d0).overflow || (*d0).n > 512 });
    unsafe { *ok = can_use };
    if !can_use {
        return;
    }
    let out = unsafe { &mut *out_ptr.cast::<SiftScopeCubeAccC>() };
    unsafe {
        *ids = sift_scube_dset_ids(cand, 0, nent);
        out.shape.ndsets = (*p.sc).shape.ndsets;
        *d1m = if out.shape.ndsets >= 2 && sc.dset_filter_meas >= 0 {
            sc.dset_filter_meas
        } else {
            -1
        };
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_delta_em_day_presence(
    sc_ptr: *const c_void,
    eid: i64,
    d0: i32,
    d1: i32,
    ue: bool,
    mm: CSiftMeasMask,
    ar: *mut bool,
    pr: *mut CSiftMeasMask,
    sk: *mut CSiftMeasMask,
    un: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sc = unsafe { &*sc_ptr.cast::<CScopeHandle>() };
    let mm_c = SiftMeasMaskC { w: mm.w };
    let mut found = false;
    unsafe {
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
            err,
        )
    }
}

/* ---- 4. added_rows pure-Rust hooks ---- */

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_added_keyset_info(
    p_ptr: *const c_void,
    f: *const c_void,
    nk: *mut i32,
    kc0: *mut i32,
    tl: *mut i32,
    tu: *mut i64,
    ml: *mut i32,
    sp: *mut CSiftScopeSpan,
    cmp: *mut bool,
) {
    let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
    let sc = unsafe { &*p.sc };
    let (mut nkey, mut col0) = (0i32, -1i32);
    unsafe {
        sift_pg_f2_rel_key_info(f, &mut nkey, &mut col0);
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

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_added_keyset_time(
    p_ptr: *mut c_void,
    f: *const c_void,
    tl: i32,
    hlo: bool,
    lo: i64,
    hhi: bool,
    hi: i64,
    ks: *mut c_void,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let rel = unsafe { (*p_ptr.cast::<CScopeParts>()).rel };
    unsafe { sift_pg_f2_key_set_bounds(rel, f, tl, hlo, lo, hhi, hi, ks, ok, err) }
}

pub(crate) unsafe fn sift_f2b_hook_added_keyset_member_pm(
    p_ptr: *mut c_void,
    mr_ptr: *const c_void,
    nm: *mut u32,
    mids: *mut *const i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *nm = 0;
        *mids = ptr::null();
    }
    let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
    let mut need =
        p.nadd > 0 || unsafe { super::query_rt::sift_f2b_hook_pend_need_mask(p_ptr, mr_ptr) };
    if !need {
        let mr_n = unsafe { *mr_ptr.cast::<u8>().add(8).cast::<i32>() };
        for k in 0..(mr_n.max(0) as usize) {
            let tv = unsafe { &*p.tails.add(k) };
            if tv.has_col_delta || tv.l0_head != INVALID_BLOCK_NUMBER {
                need = true;
                break;
            }
        }
    }
    let pm = if need {
        let mut pm_out: *mut SiftScopePairMapC = ptr::null_mut();
        let st = unsafe { sift_pg_over_pairs_get(p_ptr, &mut pm_out, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        pm_out.cast_const()
    } else {
        p.pm.cast::<SiftScopePairMapC>().cast_const()
    };
    if !pm.is_null() {
        let pmr = unsafe { &*pm };
        if pmr.probe.is_null() && pmr.base.is_null() {
            unsafe {
                *nm = pmr.nmembers;
                *mids = pmr.member_ids;
            }
        }
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_added_keyset_member_apply(
    p_ptr: *mut c_void,
    f: *const c_void,
    ml: i32,
    use_in: bool,
    vals: *const i64,
    nvals: u32,
    lo: i64,
    hi: i64,
    ks: *mut c_void,
    any: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let rel = unsafe { (*p_ptr.cast::<CScopeParts>()).rel };
    if use_in {
        let mut cv = Vec::with_capacity(nvals as usize);
        for i in 0..nvals as usize {
            cv.push(super::members_scan_rt::CColVal {
                v: unsafe { *vals.add(i) } as u64,
                len: 0,
                _rest: [0; 9],
            });
        }
        unsafe { sift_pg_f2_key_set_in(rel, f, ml, cv.as_ptr(), nvals, ks, any, err) }
    } else {
        unsafe { sift_pg_f2_key_set_bounds(rel, f, ml, true, lo, true, hi, ks, any, err) }
    }
}

pub(crate) unsafe fn sift_f2b_hook_added_run_time_null(
    a_ptr: *const c_void,
    r: u32,
    f: *mut u32,
    l: *mut u32,
    tn: *mut *const u8,
) {
    let a = unsafe { &*a_ptr.cast::<CScopeRowSet>() };
    unsafe {
        *f = *a.run_first.add(r as usize);
        *l = *a.run_first.add(r as usize + 1);
        *tn = a.time_null;
    }
}

pub(crate) unsafe fn sift_f2b_hook_added_keys_info(
    p_ptr: *const c_void,
    nke: *mut u32,
    st: *mut usize,
    ep: *mut *const u8,
    ank: *mut u32,
    kv: *mut *const i64,
    ko: *mut *const u32,
) {
    let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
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

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_added_top_ring_info(
    p_ptr: *const c_void,
    ring: i32,
    nr: *mut i32,
    v: *mut *const i64,
    vn: *mut *const u8,
    rf: *mut *const u32,
    src: *mut *const u32,
    g: *mut *const u32,
    row: *mut *const u32,
) {
    let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
    let a = unsafe { &*p.added };
    let nrings = unsafe { (*p.sc).nrings };
    unsafe {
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

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_added_cells_group(
    p_ptr: *mut c_void,
    cx: *mut HostMemCtx,
    out_cx: *mut HostMemCtx,
    grp: *const *const CSiftF2ScopeAdded,
    cnt: i32,
    rows: *const CSiftF2ScopeAdded,
    as_rows: *const CSiftScopeNewest,
    leaves: *const i32,
    nl: i32,
    cells: *mut CSiftF2ScopeCell,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
    let g0 = unsafe { &**grp };
    if (g0.src & SIFT_F2S_SRC_CACHED_SLAB) != 0 {
        let old = unsafe { sift_pg_mcxt_switch(cx.cast()) };
        let st = unsafe {
            sift_pg_over_cached_slab_cells(
                p_ptr,
                g0.src & !SIFT_F2S_SRC_CACHED_SLAB,
                grp,
                cnt,
                rows,
                leaves,
                nl,
                cells,
                out_cx.cast(),
                err,
            )
        };
        let _ = unsafe { sift_pg_mcxt_switch(old) };
        let st2 = unsafe { sift_host_pg_mcxt_reset(cx, err) };
        return if st != SiftStatus::Ok { st } else { st2 };
    }
    if (g0.src & SIFT_F2S_SRC_PART) == 0 {
        let a = unsafe { &*p.added };
        for q in 0..(cnt as usize) {
            let gq = unsafe { *grp.add(q) };
            let rb = unsafe { *a.bufs.add((*gq).src as usize) };
            let off = unsafe { gq.offset_from(rows) as usize } * (nl as usize);
            let dst = unsafe { cells.add(off) };
            let st =
                unsafe { sift_pg_rowbuf_copy_cells(rb, (*gq).row as i32, leaves, nl, dst, err) };
            if st != SiftStatus::Ok {
                return st;
            }
        }
        return SiftStatus::Ok;
    }
    let mut pk: Vec<*const CSiftScopeNewest> = Vec::with_capacity(cnt as usize);
    for q in 0..(cnt as usize) {
        let idx = unsafe { (*grp.add(q)).offset_from(rows) as usize };
        pk.push(unsafe { as_rows.add(idx) });
    }
    let slot_idx = (g0.src & !SIFT_F2S_SRC_PART) as usize;
    let slot_ptr = unsafe { p.s.add(slot_idx) };
    let old = unsafe { sift_pg_mcxt_switch(cx.cast()) };
    let st = unsafe {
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
            err,
        )
    };
    let _ = unsafe { sift_pg_mcxt_switch(old) };
    let st2 = unsafe { sift_host_pg_mcxt_reset(cx, err) };
    if st != SiftStatus::Ok { st } else { st2 }
}
