use crate::f2::cube::abi::{
    SIFT_SCOPE_NO_MONTH, SIFT_SCOPE_TOPK_RINGS_CAP, SIFT_SMETA_DUAL_EXCL, SiftMeasMaskC,
    SiftScopeCubeAccC, SiftScopeDayBlockEntryC, SiftScopeExclFooterC, SiftScopeExclKeyC,
    SiftScopeExclMonthCellC, SiftScopeNeedMaskC, SiftScopeYearCellC, sift_f2a_bytes_read,
    sift_f2a_dayblocks_range_read, sift_f2a_meta_excl_info, sift_f2a_scope_excl_cube_mask,
    sift_f2a_scope_excl_year_cube_mask, sift_f2a_scope_root_ordinal, sift_f2a_section_len,
    sift_f2a_v3_excl_cube, sift_f2a_v3_excl_days_cubes, sift_f2a_v3_excl_months,
    sift_f2a_v3_excl_year_cube, sift_f2a_v3_key_is_part_local,
};
use crate::f2::cube::cubewire::scube_read_ext_inner;
use crate::f2::cube::palloc;
use core::cmp::Ordering;
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
#[inline]
fn legacy_need(distinct: bool, dim_bins: bool) -> SiftScopeNeedMaskC {
    let all = SiftMeasMaskC {
        w: [u64::MAX, u64::MAX],
    };
    SiftScopeNeedMaskC {
        meas_mask: all,
        dim_mask: u32::MAX,
        map_mask: all,
        rollup_mask: u16::MAX,
        dset_mask: if distinct { u8::MAX } else { 0 },
        distinct,
        dim_bins,
    }
}
unsafe fn excl_find_key(
    excl_sec: *const crate::cube::abi::SiftScopeSectionC,
    key_ord: u32,
    ft: &mut SiftScopeExclFooterC,
    ek: &mut SiftScopeExclKeyC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let Some((slen, tail)) =
            crate::f2::cube::read_sec_tail_pod::<SiftScopeExclFooterC>(excl_sec, err)?
        else {
            return Ok(false);
        };
        *ft = tail;
        if ft.nkeys == 0
            || ft.keys_off > slen
            || ft.years_off > slen
            || ft.months_off > slen
            || ft.dayblocks_off > slen
        {
            return Ok(false);
        }
        let ek_sz = size_of::<SiftScopeExclKeyC>() as u64;
        let mut lo = 0u32;
        let mut hi = ft.nkeys;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            crate::check_status(crate::status_of(
                err,
                sift_f2a_bytes_read(
                    excl_sec,
                    ft.keys_off + u64::from(mid) * ek_sz,
                    ek_sz,
                    ptr::from_mut(ek).cast(),
                ),
            ))?;
            match ek.key_ord.cmp(&key_ord) {
                Ordering::Equal => return Ok(true),
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
            }
        }
        Ok(false)
    }
}
unsafe fn excl_find_cell<T: Copy>(
    excl_sec: *const crate::cube::abi::SiftScopeSectionC,
    base: u64,
    n: u32,
    key_at: usize,
    key: i32,
    cell: &mut T,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let sz = size_of::<T>() as u64;
        let mut lo = 0u32;
        let mut hi = n;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            crate::check_status(crate::status_of(
                err,
                sift_f2a_bytes_read(
                    excl_sec,
                    base + u64::from(mid) * sz,
                    sz,
                    ptr::from_mut(cell).cast(),
                ),
            ))?;
            let mut kb = [0u8; 4];
            ptr::copy_nonoverlapping(
                ptr::from_ref(cell).cast::<u8>().add(key_at),
                kb.as_mut_ptr(),
                4,
            );
            let k = i32::from_ne_bytes(kb);
            match k.cmp(&key) {
                Ordering::Equal => return Ok(true),
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
            }
        }
        Ok(false)
    }
}
enum ExclLookup {
    Done(SiftStatus),
    Found(ExclReadCtx, SiftScopeExclFooterC, SiftScopeExclKeyC),
}
unsafe fn excl_lookup_key(
    m: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
    v3_fallback: impl FnOnce() -> SiftStatus,
) -> ExclLookup {
    unsafe {
        let mut is_pl = false;
        let st = crate::status_of(err, sift_f2a_v3_key_is_part_local(m, key_ord, &mut is_pl));
        if !st.is_ok() {
            return ExclLookup::Done(st);
        }
        if is_pl {
            return ExclLookup::Done(v3_fallback());
        }
        let mut excl_sec = ptr::null();
        let mut flags = 0u32;
        sift_f2a_meta_excl_info(m, &mut excl_sec, &mut flags);
        let mut ft = SiftScopeExclFooterC::default();
        let mut ek = SiftScopeExclKeyC::default();
        let found = match excl_find_key(excl_sec, key_ord, &mut ft, &mut ek, err) {
            Ok(v) => v,
            Err(st) => return ExclLookup::Done(st),
        };
        if !found {
            *ok_out = false;
            return ExclLookup::Done(SiftStatus::Ok);
        }
        let ctx = ExclReadCtx {
            m,
            excl_sec,
            need,
            out,
            ok_out,
            err,
        };
        ExclLookup::Found(ctx, ft, ek)
    }
}
pub unsafe fn sift_rs_f2a_scope_excl_cube_mask_stored(
    m: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    month: i32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let (ctx, ft, ek) = match excl_lookup_key(m, key_ord, need, out, ok_out, err, || {
            crate::status_of(
                err,
                sift_f2a_v3_excl_cube(m, key_ord, month, need.distinct, out, ok_out),
            )
        }) {
            ExclLookup::Done(st) => return st,
            ExclLookup::Found(c, ft, ek) => (c, ft, ek),
        };
        if month == SIFT_SCOPE_NO_MONTH {
            return crate::f2::cube::write_ok_status(
                scube_read_ext_inner(m, ctx.excl_sec, ek.all_off, ek.all_len, need, out, err),
                ok_out,
            );
        }
        let mc_base = ft.months_off
            + u64::from(ek.month_dir_off) * (size_of::<SiftScopeExclMonthCellC>() as u64);
        ctx.read_cell::<SiftScopeExclMonthCellC>(
            (mc_base, u32::from(ek.nmonths)),
            (offset_of!(SiftScopeExclMonthCellC, month_id), month),
            |mc| (mc.cube_off, mc.cube_len),
        )
    })
}
struct ExclReadCtx {
    m: *const crate::cube::abi::SiftScopeMetaC,
    excl_sec: *const crate::cube::abi::SiftScopeSectionC,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
}
impl ExclReadCtx {
    unsafe fn read_cell<T: Copy + Default>(
        &self,
        dir: (u64, u32),
        key: (usize, i32),
        cube_span: fn(&T) -> (u64, u32),
    ) -> SiftStatus {
        unsafe {
            let mut cell = T::default();
            let found = match excl_find_cell(
                self.excl_sec,
                dir.0,
                dir.1,
                key.0,
                key.1,
                &mut cell,
                self.err,
            ) {
                Ok(v) => v,
                Err(st) => return st,
            };
            if !found {
                *self.ok_out = false;
                return SiftStatus::Ok;
            }
            let (coff, clen) = cube_span(&cell);
            crate::f2::cube::write_ok_status(
                scube_read_ext_inner(
                    self.m,
                    self.excl_sec,
                    coff,
                    clen,
                    self.need,
                    self.out,
                    self.err,
                ),
                self.ok_out,
            )
        }
    }
}
pub unsafe fn sift_rs_f2a_scope_excl_cube(
    m: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    month: i32,
    distinct: bool,
    out: *mut SiftScopeCubeAccC,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f2a_scope_excl_cube_mask(m, key_ord, month, legacy_need(distinct, true), out, ok_out)
    }
}
pub unsafe fn sift_rs_f2a_scope_excl_year_cube_mask_stored(
    m: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    year: i32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let (ctx, ft, ek) = match excl_lookup_key(m, key_ord, need, out, ok_out, err, || {
            crate::status_of(
                err,
                sift_f2a_v3_excl_year_cube(m, key_ord, year, need.distinct, out, ok_out),
            )
        }) {
            ExclLookup::Done(st) => return st,
            ExclLookup::Found(c, ft, ek) => (c, ft, ek),
        };
        let yc_base =
            ft.years_off + u64::from(ek.year_dir_off) * (size_of::<SiftScopeYearCellC>() as u64);
        ctx.read_cell::<SiftScopeYearCellC>(
            (yc_base, u32::from(ek.nyears)),
            (offset_of!(SiftScopeYearCellC, year), year),
            |yc| (yc.cube_off, yc.cube_len),
        )
    })
}
pub unsafe fn sift_rs_f2a_scope_excl_year_cube(
    m: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    year: i32,
    distinct: bool,
    out: *mut SiftScopeCubeAccC,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f2a_scope_excl_year_cube_mask(
            m,
            key_ord,
            year,
            legacy_need(distinct, true),
            out,
            ok_out,
        )
    }
}
unsafe fn read_excl_dayblocks(
    m: *const crate::cube::abi::SiftScopeMetaC,
    lo_day: i32,
    hi_day: i32,
    empty_ok: bool,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> Result<
    Option<(
        *const crate::cube::abi::SiftScopeSectionC,
        SiftScopeExclFooterC,
    )>,
    SiftStatus,
> {
    let mut excl_sec = ptr::null();
    let mut flags = 0u32;
    unsafe { sift_f2a_meta_excl_info(m, &mut excl_sec, &mut flags) };
    let slen = unsafe { sift_f2a_section_len(excl_sec) };
    if lo_day > hi_day || slen == 0 {
        *ok_out = empty_ok;
        return Ok(None);
    }
    let ft_sz = size_of::<SiftScopeExclFooterC>() as u64;
    if slen < ft_sz {
        *ok_out = false;
        return Ok(None);
    }
    let ft: SiftScopeExclFooterC =
        unsafe { crate::f2::cube::read_pod(excl_sec, slen - ft_sz, err) }?;
    if ft.ndayblocks == 0 {
        *ok_out = empty_ok;
        return Ok(None);
    }
    let db_bytes = u64::from(ft.ndayblocks) * (size_of::<SiftScopeDayBlockEntryC>() as u64);
    if ft.dayblocks_off > slen || db_bytes > slen - ft.dayblocks_off {
        *ok_out = false;
        return Ok(None);
    }
    Ok(Some((excl_sec, ft)))
}
pub unsafe fn sift_rs_f2a_scope_excl_dayrange_cube_mask_stored(
    m: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    need: SiftScopeNeedMaskC,
    out: &mut SiftScopeCubeAccC,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let mut is_pl = false;
        crate::try_status!(crate::status_of(
            err,
            sift_f2a_v3_key_is_part_local(m, key_ord, &mut is_pl)
        ));
        if is_pl {
            return crate::status_of(
                err,
                crate::f2::cube::abi::sift_f2a_v3_excl_dayrange_cube_mask(
                    m, key_ord, lo_day, hi_day, need, out, ok_out,
                ),
            );
        }
        let Some((excl_sec, ft)) = (match read_excl_dayblocks(m, lo_day, hi_day, false, ok_out, err)
        {
            Ok(v) => v,
            Err(st) => return st,
        }) else {
            return SiftStatus::Ok;
        };
        let mut any = false;
        let mut ok = false;
        let st = crate::status_of(
            err,
            sift_f2a_dayblocks_range_read(
                excl_sec,
                ft.dayblocks_off,
                ft.ndayblocks,
                key_ord,
                lo_day,
                hi_day,
                out,
                &mut any,
                false,
                &mut ok,
            ),
        );
        if st.is_ok() {
            *ok_out = ok && any;
        }
        st
    })
}
pub unsafe fn sift_rs_f2a_scope_excl_dayrange_cube_stored(
    m: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    out: &mut SiftScopeCubeAccC,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_rs_f2a_scope_excl_dayrange_cube_mask_stored(
            m,
            key_ord,
            lo_day,
            hi_day,
            legacy_need(true, true),
            out,
            ok_out,
        )
    }
}
pub unsafe fn sift_rs_f2a_scope_excl_days_cubes_stored(
    m: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    day: *mut SiftScopeCubeAccC,
    has: *mut bool,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let mut is_pl = false;
        let st = crate::status_of(err, sift_f2a_v3_key_is_part_local(m, key_ord, &mut is_pl));
        if !st.is_ok() {
            return st;
        }
        if is_pl {
            return crate::status_of(
                err,
                sift_f2a_v3_excl_days_cubes(m, key_ord, lo_day, hi_day, day, has, ok_out),
            );
        }
        let Some((excl_sec, ft)) = (match read_excl_dayblocks(m, lo_day, hi_day, true, ok_out, err)
        {
            Ok(v) => v,
            Err(st) => return st,
        }) else {
            return SiftStatus::Ok;
        };
        crate::status_of(
            err,
            sift_f2a_dayblocks_range_read(
                excl_sec,
                ft.dayblocks_off,
                ft.ndayblocks,
                key_ord,
                lo_day,
                hi_day,
                day,
                has,
                true,
                ok_out,
            ),
        )
    })
}
pub unsafe fn sift_rs_f2a_scope_excl_months(
    m: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    months: &mut *mut i32,
    n_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        *months = ptr::null_mut();
        *n_out = 0;
        let mut is_pl = false;
        crate::try_status!(crate::status_of(
            err,
            sift_f2a_v3_key_is_part_local(m, key_ord, &mut is_pl)
        ));
        if is_pl {
            return crate::status_of(err, sift_f2a_v3_excl_months(m, key_ord, months, n_out));
        }
        let mut excl_sec = ptr::null();
        let mut flags = 0u32;
        sift_f2a_meta_excl_info(m, &mut excl_sec, &mut flags);
        let mut ft = SiftScopeExclFooterC::default();
        let mut ek = SiftScopeExclKeyC::default();
        let found = sift_pg_base::try_status!(
            value,
            excl_find_key(excl_sec, key_ord, &mut ft, &mut ek, err)
        );
        if !found || ek.nmonths == 0 {
            return SiftStatus::Ok;
        }
        let nm = usize::from(ek.nmonths);
        let out = palloc(nm * size_of::<i32>(), false).cast::<i32>();
        let mc_sz = size_of::<SiftScopeExclMonthCellC>() as u64;
        for i in 0..nm {
            let mc: SiftScopeExclMonthCellC = match crate::f2::cube::read_pod(
                excl_sec,
                ft.months_off + (u64::from(ek.month_dir_off) + i as u64) * mc_sz,
                err,
            ) {
                Ok(v) => v,
                Err(st) => return st,
            };
            *out.add(i) = mc.month_id;
        }
        *months = out;
        *n_out = u32::from(ek.nmonths);
        SiftStatus::Ok
    })
}
pub unsafe fn sift_rs_f2a_scope_ring_excl_mask_ord(
    m: *const crate::cube::abi::SiftScopeMetaC,
    ord: u32,
    ring: u32,
    mask_out: *mut u64,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        *mask_out = 0;
        let mut excl_sec = ptr::null();
        let mut flags = 0u32;
        sift_f2a_meta_excl_info(m, &mut excl_sec, &mut flags);
        let slen = sift_f2a_section_len(excl_sec);
        if (flags & SIFT_SMETA_DUAL_EXCL) == 0
            || slen == 0
            || ring >= SIFT_SCOPE_TOPK_RINGS_CAP as u32
            || ord == u32::MAX
        {
            return SiftStatus::Ok;
        }
        let mut ft = SiftScopeExclFooterC::default();
        let mut ek = SiftScopeExclKeyC::default();
        match excl_find_key(excl_sec, ord, &mut ft, &mut ek, err) {
            Ok(true) => {
                *mask_out = ek.ring_excl_mask[ring as usize];
                SiftStatus::Ok
            }
            Ok(false) => SiftStatus::Ok,
            Err(st) => st,
        }
    })
}
pub unsafe fn sift_rs_f2a_scope_ring_excl_mask(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: *const c_void,
    ring: u32,
    mask_out: *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *mask_out = 0;
        let mut excl_sec = ptr::null();
        let mut flags = 0u32;
        sift_f2a_meta_excl_info(m, &mut excl_sec, &mut flags);
        let slen = sift_f2a_section_len(excl_sec);
        if (flags & SIFT_SMETA_DUAL_EXCL) == 0
            || slen == 0
            || ring >= SIFT_SCOPE_TOPK_RINGS_CAP as u32
        {
            return Ok(());
        }
        let mut ord = u32::MAX;
        sift_f2a_scope_root_ordinal(&*m, r, &mut ord)?;
        sift_rs_f2a_scope_ring_excl_mask_ord(m, ord, ring, mask_out)
    }
}
