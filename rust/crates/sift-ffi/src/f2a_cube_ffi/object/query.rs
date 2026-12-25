use super::*;

/// FFI entrypoint for `sift_scope_node_cube`.
///
/// # Safety
/// `m`, `n`, `out`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_node_cube(
    m: *const SiftScopeMetaC,
    n: *const SiftScopeL1NodeC,
    month: i32,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: calls fitted `sift_scope_node_cube_needs`.
    unsafe { sift_f2a_scope_node_cube_needs(m, n, month, true, true, out, ok_out, err) }
}

/// FFI entrypoint for `sift_scope_slice_cube_needs_stored`.
///
/// # Safety
/// `m`, `out`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_slice_cube_needs_stored(
    m: *const SiftScopeMetaC,
    slice_id: u32,
    distinct: bool,
    dim_bins: bool,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `m` is valid.
    let mr = unsafe { &*m };
    if slice_id >= mr.hdr.nl0_slices {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    let mut scratch = SiftScopeL0SliceEntryC::default();
    // SAFETY: reads slice entry.
    let slice = match unsafe { slice_at(mr, slice_id, &mut scratch, err) } {
        Ok(p) => {
            // SAFETY: pointer returned by `*_at` is valid for the scratch/table lifetime.
            unsafe { &*p }
        }
        Err(st) => return st,
    };
    let mut off = 0u64;
    // SAFETY: resolves 64-bit cube offset.
    crate::try_status!(unsafe { sift_rs_f2a_scope_l0_cube_off(m, slice_id, slice, &mut off, err) });
    // SAFETY: reads L0 slice cube.
    unsafe {
        sift_rs_f2a_scube_read_needs(
            ptr::from_ref(&mr.l0).cast::<c_void>(),
            off,
            slice.cube_len,
            distinct,
            dim_bins,
            out,
            ok_out,
            err,
        )
    }
}

/// FFI entrypoint for `sift_scope_slice_cube`.
///
/// # Safety
/// `m`, `out`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_slice_cube(
    m: *const SiftScopeMetaC,
    slice_id: u32,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: calls fitted `sift_scope_slice_cube_needs`.
    unsafe { sift_f2a_scope_slice_cube_needs(m, slice_id, true, true, out, ok_out, err) }
}

unsafe fn find_overlay_ord(
    mr: &SiftScopeMetaC,
    key_ord: u32,
    err: *mut SiftErrBuf,
) -> Result<Option<u32>, SiftStatus> {
    if mr.delta_overlay.is_null() {
        return Ok(None);
    }
    let mut br = SiftScopeL2RootC::default();
    // SAFETY: reads base root for `key_ord`.
    let base_r = unsafe { &*root_at(mr, key_ord, &mut br, err)? };
    let mut dord = u32::MAX;
    let mut ov: *const SiftScopeL2RootC = ptr::null();
    // SAFETY: checks delta overlay for `base_r.scope_key`.
    let st = unsafe {
        sift_rs_f2a_scope_l2_find_ord(
            mr.delta_overlay,
            base_r.scope_key,
            ptr::null_mut(),
            &mut dord,
            &mut ov,
            err,
        )
    };
    if !st.is_ok() {
        return Err(st);
    }
    Ok((!ov.is_null()).then_some(dord))
}

unsafe fn key_is_part_local(
    m: *const SiftScopeMetaC,
    key_ord: u32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut part_local = false;
    // SAFETY: checks if key is v3 part-local.
    let st =
        unsafe { sift_f2a_v3_key_is_part_local(m.cast::<c_void>(), key_ord, &mut part_local, err) };
    if st.is_ok() { Ok(part_local) } else { Err(st) }
}

unsafe fn footer_count_off(
    sec: &SiftScopeSectionC,
    rec_sz: u64,
    err: *mut SiftErrBuf,
) -> Result<Option<(u32, u64)>, SiftStatus> {
    let mut cnt = 0u32;
    let mut pool = 0u64;
    let mut off = 0u64;
    // SAFETY: reads section footer.
    if unsafe { footer_read(sec, &mut cnt, &mut pool, rec_sz, &mut off, None, err)? } {
        Ok(Some((cnt, off)))
    } else {
        Ok(None)
    }
}

unsafe fn with_dayblock_view(
    sec: *const SiftScopeSectionC,
    off: u64,
    len: u32,
    err: *mut SiftErrBuf,
    run: impl FnOnce(*const c_char, &mut bool) -> SiftStatus,
) -> Result<bool, SiftStatus> {
    // SAFETY: `sec` is valid.
    if !bytes_fit(unsafe { &*sec }, off, u64::from(len)) {
        return Ok(false);
    }
    // SAFETY: views dayblock payload.
    let (owned, bytes) =
        unsafe { crate::f2a_cube_ffi::bytes_view(sec.cast::<c_void>(), off, u64::from(len), err)? };
    let mut ok = false;
    let st = run(bytes, &mut ok);
    // SAFETY: frees view copy if allocated.
    unsafe { pfree(owned.cast::<c_void>()) };
    if !st.is_ok() {
        return Err(st);
    }
    Ok(ok)
}

enum KeyDispatch {
    Overlay(u32),
    PartLocal,
    Stored,
}

unsafe fn classify_key_read(
    m: *const SiftScopeMetaC,
    mr: &SiftScopeMetaC,
    key_ord: u32,
    err: *mut SiftErrBuf,
) -> Result<KeyDispatch, SiftStatus> {
    // SAFETY: checks delta overlay first.
    if let Some(dord) = unsafe { find_overlay_ord(mr, key_ord, err)? } {
        return Ok(KeyDispatch::Overlay(dord));
    }
    // SAFETY: checks v3 part-local flag.
    if unsafe { key_is_part_local(m, key_ord, err)? } {
        return Ok(KeyDispatch::PartLocal);
    }
    Ok(KeyDispatch::Stored)
}

unsafe fn dispatch_key_read(
    m: *const SiftScopeMetaC,
    mr: &SiftScopeMetaC,
    key_ord: u32,
    err: *mut SiftErrBuf,
    on_overlay: impl FnOnce(*const SiftScopeMetaC, u32) -> SiftStatus,
    on_part_local: impl FnOnce() -> SiftStatus,
) -> Option<SiftStatus> {
    // SAFETY: resolves overlay/v3 dispatch.
    match unsafe { classify_key_read(m, mr, key_ord, err) } {
        Ok(KeyDispatch::Overlay(dord)) => Some(on_overlay(mr.delta_overlay, dord)),
        Ok(KeyDispatch::PartLocal) => Some(on_part_local()),
        Ok(KeyDispatch::Stored) => None,
        Err(st) => Some(st),
    }
}

unsafe fn footer_nonempty_or_false<T>(
    sec: &SiftScopeSectionC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> Result<Option<(u32, u64)>, SiftStatus> {
    if sec.len == 0 {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = false };
        return Ok(None);
    }
    // SAFETY: reads section footer.
    match unsafe { footer_count_off(sec, size_of::<T>() as u64, err)? } {
        Some((cnt, off)) if cnt > 0 => Ok(Some((cnt, off))),
        _ => {
            // SAFETY: `ok_out` is valid.
            unsafe { *ok_out = false };
            Ok(None)
        }
    }
}

/// FFI entrypoint for `sift_scope_key_year_cube_mask_stored`.
///
/// # Safety
/// `m`, `out`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_key_year_cube_mask_stored(
    m: *const SiftScopeMetaC,
    key_ord: u32,
    year: i32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `m` is valid.
    let mr = unsafe { &*m };
    // SAFETY: resolves overlay/v3 dispatch.
    if let Some(st) = unsafe {
        dispatch_key_read(
            m,
            mr,
            key_ord,
            err,
            |ov, dord| {
                sift_rs_f2a_scope_key_year_cube_mask_stored(ov, dord, year, need, out, ok_out, err)
            },
            || sift_f2a_v3_key_year_cube(m, key_ord, year, need.distinct, out, ok_out, err),
        )
    } {
        return st;
    }
    if mr.l2.len > 0 {
        let mut scratch = SiftScopeL2RootC::default();
        // SAFETY: reads root at `key_ord`.
        let r = match unsafe { root_at(mr, key_ord, &mut scratch, err) } {
            Ok(p) => {
                // SAFETY: pointer returned by `*_at` is valid for the scratch/table lifetime.
                unsafe { &*p }
            }
            Err(st) => return st,
        };
        if r.nmonths == 1 {
            let mut cell = SiftScopeMonthCellC::default();
            // SAFETY: computes L2 month dir offset and reads single cell.
            let mdoff = unsafe { sift_f2a_l2_month_dir_off(r) };
            // SAFETY: reads month cell.
            crate::try_status!(unsafe {
                crate::f2a_cube_ffi::read_pod_into(
                    ptr::from_ref(&mr.l2).cast::<c_void>(),
                    mdoff,
                    &mut cell,
                    err,
                )
            });
            if sift_scope_year_of(cell.month_id) != year {
                // SAFETY: `ok_out` is valid.
                unsafe { *ok_out = false };
                return SiftStatus::Ok;
            }
            // SAFETY: delegates to `sift_scope_key_cube_mask`.
            return unsafe {
                sift_f2a_scope_key_cube_mask(m, r, cell.month_id, need, out, ok_out, err)
            };
        }
    }
    // SAFETY: reads non-empty l2_year footer.
    let (cnt, off) =
        match unsafe { footer_nonempty_or_false::<SiftScopeYearCellC>(&mr.l2_year, ok_out, err) } {
            Ok(Some(v)) => v,
            Ok(None) => return SiftStatus::Ok,
            Err(st) => return st,
        };
    let mut lo = 0u32;
    let mut hi = cnt;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let mut cell = SiftScopeYearCellC::default();
        // SAFETY: reads year cell.
        crate::try_status!(unsafe {
            crate::f2a_cube_ffi::read_pod_into(
                ptr::from_ref(&mr.l2_year).cast::<c_void>(),
                off + u64::from(mid) * (size_of::<SiftScopeYearCellC>() as u64),
                &mut cell,
                err,
            )
        });
        if cell.key_ord == key_ord && cell.year == year {
            // SAFETY: reads year cube.
            return unsafe {
                sift_rs_f2a_scube_read_ext(
                    m.cast::<c_void>(),
                    ptr::from_ref(&mr.l2_year).cast::<c_void>(),
                    cell.cube_off,
                    cell.cube_len,
                    need,
                    out,
                    ok_out,
                    err,
                )
            };
        }
        if cell.key_ord < key_ord || (cell.key_ord == key_ord && cell.year < year) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = false };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scope_key_year_cube`.
///
/// # Safety
/// `m`, `out`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_key_year_cube(
    m: *const SiftScopeMetaC,
    key_ord: u32,
    year: i32,
    distinct: bool,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: calls fitted `sift_scope_key_year_cube_mask`.
    unsafe {
        sift_f2a_scope_key_year_cube_mask(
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

/// FFI entrypoint for `sift_scope_dayblocks_range_read`.
///
/// # Safety
/// `sec`, `out`, `any`, and `ok_out` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_scope_dayblocks_range_read(
    sec: *const SiftScopeSectionC,
    entries_off: u64,
    cnt: u32,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    out: *mut SiftScopeCubeAccC,
    any: *mut bool,
    per_day: bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let lo_mo = scope_month_of(sift_scope_day_start(lo_day));
    let hi_mo = scope_month_of(sift_scope_day_start(hi_day));
    let esz = size_of::<SiftScopeDayBlockEntryC>() as u64;
    let read_entry = |idx: u32| -> Result<SiftScopeDayBlockEntryC, SiftStatus> {
        // SAFETY: reads dayblock directory entry.
        unsafe {
            crate::f2a_cube_ffi::read_pod(
                sec.cast::<c_void>(),
                entries_off + u64::from(idx) * esz,
                err,
            )
        }
    };

    let mut lo = 0u32;
    let mut hi = cnt;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let e = match read_entry(mid) {
            Ok(v) => v,
            Err(st) => return st,
        };
        if e.key_ord < key_ord || (e.key_ord == key_ord && e.month_id < lo_mo) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if lo > 0 {
        let prev = match read_entry(lo - 1) {
            Ok(v) => v,
            Err(st) => return st,
        };
        if prev.key_ord == key_ord && (prev.flags & SIFT_DAYBLOCK_KEY_PACK) != 0 {
            lo -= 1;
        }
    }
    for i in lo..cnt {
        let e = match read_entry(i) {
            Ok(v) => v,
            Err(st) => return st,
        };
        if e.key_ord != key_ord || e.month_id > hi_mo {
            break;
        }
        if (e.flags & SIFT_DAYBLOCK_KEY_PACK) != 0 {
            let last_mo = i64::from(e.month_id) + i64::from(e.day_mask);
            if i64::from(lo_mo) > last_mo {
                continue;
            }
            // SAFETY: views and walks key-packed multi-month dayblock.
            match unsafe {
                with_dayblock_view(sec, e.off, e.len, err, |bytes, ok| {
                    // SAFETY: unpacks key-packed multi-month dayblock.
                    sift_rs_f2a_dayblock_sparse_key_walk(
                        bytes,
                        &e,
                        lo_day,
                        hi_day,
                        out,
                        any,
                        per_day,
                        ptr::null_mut(),
                        ok,
                        err,
                    )
                })
            } {
                Ok(true) => continue,
                Ok(false) => {
                    // SAFETY: `ok_out` is valid.
                    unsafe { *ok_out = false };
                    return SiftStatus::Ok;
                }
                Err(st) => return st,
            }
        }
        let mstart_day = sift_scope_day_of(sift_scope_month_start(e.month_id));
        let d0 = (lo_day - mstart_day).max(0);
        let d1 = (hi_day - mstart_day).min(30);
        let mut want_mask = 0u32;
        for d in d0..=d1 {
            want_mask |= 1u32 << (d as u32);
        }
        if (e.day_mask & want_mask) == 0 {
            continue;
        }
        // SAFETY: views and unpacks regular month dayblock.
        match unsafe {
            with_dayblock_view(sec, e.off, e.len, err, |bytes, ok| {
                if per_day {
                    // SAFETY: unpacks per-day cubes.
                    sift_rs_f2a_dayblock_unpack_days(
                        bytes,
                        &e,
                        want_mask,
                        mstart_day - lo_day,
                        out,
                        any,
                        ok,
                        err,
                    )
                } else {
                    // SAFETY: unpacks merged dayrange cube.
                    sift_rs_f2a_dayblock_unpack_mask(bytes, &e, want_mask, out, any, ok, err)
                }
            })
        } {
            Ok(true) => {}
            Ok(false) => {
                // SAFETY: `ok_out` is valid.
                unsafe { *ok_out = false };
                return SiftStatus::Ok;
            }
            Err(st) => return st,
        }
    }
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = true };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scope_key_dayrange_cube_stored`.
///
/// # Safety
/// `m`, `out`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_key_dayrange_cube_stored(
    m: *const SiftScopeMetaC,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `m` is valid.
    let mr = unsafe { &*m };
    // SAFETY: resolves overlay/v3 dispatch.
    if let Some(st) = unsafe {
        dispatch_key_read(
            m,
            mr,
            key_ord,
            err,
            |ov, dord| {
                sift_rs_f2a_scope_key_dayrange_cube_stored(
                    ov, dord, lo_day, hi_day, out, ok_out, err,
                )
            },
            || sift_f2a_v3_key_dayrange_cube(m, key_ord, lo_day, hi_day, out, ok_out, err),
        )
    } {
        return st;
    }
    if lo_day > hi_day {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    // SAFETY: reads non-empty dayblocks footer.
    let (cnt, off) = match unsafe {
        footer_nonempty_or_false::<SiftScopeDayBlockEntryC>(&mr.dayblocks, ok_out, err)
    } {
        Ok(Some(v)) => v,
        Ok(None) => return SiftStatus::Ok,
        Err(st) => return st,
    };
    let mut any = false;
    let mut ok = false;
    // SAFETY: reads dayblocks range.
    crate::try_status!(unsafe {
        sift_rs_f2a_scope_dayblocks_range_read(
            &mr.dayblocks,
            off,
            cnt,
            key_ord,
            lo_day,
            hi_day,
            out,
            &mut any,
            false,
            &mut ok,
            err,
        )
    });
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = ok && any };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scope_key_days_cubes_stored`.
///
/// # Safety
/// `m`, `day`, `has`, and `ok_out` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_scope_key_days_cubes_stored(
    m: *const SiftScopeMetaC,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    day: *mut SiftScopeCubeAccC,
    has: *mut bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `m` is valid.
    let mr = unsafe { &*m };
    // SAFETY: resolves overlay/v3 dispatch.
    match unsafe { classify_key_read(m, mr, key_ord, err) } {
        Ok(KeyDispatch::Overlay(dord)) => {
            // SAFETY: delegates to delta overlay.
            return unsafe {
                sift_rs_f2a_scope_key_days_cubes_stored(
                    mr.delta_overlay,
                    dord,
                    lo_day,
                    hi_day,
                    day,
                    has,
                    ok_out,
                    err,
                )
            };
        }
        Ok(KeyDispatch::PartLocal) => {
            // SAFETY: delegates to v3 days reader.
            return unsafe {
                sift_f2a_v3_key_days_cubes(m, key_ord, lo_day, hi_day, day, has, ok_out, err)
            };
        }
        Ok(KeyDispatch::Stored) => {}
        Err(st) => return st,
    }
    if lo_day > hi_day || mr.dayblocks.len == 0 {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = true };
        return SiftStatus::Ok;
    }
    // SAFETY: reads dayblocks footer.
    let (cnt, off) = match unsafe {
        footer_count_off(
            &mr.dayblocks,
            size_of::<SiftScopeDayBlockEntryC>() as u64,
            err,
        )
    } {
        Ok(Some(v)) => v,
        Ok(None) => {
            // SAFETY: `ok_out` is valid.
            unsafe { *ok_out = false };
            return SiftStatus::Ok;
        }
        Err(st) => return st,
    };
    if cnt == 0 {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = true };
        return SiftStatus::Ok;
    }
    // SAFETY: reads per-day cubes.
    unsafe {
        sift_rs_f2a_scope_dayblocks_range_read(
            &mr.dayblocks,
            off,
            cnt,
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
