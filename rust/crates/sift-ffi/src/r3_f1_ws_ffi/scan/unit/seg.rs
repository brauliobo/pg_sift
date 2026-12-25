use super::*;
use crate::r3_f1_ws_ffi::scan::source::seg_nsb;
use crate::st_try;

unsafe fn table_allvisible_impl(
    src: *mut c_void,
    seg: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `src` and `seg` are valid.
    unsafe {
        let nsb = seg_nsb(seg);
        let vis = (src as *const u8).add(CS_OFF_VISIBILITY) as *const SiftColVisibilityC;
        let mut av = [0u64; SIFT_PAGEMASK_WORDS];
        for u in 0..nsb {
            check_status(r3_c_vis_sb_mask_try(
                vis,
                r3_c_cseg_unit_sb(seg, u),
                av.as_mut_ptr(),
                err,
            ))?;
            if av.iter().any(|&w| w != u64::MAX) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

unsafe fn seg_exact_impl(
    src: *mut c_void,
    seg: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `src` and `seg` are valid.
    unsafe {
        let nsb = seg_nsb(seg);
        let flags: u32 = src_field(src, CS_OFF_FLAGS);
        if (flags & COLO_TABLE) != 0 {
            if !table_allvisible_impl(src, seg, err)? {
                return Ok(false);
            }
            let mut dirty = false;
            check_status(r3_c_cseg_dirty_any_try(seg, 0, nsb, &mut dirty, err))?;
            return Ok(!dirty);
        }
        let keyed = r3_c_cseg_keyed(seg_entry(seg));
        let mut pm = [0u64; SIFT_PAGEMASK_WORDS];
        for u in 0..nsb {
            let mut ok = false;
            check_status(r3_c_cseg_unit_pagemask_try(
                seg,
                u,
                pm.as_mut_ptr(),
                &mut ok,
                err,
            ))?;
            if !ok {
                return Ok(false);
            }
            let cov = if keyed {
                col_range_allvisible_impl(src, seg, pm[0] as u32, (pm[0] >> 32) as u32, err)?
            } else {
                col_sb_covers_impl(
                    src,
                    seg,
                    r3_c_cseg_unit_sb(seg, u),
                    ptr::null(),
                    pm.as_ptr(),
                    err,
                )?
            };
            if !cov {
                return Ok(false);
            }
        }
        if !segments_current_impl(src, err)? {
            return Ok(false);
        }
        let mut dirty = false;
        check_status(r3_c_cseg_dirty_any_try(seg, 0, nsb, &mut dirty, err))?;
        Ok(!dirty)
    }
}

unsafe fn seg_overflows_impl(
    seg: *mut c_void,
    col: c_int,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `seg` is valid.
    unsafe {
        let nsb = seg_nsb(seg);
        let mut z = SiftCZoneC::default();
        for u in 0..nsb {
            check_status(r3_a_cseg_zone_try(seg, col, u, &mut z, err))?;
            if (z.flags & SIFT_COLZ_OVERFLOW) != 0 {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

unsafe fn units_allvisible_impl(
    src: *mut c_void,
    seg: *mut c_void,
    first: u32,
    n: u32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `src` and `seg` are valid; `n <= SIFT_SUPER_MAX_FAN`.
    unsafe {
        let mut pm = [0u64; SIFT_SUPER_MAX_FAN * SIFT_PAGEMASK_WORDS];
        check_status(r3_c_cseg_unit_pagemasks_try(
            seg,
            first,
            n,
            pm.as_mut_ptr(),
            err,
        ))?;
        let keyed = r3_c_cseg_keyed(seg_entry(seg));
        for i in 0..n as usize {
            let m = pm.as_ptr().add(i * SIFT_PAGEMASK_WORDS);
            let cov = if keyed {
                col_range_allvisible_impl(src, seg, (*m) as u32, ((*m) >> 32) as u32, err)?
            } else {
                col_sb_covers_impl(
                    src,
                    seg,
                    r3_c_cseg_unit_sb(seg, first + i as u32),
                    ptr::null(),
                    m,
                    err,
                )?
            };
            if !cov {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

#[inline]
unsafe fn keep_all(c: *const ColCursorC, first: u32, n: u32) -> bool {
    // SAFETY: `c.keep` covers `first..first+n`.
    unsafe {
        for i in 0..n {
            if !bit_test((*c).keep, first + i) {
                return false;
            }
        }
        true
    }
}

pub(crate) unsafe fn col_super_take_impl(
    src: *mut c_void,
    c: *mut ColCursorC,
    cu: *mut ColUnitC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `src`, `c`, `cu` are valid.
    unsafe {
        let seg = (*c).seg;
        if (*c).cur + SIFT_SUPER_MIN_FAN > (*c).end
            || (*c).cur < (*c).nosuper_to
            || r3_c_cseg_super_fan(seg) == 0
            || !keep_all(c, (*c).cur, SIFT_SUPER_MIN_FAN)
        {
            return Ok(false);
        }
        let mut skip = 0u32;
        let mut k = 0u32;
        while r3_c_cseg_super_at(seg, (*c).cur, skip, &mut k) {
            skip += 1;
            let mut first = 0u32;
            let mut n = 0u32;
            r3_c_cseg_super_range(seg, k, &mut first, &mut n);
            if n < SIFT_SUPER_MIN_FAN
                || (*c).cur + n > (*c).end
                || !keep_all(c, (*c).cur, n)
                || !units_allvisible_impl(src, seg, (*c).cur, n, err)?
            {
                continue;
            }
            if !segments_current_impl(src, err)? {
                return Ok(false);
            }
            r3_c_jitter();
            let mut dirty = false;
            check_status(r3_c_cseg_dirty_any_try(seg, (*c).cur, n, &mut dirty, err))?;
            if dirty {
                continue;
            }
            let sbdir = seg_sbdir(seg);
            let mut rows = 0u32;
            for i in 0..n {
                rows += (*sbdir.add(((*c).cur + i) as usize)).nrows;
            }
            (*cu).seg = seg;
            (*cu).u = (*c).cur;
            (*cu).nsu = n;
            (*cu).sb = (*sbdir.add((*c).cur as usize)).id;
            (*cu).v.nrows = rows;
            (*c).cur += n;
            return Ok(true);
        }
        Ok(false)
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_unit_chunk_sel(
    cu: *mut ColUnitC,
    col: c_int,
    idx: *const u32,
    m: u32,
    c: *mut SiftCChunkC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        match unit_chunk_sel_impl(cu, col, idx, m, c, err) {
            Ok(v) => {
                *out = v;
                SiftStatus::Ok
            }
            Err(s) => s,
        }
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_segments_pin(
    src: *mut c_void,
    flags: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        match segments_pin_impl(src, flags, err) {
            Ok(()) => SiftStatus::Ok,
            Err(s) => s,
        }
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_hf_open(src: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: Delegates to PG hook.
    unsafe { r3_c_hf_open_pg_try(src, err) }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_hf_unit(
    src: *mut c_void,
    cu: *const ColUnitC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        match col_hf_unit_impl(src, cu, err) {
            Ok(v) => {
                *out = v;
                SiftStatus::Ok
            }
            Err(s) => s,
        }
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_hf_filter_page(
    src: *mut c_void,
    blk: u32,
    offmask: *mut u64,
    left: *mut c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        match col_hf_filter_page_impl(src, blk, offmask, left, err) {
            Ok(v) => {
                *out = v;
                SiftStatus::Ok
            }
            Err(s) => s,
        }
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_unit_allvisible(
    cu: *mut ColUnitC,
    out: *mut *const u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        match unit_allvisible_impl(cu, err) {
            Ok(v) => {
                *out = v;
                SiftStatus::Ok
            }
            Err(s) => s,
        }
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_unit_allvisible_vm(
    cu: *mut ColUnitC,
    out: *mut *const u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        match unit_allvisible_vm_impl(cu, err) {
            Ok(v) => {
                *out = v;
                SiftStatus::Ok
            }
            Err(s) => s,
        }
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_zone(
    unit: *const SiftColUnitC,
    col: c_int,
    zone: *mut SiftColZoneC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        let mut z = SiftCZoneC::default();
        if !(*cu).seg.is_null() {
            st_try!(r3_a_cseg_zone_try((*cu).seg, col, (*cu).u, &mut z, err));
        } else {
            z = *(*cu).mzones.add(col as usize);
        }
        let inl = (z.flags & SIFT_COLZ_INLINE) != 0;
        (*zone).min = if inl { 0 } else { z.min };
        (*zone).max = if inl { i64::MAX } else { z.max };
        (*zone).sum_i = z.sum_i;
        (*zone).sum_f = z.sum_f;
        (*zone).nvals = z.nvals;
        (*zone).nnull = z.nnull;
        (*zone).nosum = (z.flags & SIFT_COLZ_NOSUM) != 0;
        (*zone).has_nan = (z.flags & SIFT_COLZ_NAN) != 0;
        (*zone).is_const = (z.flags & SIFT_COLZ_CONST) != 0;
        (*zone).has_ovf = (z.flags & SIFT_COLZ_OVERFLOW) != 0;
        (*zone).inline_vals = inl;
        SiftStatus::Ok
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_unit_pages_allvisible(
    cu: *mut ColUnitC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        match unit_pages_allvisible_impl(cu, err) {
            Ok(v) => {
                *out = v;
                SiftStatus::Ok
            }
            Err(s) => s,
        }
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_unit_allvisible(
    unit: *const SiftColUnitC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        match unit_clean_impl(cu, err) {
            Ok(false) => {
                *out = false;
                SiftStatus::Ok
            }
            Ok(true) => match unit_pages_allvisible_impl(cu, err) {
                Ok(v) => {
                    *out = v;
                    SiftStatus::Ok
                }
                Err(s) => s,
            },
            Err(s) => s,
        }
    }
}

/// # Safety
/// Pointers must be valid for the call.
pub unsafe extern "C" fn sift_rs_col_unit_seg_count(
    unit: *const SiftColUnitC,
    col: c_int,
    op: c_int,
    c: *const SiftColValueC,
    rows: *mut u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        let flags: u32 = src_field((*cu).src, CS_OFF_FLAGS);
        if (*cu).seg.is_null()
            || (flags & COLO_TABLE) != 0
            || !r3_c_cseg_dict_counted((*cu).seg, col)
        {
            *out = false;
            return SiftStatus::Ok;
        }
        match seg_exact_impl((*cu).src, (*cu).seg, err) {
            Ok(false) => {
                *out = false;
                SiftStatus::Ok
            }
            Ok(true) => r3_c_cseg_dict_count_try((*cu).seg, col, op, c, rows, out, err),
            Err(s) => s,
        }
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_unit_seg_elems(
    unit: *const SiftColUnitC,
    p: *const SiftColPredC,
    rows: *mut u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        let seg = (*cu).seg;
        let flags: u32 = src_field((*cu).src, CS_OFF_FLAGS);
        if seg.is_null() || (flags & COLO_TABLE) != 0 {
            *out = false;
            return SiftStatus::Ok;
        }
        let group = (*(*seg_schema(seg)).cols.add((*p).col as usize)).parent as c_int;
        if group < 0 {
            *out = false;
            return SiftStatus::Ok;
        }
        let res = (|| -> Result<bool, SiftStatus> {
            if seg_overflows_impl(seg, (*p).col, err)? || seg_overflows_impl(seg, group, err)? {
                return Ok(false);
            }
            if !scan_point_count_impl((*cu).src, seg, &*p, rows)
                .map_err(|e| err_to_status(e, err))?
            {
                return Ok(false);
            }
            seg_exact_impl((*cu).src, seg, err)
        })();
        match res {
            Ok(v) => {
                *out = v;
                SiftStatus::Ok
            }
            Err(s) => s,
        }
    }
}

/// # Safety
/// Pointers must be valid for the call.
pub unsafe extern "C" fn sift_rs_col_unit_seg_ktab(
    unit: *const SiftColUnitC,
    col: c_int,
    out: *mut *const SiftCHistDimC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        if (*cu).seg.is_null() {
            *out = ptr::null();
            return SiftStatus::Ok;
        }
        let mut kt = ptr::null();
        st_try!(r3_c_cseg_ktab_try((*cu).seg, col, &mut kt, err));
        if kt.is_null() {
            *out = ptr::null();
            return SiftStatus::Ok;
        }
        match seg_exact_impl((*cu).src, (*cu).seg, err) {
            Ok(true) => {
                *out = kt;
                SiftStatus::Ok
            }
            Ok(false) => {
                *out = ptr::null();
                SiftStatus::Ok
            }
            Err(s) => s,
        }
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_unit_seg_range(
    unit: *const SiftColUnitC,
    col: c_int,
    r: *const SiftColRangeC,
    cx: *mut sift_abi::HostMemCtx,
    rows: *mut u64,
    read_bms: *mut *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        *read_bms = ptr::null_mut();
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        let seg = (*cu).seg;
        let flags: u32 = src_field((*cu).src, CS_OFF_FLAGS);
        if seg.is_null() || (flags & COLO_TABLE) != 0 {
            *out = false;
            return SiftStatus::Ok;
        }
        let res = (|| -> Result<bool, SiftStatus> {
            let mut entries = 0u32;
            let mut values = 0u32;
            let mut has = false;
            check_status(r3_c_cseg_gorder_info_try(
                seg,
                col,
                &mut entries,
                &mut values,
                &mut has,
                err,
            ))?;
            if !has || r3_c_cseg_gorder_group(seg, col) >= 0 {
                return Ok(false);
            }
            let mut lo = (*r).lo;
            let mut hi = (*r).hi;
            if (*r).is_str {
                let mut ok = false;
                check_status(r3_c_cseg_gorder_strkeys_try(
                    seg, col, r, &mut lo, &mut hi, &mut ok, err,
                ))?;
                if !ok {
                    return Ok(false);
                }
            }
            let nsb = seg_nsb(seg);
            let mut exact_p = ptr::null_mut();
            check_status(palloc_try(nsb.max(1) as usize, &mut exact_p, err))?;
            let exact = exact_p as *mut bool;
            let keyed = r3_c_cseg_keyed(seg_entry(seg));
            let mut pm = [0u64; SIFT_PAGEMASK_WORDS];
            let body = (|| -> Result<bool, SiftStatus> {
                for u in 0..nsb {
                    let mut ok_pm = false;
                    check_status(r3_c_cseg_unit_pagemask_try(
                        seg,
                        u,
                        pm.as_mut_ptr(),
                        &mut ok_pm,
                        err,
                    ))?;
                    let cov = if ok_pm {
                        if keyed {
                            col_range_allvisible_impl(
                                (*cu).src,
                                seg,
                                pm[0] as u32,
                                (pm[0] >> 32) as u32,
                                err,
                            )?
                        } else {
                            col_sb_covers_impl(
                                (*cu).src,
                                seg,
                                r3_c_cseg_unit_sb(seg, u),
                                ptr::null(),
                                pm.as_ptr(),
                                err,
                            )?
                        }
                    } else {
                        false
                    };
                    *exact.add(u as usize) = cov;
                }
                if !segments_current_impl((*cu).src, err)? {
                    return Ok(false);
                }
                let mut nread = 0u32;
                for u in 0..nsb {
                    let mut dirty = false;
                    if *exact.add(u as usize) {
                        check_status(r3_c_cseg_dirty_try(seg, u, &mut dirty, err))?;
                    }
                    let ex = *exact.add(u as usize) && !dirty;
                    *exact.add(u as usize) = ex;
                    if !ex {
                        nread += 1;
                    }
                }
                if nread == 0 {
                    let mut m = 0u32;
                    check_status(r3_c_cseg_gorder_count_try(
                        seg,
                        col,
                        (*r).is_str,
                        lo,
                        hi,
                        &mut m,
                        err,
                    ))?;
                    *rows = m as u64;
                    return Ok(m != u32::MAX);
                }
                if keyed || (nread as u64) * 4 > nsb as u64 {
                    return Ok(false);
                }
                let mut cnt = 0u64;
                let mut ok_each = false;
                check_status(r3_c_cseg_gorder_each_exact_try(
                    seg,
                    col,
                    (*r).is_str,
                    lo,
                    hi,
                    exact,
                    &mut cnt,
                    &mut ok_each,
                    err,
                ))?;
                if !ok_each {
                    return Ok(false);
                }
                for u in 0..nsb {
                    if !*exact.add(u as usize) {
                        check_status(r3_c_bms_add_member_try(
                            cx,
                            read_bms,
                            r3_c_cseg_unit_sb(seg, u) as c_int,
                            err,
                        ))?;
                    }
                }
                *rows = cnt;
                Ok(true)
            })();
            let _ = pfree_try(exact_p, err);
            body
        })();
        match res {
            Ok(v) => {
                *out = v;
                SiftStatus::Ok
            }
            Err(s) => s,
        }
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_unit_super(
    unit: *const SiftColUnitC,
    seg: *mut *mut c_void,
    k: *mut u32,
) -> bool {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let cu = (*unit).priv_ptr as *const ColUnitC;
        *seg = (*cu).seg;
        (*cu).nsu > 0 && r3_c_cseg_super_of((*cu).seg, (*cu).u, (*cu).nsu, k)
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_unit_stored(
    unit: *const SiftColUnitC,
    seg: *mut *mut c_void,
    u: *mut u32,
) -> bool {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let cu = (*unit).priv_ptr as *const ColUnitC;
        if (*cu).seg.is_null() || (*cu).nsu > 0 {
            return false;
        }
        *seg = (*cu).seg;
        *u = (*cu).u;
        true
    }
}
