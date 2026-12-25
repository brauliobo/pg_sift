//! Pure-Rust DV-delta, slot-dirty, and gone-rowset runtime orchestration
//! (split from `query_rt.rs`).

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_alloc, sift_host_free};
use crate::f2a_cube_ffi::abi::{
    SiftScopeL2RootC, SiftScopeMonthBucketC, SiftScopeNeedMaskC, SiftScopeReadMaskC,
    SiftScopeRowsFullC, sift_f2a_scope_root_at,
};
use crate::f2a_cube_ffi::object::sift_rs_f2a_scope_l2_find_ord;
use crate::f2a_cube_ffi::topk::{
    sift_rs_f2a_scope_monthmap_buckets, sift_rs_f2a_scope_monthmap_nmonths,
};

use super::delta_rt::{sift_host_pg_mcxt_reset, sift_pg_over_slot_part};
use super::hot_cache_ffi::CSiftScopeNeedMask;
use super::over_core::sift_rs_f2b_keys_mask;
use super::over_dv::{sift_rs_f2b_dv_entry_rows, sift_rs_f2b_slot_dirty};
use super::pg_leaf::sift_pg_mcxt_switch;
use super::query_rt::{
    SIFT_PART_READ_PAGE_SIZE, SIFT_SCOPE_DIMS_CAP, SIFT_SCOPE_MEAS_CAP, ZoneNnullPrefix,
    rmask_want, rmask_want_span, sift_pg_over_cx_ensure, sift_pg_over_decode_rows,
    sift_pg_over_dv_meta_excludes, sift_pg_over_gcx_reset, sift_pg_over_overlay_cap,
    sift_pg_over_rowset_append_rows, sift_pg_over_rowset_finish, sift_pg_over_rowset_new_room,
    sift_pg_over_slot_dv, sift_pg_over_slot_excl, sift_pg_over_slot_gdir,
    sift_pg_part_swap_read_page, sift_pg_xs_add_gone,
};
use super::scope_caches::CSiftScopeSpan;
use super::scope_structs::{CScopeDv, CScopeDvDeltaEntry, CScopeParts, CScopeSlot};

/* ---- DV entry / slot_dirty / gone orchestration ---- */

pub(crate) unsafe fn sift_f2b_hook_dv_entry_rows(e_ptr: *const c_void, out_ptr: *mut c_void) {
    let e = unsafe { &*e_ptr.cast::<CScopeDvDeltaEntry>() };
    let mut r: SiftScopeRowsFullC = unsafe { core::mem::zeroed() };
    r.n = e.nrows;
    r.member = e.member;
    r.time = e.time;
    r.time_null = e.time_null;
    for d in 0..usize::from(e.ndims).min(SIFT_SCOPE_DIMS_CAP) {
        r.dim[d] = e.dim[d];
    }
    for m in 0..usize::from(e.nmeas).min(SIFT_SCOPE_MEAS_CAP) {
        r.meas[m] = e.meas[m];
        r.meas_null[m] = e.meas_null[m];
    }
    unsafe { ptr::write(out_ptr.cast::<SiftScopeRowsFullC>(), r) };
}

pub(crate) unsafe fn sift_f2b_hook_dv_info(
    dv_ptr: *const c_void,
    prefix_ptr: *const c_void,
    ndirty: *mut i32,
    nsel: *mut u32,
    sel: *mut *const u64,
) {
    let dv = unsafe { &*dv_ptr.cast::<CScopeDv>() };
    unsafe {
        *ndirty = dv.ndirty;
        if prefix_ptr.is_null() {
            *nsel = 0;
            *sel = ptr::null();
        } else {
            let pr = &*prefix_ptr.cast::<CScopeDvDeltaEntry>();
            *nsel = pr.nselected;
            *sel = pr.selected;
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn copy_dims_meas_row(
    dst_dim: &[*mut i64],
    dst_meas: &[*mut i64],
    dst_meas_null: &[*mut u8],
    k: usize,
    src_dim: &[*const i64],
    src_meas: &[*const i64],
    src_meas_null: &[*const u8],
    i: usize,
    nd: usize,
    nm: usize,
) {
    unsafe {
        for d in 0..nd {
            if !dst_dim[d].is_null() && !src_dim[d].is_null() {
                *dst_dim[d].add(k) = *src_dim[d].add(i);
            }
        }
        for m in 0..nm {
            if !dst_meas[m].is_null() && !src_meas[m].is_null() {
                *dst_meas[m].add(k) = *src_meas[m].add(i);
                *dst_meas_null[m].add(k) = *src_meas_null[m].add(i);
            }
        }
    }
}

unsafe fn copy_dv_row(out: &mut CScopeDvDeltaEntry, rows: &SiftScopeRowsFullC, i: usize) {
    let n = out.nrows as usize;
    out.nrows += 1;
    unsafe {
        *out.member.add(n) = *rows.member.add(i);
        if out.has_time {
            *out.time.add(n) = *rows.time.add(i);
            *out.time_null.add(n) = *rows.time_null.add(i);
        }
        copy_dims_meas_row(
            &out.dim,
            &out.meas,
            &out.meas_null,
            n,
            &rows.dim,
            &rows.meas,
            &rows.meas_null,
            i,
            usize::from(out.ndims),
            usize::from(out.nmeas),
        );
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_dv_apply_granule(
    p_ptr: *mut c_void,
    s_ptr: *mut c_void,
    g: u32,
    need: CSiftScopeNeedMask,
    prefix: *const c_void,
    rows: *const u16,
    ng: u32,
    matches: *const i32,
    missing: *const u16,
    nmissing: u32,
    out_ptr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut prior: SiftScopeRowsFullC = unsafe { core::mem::zeroed() };
    if !prefix.is_null() {
        unsafe { sift_rs_f2b_dv_entry_rows(prefix, (&raw mut prior).cast()) };
    }
    let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
    let mut r: SiftScopeRowsFullC = unsafe { core::mem::zeroed() };
    r.want_filter = p.meta_excl_covered;
    r.has_need = true;
    r.need = unsafe { ptr::read((&raw const need).cast::<SiftScopeNeedMaskC>()) };
    if nmissing > 0 {
        let mut gcx: *mut c_void = ptr::null_mut();
        let st = unsafe { sift_pg_over_gcx_reset(p_ptr, &mut gcx, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let old = unsafe { sift_pg_mcxt_switch(gcx) };
        let st =
            unsafe { sift_pg_over_decode_rows(p_ptr, s_ptr, g, missing, nmissing, &mut r, err) };
        let _ = unsafe { sift_pg_mcxt_switch(old) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    let out = unsafe { &mut *out_ptr.cast::<CScopeDvDeltaEntry>() };
    let mut j = 0usize;
    for i in 0..(ng as usize) {
        let mi = unsafe { *matches.add(i) };
        let mut inc = mi >= 0;
        if mi >= 0 {
            unsafe { copy_dv_row(out, &prior, mi as usize) };
        } else if mi == -1 {
            let mnull = unsafe { *r.member_null.add(j) != 0 };
            let excl = !r.excluded.is_null() && unsafe { *r.excluded.add(j) != 0 };
            inc = !mnull && !excl;
            if inc {
                unsafe { copy_dv_row(out, &r, j) };
            }
            j += 1;
        }
        if !out.selected.is_null() {
            let rv = unsafe { *rows.add(i) };
            let idx = out.nselected as usize;
            out.nselected += 1;
            unsafe {
                *out.selected.add(idx) =
                    (((u64::from(g) << 16) | u64::from(rv)) << 1) | u64::from(inc);
            }
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_slot_dirty_run(
    p_ptr: *mut c_void,
    s_ptr: *mut c_void,
    dirty_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
    let s = unsafe { &*s_ptr.cast::<CScopeSlot>() };
    if s.pruned {
        unsafe { *dirty_out = false };
        return SiftStatus::Ok;
    }
    if s.dirty {
        unsafe { *dirty_out = true };
        return SiftStatus::Ok;
    }
    let slot_idx = unsafe { s_ptr.cast::<CScopeSlot>().offset_from(p.s) } as i32;
    let check_excl = (!p.gone_read || p.gone_span.all || !s.excl_zones.is_null())
        && (slot_idx >= p.n || p.need_summary_excl);
    if !check_excl {
        unsafe { *dirty_out = false };
        return SiftStatus::Ok;
    }
    unsafe { sift_pg_over_slot_excl(p_ptr, s_ptr, dirty_out, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_gone_state(
    p_ptr: *const c_void,
    ad: *mut bool,
    gr: *mut bool,
    gm: *mut bool,
    hg: *mut bool,
    nse: *mut bool,
    gl: *mut CSiftScopeSpan,
    gs: *mut CSiftScopeSpan,
) {
    let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
    unsafe {
        *ad = p.any_dirty;
        *gr = p.gone_read;
        *gm = p.gone_many;
        *hg = !p.gone.is_null();
        *nse = p.need_summary_excl;
        *gl = p.gone_loaded;
        *gs = p.gone_span;
    }
}

#[repr(C)]
struct ZeroReadMask {
    n: u32,
    pad: u32,
    want: usize,
    kept: u64,
}

static NONE_RMASK: ZeroReadMask = ZeroReadMask {
    n: 0,
    pad: 0,
    want: 0,
    kept: 0,
};

pub(crate) unsafe fn sift_f2b_hook_gone_begin(
    p_ptr: *mut c_void,
    nparts: *mut i32,
    max_out: *mut u64,
    mask_out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = unsafe { &mut *p_ptr.cast::<CScopeParts>() };
    let mut gone_cx: *mut c_void = ptr::null_mut();
    let st = unsafe {
        sift_pg_over_cx_ensure(
            p_ptr,
            &mut p.gone_cx,
            c"sift scope gone rows".as_ptr(),
            &mut gone_cx,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    p.gone_read = false;
    p.gone = ptr::null_mut();
    p.gone_many = false;
    let st = unsafe { sift_host_pg_mcxt_reset(gone_cx.cast(), err) };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe {
        *nparts = p.n;
        *max_out = sift_pg_over_overlay_cap(p_ptr);
    }
    if !p.meta.is_null() && (p.nfkeys > 0 || !p.gone_span.all) {
        let mut m_ptr: *const c_void = ptr::null();
        let st = unsafe { sift_rs_f2b_keys_mask(p_ptr, &p.gone_span, &mut m_ptr, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        unsafe { *mask_out = m_ptr };
    } else {
        unsafe { *mask_out = (&raw const NONE_RMASK).cast() };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_gone_slot_granules(
    p_ptr: *mut c_void,
    idx: i32,
    mask_ptr: *const c_void,
    grans: *mut *mut u32,
    ng_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *grans = ptr::null_mut();
        *ng_out = 0;
    }
    let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
    let s_ptr = unsafe { p.s.add(idx as usize) };
    let s = unsafe { &*s_ptr };
    let mask = unsafe { &*mask_ptr.cast::<SiftScopeReadMaskC>() };
    if s.part_gen == 0 || !rmask_want_span(mask, s.base, s.ng) {
        return SiftStatus::Ok;
    }
    let mut is_dirty = false;
    let st = unsafe { sift_rs_f2b_slot_dirty(p_ptr, s_ptr.cast(), &mut is_dirty, err) };
    if st != SiftStatus::Ok || !is_dirty {
        return st;
    }
    let out = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            (s.ng.max(1) as usize) * size_of::<u32>(),
            0,
            false,
            err,
        )
    }
    .cast::<u32>();
    if out.is_null() {
        return SiftStatus::ErrOom;
    }
    let mut cnt = 0usize;
    if !s.unseen && !p.need_summary_excl {
        let mut excl = false;
        let st = unsafe {
            sift_pg_over_dv_meta_excludes(p_ptr, s_ptr.cast(), &p.gone_span, &mut excl, err)
        };
        if st != SiftStatus::Ok {
            unsafe { sift_host_free(out.cast()) };
            return st;
        }
        if !excl {
            let st = unsafe { sift_pg_over_slot_dv(p_ptr, s_ptr.cast(), err) };
            if st != SiftStatus::Ok {
                unsafe { sift_host_free(out.cast()) };
                return st;
            }
            let dv = unsafe { (*s_ptr).dv };
            if !dv.is_null() {
                let nd = unsafe { (*dv).ndirty };
                for d in 0..(nd.max(0) as usize) {
                    let g = unsafe { (*(*dv).gran.add(d)).granule_id };
                    if g >= s.phys_first
                        && g < s.phys_first + s.ng
                        && rmask_want(mask, s.base + (g - s.phys_first))
                    {
                        unsafe { *out.add(cnt) = g };
                        cnt += 1;
                    }
                }
            }
        }
    } else if !s.unseen {
        let mut dir: *const CSiftGranuleDesc = ptr::null();
        let st = unsafe { sift_pg_over_slot_gdir(p_ptr, s_ptr.cast(), &mut dir, err) };
        if st != SiftStatus::Ok {
            unsafe { sift_host_free(out.cast()) };
            return st;
        }
        let mut any_excl = false;
        let st = unsafe { sift_pg_over_slot_excl(p_ptr, s_ptr.cast(), &mut any_excl, err) };
        if st != SiftStatus::Ok {
            unsafe { sift_host_free(out.cast()) };
            return st;
        }
        let st = unsafe { sift_pg_over_slot_dv(p_ptr, s_ptr.cast(), err) };
        if st != SiftStatus::Ok {
            unsafe { sift_host_free(out.cast()) };
            return st;
        }
        let dv = unsafe { (*s_ptr).dv };
        let nd = if dv.is_null() {
            0
        } else {
            unsafe { (*dv).ndirty.max(0) as usize }
        };
        let mut d = 0usize;
        for off in 0..s.ng {
            let g = s.phys_first + off;
            if !rmask_want(mask, s.base + off) {
                continue;
            }
            while d < nd && unsafe { (*(*dv).gran.add(d)).granule_id } < g {
                d += 1;
            }
            let has_dv = d < nd && unsafe { (*(*dv).gran.add(d)).granule_id } == g;
            let has_excl = any_excl
                && unsafe {
                    let z = &*(*s_ptr)
                        .excl_zones
                        .cast::<ZoneNnullPrefix>()
                        .add(g as usize);
                    z.nnull != u32::from((*dir.add(g as usize)).nrows)
                };
            if has_dv || has_excl {
                unsafe { *out.add(cnt) = g };
                cnt += 1;
            }
        }
    } else {
        for off in 0..s.ng {
            if rmask_want(mask, s.base + off) {
                unsafe { *out.add(cnt) = s.phys_first + off };
                cnt += 1;
            }
        }
    }
    if cnt == 0 {
        unsafe { sift_host_free(out.cast()) };
    } else {
        unsafe {
            *grans = out;
            *ng_out = cnt as u32;
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_gone_materialize_begin(
    p_ptr: *mut c_void,
    total: u32,
    rowset: *mut *mut c_void,
    page: *mut *mut c_void,
    old_cx: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let gone_cx = unsafe { (*p_ptr.cast::<CScopeParts>()).gone_cx };
    let old = unsafe { sift_pg_mcxt_switch(gone_cx) };
    unsafe { *old_cx = old };
    let st = unsafe { sift_pg_over_rowset_new_room(p_ptr, total, rowset, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let pg = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            SIFT_PART_READ_PAGE_SIZE,
            0,
            true,
            err,
        )
    };
    if pg.is_null() {
        return SiftStatus::ErrOom;
    }
    unsafe { *page = pg };
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_gone_materialize_gran(
    p_ptr: *mut c_void,
    rowset: *mut c_void,
    page: *mut c_void,
    slot_idx: i32,
    g: u32,
    rows: *const u16,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
    let s_ptr = unsafe { p.s.add(slot_idx as usize) };
    let mut part: *mut c_void = ptr::null_mut();
    let st = unsafe { sift_pg_over_slot_part(p_ptr, s_ptr.cast(), &mut part, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut gcx: *mut c_void = ptr::null_mut();
    let st = unsafe { sift_pg_over_gcx_reset(p_ptr, &mut gcx, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut r: SiftScopeRowsFullC = unsafe { core::mem::zeroed() };
    r.want_filter = p.meta_excl_covered;
    let g_old = unsafe { sift_pg_mcxt_switch(gcx) };
    let mut saved_rp: *mut c_void = ptr::null_mut();
    let mut saved_mask = 0u8;
    unsafe { sift_pg_part_swap_read_page(part, page, 0, &mut saved_rp, &mut saved_mask) };
    let st = unsafe { sift_pg_over_decode_rows(p_ptr, s_ptr.cast(), g, rows, n, &mut r, err) };
    let mut dummy_rp: *mut c_void = ptr::null_mut();
    let mut dummy_m = 0u8;
    unsafe { sift_pg_part_swap_read_page(part, saved_rp, saved_mask, &mut dummy_rp, &mut dummy_m) };
    let _ = unsafe { sift_pg_mcxt_switch(g_old) };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe { sift_pg_over_rowset_append_rows(rowset, &r, rows, n, err) }
}

pub(crate) unsafe fn sift_f2b_hook_gone_materialize_end(
    p_ptr: *mut c_void,
    rowset: *mut c_void,
    page: *mut c_void,
    old_cx: *mut c_void,
    ok: bool,
    ngran: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if !page.is_null() {
        unsafe { sift_host_free(page) };
    }
    let p = unsafe { &mut *p_ptr.cast::<CScopeParts>() };
    if !rowset.is_null() && ok {
        let st = unsafe { sift_pg_over_rowset_finish(p_ptr, rowset, err) };
        if st != SiftStatus::Ok {
            if !old_cx.is_null() {
                let _ = unsafe { sift_pg_mcxt_switch(old_cx) };
            }
            return st;
        }
        p.gone = rowset.cast();
    }
    if !old_cx.is_null() {
        let _ = unsafe { sift_pg_mcxt_switch(old_cx) };
    }
    if !ok {
        p.gone_many = true;
    }
    let gone_rows = if p.gone.is_null() {
        0u64
    } else {
        u64::from(unsafe { (*p.gone).n })
    };
    unsafe { sift_pg_xs_add_gone(gone_rows, u64::from(ngran)) };
    p.gone_loaded = p.gone_span;
    p.gone_read = true;
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_gone_meta_key_months(
    p_ptr: *const c_void,
    key: i64,
    hm: *mut bool,
    kf: *mut bool,
    nm: *mut u32,
    ms: *mut *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
    unsafe {
        *hm = !p.meta.is_null();
        *kf = false;
        *nm = 0;
        *ms = ptr::null_mut();
    }
    if p.meta.is_null() {
        return SiftStatus::Ok;
    }
    let mut sc: SiftScopeL2RootC = unsafe { core::mem::zeroed() };
    let mut r: *const SiftScopeL2RootC = ptr::null();
    let st = unsafe {
        sift_rs_f2a_scope_l2_find_ord(p.meta, key, &mut sc, ptr::null_mut(), &mut r, err)
    };
    if st != SiftStatus::Ok || r.is_null() {
        return st;
    }
    unsafe { *kf = true };
    let mut nmonths = 0u32;
    let st = unsafe { sift_rs_f2a_scope_monthmap_nmonths(p.meta.cast(), r, &mut nmonths, err) };
    if st != SiftStatus::Ok || nmonths == 0 {
        return st;
    }
    let mut bk = vec![SiftScopeMonthBucketC::default(); nmonths as usize];
    let mut got = 0u32;
    let st = unsafe {
        sift_rs_f2a_scope_monthmap_buckets(
            p.meta.cast(),
            r,
            bk.as_mut_ptr(),
            nmonths,
            &mut got,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let m_out = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            (nmonths as usize) * 4,
            0,
            false,
            err,
        )
    }
    .cast::<i32>();
    if m_out.is_null() {
        return SiftStatus::ErrOom;
    }
    for (i, b) in bk.iter().enumerate() {
        unsafe { *m_out.add(i) = b.month_id };
    }
    unsafe {
        *nm = nmonths;
        *ms = m_out;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_gone_excl_keys(
    p_ptr: *const c_void,
    nk: *mut u32,
    ks: *mut *mut i64,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *nk = 0;
        *ks = ptr::null_mut();
        *ok = false;
    }
    let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
    if p.nfkeys > 0 {
        let bytes = (p.nfkeys as usize) * size_of::<i64>();
        let buf =
            unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), bytes, 0, false, err) }
                .cast::<i64>();
        if buf.is_null() {
            return SiftStatus::ErrOom;
        }
        unsafe {
            ptr::copy_nonoverlapping(p.fkeys, buf, p.nfkeys as usize);
            *ks = buf;
            *nk = p.nfkeys;
            *ok = true;
        }
        return SiftStatus::Ok;
    }
    if !p.meta.is_null() {
        let m_nkeys = unsafe { (*p.meta).hdr.nkeys };
        if m_nkeys <= 256 {
            let buf = if m_nkeys > 0 {
                let b = unsafe {
                    sift_host_alloc(
                        ptr::null_mut(),
                        ptr::null_mut(),
                        (m_nkeys as usize) * size_of::<i64>(),
                        0,
                        false,
                        err,
                    )
                }
                .cast::<i64>();
                if b.is_null() {
                    return SiftStatus::ErrOom;
                }
                for i in 0..m_nkeys {
                    let mut sc: SiftScopeL2RootC = unsafe { core::mem::zeroed() };
                    let st = unsafe { sift_f2a_scope_root_at(p.meta.cast(), i, &mut sc, err) };
                    if st != SiftStatus::Ok {
                        return st;
                    }
                    unsafe { *b.add(i as usize) = sc.scope_key };
                }
                b
            } else {
                ptr::null_mut()
            };
            unsafe {
                *nk = m_nkeys;
                *ks = buf;
                *ok = true;
            }
        }
    }
    SiftStatus::Ok
}
