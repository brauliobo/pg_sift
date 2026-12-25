use super::*;

/// FFI entrypoint for `sift_v3_key_dayrange_cube` and `sift_v3_excl_dayrange_cube`.
///
/// # Safety
/// `m`, `out`, and `ok_out` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_v3_dayrange_cube(
    m: *const c_void,
    key_ord: u32,
    excl_mode: bool,
    lo_day: i32,
    hi_day: i32,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `v3_days_scan`.
    match unsafe {
        v3_days_scan(
            m,
            key_ord,
            excl_mode,
            lo_day,
            hi_day,
            out,
            ptr::null_mut(),
            ptr::null_mut(),
            err,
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

/// FFI entrypoint for `sift_v3_key_days_cubes` and `sift_v3_excl_days_cubes`.
///
/// # Safety
/// `m`, `day`, `has`, and `ok_out` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_v3_days_cubes(
    m: *const c_void,
    key_ord: u32,
    excl_mode: bool,
    lo_day: i32,
    hi_day: i32,
    day: *mut SiftScopeCubeAccC,
    has: *mut bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `v3_days_scan`.
    match unsafe {
        v3_days_scan(
            m,
            key_ord,
            excl_mode,
            lo_day,
            hi_day,
            ptr::null_mut(),
            day,
            has,
            err,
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

/// FFI entrypoint for `sift_v3_excl_cube`.
///
/// # Safety
/// `m`, `out`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_v3_excl_cube(
    m: *const c_void,
    key_ord: u32,
    month: i32,
    _distinct: bool,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { crate::f2a_cube_ffi::abi::sift_f2a_phase_visit_v3(19) };
    let mut have = false;
    if month == SIFT_SCOPE_NO_MONTH {
        // SAFETY: folds all-time excluded cubes.
        let ok = match unsafe {
            v3_fold_excl_blobs(
                m,
                key_ord,
                out,
                &mut have,
                ptr::null_mut(),
                ptr::null_mut(),
                err,
            )
        } {
            Ok(v) => v,
            Err(st) => {
                if have {
                    // SAFETY: cleans up on error.
                    unsafe { sift_scube_free(out) };
                }
                return st;
            }
        };
        if !ok && have {
            // SAFETY: cleans up on corruption.
            unsafe { sift_scube_free(out) };
        }
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = ok && have };
        return SiftStatus::Ok;
    }
    // SAFETY: collects excluded months and merges matching month.
    unsafe {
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
    m: *const c_void,
    key_ord: u32,
    err: *mut SiftErrBuf,
    body: impl FnOnce(&mut SiftScopeMonthTableC) -> SiftStatus,
) -> Result<SiftStatus, SiftStatus> {
    let mut months = core::mem::MaybeUninit::<SiftScopeMonthTableC>::zeroed();
    // SAFETY: initializes month table.
    unsafe { sift_smonth_init(months.as_mut_ptr()) };
    // SAFETY: `months` is initialized.
    let months = unsafe { months.assume_init_mut() };
    // SAFETY: collects excluded months.
    let ok = match unsafe {
        v3_fold_excl_blobs(
            m,
            key_ord,
            ptr::null_mut(),
            ptr::null_mut(),
            months,
            ptr::null_mut(),
            err,
        )
    } {
        Ok(v) => v,
        Err(st) => {
            // SAFETY: frees `months`.
            unsafe { sift_smonth_free(months) };
            return Err(st);
        }
    };
    if !ok {
        // SAFETY: frees `months`.
        unsafe { sift_smonth_free(months) };
        return Err(SiftStatus::Ok);
    }
    let st = body(months);
    // SAFETY: frees `months`.
    unsafe { sift_smonth_free(months) };
    Ok(st)
}

/// FFI entrypoint for `sift_v3_excl_year_cube`.
///
/// # Safety
/// `m`, `out`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_v3_excl_year_cube(
    m: *const c_void,
    key_ord: u32,
    year: i32,
    _distinct: bool,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { crate::f2a_cube_ffi::abi::sift_f2a_phase_visit_v3(20) };
    // SAFETY: collects excluded months and merges year.
    unsafe {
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

/// FFI entrypoint for `sift_v3_key_months`.
///
/// # Safety
/// `m`, `months_out`, and `n_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_v3_key_months(
    m: *const c_void,
    key_ord: u32,
    months_out: *mut *mut i32,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: output pointers are valid.
    unsafe {
        *months_out = ptr::null_mut();
        *n_out = 0;
    }
    let mut ids: Vec<i32> = Vec::new();
    // SAFETY: collects month ids across key blobs.
    let ok = match unsafe {
        v3_foreach_key_blob_bounds(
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
                // SAFETY: views month blob bytes and collects month IDs.
                with_v3_months_slice(part_cubes, bh, payload_off, err, |msl| {
                    let mut pos = 0usize;
                    let mut valid = true;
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
        )
    } {
        Ok(v) => v,
        Err(st) => return st,
    };
    if !ok || ids.is_empty() {
        return SiftStatus::Ok;
    }
    ids.sort_unstable();
    ids.dedup();
    // SAFETY: allocates output array in `CurrentMemoryContext`.
    let out = unsafe { palloc(ids.len() * size_of::<i32>(), false) }.cast::<i32>();
    // SAFETY: copies deduped month ids.
    unsafe {
        ptr::copy_nonoverlapping(ids.as_ptr(), out, ids.len());
        *months_out = out;
        *n_out = ids.len() as u32;
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_v3_excl_months`.
///
/// # Safety
/// `m`, `months_out`, and `n_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_v3_excl_months(
    m: *const c_void,
    key_ord: u32,
    months_out: *mut *mut i32,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { crate::f2a_cube_ffi::abi::sift_f2a_phase_visit_v3(21) };
    // SAFETY: output pointers are valid.
    unsafe {
        *months_out = ptr::null_mut();
        *n_out = 0;
    }
    // SAFETY: collects excluded months and exports sorted month ids.
    unsafe {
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

pub(crate) unsafe fn v3_contrib_span_inner(
    m: *const c_void,
    ord: u32,
    blob_sec: *mut *const c_void,
    dir_off: *mut u64,
    is_v3: *mut bool,
    lo: *mut u32,
    hi: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: initializes outputs.
    unsafe {
        *lo = 0;
        *hi = 0;
    }
    // SAFETY: queries v3 info.
    let info = unsafe { query_v3_info(m) };
    // SAFETY: `is_v3` is valid.
    unsafe { *is_v3 = info.is_v3 };
    if info.is_v3 {
        // SAFETY: `blob_sec` is valid.
        unsafe { *blob_sec = info.part_cubes };
        let mut rhdr = ScopeKeyPartRouteHdrC::default();
        // SAFETY: reads route header.
        let ok = match unsafe { v3_route_read_hdr_inner(m, &mut rhdr, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
        if ok {
            // SAFETY: `dir_off` is valid.
            unsafe { *dir_off = rhdr.entries_off };
            // SAFETY: finds key range.
            return unsafe { v3_route_key_range_inner(m, &rhdr, ord, &mut *lo, &mut *hi, err) };
        }
    } else {
        // SAFETY: `blob_sec` is valid.
        unsafe { *blob_sec = info.part_contrib };
        let mut hdr = SiftScopePartContribHdrC::default();
        // SAFETY: reads part_contrib header.
        let ok = match unsafe { pcontrib_read_hdr_inner(info.part_contrib, &mut hdr, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
        if ok {
            // SAFETY: `dir_off` is valid.
            unsafe { *dir_off = hdr.dir_off };
            // SAFETY: finds key range.
            return unsafe {
                pcontrib_key_range_inner(info.part_contrib, &hdr, ord, &mut *lo, &mut *hi, err)
            };
        }
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_v3_contrib_span`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_v3_contrib_span(
    m: *const c_void,
    ord: u32,
    blob_sec: *mut *const c_void,
    dir_off: *mut u64,
    is_v3: *mut bool,
    lo: *mut u32,
    hi: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `v3_contrib_span_inner`.
    unsafe { v3_contrib_span_inner(m, ord, blob_sec, dir_off, is_v3, lo, hi, err) }
}

pub(crate) unsafe fn v3_contrib_entry_at_inner(
    m: *const c_void,
    is_v3: bool,
    dir_off: u64,
    idx: u32,
    part_id: *mut u64,
    cube_off: *mut u64,
    cube_len: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: queries v3 info.
    let info = unsafe { query_v3_info(m) };
    let res: Result<(u64, u64, u32), SiftStatus> = if is_v3 {
        // SAFETY: reads route entry `idx`.
        unsafe {
            crate::f2a_cube_ffi::read_pod::<ScopeKeyPartEntryC>(
                info.key_part_route,
                dir_off + u64::from(idx) * (size_of::<ScopeKeyPartEntryC>() as u64),
                err,
            )
            .map(|e| (e.partition_id, e.cube_off, e.cube_len))
        }
    } else {
        // SAFETY: reads part_contrib entry `idx`.
        unsafe {
            crate::f2a_cube_ffi::read_pod::<SiftScopePartContribEntryC>(
                info.part_contrib,
                dir_off + u64::from(idx) * (size_of::<SiftScopePartContribEntryC>() as u64),
                err,
            )
            .map(|e| (e.part_id, e.cube_off, e.cube_len))
        }
    };
    let (pid, coff, clen) = match res {
        Ok(v) => v,
        Err(st) => return st,
    };
    // SAFETY: output pointers are valid.
    unsafe {
        *part_id = pid;
        *cube_off = coff;
        *cube_len = clen;
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_v3_contrib_entry_at`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_v3_contrib_entry_at(
    m: *const c_void,
    is_v3: bool,
    dir_off: u64,
    idx: u32,
    part_id: *mut u64,
    cube_off: *mut u64,
    cube_len: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `v3_contrib_entry_at_inner`.
    unsafe { v3_contrib_entry_at_inner(m, is_v3, dir_off, idx, part_id, cube_off, cube_len, err) }
}

/// FFI entrypoint for `sift_v3_load_cold`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_v3_load_cold(
    old: *const c_void,
    r: *const SiftScopeL2RootC,
    old_ord: u32,
    dirty_parts: *const u64,
    ndirty_parts: u32,
    shape: SiftScopeShapeC,
    kept_all: *mut *mut SiftScopeCubeAccC,
    kept_months: *mut *mut SiftScopeMonthTableC,
    kept_days: *mut *mut SiftScopeDayTableC,
    kept_excl: *mut *mut SiftKeyExclC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `pcontrib_load_cold_inner` and stores result flag.
    unsafe {
        crate::f2a_cube_ffi::write_ok_status(
            pcontrib_load_cold_inner(
                old,
                r,
                old_ord,
                dirty_parts,
                ndirty_parts,
                shape,
                kept_all,
                kept_months,
                kept_days,
                kept_excl,
                err,
            ),
            ok_out,
        )
    }
}
