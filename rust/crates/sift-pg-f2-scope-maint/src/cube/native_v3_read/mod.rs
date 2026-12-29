use crate::f2::cube::abi::{
    SIFT_PCONTRIB_FLAG_BOUNDS, SIFT_SCOPE_MEAS_CAP, SIFT_SCOPE_NO_MONTH, ScopeKeyPartEntryC,
    ScopeKeyPartRouteHdrC, SiftMeasMaskC, SiftScopeCubeAccC, SiftScopeDayTableC, SiftScopeL1NodeC,
    SiftScopeL2RootC, SiftScopeLeafAggC, SiftScopeMonthTableC, SiftScopePartContribBlobHdrC,
    SiftScopePartContribBoundsC, SiftScopePartContribEntryC, SiftScopePartContribHdrC,
    SiftScopeShapeC, sift_f2a_bytes_view, sift_f2a_scope_node_at, sift_f2a_scope_root_at,
    sift_f2a_section_len,
};
use crate::f2::cube::cube::{
    scube_init_inner, scube_merge_inner, sift_scube_free, sift_smonth_free, sift_smonth_init,
    sift_smonth_sort,
};
use crate::f2::cube::cubewire::{scube_read_slice, sift_rs_f2a_scube_read_needs};
use crate::f2::cube::dayblock::{
    l1_excl_fold_inner, sift_scope_day_of, sift_sday_free, sift_sday_init,
};
use crate::f2::cube::dirty::repair::sift_rs_f2a_scope_fold_node_days_range;
use crate::f2::cube::native_v3::{
    query_v3_info, v3_route_key_range_inner, v3_route_read_hdr_inner,
};
use crate::f2::cube::part_contrib_codec::{
    pcontrib_hdr_size, pcontrib_key_range_inner, pcontrib_read_hdr_inner,
};
use crate::f2::cube::{palloc, pfree};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::zero::FromZeros;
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
        if pos + clen > bytes.len() || !on_entry(mid, &bytes[pos..pos + clen])? {
            return Ok(false);
        }
        pos += clen;
    }
    Ok(pos == bytes.len())
}
pub(crate) unsafe fn v3_contrib_span_info(
    m: *const crate::cube::abi::SiftScopeMetaC,
    ord: u32,
    err: *mut SiftErrBuf,
) -> Result<
    (
        *const crate::cube::abi::SiftScopeSectionC,
        u64,
        bool,
        u32,
        u32,
    ),
    SiftStatus,
> {
    let (mut blob_sec, mut dir_off, mut is_v3, mut lo) = (ptr::null(), 0u64, false, 0u32);
    let mut hi = 0u32;
    let st = unsafe {
        crate::status_of(
            err,
            query::sift_rs_f2a_v3_contrib_span(
                m,
                ord,
                &mut blob_sec,
                &mut dir_off,
                &mut is_v3,
                &mut lo,
                &mut hi,
            ),
        )
    };
    if st.is_ok() {
        Ok((blob_sec, dir_off, is_v3, lo, hi))
    } else {
        Err(st)
    }
}
pub(super) unsafe fn with_v3_months_slice<T>(
    part_cubes: *const crate::cube::abi::SiftScopeSectionC,
    bh: &SiftScopePartContribBlobHdrC,
    payload_off: u64,
    err: *mut SiftErrBuf,
    f: impl FnOnce(&[u8]) -> Result<T, SiftStatus>,
) -> Result<T, SiftStatus> {
    unsafe {
        let (owned, mb) = crate::f2::cube::bytes_view(
            part_cubes,
            payload_off + u64::from(bh.all_len),
            u64::from(bh.months_len),
        )
        .map_err(|e| crate::status_of(err, Err(e)))?;
        let msl = sift_pg_base::guard::opt_slice(mb.cast::<u8>(), bh.months_len as usize);
        let res = f(msl);
        if !owned.is_null() {
            pfree(owned);
        }
        res
    }
}
pub mod query;
pub use query::sift_rs_f2a_v3_contrib_entry_at;
pub(crate) use query::{v3_contrib_entry_at_inner, v3_contrib_span_inner};
unsafe fn v3_merge_cube_acc(
    dst: *mut SiftScopeCubeAccC,
    have: &mut bool,
    src: &SiftScopeCubeAccC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if !*have {
            scube_init_inner(dst, src.shape)?;
            *have = true;
        }
        scube_merge_inner(dst, src, ptr::null())
    }
}
unsafe fn v3_foreach_key_blob_bounds<F>(
    m: *const crate::cube::abi::SiftScopeMetaC,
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
    unsafe {
        crate::f2::cube::abi::sift_f2a_phase_visit_v3(15);
        let mut hdr = ScopeKeyPartRouteHdrC::default();
        if !v3_route_read_hdr_inner(m, &mut hdr).map_err(|e| crate::status_of(err, Err(e)))? {
            return Ok(false);
        }
        let (mut lo, mut hi) = (0u32, 0u32);
        crate::check_status(crate::status_of(
            err,
            v3_route_key_range_inner(m, &hdr, key_ord, &mut lo, &mut hi),
        ))?;
        let info = query_v3_info(m);
        let cubes_len = sift_f2a_section_len(info.part_cubes);
        let e_sz = size_of::<ScopeKeyPartEntryC>() as u64;
        let bh_sz = size_of::<SiftScopePartContribBlobHdrC>() as u64;
        let _b_sz = size_of::<SiftScopePartContribBoundsC>() as u64;
        for i in lo..hi {
            let e: ScopeKeyPartEntryC = crate::f2::cube::read_pod(
                info.key_part_route,
                hdr.entries_off + u64::from(i) * e_sz,
            )
            .map_err(|e| crate::status_of(err, Err(e)))?;
            if u64::from(e.cube_len) < bh_sz
                || e.cube_off > cubes_len
                || u64::from(e.cube_len) > cubes_len - e.cube_off
            {
                return Ok(false);
            }
            let bh: SiftScopePartContribBlobHdrC =
                crate::f2::cube::read_pod(info.part_cubes, e.cube_off)
                    .map_err(|e| crate::status_of(err, Err(e)))?;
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
                let bounds: SiftScopePartContribBoundsC =
                    crate::f2::cube::read_pod(info.part_cubes, e.cube_off + bh_sz)
                        .map_err(|e| crate::status_of(err, Err(e)))?;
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
            if !cb(
                info.part_cubes.cast(),
                &e,
                &bh,
                e.cube_off + u64::from(hsize),
                err,
            )? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
unsafe fn v3_blob_month_cube(
    months_bytes: &[u8],
    nmonths: u32,
    filter_months: bool,
    lo_m: i32,
    hi_m: i32,
    distinct: bool,
    dim_bins: bool,
    out: *mut SiftScopeCubeAccC,
    have: &mut bool,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        crate::f2::cube::abi::sift_f2a_phase_visit_v3(16);
        for_each_month_blob_entry(months_bytes, nmonths, |mid, slice| {
            let wanted = !filter_months || (mid >= lo_m && mid <= hi_m);
            if wanted {
                let mut mc: SiftScopeCubeAccC = FromZeros::new_zeroed();
                let ok = scube_read_slice(slice, distinct, dim_bins, &raw mut mc, err)?;
                if !ok {
                    return Ok(false);
                }
                let st = crate::status_of(err, v3_merge_cube_acc(out, have, &mc));
                sift_scube_free(&mut mc);
                st.into_result()?;
            }
            Ok(true)
        })
    }
}
unsafe fn v3_key_cube_common(
    m: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    distinct: bool,
    dim_bins: bool,
    filter_months: bool,
    lo_m: i32,
    hi_m: i32,
    out: *mut SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let mut have = false;
        let res = v3_foreach_key_blob_bounds(
            m,
            key_ord,
            filter_months,
            lo_m,
            hi_m,
            err,
            |part_cubes, _e, bh, payload_off, err| {
                if !filter_months && bh.all_len > 0 {
                    let mut c: SiftScopeCubeAccC = FromZeros::new_zeroed();
                    let mut ok = false;
                    crate::check_status(crate::status_of(
                        err,
                        sift_rs_f2a_scube_read_needs(
                            part_cubes.cast(),
                            payload_off,
                            bh.all_len,
                            distinct,
                            dim_bins,
                            &raw mut c,
                            &mut ok,
                        ),
                    ))?;
                    if !ok {
                        return Ok(false);
                    }
                    let st = crate::status_of(err, v3_merge_cube_acc(out, &mut have, &c));
                    sift_scube_free(&mut c);
                    st.into_result()?;
                    return Ok(true);
                }
                if bh.months_len == 0 {
                    return Ok(true);
                }
                with_v3_months_slice(part_cubes.cast(), bh, payload_off, err, |msl| {
                    v3_blob_month_cube(
                        msl,
                        bh.nmonths,
                        filter_months,
                        lo_m,
                        hi_m,
                        distinct,
                        dim_bins,
                        out,
                        &mut have,
                        err,
                    )
                })
            },
        );
        match res {
            Ok(true) => Ok(have),
            Ok(false) => {
                if have {
                    sift_scube_free(out);
                }
                Ok(false)
            }
            Err(st) => {
                if have {
                    sift_scube_free(out);
                }
                Err(st)
            }
        }
    }
}
pub(crate) unsafe fn sift_rs_f2a_v3_key_month_range_cube_needs(
    m: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    mo_lo: i32,
    mo_hi: i32,
    distinct: bool,
    dim_bins: bool,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        crate::f2::cube::abi::sift_f2a_phase_visit_v3(17);
        let filt = mo_lo != SIFT_SCOPE_NO_MONTH;
        if filt && mo_lo > mo_hi {
            *ok_out = false;
            return SiftStatus::Ok;
        }
        match v3_key_cube_common(
            m, key_ord, distinct, dim_bins, filt, mo_lo, mo_hi, out, err,
        ) {
            Ok(ok) => {
                *ok_out = ok;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    })
}
pub unsafe fn sift_rs_f2a_v3_key_cube_needs(
    m: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    month: i32,
    distinct: bool,
    dim_bins: bool,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_rs_f2a_v3_key_month_range_cube_needs(
            m, key_ord, month, month, distinct, dim_bins, out, ok_out,
        )
    }
}
pub unsafe fn sift_rs_f2a_v3_key_year_cube(
    m: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    year: i32,
    distinct: bool,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let lo_m = (year - 2000) * 12;
        let hi_m = lo_m + 11;
        match v3_key_cube_common(m, key_ord, distinct, true, true, lo_m, hi_m, out, err) {
            Ok(ok) => {
                *ok_out = ok;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    })
}
unsafe fn v3_fold_excl_blobs(
    m: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    all_out: *mut SiftScopeCubeAccC,
    have_all: *mut bool,
    months_out: *mut SiftScopeMonthTableC,
    days_out: *mut SiftScopeDayTableC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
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
                let (mut owned, mut eb) = (ptr::null_mut(), ptr::null());
                let st = crate::status_of(
                    err,
                    sift_f2a_bytes_view(
                        part_cubes.cast(),
                        off,
                        u64::from(bh.excl_len),
                        &mut owned,
                        &mut eb,
                    ),
                );
                st.into_result()?;
                let mut ea: SiftScopeCubeAccC = FromZeros::new_zeroed();
                let mut em = SiftScopeMonthTableC::default();
                let mut ed = SiftScopeDayTableC::default();
                let mp = if months_out.is_null() {
                    sift_smonth_init(&raw mut em);
                    (&raw mut em)
                } else {
                    months_out
                };
                let dp = if days_out.is_null() {
                    sift_sday_init(&raw mut ed);
                    (&raw mut ed)
                } else {
                    days_out
                };
                let fold_res = l1_excl_fold_inner(eb, bh.excl_len, &raw mut ea, mp, dp, err);
                if !owned.is_null() {
                    pfree(owned);
                }
                if months_out.is_null() {
                    sift_smonth_free(&raw mut em);
                }
                if days_out.is_null() {
                    sift_sday_free(&raw mut ed);
                }
                let ok = fold_res?;
                if !ok {
                    return Ok(false);
                }
                let mut st = SiftStatus::Ok;
                if !all_out.is_null() {
                    st = crate::status_of(err, v3_merge_cube_acc(all_out, &mut *have_all, &ea));
                }
                sift_scube_free(&mut ea);
                st.into_result()?;
                Ok(true)
            },
        )
    }
}
pub(crate) unsafe fn sift_rs_f2a_v3_dayrange_cube_with_root(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    excl_mode: bool,
    lo_day: i32,
    hi_day: i32,
    meas_mask: SiftMeasMaskC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        match v3_days_scan_with_root(
            m,
            &*r,
            excl_mode,
            lo_day,
            hi_day,
            meas_mask,
            out,
            ptr::null_mut(),
            ptr::null_mut(),
            err,
        ) {
            Ok(ok) => {
                *ok_out = ok;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    })
}
pub(crate) unsafe fn sift_rs_f2a_v3_days_cubes_with_root(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    excl_mode: bool,
    lo_day: i32,
    hi_day: i32,
    day: *mut SiftScopeCubeAccC,
    has: *mut bool,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        match v3_days_scan_with_root(
            m,
            &*r,
            excl_mode,
            lo_day,
            hi_day,
            crate::f2::cube::extrema::mm_all(),
            ptr::null_mut(),
            day,
            has,
            err,
        ) {
            Ok(ok) => {
                *ok_out = ok;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    })
}
unsafe fn v3_days_scan(
    m: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    excl_mode: bool,
    lo_day: i32,
    hi_day: i32,
    meas_mask: SiftMeasMaskC,
    single_out: *mut SiftScopeCubeAccC,
    day_arr: *mut SiftScopeCubeAccC,
    has_arr: *mut bool,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        if lo_day > hi_day {
            crate::f2::cube::abi::sift_f2a_phase_visit_v3(18);
            return Ok(!day_arr.is_null());
        }
        let mut r = SiftScopeL2RootC::default();
        crate::check_status(crate::status_of(
            err,
            sift_f2a_scope_root_at(m, key_ord, &mut r),
        ))?;
        v3_days_scan_with_root(
            m, &r, excl_mode, lo_day, hi_day, meas_mask, single_out, day_arr, has_arr, err,
        )
    }
}
pub(crate) unsafe fn open_l1_dayindex(
    m: &crate::cube::abi::SiftScopeMetaC,
) -> Result<Option<crate::cube::abi::SiftScopeSectionC>, sift_host::SiftError> {
    // SAFETY: `m` is an open scope metadata handle.
    let Some(sec) = (unsafe {
        crate::f2::cube::object::meta::probe_optional_section(
            m,
            crate::f2::consts::SEC_SCOPE_L1_DAYINDEX,
        )?
    }) else {
        return Ok(None);
    };
    let hdr_len = sift_f2_cube::l1_dayindex::L1_DAYINDEX_HDR_LEN as u64;
    if sec.len < hdr_len {
        return Ok(None);
    }
    let mut raw_hdr = [0u8; sift_f2_cube::l1_dayindex::L1_DAYINDEX_HDR_LEN];
    // SAFETY: `raw_hdr` is valid for `hdr_len` bytes and `sec.len >= hdr_len`.
    unsafe {
        crate::f2::cube::read_bytes(&sec, 0, hdr_len, raw_hdr.as_mut_ptr().cast())?;
    }
    let Ok(dh) = sift_f2_cube::l1_dayindex::decode_l1_dayindex_hdr(&raw_hdr) else {
        return Ok(None);
    };
    if dh.nnodes != m.hdr.nl1_nodes
        || sec.len != sift_f2_cube::l1_dayindex::l1_dayindex_byte_len(dh.nnodes)
    {
        return Ok(None);
    }
    Ok(Some(sec))
}
unsafe fn v3_days_scan_with_root(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    excl_mode: bool,
    lo_day: i32,
    hi_day: i32,
    meas_mask: SiftMeasMaskC,
    single_out: *mut SiftScopeCubeAccC,
    day_arr: *mut SiftScopeCubeAccC,
    has_arr: *mut bool,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        crate::f2::cube::abi::sift_f2a_phase_visit_v3(18);
        if lo_day > hi_day {
            return Ok(!day_arr.is_null());
        }
        let has_time = (*m).hdr.time_leaf >= 0;
        if !excl_mode
            && has_time
            && r.row_count > 0
            && r.time_min <= r.time_max
            && (sift_scope_day_of(r.time_max) < lo_day || sift_scope_day_of(r.time_min) > hi_day)
        {
            return Ok(!day_arr.is_null());
        }
        let dayindex_sec = match open_l1_dayindex(&*m) {
            Ok(opt) => opt,
            Err(e) => return Err(crate::status_of(err, Err(e))),
        };
        let mut days: SiftScopeDayTableC = FromZeros::new_zeroed();
        sift_sday_init(&raw mut days);
        let days = &mut days;
        for i in 0..r.l1_count {
            let mut node = SiftScopeL1NodeC::default();
            let st = crate::status_of(err, sift_f2a_scope_node_at(m, r.l1_first + i, &mut node));
            if !st.is_ok() {
                sift_sday_free(days);
                return Err(st);
            }
            if (excl_mode && node.excl_len == 0) || (!excl_mode && node.day_len == 0) {
                continue;
            }
            if !excl_mode
                && has_time
                && node.row_count > 0
                && node.time_min <= node.time_max
                && (sift_scope_day_of(node.time_max) < lo_day
                    || sift_scope_day_of(node.time_min) > hi_day)
            {
                continue;
            }
            if let Some(ref di_sec) = dayindex_sec {
                let entry_off = (sift_f2_cube::l1_dayindex::L1_DAYINDEX_HDR_LEN as u64)
                    + u64::from(r.l1_first + i)
                        * (sift_f2_cube::l1_dayindex::L1_DAYINDEX_ENTRY_LEN as u64);
                let mut raw = [0u8; sift_f2_cube::l1_dayindex::L1_DAYINDEX_ENTRY_LEN];
                let st = crate::status_of(
                    err,
                    crate::f2::cube::read_bytes(
                        di_sec,
                        entry_off,
                        raw.len() as u64,
                        raw.as_mut_ptr().cast(),
                    ),
                );
                if !st.is_ok() {
                    sift_sday_free(days);
                    return Err(st);
                }
                if let Ok(entry) = sift_f2_cube::l1_dayindex::decode_l1_dayindex_entry_raw(&raw) {
                    if excl_mode {
                        if !sift_f2_cube::l1_dayindex::l1_excl_may_overlap(&entry, lo_day, hi_day) {
                            continue;
                        }
                    } else if has_time && node.row_count > 0 && node.time_min <= node.time_max {
                        let node_min_day = sift_scope_day_of(node.time_min);
                        if !sift_f2_cube::l1_dayindex::l1_live_daymask_may_overlap(
                            node_min_day,
                            &entry,
                            lo_day,
                            hi_day,
                        ) {
                            continue;
                        }
                    }
                }
            }
            let mut ok = false;
            let st = crate::status_of(
                err,
                sift_rs_f2a_scope_fold_node_days_range(
                    m, &node, excl_mode, lo_day, hi_day, meas_mask, days, &mut ok,
                ),
            );
            if !st.is_ok() {
                sift_sday_free(days);
                return Err(st);
            }
            if !ok {
                sift_sday_free(days);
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
        for de in sift_pg_base::guard::opt_slice(days.e, days.n.max(0) as usize) {
            if de.day_id < lo_day || de.day_id > hi_day || de.row_count == 0 {
                continue;
            }
            let mut leaf = [SiftScopeLeafAggC::default(); SIFT_SCOPE_MEAS_CAP as usize];
            let acc =
                crate::f2::cube::dayblock::pack::day_entry_as_cube(days, de, cshape, &mut leaf);
            let st = if !day_arr.is_null() {
                let idx = (de.day_id - lo_day) as usize;
                crate::status_of(
                    err,
                    v3_merge_cube_acc(day_arr.add(idx), &mut *has_arr.add(idx), &acc),
                )
            } else {
                crate::status_of(err, v3_merge_cube_acc(single_out, &mut have, &acc))
            };
            if !st.is_ok() {
                sift_sday_free(days);
                return Err(st);
            }
        }
        sift_sday_free(days);
        Ok(if !day_arr.is_null() { true } else { have })
    }
}
