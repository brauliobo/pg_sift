use super::*;
use sift_pg_base::zero::FromZeros;
#[derive(Debug)]
pub struct SiftRsF2aV3DayrangeCubeArgs<'a0> {
    pub m: *const crate::cube::abi::SiftScopeMetaC,
    pub key_ord: u32,
    pub excl_mode: bool,
    pub lo_day: i32,
    pub hi_day: i32,
    pub out: *mut SiftScopeCubeAccC,
    pub ok_out: *mut bool,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_rs_f2a_v3_dayrange_cube(
    SiftRsF2aV3DayrangeCubeArgs {
        m,
        key_ord,
        excl_mode,
        lo_day,
        hi_day,
        out,
        ok_out,
        err,
    }: SiftRsF2aV3DayrangeCubeArgs<'_>,
) -> SiftStatus {
    unsafe {
        match v3_days_scan(crate::cube::native_v3_read::V3DaysScanArgs {
            m,
            key_ord,
            excl_mode,
            lo_day,
            hi_day,
            single_out: out,
            day_arr: ptr::null_mut(),
            has_arr: ptr::null_mut(),
            err,
        }) {
            Ok(ok) => {
                *ok_out = ok;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
#[derive(Debug)]
pub struct SiftRsF2aV3DaysCubesArgs<'a0, 'a1> {
    pub m: *const crate::cube::abi::SiftScopeMetaC,
    pub key_ord: u32,
    pub excl_mode: bool,
    pub lo_day: i32,
    pub hi_day: i32,
    pub day: *mut SiftScopeCubeAccC,
    pub has: *mut bool,
    pub ok_out: &'a0 mut bool,
    pub err: &'a1 mut SiftErrBuf,
}
pub unsafe fn sift_rs_f2a_v3_days_cubes(
    SiftRsF2aV3DaysCubesArgs {
        m,
        key_ord,
        excl_mode,
        lo_day,
        hi_day,
        day,
        has,
        ok_out,
        err,
    }: SiftRsF2aV3DaysCubesArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        match v3_days_scan(crate::cube::native_v3_read::V3DaysScanArgs {
            m,
            key_ord,
            excl_mode,
            lo_day,
            hi_day,
            single_out: ptr::null_mut(),
            day_arr: day,
            has_arr: has,
            err,
        }) {
            Ok(ok) => {
                *ok_out = ok;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
pub unsafe fn sift_rs_f2a_v3_excl_cube(
    m: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    month: i32,
    _distinct: bool,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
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
                    st = v3_merge_cube_acc(out, &mut have, &me.cube, err);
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
    }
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
pub unsafe fn sift_rs_f2a_v3_excl_year_cube(
    m: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    year: i32,
    _distinct: bool,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::cube::abi::sift_f2a_phase_visit_v3(20);
        with_v3_excl_months(m, key_ord, err, |months| {
            let mut have = false;
            let mut st = SiftStatus::Ok;
            for i in 0..months.n {
                let me = &*months.e.add(i as usize);
                if sift_scope_year_of(me.month_id) == year && me.cube.row_count > 0 {
                    st = v3_merge_cube_acc(out, &mut have, &me.cube, err);
                    if !st.is_ok() {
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
pub unsafe fn sift_rs_f2a_v3_key_months(
    m: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    months_out: *mut *mut i32,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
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
    }
}
pub unsafe fn sift_rs_f2a_v3_excl_months(
    m: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    months_out: &mut *mut i32,
    n_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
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
    }
}
#[derive(Debug)]
pub struct SiftRsF2aV3ContribSpanArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub m: *const crate::cube::abi::SiftScopeMetaC,
    pub ord: u32,
    pub blob_sec: &'a0 mut *const crate::cube::abi::SiftScopeSectionC,
    pub dir_off: &'a1 mut u64,
    pub is_v3: &'a2 mut bool,
    pub lo: &'a3 mut u32,
    pub hi: &'a4 mut u32,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_rs_f2a_v3_contrib_span(
    SiftRsF2aV3ContribSpanArgs {
        m,
        ord,
        blob_sec,
        dir_off,
        is_v3,
        lo,
        hi,
        err,
    }: SiftRsF2aV3ContribSpanArgs<'_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        *lo = 0;
        *hi = 0;
        let info = query_v3_info(m);
        *is_v3 = info.is_v3;
        if info.is_v3 {
            *blob_sec = info.part_cubes;
            let mut rhdr = ScopeKeyPartRouteHdrC::default();
            let ok = sift_pg_base::try_status!(value, v3_route_read_hdr_inner(m, &mut rhdr, err));
            if ok {
                *dir_off = rhdr.entries_off;
                return v3_route_key_range_inner(m, &rhdr, ord, &mut *lo, &mut *hi, err);
            }
        } else {
            *blob_sec = info.part_contrib;
            let mut hdr = SiftScopePartContribHdrC::default();
            let ok = sift_pg_base::try_status!(
                value,
                pcontrib_read_hdr_inner(info.part_contrib, &mut hdr, err)
            );
            if ok {
                *dir_off = hdr.dir_off;
                return pcontrib_key_range_inner(
                    info.part_contrib,
                    &hdr,
                    ord,
                    &mut *lo,
                    &mut *hi,
                    err,
                );
            }
        }
        SiftStatus::Ok
    }
}
pub(crate) use self::sift_rs_f2a_v3_contrib_span as v3_contrib_span_inner;
#[derive(Debug)]
pub struct SiftRsF2aV3ContribEntryAtArgs<'a0, 'a1, 'a2> {
    pub m: *const crate::cube::abi::SiftScopeMetaC,
    pub is_v3: bool,
    pub dir_off: u64,
    pub idx: u32,
    pub part_id: &'a0 mut u64,
    pub cube_off: &'a1 mut u64,
    pub cube_len: &'a2 mut u32,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_rs_f2a_v3_contrib_entry_at(
    SiftRsF2aV3ContribEntryAtArgs {
        m,
        is_v3,
        dir_off,
        idx,
        part_id,
        cube_off,
        cube_len,
        err,
    }: SiftRsF2aV3ContribEntryAtArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let info = query_v3_info(m);
        let res: Result<(u64, u64, u32), SiftStatus> = if is_v3 {
            crate::f2::cube::read_pod::<ScopeKeyPartEntryC>(
                info.key_part_route,
                dir_off + u64::from(idx) * (size_of::<ScopeKeyPartEntryC>() as u64),
                err,
            )
            .map(|e| (e.partition_id, e.cube_off, e.cube_len))
        } else {
            crate::f2::cube::read_pod::<SiftScopePartContribEntryC>(
                info.part_contrib,
                dir_off + u64::from(idx) * (size_of::<SiftScopePartContribEntryC>() as u64),
                err,
            )
            .map(|e| (e.part_id, e.cube_off, e.cube_len))
        };
        let (pid, coff, clen) = match res {
            Ok(v) => v,
            Err(st) => return st,
        };
        *part_id = pid;
        *cube_off = coff;
        *cube_len = clen;
        SiftStatus::Ok
    }
}
pub(crate) use self::sift_rs_f2a_v3_contrib_entry_at as v3_contrib_entry_at_inner;
