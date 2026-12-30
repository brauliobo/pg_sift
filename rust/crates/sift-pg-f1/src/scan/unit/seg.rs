use super::*;
use crate::scan::source::seg_nsb;
unsafe fn table_allvisible_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
) -> Result<bool, SiftError> {
    unsafe {
        let nsb = seg_nsb(&*seg);
        let vis = &raw const (*src).visibility;
        let mut av = [0u64; SIFT_PAGEMASK_WORDS];
        for u in 0..nsb {
            host_result!(vis_sb_mask_try(vis, cseg_unit_sb(seg, u), av.as_mut_ptr()))?;
            if av.iter().any(|&w| w != u64::MAX) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
unsafe fn seg_exact_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
) -> Result<bool, SiftError> {
    unsafe {
        let nsb = seg_nsb(&*seg);
        let flags: u32 = (*src).flags;
        if (flags & COLO_TABLE) != 0 {
            if !table_allvisible_impl(src, seg)? {
                return Ok(false);
            }
            let mut dirty = false;
            cseg_dirty_any_try(seg, 0, nsb, &mut dirty)?;
            return Ok(!dirty);
        }
        let keyed = cseg_keyed(seg_entry(seg));
        let mut pm = [0u64; SIFT_PAGEMASK_WORDS];
        for u in 0..nsb {
            let mut ok = false;
            cseg_unit_pagemask_try(seg, u, pm.as_mut_ptr(), &mut ok)?;
            if !ok {
                return Ok(false);
            }
            let cov = if keyed {
                col_range_allvisible_impl(src, seg, pm[0] as u32, (pm[0] >> 32) as u32)?
            } else {
                col_sb_covers_impl(src, seg, cseg_unit_sb(seg, u), ptr::null(), pm.as_ptr())?
            };
            if !cov {
                return Ok(false);
            }
        }
        if !segments_current_impl(src)? {
            return Ok(false);
        }
        let mut dirty = false;
        cseg_dirty_any_try(seg, 0, nsb, &mut dirty)?;
        Ok(!dirty)
    }
}
unsafe fn seg_overflows_impl(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let nsb = seg_nsb(&*seg);
        let mut z = SiftCZoneC::default();
        for u in 0..nsb {
            host_result!(cseg_zone_try(seg, col, u, &mut z))?;
            if (z.flags & SIFT_COLZ_OVERFLOW) != 0 {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
unsafe fn units_allvisible_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    first: u32,
    n: u32,
) -> Result<bool, SiftError> {
    unsafe {
        let mut pm = [0u64; SIFT_SUPER_MAX_FAN * SIFT_PAGEMASK_WORDS];
        cseg_unit_pagemasks_try(seg, first, n, pm.as_mut_ptr())?;
        let keyed = cseg_keyed(seg_entry(seg));
        for i in 0..n as usize {
            let m = pm.as_ptr().add(i * SIFT_PAGEMASK_WORDS);
            let cov = if keyed {
                col_range_allvisible_impl(src, seg, (*m) as u32, ((*m) >> 32) as u32)?
            } else {
                col_sb_covers_impl(
                    src,
                    seg,
                    cseg_unit_sb(seg, first + i as u32),
                    ptr::null(),
                    m,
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
fn keep_all(c: &ColCursorC, first: u32, n: u32) -> bool {
    unsafe {
        for i in 0..n {
            if !bit_test(c.keep, first + i) {
                return false;
            }
        }
        true
    }
}
pub(crate) unsafe fn col_super_take_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    c: *mut ColCursorC,
    cu: *mut ColUnitC,
) -> Result<bool, SiftError> {
    unsafe {
        let seg = (*c).seg;
        if (*c).cur + SIFT_SUPER_MIN_FAN > (*c).end
            || (*c).cur < (*c).nosuper_to
            || cseg_super_fan(seg) == 0
            || !keep_all(&*c, (*c).cur, SIFT_SUPER_MIN_FAN)
        {
            return Ok(false);
        }
        let (mut skip, mut k) = (0u32, 0u32);
        while cseg_super_at(seg, (*c).cur, skip, &mut k) {
            skip += 1;
            let (mut first, mut n) = (0u32, 0u32);
            cseg_super_range(seg, k, &mut first, &mut n);
            if n < SIFT_SUPER_MIN_FAN
                || (*c).cur + n > (*c).end
                || !keep_all(&*c, (*c).cur, n)
                || !units_allvisible_impl(src, seg, (*c).cur, n)?
            {
                continue;
            }
            if !segments_current_impl(src)? {
                return Ok(false);
            }
            jitter();
            let mut dirty = false;
            cseg_dirty_any_try(seg, (*c).cur, n, &mut dirty)?;
            if dirty {
                continue;
            }
            let (sbdir, mut rows) = ((*seg).sbdir, 0u32);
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
pub(crate) unsafe fn sift_rs_unit_chunk_sel(
    cu: *mut ColUnitC,
    col: c_int,
    idx: *const u32,
    m: u32,
    c: *mut SiftCChunkC,
    out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { status_out(unit_chunk_sel_impl(cu, col, idx, m, c), out, err) }
}
pub unsafe fn sift_rs_segments_pin(
    src: *mut crate::abi::src::SiftColSourceC,
    flags: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { result_to_status(err, segments_pin_impl(src, flags)) }
}
pub unsafe fn sift_rs_col_hf_open(src: *mut u8, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { hf_open_pg_try(src.cast(), err) }
}
pub(crate) unsafe fn sift_rs_col_hf_unit(
    src: *mut crate::abi::src::SiftColSourceC,
    cu: *const ColUnitC,
    out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { status_out(col_hf_unit_impl(src, cu), out, err) }
}
pub(crate) unsafe fn sift_rs_col_hf_filter_page(
    src: *mut crate::abi::src::SiftColSourceC,
    blk: u32,
    offmask: *mut u64,
    left: *mut c_int,
    out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { status_out(col_hf_filter_page_impl(src, blk, offmask, left), out, err) }
}
pub(crate) unsafe fn sift_rs_unit_allvisible(
    cu: *mut ColUnitC,
    out: &mut *const u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { status_out(unit_allvisible_impl(cu), out, err) }
}
pub unsafe extern "C" fn sift_rs_unit_allvisible_vm(
    cu: *mut ColUnitC,
    out: *mut *const u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { status_out(unit_allvisible_vm_impl(cu), out, err) }
}
pub(crate) unsafe fn sift_rs_col_zone(
    unit: *const SiftColUnitC,
    col: c_int,
    zone: *mut SiftColZoneC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (cu, mut z) = ((*unit).priv_ptr as *mut ColUnitC, SiftCZoneC::default());
        if !(*cu).seg.is_null() {
            let st = cseg_zone_try((*cu).seg, col, (*cu).u, &mut z, err);
            if st != SiftStatus::Ok {
                return st;
            }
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
pub(crate) unsafe fn sift_rs_unit_pages_allvisible(
    cu: *mut ColUnitC,
    out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { status_out(unit_pages_allvisible_impl(cu), out, err) }
}
pub unsafe fn sift_rs_col_unit_allvisible(
    unit: *const SiftColUnitC,
    out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        status_out(
            (|| -> Result<bool, SiftError> {
                Ok(unit_clean_impl(cu)? && unit_pages_allvisible_impl(cu)?)
            })(),
            out,
            err,
        )
    }
}
pub unsafe fn sift_rs_col_unit_seg_count(
    unit: *const SiftColUnitC,
    col: c_int,
    op: c_int,
    c: *const SiftColValueC,
    rows: *mut u64,
    out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        let flags: u32 = (*(*cu).src).flags;
        if (*cu).seg.is_null() || (flags & COLO_TABLE) != 0 || !cseg_dict_counted((*cu).seg, col) {
            *out = false;
            return SiftStatus::Ok;
        }
        result_to_status(
            err,
            (|| -> Result<(), SiftError> {
                if !seg_exact_impl((*cu).src, (*cu).seg)? {
                    *out = false;
                    return Ok(());
                }
                cseg_dict_count_try((*cu).seg, col, op, c, rows, out)
            })(),
        )
    }
}
pub(crate) unsafe fn sift_rs_col_unit_seg_elems(
    unit: &SiftColUnitC,
    p: *const SiftColPredC,
    rows: *mut u64,
    out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        let seg = (*cu).seg;
        let flags: u32 = (*(*cu).src).flags;
        if seg.is_null() || (flags & COLO_TABLE) != 0 {
            *out = false;
            return SiftStatus::Ok;
        }
        let group = i32::from((*(*seg_schema(seg)).cols.add((*p).col as usize)).parent);
        if group < 0 {
            *out = false;
            return SiftStatus::Ok;
        }
        status_out(
            (|| -> Result<bool, SiftError> {
                if seg_overflows_impl(seg, (*p).col)? || seg_overflows_impl(seg, group)? {
                    return Ok(false);
                }
                if !scan_point_count_impl((*cu).src, seg, &*p, rows)? {
                    return Ok(false);
                }
                seg_exact_impl((*cu).src, seg)
            })(),
            out,
            err,
        )
    }
}
pub unsafe fn sift_rs_col_unit_seg_ktab(
    unit: *const SiftColUnitC,
    col: c_int,
    out: *mut *const SiftCHistDimC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        if (*cu).seg.is_null() {
            *out = ptr::null();
            return SiftStatus::Ok;
        }
        status_out(
            (|| -> Result<*const SiftCHistDimC, SiftError> {
                let mut kt = ptr::null();
                cseg_ktab_try((*cu).seg, col, &mut kt)?;
                if kt.is_null() || !seg_exact_impl((*cu).src, (*cu).seg)? {
                    return Ok(ptr::null());
                }
                Ok(kt)
            })(),
            out,
            err,
        )
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_col_unit_seg_range(
    unit: &SiftColUnitC,
    col: c_int,
    r: *const SiftColRangeC,
    cx: *mut sift_abi::HostMemCtx,
    rows: *mut u64,
    read_bms: *mut *mut c_void,
    out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *read_bms = ptr::null_mut();
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        let seg = (*cu).seg;
        let flags: u32 = (*(*cu).src).flags;
        if seg.is_null() || (flags & COLO_TABLE) != 0 {
            *out = false;
            return SiftStatus::Ok;
        }
        status_out(
            (|| -> Result<bool, SiftError> {
                let mut entries = 0u32;
                let mut values = 0u32;
                let mut has = false;
                cseg_gorder_info_try(seg, col, &mut entries, &mut values, &mut has)?;
                if !has || cseg_gorder_group(seg, col) >= 0 {
                    return Ok(false);
                }
                let mut lo = (*r).lo;
                let mut hi = (*r).hi;
                if (*r).is_str {
                    let mut ok = false;
                    host_result!(cseg_gorder_strkeys_try(
                        seg, col, r, &mut lo, &mut hi, &mut ok
                    ))?;
                    if !ok {
                        return Ok(false);
                    }
                }
                let nsb = seg_nsb(&*seg);
                let exact = palloc_typed::<bool>(nsb.max(1) as usize)?;
                let keyed = cseg_keyed(seg_entry(seg));
                let mut pm = [0u64; SIFT_PAGEMASK_WORDS];
                let body = (|| -> Result<bool, SiftError> {
                    for u in 0..nsb {
                        let mut ok_pm = false;
                        cseg_unit_pagemask_try(seg, u, pm.as_mut_ptr(), &mut ok_pm)?;
                        let cov = if ok_pm {
                            if keyed {
                                col_range_allvisible_impl(
                                    (*cu).src,
                                    seg,
                                    pm[0] as u32,
                                    (pm[0] >> 32) as u32,
                                )?
                            } else {
                                col_sb_covers_impl(
                                    (*cu).src,
                                    seg,
                                    cseg_unit_sb(seg, u),
                                    ptr::null(),
                                    pm.as_ptr(),
                                )?
                            }
                        } else {
                            false
                        };
                        *exact.add(u as usize) = cov;
                    }
                    if !segments_current_impl((*cu).src)? {
                        return Ok(false);
                    }
                    let mut nread = 0u32;
                    for u in 0..nsb {
                        let mut dirty = false;
                        if *exact.add(u as usize) {
                            crate::seg::core_exports::sift_rs_unit_dirty(seg, u, &mut dirty)?;
                        }
                        let ex = *exact.add(u as usize) && !dirty;
                        *exact.add(u as usize) = ex;
                        if !ex {
                            nread += 1;
                        }
                    }
                    if nread == 0 {
                        let mut m = 0u32;
                        host_result!(cseg_gorder_count_try(seg, col, (*r).is_str, lo, hi, &mut m))?;
                        *rows = m as u64;
                        return Ok(m != u32::MAX);
                    }
                    if keyed || (nread as u64) * 4 > nsb as u64 {
                        return Ok(false);
                    }
                    let mut cnt = 0u64;
                    let mut ok_each = false;
                    host_result!(cseg_gorder_each_exact_try(
                        seg,
                        col,
                        (*r).is_str,
                        lo,
                        hi,
                        exact,
                        &mut cnt,
                        &mut ok_each
                    ))?;
                    if !ok_each {
                        return Ok(false);
                    }
                    for u in 0..nsb {
                        if !*exact.add(u as usize) {
                            host_result!(bms_add_member_try(
                                cx,
                                read_bms.cast(),
                                cseg_unit_sb(seg, u) as i32
                            ))?;
                        }
                    }
                    *rows = cnt;
                    Ok(true)
                })();
                pg_free(exact);
                body
            })(),
            out,
            err,
        )
    }
}
pub unsafe fn sift_col_unit_super(
    unit: *const SiftColUnitC,
    seg: &mut *mut sift_pg_col::host::types::SiftColSegmentC,
    k: &mut u32,
) -> bool {
    unsafe {
        let cu = (*unit).priv_ptr as *const ColUnitC;
        *seg = (*cu).seg;
        (*cu).nsu > 0 && cseg_super_of((*cu).seg, (*cu).u, (*cu).nsu, k)
    }
}
pub unsafe fn sift_col_unit_stored(
    unit: *const SiftColUnitC,
    seg: *mut *mut sift_pg_col::host::types::SiftColSegmentC,
    u: *mut u32,
) -> bool {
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
