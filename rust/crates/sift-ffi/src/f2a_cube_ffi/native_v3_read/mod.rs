//! Live Rust replacement for `src/col/f2/cube/native_v3_read.c`.
//!
//! Format 2.3 on-demand partition cube readers over `SEC_SCOPE_KEY_PART_ROUTE`
//! (`0x0422`) and `SEC_SCOPE_PART_CUBES` (`0x041D`).

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2a_cube_ffi::abi::{
    SIFT_PCONTRIB_FLAG_BOUNDS, SIFT_SCOPE_MEAS_CAP, SIFT_SCOPE_NO_MONTH, ScopeKeyPartEntryC,
    ScopeKeyPartRouteHdrC, SiftKeyExclC, SiftScopeCubeAccC, SiftScopeDayTableC, SiftScopeL1NodeC,
    SiftScopeL2RootC, SiftScopeLeafAggC, SiftScopeMonthTableC, SiftScopePartContribBlobHdrC,
    SiftScopePartContribBoundsC, SiftScopePartContribEntryC, SiftScopePartContribHdrC,
    SiftScopeShapeC, sift_f2a_bytes_view, sift_f2a_fold_node_days, sift_f2a_scope_node_at,
    sift_f2a_scope_root_at, sift_f2a_section_len,
};
use crate::f2a_cube_ffi::cube::{
    scube_init_inner, scube_merge_inner, sift_scube_free, sift_smonth_free, sift_smonth_init,
    sift_smonth_sort,
};
use crate::f2a_cube_ffi::cubewire::{scube_read_slice, sift_rs_f2a_scube_read_needs};
use crate::f2a_cube_ffi::dayblock::{
    l1_excl_fold_inner, sift_scope_year_of, sift_sday_free, sift_sday_init,
};
use crate::f2a_cube_ffi::native_v3::{
    query_v3_info, v3_route_key_range_inner, v3_route_read_hdr_inner,
};
use crate::f2a_cube_ffi::part_contrib_codec::{
    pcontrib_hdr_size, pcontrib_key_range_inner, pcontrib_load_cold_inner, pcontrib_read_hdr_inner,
};
use crate::f2a_cube_ffi::{palloc, pfree};

/// Parses `nmonths` `(month_id: i32, len: u32, payload: [u8; len])` entries from `bytes`,
/// returning `Ok(false)` on truncation, trailing bytes, or early stop from `on_entry`.
pub(crate) fn for_each_month_blob_entry(
    bytes: &[u8],
    nmonths: u32,
    mut on_entry: impl FnMut(i32, &[u8]) -> Result<bool, SiftStatus>,
) -> Result<bool, SiftStatus> {
    let mut pos = 0usize;
    for _ in 0..nmonths {
        if pos + 8 > bytes.len() {
            return Ok(false);
        }
        let mid = i32::from_ne_bytes(bytes[pos..pos + 4].try_into().unwrap_or([0; 4]));
        pos += 4;
        let clen = u32::from_ne_bytes(bytes[pos..pos + 4].try_into().unwrap_or([0; 4])) as usize;
        pos += 4;
        if pos + clen > bytes.len() {
            return Ok(false);
        }
        if !on_entry(mid, &bytes[pos..pos + clen])? {
            return Ok(false);
        }
        pos += clen;
    }
    Ok(pos == bytes.len())
}

/// Resolves a key ordinal's contribution span via `sift_rs_f2a_v3_contrib_span`.
///
/// # Safety
/// `m` and `err` must be valid.
pub(crate) unsafe fn v3_contrib_span_info(
    m: *const c_void,
    ord: u32,
    err: *mut SiftErrBuf,
) -> Result<(*const c_void, u64, bool, u32, u32), SiftStatus> {
    let mut blob_sec: *const c_void = ptr::null();
    let mut dir_off = 0u64;
    let mut is_v3 = false;
    let mut lo = 0u32;
    let mut hi = 0u32;
    // SAFETY: resolves partition contribution span.
    let st = unsafe {
        query::sift_rs_f2a_v3_contrib_span(
            m,
            ord,
            &mut blob_sec,
            &mut dir_off,
            &mut is_v3,
            &mut lo,
            &mut hi,
            err,
        )
    };
    if st.is_ok() {
        Ok((blob_sec, dir_off, is_v3, lo, hi))
    } else {
        Err(st)
    }
}

pub(super) unsafe fn with_v3_months_slice<T>(
    part_cubes: *const c_void,
    bh: &SiftScopePartContribBlobHdrC,
    payload_off: u64,
    err: *mut SiftErrBuf,
    f: impl FnOnce(&[u8]) -> Result<T, SiftStatus>,
) -> Result<T, SiftStatus> {
    // SAFETY: views month blob bytes.
    let (owned, mb) = unsafe {
        crate::f2a_cube_ffi::bytes_view(
            part_cubes,
            payload_off + u64::from(bh.all_len),
            u64::from(bh.months_len),
            err,
        )?
    };
    // SAFETY: `mb` spans `bh.months_len` bytes.
    let msl = unsafe { slice::from_raw_parts(mb.cast::<u8>(), bh.months_len as usize) };
    let res = f(msl);
    if !owned.is_null() {
        // SAFETY: frees view buffer.
        unsafe { pfree(owned.cast::<c_void>()) };
    }
    res
}

pub(crate) mod query;

pub use query::{
    sift_rs_f2a_v3_contrib_entry_at, sift_rs_f2a_v3_contrib_span, sift_rs_f2a_v3_dayrange_cube,
    sift_rs_f2a_v3_days_cubes, sift_rs_f2a_v3_excl_cube, sift_rs_f2a_v3_excl_months,
    sift_rs_f2a_v3_excl_year_cube, sift_rs_f2a_v3_key_months, sift_rs_f2a_v3_load_cold,
};
pub(crate) use query::{v3_contrib_entry_at_inner, v3_contrib_span_inner};

unsafe fn v3_merge_cube_acc(
    dst: *mut SiftScopeCubeAccC,
    have: &mut bool,
    src: &SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if !*have {
        // SAFETY: initializes `dst` with `src.shape`.
        crate::try_status!(unsafe { scube_init_inner(dst, src.shape, err) });
        *have = true;
    }
    // SAFETY: merges `src` into `dst`.
    unsafe { scube_merge_inner(dst, src, ptr::null(), err) }
}

#[allow(clippy::too_many_arguments)]
unsafe fn v3_foreach_key_blob_bounds<F>(
    m: *const c_void,
    key_ord: u32,
    filter_months: bool,
    lo_month: i32,
    hi_month: i32,
    err: *mut SiftErrBuf,
    mut cb: F,
) -> Result<bool, SiftStatus>
where
    F: FnMut(
        *const c_void,
        &ScopeKeyPartEntryC,
        &SiftScopePartContribBlobHdrC,
        u64,
        *mut SiftErrBuf,
    ) -> Result<bool, SiftStatus>,
{
    // SAFETY: records phase visit.
    unsafe { crate::f2a_cube_ffi::abi::sift_f2a_phase_visit_v3(15) };
    let mut hdr = ScopeKeyPartRouteHdrC::default();
    // SAFETY: reads route header.
    if !unsafe { v3_route_read_hdr_inner(m, &mut hdr, err)? } {
        return Ok(false);
    }
    let mut lo = 0u32;
    let mut hi = 0u32;
    // SAFETY: finds route entry range for `key_ord`.
    let st = unsafe { v3_route_key_range_inner(m, &hdr, key_ord, &mut lo, &mut hi, err) };
    if !st.is_ok() {
        return Err(st);
    }
    // SAFETY: queries v3 sections.
    let info = unsafe { query_v3_info(m) };
    // SAFETY: `info.part_cubes` is valid.
    let cubes_len = unsafe { sift_f2a_section_len(info.part_cubes) };
    let e_sz = size_of::<ScopeKeyPartEntryC>() as u64;
    let bh_sz = size_of::<SiftScopePartContribBlobHdrC>() as u64;
    let _b_sz = size_of::<SiftScopePartContribBoundsC>() as u64;
    for i in lo..hi {
        // SAFETY: reads `ScopeKeyPartEntryC` from section.
        let e: ScopeKeyPartEntryC = unsafe {
            crate::f2a_cube_ffi::read_pod(
                info.key_part_route,
                hdr.entries_off + u64::from(i) * e_sz,
                err,
            )?
        };
        if u64::from(e.cube_len) < bh_sz
            || e.cube_off > cubes_len
            || u64::from(e.cube_len) > cubes_len - e.cube_off
        {
            return Ok(false);
        }
        // SAFETY: reads `SiftScopePartContribBlobHdrC` from section.
        let bh: SiftScopePartContribBlobHdrC =
            unsafe { crate::f2a_cube_ffi::read_pod(info.part_cubes, e.cube_off, err)? };
        let hsize = pcontrib_hdr_size(&bh);
        if e.cube_len < hsize
            || u64::from(hsize)
                + u64::from(bh.all_len)
                + u64::from(bh.months_len)
                + u64::from(bh.days_len)
                + u64::from(bh.excl_len)
                != u64::from(e.cube_len)
        {
            return Ok(false);
        }
        if (bh.flags & SIFT_PCONTRIB_FLAG_BOUNDS) != 0 {
            // SAFETY: reads `SiftScopePartContribBoundsC` from section.
            let bounds: SiftScopePartContribBoundsC =
                unsafe { crate::f2a_cube_ffi::read_pod(info.part_cubes, e.cube_off + bh_sz, err)? };
            if bounds.sub_span_bytes != bh.months_len + bh.days_len {
                return Ok(false);
            }
            if filter_months
                && bounds.min_month <= bounds.max_month
                && (bounds.max_month < lo_month || bounds.min_month > hi_month)
            {
                continue;
            }
        }
        if !cb(info.part_cubes, &e, &bh, e.cube_off + u64::from(hsize), err)? {
            return Ok(false);
        }
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
unsafe fn v3_blob_month_cube(
    months_bytes: &[u8],
    nmonths: u32,
    want_key: i32,
    by_year: bool,
    distinct: bool,
    dim_bins: bool,
    out: *mut SiftScopeCubeAccC,
    have: &mut bool,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: records phase visit.
    unsafe { crate::f2a_cube_ffi::abi::sift_f2a_phase_visit_v3(16) };
    for_each_month_blob_entry(months_bytes, nmonths, |mid, slice| {
        let wanted = if by_year {
            sift_scope_year_of(mid) == want_key
        } else {
            want_key == SIFT_SCOPE_NO_MONTH || mid == want_key
        };
        if wanted {
            let mut mc = core::mem::MaybeUninit::<SiftScopeCubeAccC>::zeroed();
            // SAFETY: decodes month cube.
            let ok = unsafe { scube_read_slice(slice, distinct, dim_bins, mc.as_mut_ptr(), err)? };
            if !ok {
                return Ok(false);
            }
            // SAFETY: `mc` was initialized.
            let mut mc = unsafe { mc.assume_init() };
            // SAFETY: merges month cube into `out`.
            let st = unsafe { v3_merge_cube_acc(out, have, &mc, err) };
            // SAFETY: frees `mc`.
            unsafe { sift_scube_free(&mut mc) };
            if !st.is_ok() {
                return Err(st);
            }
        }
        Ok(true)
    })
}

#[allow(clippy::too_many_arguments)]
unsafe fn v3_key_cube_common(
    m: *const c_void,
    key_ord: u32,
    want: i32,
    by_year: bool,
    distinct: bool,
    dim_bins: bool,
    filter_months: bool,
    lo_m: i32,
    hi_m: i32,
    out: *mut SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut have = false;
    // SAFETY: iterates key blobs with month bounds filtering.
    let res = unsafe {
        v3_foreach_key_blob_bounds(
            m,
            key_ord,
            filter_months,
            lo_m,
            hi_m,
            err,
            |part_cubes, _e, bh, payload_off, err| {
                if !by_year && want == SIFT_SCOPE_NO_MONTH && bh.all_len > 0 {
                    let mut c = core::mem::MaybeUninit::<SiftScopeCubeAccC>::zeroed();
                    let mut ok = false;
                    // SAFETY: decodes all-time cube directly from `part_cubes`.
                    let st = sift_rs_f2a_scube_read_needs(
                        part_cubes,
                        payload_off,
                        bh.all_len,
                        distinct,
                        dim_bins,
                        c.as_mut_ptr(),
                        &mut ok,
                        err,
                    );
                    if !st.is_ok() {
                        return Err(st);
                    }
                    if !ok {
                        return Ok(false);
                    }
                    // SAFETY: `c` was initialized.
                    let mut c = c.assume_init();
                    // SAFETY: merges into `out`.
                    let st = v3_merge_cube_acc(out, &mut have, &c, err);
                    // SAFETY: frees `c`.
                    sift_scube_free(&mut c);
                    if !st.is_ok() {
                        return Err(st);
                    }
                    return Ok(true);
                }
                if bh.months_len == 0 {
                    return Ok(true);
                }
                // SAFETY: views month blob bytes and decodes matching months.
                with_v3_months_slice(part_cubes, bh, payload_off, err, |msl| {
                    // SAFETY: decodes matching months.
                    v3_blob_month_cube(
                        msl, bh.nmonths, want, by_year, distinct, dim_bins, out, &mut have, err,
                    )
                })
            },
        )
    };
    match res {
        Ok(true) => Ok(have),
        Ok(false) => {
            if have {
                // SAFETY: cleans up on corruption.
                unsafe { sift_scube_free(out) };
            }
            Ok(false)
        }
        Err(st) => {
            if have {
                // SAFETY: cleans up on error.
                unsafe { sift_scube_free(out) };
            }
            Err(st)
        }
    }
}

/// FFI entrypoint for `sift_v3_key_cube_needs`.
///
/// # Safety
/// `m`, `out`, and `ok_out` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_v3_key_cube_needs(
    m: *const c_void,
    key_ord: u32,
    month: i32,
    distinct: bool,
    dim_bins: bool,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { crate::f2a_cube_ffi::abi::sift_f2a_phase_visit_v3(17) };
    let filt = month != SIFT_SCOPE_NO_MONTH;
    // SAFETY: reads key cube across v3 partitions.
    match unsafe {
        v3_key_cube_common(
            m, key_ord, month, false, distinct, dim_bins, filt, month, month, out, err,
        )
    } {
        Ok(ok) => {
            // SAFETY: `ok_out` is valid.
            unsafe { *ok_out = ok };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

/// FFI entrypoint for `sift_v3_key_year_cube`.
///
/// # Safety
/// `m`, `out`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_v3_key_year_cube(
    m: *const c_void,
    key_ord: u32,
    year: i32,
    distinct: bool,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let lo_m = (year - 2000) * 12;
    let hi_m = lo_m + 11;
    // SAFETY: reads key year cube across v3 partitions.
    match unsafe {
        v3_key_cube_common(
            m, key_ord, year, true, distinct, true, true, lo_m, hi_m, out, err,
        )
    } {
        Ok(ok) => {
            // SAFETY: `ok_out` is valid.
            unsafe { *ok_out = ok };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

unsafe fn v3_fold_excl_blobs(
    m: *const c_void,
    key_ord: u32,
    all_out: *mut SiftScopeCubeAccC,
    have_all: *mut bool,
    months_out: *mut SiftScopeMonthTableC,
    days_out: *mut SiftScopeDayTableC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: iterates blobs of `key_ord`.
    unsafe {
        v3_foreach_key_blob_bounds(
            m,
            key_ord,
            false,
            0,
            0,
            err,
            |part_cubes, _e, bh, payload_off, err| {
                if bh.excl_len == 0 {
                    return Ok(true);
                }
                let off = payload_off
                    + u64::from(bh.all_len)
                    + u64::from(bh.months_len)
                    + u64::from(bh.days_len);
                let mut owned: *mut c_char = ptr::null_mut();
                let mut eb: *const c_char = ptr::null();
                // SAFETY: views excl blob bytes.
                let st = sift_f2a_bytes_view(
                    part_cubes,
                    off,
                    u64::from(bh.excl_len),
                    &mut owned,
                    &mut eb,
                    err,
                );
                if !st.is_ok() {
                    return Err(st);
                }
                let mut ea = core::mem::MaybeUninit::<SiftScopeCubeAccC>::zeroed();
                let mut em = core::mem::MaybeUninit::<SiftScopeMonthTableC>::zeroed();
                let mut ed = core::mem::MaybeUninit::<SiftScopeDayTableC>::zeroed();
                let mp = if months_out.is_null() {
                    // SAFETY: initializes temporary month table.
                    sift_smonth_init(em.as_mut_ptr());
                    em.as_mut_ptr()
                } else {
                    months_out
                };
                let dp = if days_out.is_null() {
                    // SAFETY: initializes temporary day table.
                    sift_sday_init(ed.as_mut_ptr());
                    ed.as_mut_ptr()
                } else {
                    days_out
                };
                // SAFETY: folds excluded blob.
                let fold_res = l1_excl_fold_inner(eb, bh.excl_len, ea.as_mut_ptr(), mp, dp, err);
                if !owned.is_null() {
                    // SAFETY: frees view buffer.
                    pfree(owned.cast::<c_void>());
                }
                if months_out.is_null() {
                    // SAFETY: frees temporary month table.
                    sift_smonth_free(em.as_mut_ptr());
                }
                if days_out.is_null() {
                    // SAFETY: frees temporary day table.
                    sift_sday_free(ed.as_mut_ptr());
                }
                let ok = fold_res?;
                if !ok {
                    return Ok(false);
                }
                // SAFETY: `ea` was initialized on `Ok(true)`.
                let mut ea = ea.assume_init();
                let mut st = SiftStatus::Ok;
                if !all_out.is_null() {
                    // SAFETY: merges into `all_out`.
                    st = v3_merge_cube_acc(all_out, &mut *have_all, &ea, err);
                }
                // SAFETY: frees `ea`.
                sift_scube_free(&mut ea);
                if !st.is_ok() {
                    return Err(st);
                }
                Ok(true)
            },
        )
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn v3_days_scan(
    m: *const c_void,
    key_ord: u32,
    excl_mode: bool,
    lo_day: i32,
    hi_day: i32,
    single_out: *mut SiftScopeCubeAccC,
    day_arr: *mut SiftScopeCubeAccC,
    has_arr: *mut bool,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: records phase visit.
    unsafe { crate::f2a_cube_ffi::abi::sift_f2a_phase_visit_v3(18) };
    if lo_day > hi_day {
        return Ok(!day_arr.is_null());
    }
    let mut r = SiftScopeL2RootC::default();
    // SAFETY: reads L2 root `key_ord`.
    let st = unsafe { sift_f2a_scope_root_at(m, key_ord, &mut r, err) };
    if !st.is_ok() {
        return Err(st);
    }
    let mut days = core::mem::MaybeUninit::<SiftScopeDayTableC>::zeroed();
    // SAFETY: initializes day table.
    unsafe { sift_sday_init(days.as_mut_ptr()) };
    // SAFETY: `days` is initialized.
    let days = unsafe { days.assume_init_mut() };
    for i in 0..r.l1_count {
        let mut node = SiftScopeL1NodeC::default();
        // SAFETY: reads L1 node.
        let st = unsafe { sift_f2a_scope_node_at(m, r.l1_first + i, &mut node, err) };
        if !st.is_ok() {
            // SAFETY: frees day table.
            unsafe { sift_sday_free(days) };
            return Err(st);
        }
        let mut ok = false;
        // SAFETY: folds node days via `SIFT_HOST_TRY`.
        let st = unsafe { sift_f2a_fold_node_days(m, &node, excl_mode, days, &mut ok, err) };
        if !st.is_ok() {
            // SAFETY: frees day table.
            unsafe { sift_sday_free(days) };
            return Err(st);
        }
        if !ok {
            // SAFETY: frees day table.
            unsafe { sift_sday_free(days) };
            return Ok(false);
        }
    }
    let mut have = false;
    let cshape = SiftScopeShapeC {
        nmeas: days.shape.nmeas,
        float_meas: days.shape.float_meas,
        bin_meas: days.shape.bin_meas,
        minmax: days.shape.minmax,
        ..SiftScopeShapeC::default()
    };
    for i in 0..days.n {
        // SAFETY: `i < days.n`.
        let de = unsafe { &*days.e.add(i as usize) };
        if de.day_id < lo_day || de.day_id > hi_day || de.row_count == 0 {
            continue;
        }
        let mut leaf = [SiftScopeLeafAggC::default(); SIFT_SCOPE_MEAS_CAP as usize];
        // SAFETY: builds cube view of day entry `de`.
        let acc = unsafe {
            crate::f2a_cube_ffi::dayblock::pack::day_entry_as_cube(days, de, cshape, &mut leaf)
        };
        let st = if !day_arr.is_null() {
            let idx = (de.day_id - lo_day) as usize;
            // SAFETY: merges into `day_arr[idx]`.
            unsafe { v3_merge_cube_acc(day_arr.add(idx), &mut *has_arr.add(idx), &acc, err) }
        } else {
            // SAFETY: merges into `single_out`.
            unsafe { v3_merge_cube_acc(single_out, &mut have, &acc, err) }
        };
        if !st.is_ok() {
            // SAFETY: frees day table.
            unsafe { sift_sday_free(days) };
            return Err(st);
        }
    }
    // SAFETY: frees day table.
    unsafe { sift_sday_free(days) };
    Ok(if !day_arr.is_null() { true } else { have })
}
