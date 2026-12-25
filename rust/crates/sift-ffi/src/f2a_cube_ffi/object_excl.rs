//! Live Rust replacement for `src/col/f2/cube/object_excl.c`.
//!
//! Exclusion section (`SEC_SCOPE_EXCL`) binary search readers for per-key,
//! month, year, day-range, and ring exclusion masks.

use core::cmp::Ordering;
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2a_cube_ffi::abi::{
    SIFT_SCOPE_NO_MONTH, SIFT_SCOPE_TOPK_RINGS_CAP, SIFT_SMETA_DUAL_EXCL, SiftMeasMaskC,
    SiftScopeCubeAccC, SiftScopeDayBlockEntryC, SiftScopeExclFooterC, SiftScopeExclKeyC,
    SiftScopeExclMonthCellC, SiftScopeNeedMaskC, SiftScopeYearCellC, sift_f2a_bytes_read,
    sift_f2a_dayblocks_range_read, sift_f2a_meta_excl_info, sift_f2a_scope_excl_cube_mask,
    sift_f2a_scope_excl_year_cube_mask, sift_f2a_scope_root_ordinal, sift_f2a_section_len,
    sift_f2a_v3_excl_cube, sift_f2a_v3_excl_dayrange_cube, sift_f2a_v3_excl_days_cubes,
    sift_f2a_v3_excl_months, sift_f2a_v3_excl_year_cube, sift_f2a_v3_key_is_part_local,
};
use crate::f2a_cube_ffi::cubewire::scube_read_ext_inner;
use crate::f2a_cube_ffi::palloc;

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
    excl_sec: *const c_void,
    key_ord: u32,
    ft: &mut SiftScopeExclFooterC,
    ek: &mut SiftScopeExclKeyC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: reads trailing footer from `excl_sec`.
    let Some((slen, tail)) =
        (unsafe { crate::f2a_cube_ffi::read_sec_tail_pod::<SiftScopeExclFooterC>(excl_sec, err)? })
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
        // SAFETY: reads key record `mid` via `SIFT_HOST_TRY`.
        let st = unsafe {
            sift_f2a_bytes_read(
                excl_sec,
                ft.keys_off + u64::from(mid) * ek_sz,
                ek_sz,
                ptr::from_mut(ek).cast::<c_void>(),
                err,
            )
        };
        if !st.is_ok() {
            return Err(st);
        }
        match ek.key_ord.cmp(&key_ord) {
            Ordering::Equal => return Ok(true),
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
        }
    }
    Ok(false)
}

unsafe fn excl_find_cell<T: Copy>(
    excl_sec: *const c_void,
    base: u64,
    n: u32,
    key_at: usize,
    key: i32,
    cell: &mut T,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let sz = size_of::<T>() as u64;
    let mut lo = 0u32;
    let mut hi = n;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: reads cell `mid` via `SIFT_HOST_TRY`.
        let st = unsafe {
            sift_f2a_bytes_read(
                excl_sec,
                base + u64::from(mid) * sz,
                sz,
                ptr::from_mut(cell).cast::<c_void>(),
                err,
            )
        };
        if !st.is_ok() {
            return Err(st);
        }
        let mut kb = [0u8; 4];
        // SAFETY: `key_at + 4 <= size_of::<T>()`.
        unsafe {
            ptr::copy_nonoverlapping(
                ptr::from_ref(cell).cast::<u8>().add(key_at),
                kb.as_mut_ptr(),
                4,
            );
        }
        let k = i32::from_ne_bytes(kb);
        match k.cmp(&key) {
            Ordering::Equal => return Ok(true),
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
        }
    }
    Ok(false)
}

enum ExclLookup {
    Done(SiftStatus),
    Found(ExclReadCtx, SiftScopeExclFooterC, SiftScopeExclKeyC),
}

#[allow(clippy::too_many_arguments)]
unsafe fn excl_lookup_key(
    m: *const c_void,
    key_ord: u32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
    v3_fallback: impl FnOnce() -> SiftStatus,
) -> ExclLookup {
    let mut is_pl = false;
    // SAFETY: checks v3 part-local flag via `SIFT_HOST_TRY`.
    let st = unsafe { sift_f2a_v3_key_is_part_local(m, key_ord, &mut is_pl, err) };
    if !st.is_ok() {
        return ExclLookup::Done(st);
    }
    if is_pl {
        return ExclLookup::Done(v3_fallback());
    }
    let mut excl_sec: *const c_void = ptr::null();
    let mut flags = 0u32;
    // SAFETY: queries excl section & meta flags.
    unsafe { sift_f2a_meta_excl_info(m, &mut excl_sec, &mut flags) };
    let mut ft = SiftScopeExclFooterC::default();
    let mut ek = SiftScopeExclKeyC::default();
    // SAFETY: binary searches `key_ord`.
    let found = match unsafe { excl_find_key(excl_sec, key_ord, &mut ft, &mut ek, err) } {
        Ok(v) => v,
        Err(st) => return ExclLookup::Done(st),
    };
    if !found {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = false };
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

/// FFI entrypoint for `sift_scope_excl_cube_mask_stored`.
///
/// # Safety
/// `m`, `out`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_excl_cube_mask_stored(
    m: *const c_void,
    key_ord: u32,
    month: i32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: looks up excluded key or delegates to v3 reader.
    let (ctx, ft, ek) = match unsafe {
        excl_lookup_key(m, key_ord, need, out, ok_out, err, || {
            // SAFETY: delegates to v3 reader via `SIFT_HOST_TRY`.
            sift_f2a_v3_excl_cube(m, key_ord, month, need.distinct, out, ok_out, err)
        })
    } {
        ExclLookup::Done(st) => return st,
        ExclLookup::Found(c, ft, ek) => (c, ft, ek),
    };
    if month == SIFT_SCOPE_NO_MONTH {
        // SAFETY: decodes all-time excluded cube.
        return unsafe {
            crate::f2a_cube_ffi::write_ok_status(
                scube_read_ext_inner(m, ctx.excl_sec, ek.all_off, ek.all_len, need, out, err),
                ok_out,
            )
        };
    }
    let mc_base =
        ft.months_off + u64::from(ek.month_dir_off) * (size_of::<SiftScopeExclMonthCellC>() as u64);
    // SAFETY: binary searches `month` and decodes excluded month cube.
    unsafe {
        ctx.read_cell::<SiftScopeExclMonthCellC>(
            (mc_base, u32::from(ek.nmonths)),
            (offset_of!(SiftScopeExclMonthCellC, month_id), month),
            |mc| (mc.cube_off, mc.cube_len),
        )
    }
}

struct ExclReadCtx {
    m: *const c_void,
    excl_sec: *const c_void,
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
        let mut cell = T::default();
        // SAFETY: binary searches `key.1` in sorted cell directory.
        let found = match unsafe {
            excl_find_cell(
                self.excl_sec,
                dir.0,
                dir.1,
                key.0,
                key.1,
                &mut cell,
                self.err,
            )
        } {
            Ok(v) => v,
            Err(st) => return st,
        };
        if !found {
            // SAFETY: `self.ok_out` is valid.
            unsafe { *self.ok_out = false };
            return SiftStatus::Ok;
        }
        let (coff, clen) = cube_span(&cell);
        // SAFETY: decodes matched excluded cube.
        unsafe {
            crate::f2a_cube_ffi::write_ok_status(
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

/// FFI entrypoint for `sift_scope_excl_cube`.
///
/// # Safety
/// `m`, `out`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_excl_cube(
    m: *const c_void,
    key_ord: u32,
    month: i32,
    distinct: bool,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates through `SIFT_HOST_TRY` to `sift_scope_excl_cube_mask`.
    unsafe {
        sift_f2a_scope_excl_cube_mask(
            m,
            key_ord,
            month,
            legacy_need(distinct, true),
            out,
            ok_out,
            err,
        )
    }
}

/// FFI entrypoint for `sift_scope_excl_year_cube_mask_stored`.
///
/// # Safety
/// `m`, `out`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_excl_year_cube_mask_stored(
    m: *const c_void,
    key_ord: u32,
    year: i32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: looks up excluded key or delegates to v3 reader.
    let (ctx, ft, ek) = match unsafe {
        excl_lookup_key(m, key_ord, need, out, ok_out, err, || {
            // SAFETY: delegates to v3 reader.
            sift_f2a_v3_excl_year_cube(m, key_ord, year, need.distinct, out, ok_out, err)
        })
    } {
        ExclLookup::Done(st) => return st,
        ExclLookup::Found(c, ft, ek) => (c, ft, ek),
    };
    let yc_base =
        ft.years_off + u64::from(ek.year_dir_off) * (size_of::<SiftScopeYearCellC>() as u64);
    // SAFETY: binary searches `year` and decodes excluded year cube.
    unsafe {
        ctx.read_cell::<SiftScopeYearCellC>(
            (yc_base, u32::from(ek.nyears)),
            (offset_of!(SiftScopeYearCellC, year), year),
            |yc| (yc.cube_off, yc.cube_len),
        )
    }
}

/// FFI entrypoint for `sift_scope_excl_year_cube`.
///
/// # Safety
/// `m`, `out`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_excl_year_cube(
    m: *const c_void,
    key_ord: u32,
    year: i32,
    distinct: bool,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates through `SIFT_HOST_TRY`.
    unsafe {
        sift_f2a_scope_excl_year_cube_mask(
            m,
            key_ord,
            year,
            legacy_need(distinct, true),
            out,
            ok_out,
            err,
        )
    }
}

/// FFI entrypoint for `sift_scope_excl_dayrange_cube_stored`.
///
/// # Safety
/// `m`, `out`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_excl_dayrange_cube_stored(
    m: *const c_void,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut is_pl = false;
    // SAFETY: checks v3 part-local flag.
    crate::try_status!(unsafe { sift_f2a_v3_key_is_part_local(m, key_ord, &mut is_pl, err) });
    if is_pl {
        // SAFETY: delegates to v3 reader.
        return unsafe {
            sift_f2a_v3_excl_dayrange_cube(m, key_ord, lo_day, hi_day, out, ok_out, err)
        };
    }
    let mut excl_sec: *const c_void = ptr::null();
    let mut flags = 0u32;
    // SAFETY: queries excl section.
    unsafe { sift_f2a_meta_excl_info(m, &mut excl_sec, &mut flags) };
    // SAFETY: `excl_sec` is valid.
    let slen = unsafe { sift_f2a_section_len(excl_sec) };
    let ft_sz = size_of::<SiftScopeExclFooterC>() as u64;
    if lo_day > hi_day || slen < ft_sz {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    // SAFETY: reads `SiftScopeExclFooterC` from section.
    let ft: SiftScopeExclFooterC =
        match unsafe { crate::f2a_cube_ffi::read_pod(excl_sec, slen - ft_sz, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
    let db_bytes = u64::from(ft.ndayblocks) * (size_of::<SiftScopeDayBlockEntryC>() as u64);
    if ft.ndayblocks == 0 || ft.dayblocks_off > slen || db_bytes > slen - ft.dayblocks_off {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    let mut any = false;
    let mut ok = false;
    // SAFETY: reads dayblocks range via `SIFT_HOST_TRY`.
    let st = unsafe {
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
            err,
        )
    };
    if st.is_ok() {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = ok && any };
    }
    st
}

/// FFI entrypoint for `sift_scope_excl_days_cubes_stored`.
///
/// # Safety
/// `m`, `day`, `has`, and `ok_out` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_scope_excl_days_cubes_stored(
    m: *const c_void,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    day: *mut SiftScopeCubeAccC,
    has: *mut bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut is_pl = false;
    // SAFETY: checks v3 part-local flag.
    crate::try_status!(unsafe { sift_f2a_v3_key_is_part_local(m, key_ord, &mut is_pl, err) });
    if is_pl {
        // SAFETY: delegates to v3 reader.
        return unsafe {
            sift_f2a_v3_excl_days_cubes(m, key_ord, lo_day, hi_day, day, has, ok_out, err)
        };
    }
    let mut excl_sec: *const c_void = ptr::null();
    let mut flags = 0u32;
    // SAFETY: queries excl section.
    unsafe { sift_f2a_meta_excl_info(m, &mut excl_sec, &mut flags) };
    // SAFETY: `excl_sec` is valid.
    let slen = unsafe { sift_f2a_section_len(excl_sec) };
    if lo_day > hi_day || slen == 0 {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = true };
        return SiftStatus::Ok;
    }
    let ft_sz = size_of::<SiftScopeExclFooterC>() as u64;
    if slen < ft_sz {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    // SAFETY: reads `SiftScopeExclFooterC` from section.
    let ft: SiftScopeExclFooterC =
        match unsafe { crate::f2a_cube_ffi::read_pod(excl_sec, slen - ft_sz, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
    if ft.ndayblocks == 0 {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = true };
        return SiftStatus::Ok;
    }
    let db_bytes = u64::from(ft.ndayblocks) * (size_of::<SiftScopeDayBlockEntryC>() as u64);
    if ft.dayblocks_off > slen || db_bytes > slen - ft.dayblocks_off {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    // SAFETY: reads dayblocks range via `SIFT_HOST_TRY`.
    unsafe {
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
            err,
        )
    }
}

/// FFI entrypoint for `sift_scope_excl_months`.
///
/// # Safety
/// `m`, `months`, and `n_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_excl_months(
    m: *const c_void,
    key_ord: u32,
    months: *mut *mut i32,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: output pointers are valid.
    unsafe {
        *months = ptr::null_mut();
        *n_out = 0;
    }
    let mut is_pl = false;
    // SAFETY: checks v3 part-local flag.
    crate::try_status!(unsafe { sift_f2a_v3_key_is_part_local(m, key_ord, &mut is_pl, err) });
    if is_pl {
        // SAFETY: delegates to v3 reader.
        return unsafe { sift_f2a_v3_excl_months(m, key_ord, months, n_out, err) };
    }
    let mut excl_sec: *const c_void = ptr::null();
    let mut flags = 0u32;
    // SAFETY: queries excl section.
    unsafe { sift_f2a_meta_excl_info(m, &mut excl_sec, &mut flags) };
    let mut ft = SiftScopeExclFooterC::default();
    let mut ek = SiftScopeExclKeyC::default();
    // SAFETY: finds key entry.
    let found = match unsafe { excl_find_key(excl_sec, key_ord, &mut ft, &mut ek, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    if !found || ek.nmonths == 0 {
        return SiftStatus::Ok;
    }
    let nm = usize::from(ek.nmonths);
    // SAFETY: allocates output month id array.
    let out = unsafe { palloc(nm * size_of::<i32>(), false) }.cast::<i32>();
    let mc_sz = size_of::<SiftScopeExclMonthCellC>() as u64;
    for i in 0..nm {
        // SAFETY: reads `SiftScopeExclMonthCellC` from section.
        let mc: SiftScopeExclMonthCellC = match unsafe {
            crate::f2a_cube_ffi::read_pod(
                excl_sec,
                ft.months_off + (u64::from(ek.month_dir_off) + i as u64) * mc_sz,
                err,
            )
        } {
            Ok(v) => v,
            Err(st) => return st,
        };
        // SAFETY: `i < nm`.
        unsafe { *out.add(i) = mc.month_id };
    }
    // SAFETY: writes outputs.
    unsafe {
        *months = out;
        *n_out = u32::from(ek.nmonths);
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scope_ring_excl_mask_ord`.
///
/// # Safety
/// `m` and `mask_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_ring_excl_mask_ord(
    m: *const c_void,
    ord: u32,
    ring: u32,
    mask_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `mask_out` is valid.
    unsafe { *mask_out = 0 };
    let mut excl_sec: *const c_void = ptr::null();
    let mut flags = 0u32;
    // SAFETY: queries excl section and flags.
    unsafe { sift_f2a_meta_excl_info(m, &mut excl_sec, &mut flags) };
    // SAFETY: `excl_sec` is valid.
    let slen = unsafe { sift_f2a_section_len(excl_sec) };
    if (flags & SIFT_SMETA_DUAL_EXCL) == 0
        || slen == 0
        || ring >= SIFT_SCOPE_TOPK_RINGS_CAP
        || ord == u32::MAX
    {
        return SiftStatus::Ok;
    }
    let mut ft = SiftScopeExclFooterC::default();
    let mut ek = SiftScopeExclKeyC::default();
    // SAFETY: searches key `ord`.
    match unsafe { excl_find_key(excl_sec, ord, &mut ft, &mut ek, err) } {
        Ok(true) => {
            // SAFETY: `mask_out` is valid.
            unsafe { *mask_out = ek.ring_excl_mask[ring as usize] };
            SiftStatus::Ok
        }
        Ok(false) => SiftStatus::Ok,
        Err(st) => st,
    }
}

/// FFI entrypoint for `sift_scope_ring_excl_mask`.
///
/// # Safety
/// `m`, `r`, and `mask_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_ring_excl_mask(
    m: *const c_void,
    r: *const c_void,
    ring: u32,
    mask_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `mask_out` is valid.
    unsafe { *mask_out = 0 };
    let mut excl_sec: *const c_void = ptr::null();
    let mut flags = 0u32;
    // SAFETY: queries excl section and flags.
    unsafe { sift_f2a_meta_excl_info(m, &mut excl_sec, &mut flags) };
    // SAFETY: `excl_sec` is valid.
    let slen = unsafe { sift_f2a_section_len(excl_sec) };
    if (flags & SIFT_SMETA_DUAL_EXCL) == 0 || slen == 0 || ring >= SIFT_SCOPE_TOPK_RINGS_CAP {
        return SiftStatus::Ok;
    }
    let mut ord = u32::MAX;
    // SAFETY: queries root ordinal via `SIFT_HOST_TRY`.
    crate::try_status!(unsafe { sift_f2a_scope_root_ordinal(m, r, &mut ord, err) });
    // SAFETY: delegates to `sift_rs_f2a_scope_ring_excl_mask_ord`.
    unsafe { sift_rs_f2a_scope_ring_excl_mask_ord(m, ord, ring, mask_out, err) }
}
