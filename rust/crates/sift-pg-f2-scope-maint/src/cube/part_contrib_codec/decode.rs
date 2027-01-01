use super::*;
use crate::cube::abi::Section;
use crate::cube::native_v3_read::ContribDir;
use crate::f2::cube::abi::SIFT_SMETA_DUAL_EXCL;
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::host::record_bytes_mut;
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
) -> Result<bool, sift_host::SiftError> {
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
            let ok = scube_read_slice(&sl[pos..pos + hdr.all_len as usize], true, true, &raw mut c)?;
            if !ok {
                return Ok(false);
            }
            let res = scube_merge_inner(all, &c);
            sift_scube_free(&mut c);
            res?;
            pos += hdr.all_len as usize;
        }
        if hdr.months_len > 0 {
            if (has_time && !months.is_null()) || hdr.all_len == 0 {
                let mp = if has_time { months } else { ptr::null_mut() };
                let ap = if hdr.all_len == 0 { all } else { ptr::null_mut() };
                if !fold_months_blob(&sl[pos..pos + hdr.months_len as usize], hdr.nmonths, shape, mp, ap.as_mut())? {
                    return Ok(false);
                }
            }
            pos += hdr.months_len as usize;
        }
        if hdr.days_len > 0 {
            if has_time && !days.is_null() {
                let mut dok = false;
                sift_rs_f2a_l1_days_read(bytes.add(pos), hdr.days_len, days, &mut dok)?;
                if !dok {
                    return Ok(false);
                }
            }
            pos += hdr.days_len as usize;
        }
        if hdr.excl_len > 0 && dual_excl && !excl.is_null() {
            crate::cube::ensure_key_excl(excl, shape)?;
            let ex = &mut **excl;
            let mut ea: SiftScopeCubeAccC = FromZeros::new_zeroed();
            let eok = l1_excl_fold_inner(bytes.add(pos), hdr.excl_len, &raw mut ea, &mut ex.months, &mut ex.days)?;
            if !eok {
                return Ok(false);
            }
            let res = scube_merge_inner(&mut ex.all, &ea);
            sift_scube_free(&mut ea);
            res?;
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
    unsafe {
        *ok_out = pcontrib_fold_blob_inner(bytes, len, shape, has_time, dual_excl, all, months, days, excl)?;
        Ok(())
    }
}
pub(crate) fn pcontrib_hdr(sec: Section<'_>) -> Result<Option<SiftScopePartContribHdrC>, SiftError> {
    let hsz = size_of::<SiftScopePartContribHdrC>() as u64;
    let entries =
        |hdr: &SiftScopePartContribHdrC| u64::from(hdr.nentries) * size_of::<SiftScopePartContribEntryC>() as u64;
    Ok(sec
        .read_tail::<SiftScopePartContribHdrC>()?
        .filter(|hdr| hdr.magic == SIFT_PART_CONTRIB_MAGIC && hdr.dir_off + entries(hdr) + hsz == sec.len()))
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
    old: &crate::cube::abi::SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    old_ord: u32,
    dirty: &[u64],
    shape: SiftScopeShapeC,
) -> Result<Option<ColdTables>, sift_host::SiftError> {
    unsafe { load_cold_opts(old, r, old_ord, dirty, shape, true) }
}
pub(crate) unsafe fn load_cold_opts(
    old: &crate::cube::abi::SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    old_ord: u32,
    dirty: &[u64],
    shape: SiftScopeShapeC,
    need_days: bool,
) -> Result<Option<ColdTables>, sift_host::SiftError> {
    unsafe {
        let mut tables = ColdTables::default();
        let (has_time, dual) = (old.hdr.time_leaf >= 0, old.hdr.flags & SIFT_SMETA_DUAL_EXCL != 0);
        if !old.is_part_aligned() || r.is_null() {
            return Ok(None);
        }
        crate::f2::cube::abi::sift_f2a_phase_visit_pcontrib(14);
        let dir = ContribDir::open(old)?;
        let span = dir.key_range(old_ord)?;
        let source = crate::cube::dirty::repair::ColdSource { old, root: &*r, dirty, shape, dual };
        if span.is_empty() {
            let rflags = (&*r).flags;
            if (rflags & SIFT_L2_PART_LOCAL) != 0 && shape_needs_pcontrib(&shape) {
                return Ok(None);
            }
            if !shape_needs_pcontrib(&shape) {
                if !source.fold(&mut tables, true)? {
                    return Ok(None);
                }
            } else {
                let mut pid = 0u64;
                sift_rs_f2a_pcontrib_single_part_id(old, r, &mut pid)?;
                if pid == 0 || dirty.binary_search(&pid).is_ok() {
                    return Ok(Some(tables));
                }
                let (mut blob, mut ok, mut blob_has_days) = (Vec::new(), false, false);
                sift_rs_f2a_pcontrib_encode_l2(old, r, old_ord, &mut blob, &mut ok)?;
                if ok {
                    if let Some(hdr) = blob.get(..size_of::<SiftScopePartContribBlobHdrC>()) {
                        let mut bhdr = SiftScopePartContribBlobHdrC::default();
                        record_bytes_mut(core::slice::from_mut(&mut bhdr)).copy_from_slice(hdr);
                        blob_has_days = bhdr.days_len > 0;
                    }
                    tables.ensure_opts(shape, has_time, need_days)?;
                    ok = pcontrib_fold_blob_inner(
                        blob.as_ptr().cast(),
                        blob.len() as u32,
                        shape,
                        has_time,
                        dual,
                        tables.all,
                        tables.months,
                        tables.days,
                        &mut tables.excl,
                    )?;
                }
                if ok && has_time && (need_days || dual) && !blob_has_days {
                    ok = source.fold(&mut tables, false)?;
                }
                if !ok {
                    return Ok(None);
                }
            }
        } else {
            let mut folded_blobs = 0u32;
            let mut missing_blob_days = false;
            let bh_sz = size_of::<SiftScopePartContribBlobHdrC>();
            for i in span {
                let cube = dir.entry(i)?;
                if dirty.binary_search(&cube.part_id).is_ok() {
                    continue;
                }
                tables.ensure_opts(shape, has_time, need_days)?;
                if !dir.cubes.fits(cube.off, u64::from(cube.len)) {
                    return Ok(None);
                }
                let bytes = dir.cubes.view(cube.off, u64::from(cube.len))?;
                folded_blobs += 1;
                if bytes.len() >= bh_sz {
                    let mut bhdr = SiftScopePartContribBlobHdrC::default();
                    sift_pg_base::guard::copy_opt(bytes.as_ptr(), ptr::from_mut(&mut bhdr).cast::<u8>(), bh_sz);
                    if bhdr.days_len == 0 {
                        missing_blob_days = true;
                    }
                } else {
                    missing_blob_days = true;
                }
                let fres = pcontrib_fold_blob_inner(
                    bytes.as_ptr().cast(),
                    cube.len,
                    shape,
                    has_time,
                    dual,
                    tables.all,
                    tables.months,
                    tables.days,
                    &mut tables.excl,
                );
                if !fres? {
                    return Ok(None);
                }
            }
            if has_time && (need_days || dual) && (folded_blobs == 0 || missing_blob_days) && !tables.all.is_null() {
                if !tables.days.is_null() {
                    crate::f2::cube::dayblock::sift_sday_clear(tables.days);
                }
                if !tables.excl.is_null() {
                    crate::f2::cube::dayblock::sift_sday_clear(&mut (&mut *tables.excl).days);
                }
                if !source.fold(&mut tables, false)? {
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
            sift_smonth_sort(&(&*tables.excl).months);
            sift_sday_sort(&(&*tables.excl).days);
        }
        Ok(Some(tables))
    }
}
