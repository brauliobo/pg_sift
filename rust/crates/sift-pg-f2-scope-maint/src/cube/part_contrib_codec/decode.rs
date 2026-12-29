use super::*;
use sift_pg_base::zero::FromZeros;
pub(crate) struct PcontribFoldBlobInnerArgs {
    pub(crate) bytes: *const c_char,
    pub(crate) len: u32,
    pub(crate) shape: SiftScopeShapeC,
    pub(crate) has_time: bool,
    pub(crate) dual_excl: bool,
    pub(crate) all: *mut SiftScopeCubeAccC,
    pub(crate) months: *mut SiftScopeMonthTableC,
    pub(crate) days: *mut SiftScopeDayTableC,
    pub(crate) excl: *mut *mut SiftKeyExclC,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn pcontrib_fold_blob_inner(
    PcontribFoldBlobInnerArgs {
        bytes,
        len,
        shape,
        has_time,
        dual_excl,
        all,
        months,
        days,
        excl,
        err,
    }: PcontribFoldBlobInnerArgs,
) -> Result<bool, SiftStatus> {
    unsafe {
        let hsz_min = size_of::<SiftScopePartContribBlobHdrC>();
        if (len as usize) < hsz_min {
            return Ok(false);
        }
        let sl = slice::from_raw_parts(bytes.cast::<u8>(), len as usize);
        let mut hdr = SiftScopePartContribBlobHdrC::default();
        ptr::copy_nonoverlapping(sl.as_ptr(), ptr::from_mut(&mut hdr).cast::<u8>(), hsz_min);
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
            let st = scube_merge_inner(all, &c, ptr::null(), err);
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
                crate::check_status(sift_rs_f2a_l1_days_read(
                    bytes.add(pos),
                    hdr.days_len,
                    days,
                    &mut dok,
                    err,
                ))?;
                if !dok {
                    return Ok(false);
                }
            }
            pos += hdr.days_len as usize;
        }
        if hdr.excl_len > 0 && dual_excl && !excl.is_null() {
            crate::check_status(crate::cube::ensure_key_excl(excl, shape, err))?;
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
            let st = scube_merge_inner(&mut ex.all, &ea, ptr::null(), err);
            sift_scube_free(&mut ea);
            st.into_result()?;
        }
        Ok(true)
    }
}
#[derive(Debug)]
pub struct SiftRsF2aPcontribFoldBlobArgs<'a0, 'a1> {
    pub bytes: *const c_char,
    pub len: u32,
    pub shape: SiftScopeShapeC,
    pub has_time: bool,
    pub dual_excl: bool,
    pub all: *mut SiftScopeCubeAccC,
    pub months: *mut SiftScopeMonthTableC,
    pub days: *mut SiftScopeDayTableC,
    pub excl: &'a0 mut *mut SiftKeyExclC,
    pub ok_out: &'a1 mut bool,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_rs_f2a_pcontrib_fold_blob(
    SiftRsF2aPcontribFoldBlobArgs {
        bytes,
        len,
        shape,
        has_time,
        dual_excl,
        all,
        months,
        days,
        excl,
        ok_out,
        err,
    }: SiftRsF2aPcontribFoldBlobArgs<'_, '_>,
) -> SiftStatus {
    match unsafe {
        pcontrib_fold_blob_inner(PcontribFoldBlobInnerArgs {
            bytes,
            len,
            shape,
            has_time,
            dual_excl,
            all,
            months,
            days,
            excl,
            err,
        })
    } {
        Ok(ok) => {
            *ok_out = ok;
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}
pub(crate) unsafe fn pcontrib_read_hdr_inner(
    sec: *const crate::cube::abi::SiftScopeSectionC,
    hdr: &mut SiftScopePartContribHdrC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let hsz = size_of::<SiftScopePartContribHdrC>() as u64;
    let Some((slen, tail)) =
        (unsafe { crate::f2::cube::read_sec_tail_pod::<SiftScopePartContribHdrC>(sec, err)? })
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        match pcontrib_read_hdr_inner(sec, &mut *hdr, err) {
            Ok(ok) => {
                *ok_out = ok;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
pub(crate) unsafe fn pcontrib_key_range_inner(
    sec: *const crate::cube::abi::SiftScopeSectionC,
    hdr: &SiftScopePartContribHdrC,
    key_ord: u32,
    lo_out: &mut u32,
    hi_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let e_sz = size_of::<SiftScopePartContribEntryC>() as u64;
        let mut lo = match crate::f2::cube::lower_bound_u32(hdr.nentries, |mid| {
            let e: SiftScopePartContribEntryC =
                crate::f2::cube::read_pod(sec, hdr.dir_off + u64::from(mid) * e_sz, err)?;
            Ok(e.key_ord < key_ord)
        }) {
            Ok(v) => v,
            Err(st) => return st,
        };
        *lo_out = lo;
        while lo < hdr.nentries {
            let e: SiftScopePartContribEntryC =
                match crate::f2::cube::read_pod(sec, hdr.dir_off + u64::from(lo) * e_sz, err) {
                    Ok(v) => v,
                    Err(st) => return st,
                };
            if e.key_ord != key_ord {
                break;
            }
            lo += 1;
        }
        *hi_out = lo;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_f2a_pcontrib_key_range(
    sec: *const crate::cube::abi::SiftScopeSectionC,
    hdr: &SiftScopePartContribHdrC,
    key_ord: u32,
    lo_out: &mut u32,
    hi_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pcontrib_key_range_inner(sec, hdr, key_ord, &mut *lo_out, &mut *hi_out, err) }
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
        crate::check_status(v3_contrib_span_inner(
            crate::cube::native_v3_read::query::SiftRsF2aV3ContribSpanArgs {
                m: old,
                ord: old_ord,
                blob_sec: &mut blob_sec,
                dir_off: &mut dir_off,
                is_v3: &mut is_v3,
                lo: &mut lo,
                hi: &mut hi,
                err,
            },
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
                crate::check_status(sift_rs_f2a_pcontrib_single_part_id(old, r, &mut pid, err))?;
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
                let st = sift_rs_f2a_pcontrib_encode_l2(
                    old,
                    r,
                    old_ord,
                    ptr::from_mut(&mut si).cast(),
                    &mut ok,
                    err,
                );
                buf_data = si.data;
                if !st.is_ok() {
                    pfree(buf_data);
                    return Err(st);
                }
                if ok {
                    let st = tables.ensure_opts(shape, has_time, need_days, err);
                    if !st.is_ok() {
                        pfree(buf_data);
                        return Err(st);
                    }
                    let fres = pcontrib_fold_blob_inner(PcontribFoldBlobInnerArgs {
                        bytes: buf_data,
                        len: si.len as u32,
                        shape,
                        has_time,
                        dual_excl: dual,
                        all: tables.all,
                        months: tables.months,
                        days: tables.days,
                        excl: &mut tables.excl,
                        err,
                    });
                    pfree(buf_data);
                    ok = fres?;
                } else {
                    pfree(buf_data);
                }
                if ok && has_time && (need_days || dual) {
                    ok = source.fold(&mut tables, false, err)?;
                }
                if !ok {
                    return Ok(None);
                }
            }
        } else {
            let mut any_blob_days = false;
            let bsec_len = sift_f2a_section_len(blob_sec);
            let bh_sz = size_of::<SiftScopePartContribBlobHdrC>();
            for i in lo..hi {
                let (mut part_id, mut cube_off, mut cube_len) = (0u64, 0u64, 0u32);
                crate::check_status(v3_contrib_entry_at_inner(
                    crate::cube::native_v3_read::query::SiftRsF2aV3ContribEntryAtArgs {
                        m: old,
                        is_v3,
                        dir_off,
                        idx: i,
                        part_id: &mut part_id,
                        cube_off: &mut cube_off,
                        cube_len: &mut cube_len,
                        err,
                    },
                ))?;
                if dirty.binary_search(&part_id).is_ok() {
                    continue;
                }
                crate::check_status(tables.ensure_opts(shape, has_time, need_days, err))?;
                if cube_off > bsec_len || u64::from(cube_len) > bsec_len - cube_off {
                    return Ok(None);
                }
                let (owned, bytes) =
                    crate::f2::cube::bytes_view(blob_sec, cube_off, u64::from(cube_len), err)?;
                if (cube_len as usize) >= bh_sz {
                    let mut bhdr = SiftScopePartContribBlobHdrC::default();
                    ptr::copy_nonoverlapping(
                        bytes.cast::<u8>(),
                        ptr::from_mut(&mut bhdr).cast::<u8>(),
                        bh_sz,
                    );
                    if bhdr.days_len > 0 {
                        any_blob_days = true;
                    }
                }
                let fres = pcontrib_fold_blob_inner(PcontribFoldBlobInnerArgs {
                    bytes,
                    len: cube_len,
                    shape,
                    has_time,
                    dual_excl: dual,
                    all: tables.all,
                    months: tables.months,
                    days: tables.days,
                    excl: &mut tables.excl,
                    err,
                });
                if !owned.is_null() {
                    pfree(owned);
                }
                if !fres? {
                    return Ok(None);
                }
            }
            if has_time && (need_days || dual) && !any_blob_days && !tables.all.is_null() {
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
