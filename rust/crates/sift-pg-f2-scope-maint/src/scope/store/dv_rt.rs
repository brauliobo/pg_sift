use super::caches::CSiftScopeSpan;
use super::hot_cache::CSiftScopeNeedMask;
use super::pg_leaf::sift_pg_mcxt_switch;
use super::query_rt::{
    SIFT_PART_READ_PAGE_SIZE, SIFT_SCOPE_DIMS_CAP, SIFT_SCOPE_MEAS_CAP, ZoneNnullPrefix,
    rmask_want, rmask_want_span, sift_pg_over_cx_ensure, sift_pg_over_decode_rows,
    sift_pg_over_dv_meta_excludes, sift_pg_over_gcx_reset, sift_pg_over_overlay_cap,
    sift_pg_over_rowset_append_rows, sift_pg_over_rowset_finish, sift_pg_over_rowset_new_room,
    sift_pg_over_slot_dv, sift_pg_over_slot_excl, sift_pg_over_slot_gdir,
    sift_pg_part_swap_read_page, sift_pg_xs_add_gone,
};
use super::structs::{CScopeDv, CScopeDvDeltaEntry, CScopeParts, CScopeSlot};
use crate::c::sift_host_free;
use crate::f2::cube::abi::{
    SiftScopeL2RootC, SiftScopeMonthBucketC, SiftScopeNeedMaskC, SiftScopeReadMaskC,
    SiftScopeRowsFullC, sift_f2a_scope_root_at,
};
use crate::f2::cube::object::sift_rs_f2a_scope_l2_find_ord;
use crate::f2::cube::topk::{
    sift_rs_f2a_scope_monthmap_buckets, sift_rs_f2a_scope_monthmap_nmonths,
};
use crate::scope::store::delta::rt::{sift_host_pg_mcxt_reset, sift_pg_over_slot_part};
use crate::scope::store::over::core::sift_rs_f2b_keys_mask;
use crate::scope::store::over::dv::{sift_rs_f2b_dv_entry_rows, sift_rs_f2b_slot_dirty};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftStatus;
/* ---- DV entry / slot_dirty / gone orchestration ---- */
pub(crate) unsafe fn sift_f2b_hook_dv_entry_rows(
    e_ptr: *const CScopeDvDeltaEntry,
    out_ptr: *mut SiftScopeRowsFullC,
) {
    unsafe {
        let e = &*e_ptr;
        let mut r = SiftScopeRowsFullC::default();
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
        ptr::write(out_ptr, r);
    }
}
pub(crate) unsafe fn sift_f2b_hook_dv_info(
    dv_ptr: *const CScopeDv,
    prefix_ptr: *const CScopeDvDeltaEntry,
    ndirty: &mut i32,
    nsel: &mut u32,
    sel: &mut *const u64,
) {
    unsafe {
        let dv = &*dv_ptr;
        *ndirty = dv.ndirty;
        if prefix_ptr.is_null() {
            *nsel = 0;
            *sel = ptr::null();
        } else {
            let pr = &*prefix_ptr;
            *nsel = pr.nselected;
            *sel = pr.selected;
        }
    }
}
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
fn copy_dv_row(out: &mut CScopeDvDeltaEntry, rows: &SiftScopeRowsFullC, i: usize) {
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
pub(crate) unsafe fn sift_f2b_hook_dv_apply_granule(
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    s_ptr: *mut c_void,
    g: u32,
    need: CSiftScopeNeedMask,
    prefix: *const c_void,
    rows: *const u16,
    ng: u32,
    matches: *const i32,
    missing: *const u16,
    nmissing: u32,
    out_ptr: *mut CScopeDvDeltaEntry,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let mut prior = SiftScopeRowsFullC::default();
        if !prefix.is_null() {
            sift_rs_f2b_dv_entry_rows(prefix, (&raw mut prior).cast());
        }
        let p = &*p_ptr;
        let mut r = SiftScopeRowsFullC::default();
        r.want_filter = p.meta_excl_covered;
        r.has_need = true;
        r.need = ptr::read((&raw const need).cast::<SiftScopeNeedMaskC>());
        if nmissing > 0 {
            let mut gcx = ptr::null_mut();
            crate::try_status!(crate::status_of(
                err,
                sift_pg_over_gcx_reset(p_ptr, &mut gcx)
            ));
            let old = sift_pg_mcxt_switch(gcx);
            let st = crate::status_of(
                err,
                sift_pg_over_decode_rows(p_ptr, s_ptr, g, missing, nmissing, &mut r),
            );
            let _ = sift_pg_mcxt_switch(old);
            sift_pg_base::try_status!(st);
        }
        let out = &mut *out_ptr;
        let mut j = 0usize;
        for (i, &mi) in (sift_pg_base::guard::opt_slice(matches, ng as usize))
            .iter()
            .enumerate()
        {
            let mut inc = mi >= 0;
            if mi >= 0 {
                copy_dv_row(out, &prior, mi as usize);
            } else if mi == -1 {
                let mnull = *r.member_null.add(j) != 0;
                let excl = !r.excluded.is_null() && *r.excluded.add(j) != 0;
                inc = !mnull && !excl;
                if inc {
                    copy_dv_row(out, &r, j);
                }
                j += 1;
            }
            if !out.selected.is_null() {
                let rv = *rows.add(i);
                let idx = out.nselected as usize;
                out.nselected += 1;
                *out.selected.add(idx) =
                    (((u64::from(g) << 16) | u64::from(rv)) << 1) | u64::from(inc);
            }
        }
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_f2b_hook_slot_dirty_run(
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    s_ptr: *mut CScopeSlot,
    dirty_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let (p, s) = unsafe { (&*p_ptr, &*s_ptr) };
    if s.pruned {
        unsafe { *dirty_out = false };
        return Ok(());
    }
    if s.dirty {
        unsafe { *dirty_out = true };
        return Ok(());
    }
    let slot_idx = unsafe { s_ptr.offset_from(p.s) } as i32;
    let check_excl = (!p.gone_read || p.gone_span.all || !s.excl_zones.is_null())
        && (slot_idx >= p.n || p.need_summary_excl);
    if !check_excl {
        unsafe { *dirty_out = false };
        return Ok(());
    }
    unsafe { sift_pg_over_slot_excl(p_ptr, s_ptr.cast(), &mut *dirty_out) }
}
pub(crate) fn sift_f2b_hook_gone_state(
    p: &CScopeParts,
    ad: &mut bool,
    gr: &mut bool,
    gm: &mut bool,
    hg: &mut bool,
    nse: &mut bool,
    gl: &mut CSiftScopeSpan,
    gs: &mut CSiftScopeSpan,
) {
    *ad = p.any_dirty;
    *gr = p.gone_read;
    *gm = p.gone_many;
    *hg = !p.gone.is_null();
    *nse = p.need_summary_excl;
    *gl = p.gone_loaded;
    *gs = p.gone_span;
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
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    nparts: &mut i32,
    max_out: &mut u64,
    mask_out: &mut *const c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let p = &mut *p_ptr;
        let mut gone_cx = ptr::null_mut();
        crate::try_status!(crate::status_of(
            err,
            sift_pg_over_cx_ensure(
                p_ptr,
                &mut p.gone_cx,
                c"sift scope gone rows".as_ptr(),
                &mut gone_cx
            )
        ));
        p.gone_read = false;
        p.gone = ptr::null_mut();
        p.gone_many = false;
        crate::try_status!(sift_host_pg_mcxt_reset(gone_cx, err));
        *nparts = p.n;
        *max_out = sift_pg_over_overlay_cap(p_ptr);
        if !p.meta.is_null() && (p.nfkeys > 0 || !p.gone_span.all) {
            let mut m_ptr = ptr::null();
            crate::try_status!(crate::guard::run_ffi(err, || {
                sift_rs_f2b_keys_mask(p_ptr, &p.gone_span, &mut m_ptr)
            }));
            *mask_out = m_ptr;
        } else {
            *mask_out = (&raw const NONE_RMASK).cast();
        }
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_f2b_hook_gone_slot_granules(
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    idx: i32,
    mask_ptr: *const SiftScopeReadMaskC,
    grans: &mut *mut u32,
    ng_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *grans = ptr::null_mut();
        *ng_out = 0;
        let p = &*p_ptr;
        let s_ptr = p.s.add(idx as usize);
        let (s, mask) = (&*s_ptr, &*mask_ptr);
        if s.part_gen == 0 || !rmask_want_span(mask, s.base, s.ng) {
            return SiftStatus::Ok;
        }
        let mut is_dirty = false;
        let st = crate::status_of(
            err,
            sift_rs_f2b_slot_dirty(p_ptr, s_ptr.cast(), &mut is_dirty),
        );
        if st != SiftStatus::Ok || !is_dirty {
            return st;
        }
        let out = crate::f2::scope::store::common::host_alloc_cur(
            (s.ng.max(1) as usize) * size_of::<u32>(),
            false,
            err,
        )
        .cast::<u32>();
        if out.is_null() {
            return SiftStatus::ErrOom;
        }
        let mut cnt = 0usize;
        if !s.unseen && !p.need_summary_excl {
            let mut excl = false;
            let st = crate::status_of(
                err,
                sift_pg_over_dv_meta_excludes(p_ptr, s_ptr, &p.gone_span, &mut excl),
            );
            if st != SiftStatus::Ok {
                sift_host_free(out);
                return st;
            }
            if !excl {
                let st = crate::status_of(err, sift_pg_over_slot_dv(p_ptr, s_ptr.cast()));
                if st != SiftStatus::Ok {
                    sift_host_free(out);
                    return st;
                }
                let dv = (*s_ptr).dv;
                if !dv.is_null() {
                    let nd = (*dv).ndirty;
                    for d in 0..(nd.max(0) as usize) {
                        let g = (*(*dv).gran.add(d)).granule_id;
                        if g >= s.phys_first
                            && g < s.phys_first + s.ng
                            && rmask_want(mask, s.base + (g - s.phys_first))
                        {
                            *out.add(cnt) = g;
                            cnt += 1;
                        }
                    }
                }
            }
        } else if !s.unseen {
            let mut dir = ptr::null();
            let st = crate::status_of(err, sift_pg_over_slot_gdir(p_ptr, s_ptr.cast(), &mut dir));
            if st != SiftStatus::Ok {
                sift_host_free(out);
                return st;
            }
            let mut any_excl = false;
            let st = crate::status_of(
                err,
                sift_pg_over_slot_excl(p_ptr, s_ptr.cast(), &mut any_excl),
            );
            if st != SiftStatus::Ok {
                sift_host_free(out);
                return st;
            }
            let st = crate::status_of(err, sift_pg_over_slot_dv(p_ptr, s_ptr.cast()));
            if st != SiftStatus::Ok {
                sift_host_free(out);
                return st;
            }
            let dv = (*s_ptr).dv;
            let nd = if dv.is_null() {
                0
            } else {
                (*dv).ndirty.max(0) as usize
            };
            let mut d = 0usize;
            for off in 0..s.ng {
                let g = s.phys_first + off;
                if !rmask_want(mask, s.base + off) {
                    continue;
                }
                while d < nd && (*(*dv).gran.add(d)).granule_id < g {
                    d += 1;
                }
                let has_dv = d < nd && (*(*dv).gran.add(d)).granule_id == g;
                let has_excl = any_excl && {
                    let z = &*(*s_ptr)
                        .excl_zones
                        .cast::<ZoneNnullPrefix>()
                        .add(g as usize);
                    z.nnull != u32::from((*dir.add(g as usize)).nrows)
                };
                if has_dv || has_excl {
                    *out.add(cnt) = g;
                    cnt += 1;
                }
            }
        } else {
            for off in 0..s.ng {
                if rmask_want(mask, s.base + off) {
                    *out.add(cnt) = s.phys_first + off;
                    cnt += 1;
                }
            }
        }
        if cnt == 0 {
            sift_host_free(out);
        } else {
            *grans = out;
            *ng_out = cnt as u32;
        }
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_f2b_hook_gone_materialize_begin(
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    total: u32,
    rowset: &mut *mut c_void,
    page: &mut *mut c_void,
    old_cx: &mut *mut sift_abi::HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let gone_cx = (*p_ptr).gone_cx;
        let old = sift_pg_mcxt_switch(gone_cx);
        *old_cx = old;
        crate::try_status!(crate::status_of(
            err,
            sift_pg_over_rowset_new_room(p_ptr, total, rowset)
        ));
        let pg =
            crate::f2::scope::store::common::host_alloc_cur(SIFT_PART_READ_PAGE_SIZE, true, err);
        if pg.is_null() {
            return SiftStatus::ErrOom;
        }
        *page = pg.cast();
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_f2b_hook_gone_materialize_gran(
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    rowset: *mut c_void,
    page: *mut u8,
    slot_idx: i32,
    g: u32,
    rows: *const u16,
    n: u32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let p = &*p_ptr;
        let s_ptr = p.s.add(slot_idx as usize);
        let mut part = ptr::null_mut();
        crate::try_status!(crate::status_of(
            err,
            sift_pg_over_slot_part(p_ptr, s_ptr, &mut part)
        ));
        let mut gcx = ptr::null_mut();
        crate::try_status!(crate::status_of(
            err,
            sift_pg_over_gcx_reset(p_ptr, &mut gcx)
        ));
        let mut r = SiftScopeRowsFullC::default();
        r.want_filter = p.meta_excl_covered;
        let g_old = sift_pg_mcxt_switch(gcx);
        let (mut saved_rp, mut saved_mask) = (ptr::null_mut(), 0u8);
        sift_pg_part_swap_read_page(part, page.cast(), 0, &mut saved_rp, &mut saved_mask);
        let st = crate::status_of(
            err,
            sift_pg_over_decode_rows(p_ptr, s_ptr.cast(), g, rows, n, &mut r),
        );
        let (mut dummy_rp, mut dummy_m) = (ptr::null_mut(), 0u8);
        sift_pg_part_swap_read_page(part, saved_rp, saved_mask, &mut dummy_rp, &mut dummy_m);
        let _ = sift_pg_mcxt_switch(g_old);
        sift_pg_base::try_status!(st);
        crate::status_of(err, sift_pg_over_rowset_append_rows(rowset, &r, rows, n))
    })
}
pub(crate) unsafe fn sift_f2b_hook_gone_materialize_end(
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    rowset: *mut c_void,
    page: *mut u8,
    old_cx: *mut sift_abi::HostMemCtx,
    ok: bool,
    ngran: u32,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        if !page.is_null() {
            sift_host_free(page);
        }
        let p = &mut *p_ptr;
        if !rowset.is_null() && ok {
            let st = crate::status_of(err, sift_pg_over_rowset_finish(p_ptr, rowset));
            if st != SiftStatus::Ok {
                if !old_cx.is_null() {
                    let _ = sift_pg_mcxt_switch(old_cx);
                }
                return st;
            }
            p.gone = rowset.cast();
        }
        if !old_cx.is_null() {
            let _ = sift_pg_mcxt_switch(old_cx);
        }
        if !ok {
            p.gone_many = true;
        }
        let gone_rows = if p.gone.is_null() {
            0u64
        } else {
            u64::from((*p.gone).n)
        };
        sift_pg_xs_add_gone(gone_rows, u64::from(ngran));
        p.gone_loaded = p.gone_span;
        p.gone_read = true;
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_f2b_hook_gone_meta_key_months(
    p: &CScopeParts,
    key: i64,
    hm: &mut bool,
    kf: &mut bool,
    nm: &mut u32,
    ms: &mut *mut i32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *hm = !p.meta.is_null();
        *kf = false;
        *nm = 0;
        *ms = ptr::null_mut();
        if p.meta.is_null() {
            return SiftStatus::Ok;
        }
        let (mut sc, mut r) = (SiftScopeL2RootC::default(), ptr::null());
        let st = crate::status_of(
            err,
            sift_rs_f2a_scope_l2_find_ord(&*p.meta, key, &mut sc, ptr::null_mut(), &mut r),
        );
        if st != SiftStatus::Ok || r.is_null() {
            return st;
        }
        *kf = true;
        let mut nmonths = 0u32;
        let st = crate::status_of(
            err,
            sift_rs_f2a_scope_monthmap_nmonths(p.meta, &*r, &mut nmonths),
        );
        if st != SiftStatus::Ok || nmonths == 0 {
            return st;
        }
        let mut bk = vec![SiftScopeMonthBucketC::default(); nmonths as usize];
        let mut got = 0u32;
        crate::try_status!(crate::status_of(
            err,
            sift_rs_f2a_scope_monthmap_buckets(p.meta, &*r, bk.as_mut_ptr(), nmonths, &mut got)
        ));
        let m_out =
            (crate::f2::scope::store::common::host_alloc_cur((nmonths as usize) * 4, false, err))
                .cast::<i32>();
        if m_out.is_null() {
            return SiftStatus::ErrOom;
        }
        for (i, b) in bk.iter().enumerate() {
            *m_out.add(i) = b.month_id;
        }
        *nm = nmonths;
        *ms = m_out;
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_f2b_hook_gone_excl_keys(
    p: &CScopeParts,
    nk: &mut u32,
    ks: &mut *mut i64,
    ok: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *nk = 0;
        *ks = ptr::null_mut();
        *ok = false;
        if p.nfkeys > 0 {
            let bytes = (p.nfkeys as usize) * size_of::<i64>();
            let buf =
                crate::f2::scope::store::common::host_alloc_cur(bytes, false, err).cast::<i64>();
            if buf.is_null() {
                return SiftStatus::ErrOom;
            }
            ptr::copy_nonoverlapping(p.fkeys, buf, p.nfkeys as usize);
            *ks = buf;
            *nk = p.nfkeys;
            *ok = true;
            return SiftStatus::Ok;
        }
        if !p.meta.is_null() {
            let m_nkeys = (*p.meta).hdr.nkeys;
            if m_nkeys <= 256 {
                let buf = if m_nkeys > 0 {
                    let b = (crate::f2::scope::store::common::host_alloc_cur(
                        (m_nkeys as usize) * size_of::<i64>(),
                        false,
                        err,
                    ))
                    .cast::<i64>();
                    if b.is_null() {
                        return SiftStatus::ErrOom;
                    }
                    for i in 0..m_nkeys {
                        let mut sc = SiftScopeL2RootC::default();
                        crate::try_status!(crate::status_of(
                            err,
                            sift_f2a_scope_root_at(p.meta, i, &mut sc)
                        ));
                        *b.add(i as usize) = sc.scope_key;
                    }
                    b
                } else {
                    ptr::null_mut()
                };
                *nk = m_nkeys;
                *ks = buf;
                *ok = true;
            }
        }
        SiftStatus::Ok
    })
}
