use super::*;
use sift_pg_base::zero::FromZeros;
pub(crate) unsafe fn pcontrib_fold_blob_inner(
    bytes: *const c_char,
    len: u32,
    shape: SiftScopeShapeC,
    has_time: bool,
    dual_excl: bool,
    all: *mut SiftScopeCubeAccC,
    months: *mut SiftScopeMonthTableC,
    days: *mut SiftScopeDayTableC,
    excl: *mut *mut SiftKeyExclC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let hsz_min = size_of::<SiftScopePartContribBlobHdrC>();
        if (len as usize) < hsz_min {
            return Ok(false);
        }
        let sl = sift_pg_base::guard::opt_slice(bytes.cast::<u8>(), len as usize);
        let mut hdr = SiftScopePartContribBlobHdrC::default();
        sift_pg_base::guard::copy_opt(sl.as_ptr(), ptr::from_mut(&mut hdr).cast::<u8>(), hsz_min);
        let mut pos = pcontrib_hdr_size(&hdr) as usize;
        if (len as usize) < pos
            || (pos as u64)
                + u64::from(hdr.all_len)
                + u64::from(hdr.months_len)
                + u64::from(hdr.days_len)
                + u64::from(hdr.excl_len)
                != u64::from(len)
        {
            return Ok(false);
        }
        if hdr.all_len > 0 {
            let mut c: SiftScopeCubeAccC = FromZeros::new_zeroed();
            let ok = scube_read_slice(
                &sl[pos..pos + hdr.all_len as usize],
                true,
                true,
                &raw mut c,
                err,
            )?;
            if !ok {
                return Ok(false);
            }
            let st = crate::status_of(err, scube_merge_inner(all, &c, ptr::null()));
            sift_scube_free(&mut c);
            st.into_result()?;
            pos += hdr.all_len as usize;
        }
        if hdr.months_len > 0 {
            if (has_time && !months.is_null()) || hdr.all_len == 0 {
                let mp = if has_time { months } else { ptr::null_mut() };
                let ap = if hdr.all_len == 0 {
                    all
                } else {
                    ptr::null_mut()
                };
                if !fold_months_blob(
                    &sl[pos..pos + hdr.months_len as usize],
                    hdr.nmonths,
                    shape,
                    mp,
                    ap,
                    err,
                )? {
                    return Ok(false);
                }
            }
            pos += hdr.months_len as usize;
        }
        if hdr.days_len > 0 {
            if has_time && !days.is_null() {
                let mut dok = false;
                crate::check_status(crate::status_of(
                    err,
                    sift_rs_f2a_l1_days_read(bytes.add(pos), hdr.days_len, days, &mut dok),
                ))?;
                if !dok {
                    return Ok(false);
                }
            }
            pos += hdr.days_len as usize;
        }
        if hdr.excl_len > 0 && dual_excl && !excl.is_null() {
            crate::check_status(crate::status_of(
                err,
                crate::cube::ensure_key_excl(excl, shape),
            ))?;
            let ex = &mut **excl;
            let mut ea: SiftScopeCubeAccC = FromZeros::new_zeroed();
            let eok = l1_excl_fold_inner(
                bytes.add(pos),
                hdr.excl_len,
                &raw mut ea,
                &mut ex.months,
                &mut ex.days,
                err,
            )?;
            if !eok {
                return Ok(false);
            }
            let st = crate::status_of(err, scube_merge_inner(&mut ex.all, &ea, ptr::null()));
            sift_scube_free(&mut ea);
            st.into_result()?;
        }
        Ok(true)
    }
}
pub unsafe fn sift_rs_f2a_pcontrib_fold_blob(
    bytes: *const c_char,
    len: u32,
    shape: SiftScopeShapeC,
    has_time: bool,
    dual_excl: bool,
    all: *mut SiftScopeCubeAccC,
    months: *mut SiftScopeMonthTableC,
    days: *mut SiftScopeDayTableC,
    excl: &mut *mut SiftKeyExclC,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        match unsafe {
            pcontrib_fold_blob_inner(
                bytes, len, shape, has_time, dual_excl, all, months, days, excl, err,
            )
        } {
            Ok(ok) => {
                *ok_out = ok;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    })
}
pub(crate) unsafe fn pcontrib_read_hdr_inner(
    sec: *const crate::cube::abi::SiftScopeSectionC,
    hdr: &mut SiftScopePartContribHdrC,
) -> Result<bool, sift_host::SiftError> {
    let hsz = size_of::<SiftScopePartContribHdrC>() as u64;
    let Some((slen, tail)) =
        (unsafe { crate::f2::cube::read_sec_tail_pod::<SiftScopePartContribHdrC>(sec)? })
    else {
        return Ok(false);
    };
    *hdr = tail;
    Ok(hdr.magic == SIFT_PART_CONTRIB_MAGIC
        && hdr.dir_off
            + u64::from(hdr.nentries) * (size_of::<SiftScopePartContribEntryC>() as u64)
            + hsz
            == slen)
}
pub unsafe fn sift_rs_f2a_pcontrib_read_hdr(
    sec: *const crate::cube::abi::SiftScopeSectionC,
    hdr: *mut SiftScopePartContribHdrC,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        match pcontrib_read_hdr_inner(sec, &mut *hdr) {
            Ok(ok) => {
                *ok_out = ok;
                Ok(())
            }
            Err(st) => Err(st),
        }
    }
}
pub(crate) unsafe fn pcontrib_key_range_inner(
    sec: *const crate::cube::abi::SiftScopeSectionC,
    hdr: &SiftScopePartContribHdrC,
    key_ord: u32,
    lo_out: &mut u32,
    hi_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let e_sz = size_of::<SiftScopePartContribEntryC>() as u64;
        let mut lo = match crate::f2::cube::lower_bound_u32(hdr.nentries, |mid| {
            let e: SiftScopePartContribEntryC =
                crate::f2::cube::read_pod(sec, hdr.dir_off + u64::from(mid) * e_sz)?;
            Ok(e.key_ord < key_ord)
        }) {
            Ok(v) => v,
            Err(e) => return Err(e),
        };
        *lo_out = lo;
        while lo < hdr.nentries {
            let e: SiftScopePartContribEntryC =
                crate::f2::cube::read_pod(sec, hdr.dir_off + u64::from(lo) * e_sz)?;
            if e.key_ord != key_ord {
                break;
            }
            lo += 1;
        }
        *hi_out = lo;
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_pcontrib_key_range(
    sec: *const crate::cube::abi::SiftScopeSectionC,
    hdr: &SiftScopePartContribHdrC,
    key_ord: u32,
    lo_out: &mut u32,
    hi_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe { pcontrib_key_range_inner(sec, hdr, key_ord, &mut *lo_out, &mut *hi_out) }
}
#[derive(Default)]
pub(crate) struct ColdTables {
    pub(crate) all: *mut SiftScopeCubeAccC,
    pub(crate) months: *mut SiftScopeMonthTableC,
    pub(crate) days: *mut SiftScopeDayTableC,
    pub(crate) excl: *mut SiftKeyExclC,
}
impl Drop for ColdTables {
    fn drop(&mut self) {
        use crate::cube::{dayblock::sift_sday_free, kept::free_pg_table};
        unsafe {
            free_pg_table(self.all, sift_scube_free);
            free_pg_table(self.months, sift_smonth_free);
            free_pg_table(self.days, sift_sday_free);
            sift_pcontrib_free_excl(&mut self.excl);
        }
    }
}
pub(crate) unsafe fn load_cold(
    old: *const crate::cube::abi::SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    old_ord: u32,
    dirty: &[u64],
    shape: SiftScopeShapeC,
    err: *mut SiftErrBuf,
) -> Result<Option<ColdTables>, SiftStatus> {
    unsafe { load_cold_opts(old, r, old_ord, dirty, shape, true, err) }
}
pub(crate) unsafe fn load_cold_opts(
    old: *const crate::cube::abi::SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    old_ord: u32,
    dirty: &[u64],
    shape: SiftScopeShapeC,
    need_days: bool,
    err: *mut SiftErrBuf,
) -> Result<Option<ColdTables>, SiftStatus> {
    unsafe {
        let mut tables = ColdTables::default();
        let MetaPcontribInfo {
            is_part_aligned,
            has_time,
            dual,
            ..
        } = meta_pcontrib_info(old);
        if !is_part_aligned || r.is_null() {
            return Ok(None);
        }
        crate::f2::cube::abi::sift_f2a_phase_visit_pcontrib(14);
        let (mut blob_sec, mut dir_off, mut is_v3, mut lo) = (ptr::null(), 0u64, false, 0u32);
        let mut hi = 0u32;
        crate::check_status(crate::status_of(
            err,
            v3_contrib_span_inner(
                old,
                old_ord,
                &mut blob_sec,
                &mut dir_off,
                &mut is_v3,
                &mut lo,
                &mut hi,
            ),
        ))?;
        let source = crate::cube::dirty::repair::ColdSource {
            old,
            root: &*r,
            dirty,
            shape,
            dual,
        };
        if lo == hi {
            let rflags = (*r).flags;
            if (rflags & SIFT_L2_PART_LOCAL) != 0 && shape_needs_pcontrib(&shape) {
                return Ok(None);
            }
            if !shape_needs_pcontrib(&shape) {
                if !source.fold(&mut tables, true, err)? {
                    return Ok(None);
                }
            } else {
                let mut pid = 0u64;
                crate::check_status(crate::status_of(
                    err,
                    sift_rs_f2a_pcontrib_single_part_id(old, r, &mut pid),
                ))?;
                if pid == 0 || dirty.binary_search(&pid).is_ok() {
                    return Ok(Some(tables));
                }
                let mut buf_data = palloc(1024, false).cast::<c_char>();
                let mut si = crate::f2::cube::abi::StringInfoDataC {
                    data: buf_data,
                    len: 0,
                    maxlen: 1024,
                    cursor: 0,
                };
                *buf_data = 0;
                let mut ok = false;
                let st = crate::status_of(
                    err,
                    sift_rs_f2a_pcontrib_encode_l2(
                        old,
                        r,
                        old_ord,
                        ptr::from_mut(&mut si).cast(),
                        &mut ok,
                    ),
                );
                buf_data = si.data;
                if !st.is_ok() {
                    pfree(buf_data);
                    return Err(st);
                }
                let mut blob_has_days = false;
                if ok {
                    let bh_sz = size_of::<SiftScopePartContribBlobHdrC>();
                    if (si.len as usize) >= bh_sz {
                        let mut bhdr = SiftScopePartContribBlobHdrC::default();
                        sift_pg_base::guard::copy_opt(
                            buf_data.cast::<u8>(),
                            ptr::from_mut(&mut bhdr).cast::<u8>(),
                            bh_sz,
                        );
                        blob_has_days = bhdr.days_len > 0;
                    }
                    let st = tables.ensure_opts(shape, has_time, need_days, err);
                    if !st.is_ok() {
                        pfree(buf_data);
                        return Err(st);
                    }
                    let fres = pcontrib_fold_blob_inner(
                        buf_data,
                        si.len as u32,
                        shape,
                        has_time,
                        dual,
                        tables.all,
                        tables.months,
                        tables.days,
                        &mut tables.excl,
                        err,
                    );
                    pfree(buf_data);
                    ok = fres?;
                } else {
                    pfree(buf_data);
                }
                if ok && has_time && (need_days || dual) && !blob_has_days {
                    ok = source.fold(&mut tables, false, err)?;
                }
                if !ok {
                    return Ok(None);
                }
            }
        } else {
            let mut folded_blobs = 0u32;
            let mut missing_blob_days = false;
            let bsec_len = sift_f2a_section_len(blob_sec);
            let bh_sz = size_of::<SiftScopePartContribBlobHdrC>();
            for i in lo..hi {
                let (mut part_id, mut cube_off, mut cube_len) = (0u64, 0u64, 0u32);
                crate::check_status(crate::status_of(
                    err,
                    v3_contrib_entry_at_inner(
                        old,
                        is_v3,
                        dir_off,
                        i,
                        &mut part_id,
                        &mut cube_off,
                        &mut cube_len,
                    ),
                ))?;
                if dirty.binary_search(&part_id).is_ok() {
                    continue;
                }
                crate::check_status(tables.ensure_opts(shape, has_time, need_days, err))?;
                if cube_off > bsec_len || u64::from(cube_len) > bsec_len - cube_off {
                    return Ok(None);
                }
                let (owned, bytes) =
                    crate::f2::cube::bytes_view(blob_sec, cube_off, u64::from(cube_len))
                        .map_err(|e| crate::status_of(err, Err(e)))?;
                folded_blobs += 1;
                if (cube_len as usize) >= bh_sz {
                    let mut bhdr = SiftScopePartContribBlobHdrC::default();
                    sift_pg_base::guard::copy_opt(
                        bytes.cast::<u8>(),
                        ptr::from_mut(&mut bhdr).cast::<u8>(),
                        bh_sz,
                    );
                    if bhdr.days_len == 0 {
                        missing_blob_days = true;
                    }
                } else {
                    missing_blob_days = true;
                }
                let fres = pcontrib_fold_blob_inner(
                    bytes,
                    cube_len,
                    shape,
                    has_time,
                    dual,
                    tables.all,
                    tables.months,
                    tables.days,
                    &mut tables.excl,
                    err,
                );
                if !owned.is_null() {
                    pfree(owned);
                }
                if !fres? {
                    return Ok(None);
                }
            }
            if has_time
                && (need_days || dual)
                && (folded_blobs == 0 || missing_blob_days)
                && !tables.all.is_null()
            {
                if !tables.days.is_null() {
                    crate::f2::cube::dayblock::sift_sday_clear(tables.days);
                }
                if !tables.excl.is_null() {
                    crate::f2::cube::dayblock::sift_sday_clear(&mut (*tables.excl).days);
                }
                if !source.fold(&mut tables, false, err)? {
                    return Ok(None);
                }
            }
        }
        if !tables.months.is_null() {
            sift_smonth_sort(tables.months);
        }
        if !tables.days.is_null() {
            sift_sday_sort(tables.days);
        }
        if !tables.excl.is_null() {
            sift_smonth_sort(&(*tables.excl).months);
            sift_sday_sort(&(*tables.excl).days);
        }
        Ok(Some(tables))
    }
}
