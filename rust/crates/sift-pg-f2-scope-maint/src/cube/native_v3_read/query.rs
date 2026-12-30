use super::*;
use sift_pg_base::zero::FromZeros;
pub unsafe fn sift_rs_f2a_v3_dayrange_cube(
    m: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    excl_mode: bool,
    lo_day: i32,
    hi_day: i32,
    meas_mask: SiftMeasMaskC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        match v3_days_scan(
            m,
            key_ord,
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
pub unsafe fn sift_rs_f2a_v3_key_is_part_local(
    m: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { crate::f2::cube::abi::externs::core::sift_f2a_v3_key_is_part_local(m, key_ord, out) }
}
pub unsafe fn sift_rs_f2a_v3_days_cubes_mask(
    m: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    excl_mode: bool,
    lo_day: i32,
    hi_day: i32,
    meas_mask: SiftMeasMaskC,
    day: *mut SiftScopeCubeAccC,
    has: *mut bool,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        match v3_days_scan(
            m,
            key_ord,
            excl_mode,
            lo_day,
            hi_day,
            meas_mask,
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
pub unsafe fn sift_rs_f2a_v3_days_cubes_need(
    m: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    excl_mode: bool,
    lo_day: i32,
    hi_day: i32,
    has_need: bool,
    need: crate::scope::store::hot_cache::CSiftScopeNeedMask,
    day: *mut SiftScopeCubeAccC,
    has: *mut bool,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let meas_mask = if has_need {
            let nc: crate::cube::abi::SiftScopeNeedMaskC = ptr::read((&raw const need).cast());
            crate::f2::cube::extrema::mm_or(nc.meas_mask, nc.map_mask)
        } else {
            crate::f2::cube::extrema::mm_all()
        };
        sift_rs_f2a_v3_days_cubes_mask(
            m, key_ord, excl_mode, lo_day, hi_day, meas_mask, day, has, ok_out,
        )
    }
}
pub unsafe fn sift_rs_f2a_v3_days_cubes(
    m: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    excl_mode: bool,
    lo_day: i32,
    hi_day: i32,
    day: *mut SiftScopeCubeAccC,
    has: *mut bool,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_rs_f2a_v3_days_cubes_mask(
            m,
            key_ord,
            excl_mode,
            lo_day,
            hi_day,
            crate::f2::cube::extrema::mm_all(),
            day,
            has,
            ok_out,
        )
    }
}
pub unsafe fn sift_rs_f2a_v3_excl_cube(
    m: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    month: i32,
    _distinct: bool,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        crate::f2::cube::abi::sift_f2a_phase_visit_v3(19);
        let mut have = false;
        if month == SIFT_SCOPE_NO_MONTH {
            let ok = match v3_fold_excl_blobs(
                m,
                key_ord,
                out,
                &mut have,
                ptr::null_mut(),
                ptr::null_mut(),
                err,
            ) {
                Ok(v) => v,
                Err(st) => {
                    if have {
                        sift_scube_free(out);
                    }
                    return st;
                }
            };
            if !ok && have {
                sift_scube_free(out);
            }
            *ok_out = ok && have;
            return SiftStatus::Ok;
        }
        with_v3_excl_months(m, key_ord, err, |months| {
            let mut st = SiftStatus::Ok;
            for i in 0..months.n {
                let me = &*months.e.add(i as usize);
                if me.month_id == month && me.cube.row_count > 0 {
                    st = crate::status_of(err, v3_merge_cube_acc(out, &mut have, &me.cube));
                    break;
                }
            }
            if st.is_ok() {
                *ok_out = have;
            }
            st
        })
        .unwrap_or_else(|st| {
            if st.is_ok() {
                *ok_out = false;
            }
            st
        })
    })
}
unsafe fn with_v3_excl_months(
    m: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    err: *mut SiftErrBuf,
    body: impl FnOnce(&mut SiftScopeMonthTableC) -> SiftStatus,
) -> Result<SiftStatus, SiftStatus> {
    unsafe {
        let mut months: SiftScopeMonthTableC = FromZeros::new_zeroed();
        sift_smonth_init(&raw mut months);
        let months = &mut months;
        let ok = match v3_fold_excl_blobs(
            m,
            key_ord,
            ptr::null_mut(),
            ptr::null_mut(),
            months,
            ptr::null_mut(),
            err,
        ) {
            Ok(v) => v,
            Err(st) => {
                sift_smonth_free(months);
                return Err(st);
            }
        };
        if !ok {
            sift_smonth_free(months);
            return Err(SiftStatus::Ok);
        }
        let st = body(months);
        sift_smonth_free(months);
        Ok(st)
    }
}
unsafe fn v3_excl_month_range_inner(
    m: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    lo_m: i32,
    hi_m: i32,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if lo_m > hi_m {
            *ok_out = false;
            return SiftStatus::Ok;
        }
        with_v3_excl_months(m, key_ord, err, |months| {
            let mut have = false;
            let mut st = SiftStatus::Ok;
            for i in 0..months.n {
                let me = &*months.e.add(i as usize);
                if me.month_id >= lo_m && me.month_id <= hi_m && me.cube.row_count > 0 {
                    st = crate::status_of(err, v3_merge_cube_acc(out, &mut have, &me.cube));
                    if !st.is_ok() {
                        if have {
                            sift_scube_free(out);
                        }
                        break;
                    }
                }
            }
            if st.is_ok() {
                *ok_out = have;
            }
            st
        })
        .unwrap_or_else(|st| {
            if st.is_ok() {
                *ok_out = false;
            }
            st
        })
    }
}
pub(crate) unsafe fn sift_rs_f2a_v3_excl_month_range_cube(
    m: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    mo_lo: i32,
    mo_hi: i32,
    distinct: bool,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if mo_lo == SIFT_SCOPE_NO_MONTH {
            return sift_rs_f2a_v3_excl_cube(
                m,
                key_ord,
                SIFT_SCOPE_NO_MONTH,
                distinct,
                out,
                ok_out,
            );
        }
        crate::call_host_ptr(|err| {
            crate::f2::cube::abi::sift_f2a_phase_visit_v3(20);
            v3_excl_month_range_inner(m, key_ord, mo_lo, mo_hi, out, ok_out, err)
        })
    }
}
pub unsafe fn sift_rs_f2a_v3_excl_year_cube(
    m: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    year: i32,
    _distinct: bool,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        crate::f2::cube::abi::sift_f2a_phase_visit_v3(20);
        let lo_m = (year - 2000) * 12;
        v3_excl_month_range_inner(m, key_ord, lo_m, lo_m + 11, out, ok_out, err)
    })
}
pub unsafe fn sift_rs_f2a_v3_key_months(
    m: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    months_out: *mut *mut i32,
    n_out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        *months_out = ptr::null_mut();
        *n_out = 0;
        let mut ids: Vec<i32> = Vec::new();
        let ok = match v3_foreach_key_blob_bounds(
            m,
            key_ord,
            false,
            0,
            0,
            err,
            |part_cubes, _e, bh, payload_off, err| {
                if bh.months_len == 0 {
                    return Ok(true);
                }
                with_v3_months_slice(part_cubes.cast(), bh, payload_off, err, |msl| {
                    let (mut pos, mut valid) = (0usize, true);
                    for _ in 0..bh.nmonths {
                        if pos + 8 > msl.len() {
                            valid = false;
                            break;
                        }
                        let mid =
                            i32::from_ne_bytes(msl[pos..pos + 4].try_into().unwrap_or([0; 4]));
                        pos += 4;
                        let clen =
                            u32::from_ne_bytes(msl[pos..pos + 4].try_into().unwrap_or([0; 4]))
                                as usize;
                        pos += 4;
                        if pos + clen > msl.len() {
                            valid = false;
                            break;
                        }
                        ids.push(mid);
                        pos += clen;
                    }
                    Ok(valid && pos == msl.len())
                })
            },
        ) {
            Ok(v) => v,
            Err(st) => return st,
        };
        if !ok || ids.is_empty() {
            return SiftStatus::Ok;
        }
        ids.sort_unstable();
        ids.dedup();
        let out = palloc(ids.len() * size_of::<i32>(), false).cast::<i32>();
        sift_pg_base::guard::write_slice(out, ids.as_ref());
        *months_out = out;
        *n_out = ids.len() as u32;
        SiftStatus::Ok
    })
}
pub unsafe fn sift_rs_f2a_v3_excl_months(
    m: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    months_out: &mut *mut i32,
    n_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        crate::f2::cube::abi::sift_f2a_phase_visit_v3(21);
        *months_out = ptr::null_mut();
        *n_out = 0;
        with_v3_excl_months(m, key_ord, err, |months| {
            if months.n == 0 {
                return SiftStatus::Ok;
            }
            sift_smonth_sort(months);
            let n = months.n as usize;
            let out = palloc(n * size_of::<i32>(), false).cast::<i32>();
            for i in 0..n {
                *out.add(i) = (*months.e.add(i)).month_id;
            }
            *months_out = out;
            *n_out = months.n;
            SiftStatus::Ok
        })
        .unwrap_or_else(|st| st)
    })
}
pub unsafe fn sift_rs_f2a_v3_contrib_span(
    m: *const crate::cube::abi::SiftScopeMetaC,
    ord: u32,
    blob_sec: &mut *const crate::cube::abi::SiftScopeSectionC,
    dir_off: &mut u64,
    is_v3: &mut bool,
    lo: &mut u32,
    hi: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *lo = 0;
        *hi = 0;
        let info = query_v3_info(m);
        *is_v3 = info.is_v3;
        if info.is_v3 {
            *blob_sec = info.part_cubes;
            let mut rhdr = ScopeKeyPartRouteHdrC::default();
            let ok = crate::call_host_val(|err| {
                v3_route_read_hdr_inner(m, &mut rhdr).map_err(|e| crate::status_of(err, Err(e)))
            })?;
            if ok {
                *dir_off = rhdr.entries_off;
                return v3_route_key_range_inner(m, &rhdr, ord, &mut *lo, &mut *hi);
            }
        } else {
            *blob_sec = info.part_contrib;
            let mut hdr = SiftScopePartContribHdrC::default();
            let ok = crate::call_host_val(|err| {
                pcontrib_read_hdr_inner(info.part_contrib, &mut hdr)
                    .map_err(|e| crate::status_of(err, Err(e)))
            })?;
            if ok {
                *dir_off = hdr.dir_off;
                return pcontrib_key_range_inner(info.part_contrib, &hdr, ord, &mut *lo, &mut *hi);
            }
        }
        Ok(())
    }
}
pub(crate) use self::sift_rs_f2a_v3_contrib_span as v3_contrib_span_inner;
pub unsafe fn sift_rs_f2a_v3_contrib_entry_at(
    m: *const crate::cube::abi::SiftScopeMetaC,
    is_v3: bool,
    dir_off: u64,
    idx: u32,
    part_id: &mut u64,
    cube_off: &mut u64,
    cube_len: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let info = query_v3_info(m);
        let (pid, coff, clen) = if is_v3 {
            crate::f2::cube::read_pod::<ScopeKeyPartEntryC>(
                info.key_part_route,
                dir_off + u64::from(idx) * (size_of::<ScopeKeyPartEntryC>() as u64),
            )
            .map(|e| (e.partition_id, e.cube_off, e.cube_len))?
        } else {
            crate::f2::cube::read_pod::<SiftScopePartContribEntryC>(
                info.part_contrib,
                dir_off + u64::from(idx) * (size_of::<SiftScopePartContribEntryC>() as u64),
            )
            .map(|e| (e.part_id, e.cube_off, e.cube_len))?
        };
        *part_id = pid;
        *cube_off = coff;
        *cube_len = clen;
        Ok(())
    }
}
pub(crate) use self::sift_rs_f2a_v3_contrib_entry_at as v3_contrib_entry_at_inner;
unsafe fn read_month_range_cells<T: Copy + Default>(
    m: &crate::cube::abi::SiftScopeMetaC,
    sec: *const crate::cube::abi::SiftScopeSectionC,
    dir_off: u64,
    n: u32,
    mo_lo: i32,
    mo_hi: i32,
    need_c: crate::cube::abi::SiftScopeNeedMaskC,
    cell_info: impl Fn(&T) -> (i32, u64, u32),
    out_ptr: *mut SiftScopeCubeAccC,
    have: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let csz = size_of::<T>() as u64;
        let (mut lo, mut hi) = (0u32, n);
        let mut cell = T::default();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            crate::f2::cube::abi::sift_f2a_bytes_read(
                sec,
                dir_off + u64::from(mid) * csz,
                csz,
                ptr::from_mut(&mut cell).cast(),
            )?;
            if cell_info(&cell).0 < mo_lo {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        *have = false;
        for idx in lo..n {
            crate::f2::cube::abi::sift_f2a_bytes_read(
                sec,
                dir_off + u64::from(idx) * csz,
                csz,
                ptr::from_mut(&mut cell).cast(),
            )?;
            let (month_id, coff, clen) = cell_info(&cell);
            if month_id > mo_hi {
                break;
            }
            let (mut c, mut has_c) = (SiftScopeCubeAccC::default(), false);
            let res = crate::f2::cube::cubewire::sift_rs_f2a_scube_read_ext(
                m, sec, coff, clen, need_c, &mut c, &mut has_c,
            );
            if let Err(e) = res {
                if *have {
                    sift_scube_free(out_ptr);
                    *have = false;
                }
                return Err(e);
            }
            if has_c {
                if *have {
                    let st =
                        crate::f2::cube::cube::sift_rs_f2a_scube_merge(out_ptr, &c, ptr::null());
                    sift_scube_free(&mut c);
                    if st.is_err() {
                        sift_scube_free(out_ptr);
                        *have = false;
                        return st;
                    }
                } else {
                    ptr::write(out_ptr, c);
                    *have = true;
                }
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn read_l2_month_range_stored(
    m: &crate::cube::abi::SiftScopeMetaC,
    rb: *const SiftScopeL2RootC,
    ord: u32,
    mo_lo: i32,
    mo_hi: i32,
    need_c: crate::cube::abi::SiftScopeNeedMaskC,
    out_ptr: *mut SiftScopeCubeAccC,
    have: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if mo_lo == SIFT_SCOPE_NO_MONTH {
            return crate::f2::cube::object::sift_rs_f2a_scope_key_cube_mask_stored(
                m,
                rb,
                SIFT_SCOPE_NO_MONTH,
                need_c,
                out_ptr,
                have,
            );
        }
        if mo_lo > mo_hi {
            *have = false;
            return Ok(());
        }
        let rr = &*rb;
        if !m.delta_overlay.is_null() {
            let mut dr = SiftScopeL2RootC::default();
            let (mut ov_ord, mut ov) = (0u32, ptr::null());
            crate::f2::cube::object::sift_rs_f2a_scope_l2_find_ord(
                &*m.delta_overlay,
                rr.scope_key,
                &mut dr,
                &mut ov_ord,
                &mut ov,
            )?;
            if !ov.is_null() {
                return read_l2_month_range_stored(
                    &*m.delta_overlay,
                    ov,
                    ov_ord,
                    mo_lo,
                    mo_hi,
                    need_c,
                    out_ptr,
                    have,
                );
            }
        }
        if (rr.flags & crate::f2::cube::abi::SIFT_L2_PART_LOCAL) != 0 {
            return sift_rs_f2a_v3_key_month_range_cube_needs(
                m,
                ord,
                mo_lo,
                mo_hi,
                need_c.distinct,
                need_c.dim_bins,
                out_ptr,
                have,
            );
        }
        let l2_base = ((rr.reserved1[1] >> 32) << 32) | (rr.all_cube_off as u64);
        let base = if (rr.flags & crate::f2::cube::abi::SIFT_L2_REL_OFF) != 0 {
            l2_base
        } else {
            0
        };
        let cbase = if (rr.flags
            & (crate::f2::cube::abi::SIFT_L2_REL_OFF | crate::f2::cube::abi::SIFT_L2_CELL_REL))
            != 0
        {
            l2_base
        } else {
            0
        };
        read_month_range_cells::<crate::cube::abi::SiftScopeMonthCellC>(
            m,
            ptr::from_ref(&m.l2),
            base + u64::from(rr.month_dir_off),
            u32::from(rr.nmonths),
            mo_lo,
            mo_hi,
            need_c,
            |c| (c.month_id, cbase + u64::from(c.cube_off), c.cube_len),
            out_ptr,
            have,
        )
    }
}
pub(crate) unsafe fn read_excl_month_range_stored(
    m: &crate::cube::abi::SiftScopeMetaC,
    is_pl: bool,
    ord: u32,
    mo_lo: i32,
    mo_hi: i32,
    need_c: crate::cube::abi::SiftScopeNeedMaskC,
    out_ptr: *mut SiftScopeCubeAccC,
    have: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if mo_lo == SIFT_SCOPE_NO_MONTH {
            return crate::f2::cube::object_excl::sift_rs_f2a_scope_excl_cube_mask_stored(
                m,
                ord,
                SIFT_SCOPE_NO_MONTH,
                need_c,
                out_ptr,
                have,
            );
        }
        if mo_lo > mo_hi {
            *have = false;
            return Ok(());
        }
        if is_pl {
            return sift_rs_f2a_v3_excl_month_range_cube(
                m,
                ord,
                mo_lo,
                mo_hi,
                need_c.distinct,
                out_ptr,
                have,
            );
        }
        let excl_sec = ptr::from_ref(&m.excl);
        let Some((slen, ft)) =
            crate::f2::cube::read_sec_tail_pod::<crate::cube::abi::SiftScopeExclFooterC>(excl_sec)?
        else {
            *have = false;
            return Ok(());
        };
        if ft.nkeys == 0 || ft.keys_off > slen || ft.months_off > slen {
            *have = false;
            return Ok(());
        }
        let ek_sz = size_of::<crate::cube::abi::SiftScopeExclKeyC>() as u64;
        let (mut lo, mut hi) = (0u32, ft.nkeys);
        let (mut ek, mut found) = (crate::cube::abi::SiftScopeExclKeyC::default(), false);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            crate::f2::cube::abi::sift_f2a_bytes_read(
                excl_sec,
                ft.keys_off + u64::from(mid) * ek_sz,
                ek_sz,
                ptr::from_mut(&mut ek).cast(),
            )?;
            if ek.key_ord == ord {
                found = true;
                break;
            } else if ek.key_ord < ord {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if !found || ek.nmonths == 0 {
            *have = false;
            return Ok(());
        }
        let mc_base = ft.months_off
            + u64::from(ek.month_dir_off)
                * (size_of::<crate::cube::abi::SiftScopeExclMonthCellC>() as u64);
        read_month_range_cells::<crate::cube::abi::SiftScopeExclMonthCellC>(
            m,
            excl_sec,
            mc_base,
            u32::from(ek.nmonths),
            mo_lo,
            mo_hi,
            need_c,
            |mc| (mc.month_id, mc.cube_off, mc.cube_len),
            out_ptr,
            have,
        )
    }
}
