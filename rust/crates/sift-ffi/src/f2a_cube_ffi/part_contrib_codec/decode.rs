use super::*;

#[allow(clippy::too_many_arguments)]
unsafe fn fold_cold_l1_days(
    old: *const c_void,
    r: *const SiftScopeL2RootC,
    dirty_parts: *const u64,
    ndirty_parts: u32,
    shape: SiftScopeShapeC,
    dual: bool,
    kept_all: *mut *mut SiftScopeCubeAccC,
    kept_months: *mut *mut SiftScopeMonthTableC,
    kept_days: *mut *mut SiftScopeDayTableC,
    kept_excl: *mut *mut SiftKeyExclC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut fok = false;
    // SAFETY: folds cold L1 days.
    let st = unsafe {
        sift_f2a_pcontrib_fold_cold_l1(
            old,
            r,
            dirty_parts,
            ndirty_parts,
            shape,
            false,
            true,
            dual,
            kept_all,
            kept_months,
            kept_days,
            kept_excl,
            &mut fok,
            err,
        )
    };
    if st.is_ok() { Ok(fok) } else { Err(st) }
}

#[allow(clippy::too_many_arguments)]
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
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let hsz_min = size_of::<SiftScopePartContribBlobHdrC>();
    if (len as usize) < hsz_min {
        return Ok(false);
    }
    // SAFETY: `bytes` spans `len` bytes.
    let sl = unsafe { slice::from_raw_parts(bytes.cast::<u8>(), len as usize) };
    let mut hdr = SiftScopePartContribBlobHdrC::default();
    // SAFETY: copies POD header.
    unsafe {
        ptr::copy_nonoverlapping(sl.as_ptr(), ptr::from_mut(&mut hdr).cast::<u8>(), hsz_min);
    }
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
        let mut c = core::mem::MaybeUninit::<SiftScopeCubeAccC>::zeroed();
        // SAFETY: decodes `all` cube.
        let ok = unsafe {
            scube_read_slice(
                &sl[pos..pos + hdr.all_len as usize],
                true,
                true,
                c.as_mut_ptr(),
                err,
            )?
        };
        if !ok {
            return Ok(false);
        }
        // SAFETY: `c` initialized.
        let mut c = unsafe { c.assume_init() };
        // SAFETY: merges `c` into `all`.
        let st = unsafe { scube_merge_inner(all, &c, ptr::null(), err) };
        // SAFETY: frees `c`.
        unsafe { sift_scube_free(&mut c) };
        if !st.is_ok() {
            return Err(st);
        }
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
            // SAFETY: folds months blob.
            if !unsafe {
                fold_months_blob(
                    &sl[pos..pos + hdr.months_len as usize],
                    hdr.nmonths,
                    shape,
                    mp,
                    ap,
                    err,
                )?
            } {
                return Ok(false);
            }
        }
        pos += hdr.months_len as usize;
    }
    if hdr.days_len > 0 {
        if has_time && !days.is_null() {
            let mut dok = false;
            // SAFETY: decodes L1 days blob.
            let st = unsafe {
                sift_rs_f2a_l1_days_read(bytes.add(pos), hdr.days_len, days, &mut dok, err)
            };
            if !st.is_ok() {
                return Err(st);
            }
            if !dok {
                return Ok(false);
            }
        }
        pos += hdr.days_len as usize;
    }
    if hdr.excl_len > 0 && dual_excl && !excl.is_null() {
        // SAFETY: ensures `*excl` is allocated.
        let st = unsafe { pcontrib_ensure_excl(excl, shape, err) };
        if !st.is_ok() {
            return Err(st);
        }
        // SAFETY: `*excl` is non-null.
        let ex = unsafe { &mut **excl };
        let mut ea = core::mem::MaybeUninit::<SiftScopeCubeAccC>::zeroed();
        // SAFETY: folds excluded blob.
        let eok = unsafe {
            l1_excl_fold_inner(
                bytes.add(pos),
                hdr.excl_len,
                ea.as_mut_ptr(),
                &mut ex.months,
                &mut ex.days,
                err,
            )?
        };
        if !eok {
            return Ok(false);
        }
        // SAFETY: `ea` initialized.
        let mut ea = unsafe { ea.assume_init() };
        // SAFETY: merges excluded all-time cube.
        let st = unsafe { scube_merge_inner(&mut ex.all, &ea, ptr::null(), err) };
        // SAFETY: frees `ea`.
        unsafe { sift_scube_free(&mut ea) };
        if !st.is_ok() {
            return Err(st);
        }
    }
    Ok(true)
}

/// FFI entrypoint for `sift_pcontrib_fold_blob`.
///
/// # Safety
/// Pointers must be valid for their roles.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_pcontrib_fold_blob(
    bytes: *const c_char,
    len: u32,
    shape: SiftScopeShapeC,
    has_time: bool,
    dual_excl: bool,
    all: *mut SiftScopeCubeAccC,
    months: *mut SiftScopeMonthTableC,
    days: *mut SiftScopeDayTableC,
    excl: *mut *mut SiftKeyExclC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `pcontrib_fold_blob_inner`.
    match unsafe {
        pcontrib_fold_blob_inner(
            bytes, len, shape, has_time, dual_excl, all, months, days, excl, err,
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

pub(crate) unsafe fn pcontrib_read_hdr_inner(
    sec: *const c_void,
    hdr: &mut SiftScopePartContribHdrC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let hsz = size_of::<SiftScopePartContribHdrC>() as u64;
    // SAFETY: reads trailing header from `sec`.
    let Some((slen, tail)) =
        (unsafe { crate::f2a_cube_ffi::read_sec_tail_pod::<SiftScopePartContribHdrC>(sec, err)? })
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

/// FFI entrypoint for `sift_pcontrib_read_hdr`.
///
/// # Safety
/// `hdr` and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_pcontrib_read_hdr(
    sec: *const c_void,
    hdr: *mut SiftScopePartContribHdrC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `hdr` is valid.
    match unsafe { pcontrib_read_hdr_inner(sec, &mut *hdr, err) } {
        Ok(ok) => {
            // SAFETY: `ok_out` is valid.
            unsafe { *ok_out = ok };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn pcontrib_key_range_inner(
    sec: *const c_void,
    hdr: &SiftScopePartContribHdrC,
    key_ord: u32,
    lo_out: &mut u32,
    hi_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let e_sz = size_of::<SiftScopePartContribEntryC>() as u64;
    let mut lo = match crate::f2a_cube_ffi::lower_bound_u32(hdr.nentries, |mid| {
        // SAFETY: reads `SiftScopePartContribEntryC` from section.
        let e: SiftScopePartContribEntryC = unsafe {
            crate::f2a_cube_ffi::read_pod(sec, hdr.dir_off + u64::from(mid) * e_sz, err)?
        };
        Ok(e.key_ord < key_ord)
    }) {
        Ok(v) => v,
        Err(st) => return st,
    };
    *lo_out = lo;
    while lo < hdr.nentries {
        // SAFETY: reads `SiftScopePartContribEntryC` from section.
        let e: SiftScopePartContribEntryC = match unsafe {
            crate::f2a_cube_ffi::read_pod(sec, hdr.dir_off + u64::from(lo) * e_sz, err)
        } {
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

/// FFI entrypoint for `sift_pcontrib_key_range`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_f2a_pcontrib_key_range(
    sec: *const c_void,
    hdr: *const SiftScopePartContribHdrC,
    key_ord: u32,
    lo_out: *mut u32,
    hi_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: pointers are valid.
    unsafe { pcontrib_key_range_inner(sec, &*hdr, key_ord, &mut *lo_out, &mut *hi_out, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn pcontrib_load_cold_inner(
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
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: initializes outputs.
    unsafe {
        *kept_all = ptr::null_mut();
        *kept_months = ptr::null_mut();
        *kept_days = ptr::null_mut();
        *kept_excl = ptr::null_mut();
    }
    // SAFETY: queries metadata flags.
    let MetaPcontribInfo {
        is_part_aligned,
        has_time,
        dual,
        ..
    } = unsafe { meta_pcontrib_info(old) };
    if !is_part_aligned || r.is_null() {
        return Ok(false);
    }
    // SAFETY: records phase visit.
    unsafe { crate::f2a_cube_ffi::abi::sift_f2a_phase_visit_pcontrib(14) };
    let mut blob_sec: *const c_void = ptr::null();
    let mut dir_off = 0u64;
    let mut is_v3 = false;
    let mut lo = 0u32;
    let mut hi = 0u32;
    // SAFETY: looks up contribution span for `old_ord`.
    let st = unsafe {
        v3_contrib_span_inner(
            old,
            old_ord,
            &mut blob_sec,
            &mut dir_off,
            &mut is_v3,
            &mut lo,
            &mut hi,
            err,
        )
    };
    if !st.is_ok() {
        return Err(st);
    }
    if lo == hi {
        // SAFETY: `r` is non-null.
        let rflags = unsafe { (*r).flags };
        if (rflags & SIFT_L2_PART_LOCAL) != 0 && shape_needs_pcontrib(&shape) {
            return Ok(false);
        }
        if !shape_needs_pcontrib(&shape) {
            let mut fok = false;
            // SAFETY: folds cold L1 nodes via `SIFT_HOST_TRY`.
            let st = unsafe {
                sift_f2a_pcontrib_fold_cold_l1(
                    old,
                    r,
                    dirty_parts,
                    ndirty_parts,
                    shape,
                    true,
                    has_time,
                    dual,
                    kept_all,
                    kept_months,
                    kept_days,
                    kept_excl,
                    &mut fok,
                    err,
                )
            };
            if !st.is_ok() {
                return Err(st);
            }
            if !fok {
                return Ok(false);
            }
        } else {
            let mut pid = 0u64;
            // SAFETY: reads single part id.
            let st = unsafe { sift_rs_f2a_pcontrib_single_part_id(old, r, &mut pid, err) };
            if !st.is_ok() {
                return Err(st);
            }
            if pid == 0 || u64_in_sorted(dirty_parts, ndirty_parts, pid) {
                return Ok(true);
            }
            // Encode L2 using a temporary PG StringInfo via our own `sift_rs_f2a_pcontrib_encode_l2`
            // Wait: simpler! Call `sift_f2a_pcontrib_encode_l2_buf` or use `palloc`-backed `StringInfoData`!
            // SAFETY: allocates temporary StringInfo backing buffer.
            let mut buf_data = unsafe { palloc(1024, false) }.cast::<c_char>();
            let mut si = crate::f2a_cube_ffi::abi::StringInfoDataC {
                data: buf_data,
                len: 0,
                maxlen: 1024,
                cursor: 0,
            };
            // SAFETY: NUL-terminates empty StringInfo.
            unsafe { *buf_data = 0 };
            let mut ok = false;
            // SAFETY: encodes L2 into `si`.
            let st = unsafe {
                sift_rs_f2a_pcontrib_encode_l2(
                    old,
                    r,
                    old_ord,
                    ptr::from_mut(&mut si).cast::<c_void>(),
                    &mut ok,
                    err,
                )
            };
            buf_data = si.data;
            if !st.is_ok() {
                // SAFETY: frees temporary buffer.
                unsafe { pfree(buf_data.cast::<c_void>()) };
                return Err(st);
            }
            if ok {
                // SAFETY: initializes kept containers.
                let st = unsafe {
                    pcontrib_init_kept(shape, has_time, kept_all, kept_months, kept_days, err)
                };
                if !st.is_ok() {
                    // SAFETY: frees temporary buffer.
                    unsafe { pfree(buf_data.cast::<c_void>()) };
                    return Err(st);
                }
                // SAFETY: folds encoded L2 blob.
                let fres = unsafe {
                    pcontrib_fold_blob_inner(
                        buf_data,
                        si.len as u32,
                        shape,
                        has_time,
                        dual,
                        *kept_all,
                        *kept_months,
                        *kept_days,
                        kept_excl,
                        err,
                    )
                };
                // SAFETY: frees temporary buffer.
                unsafe { pfree(buf_data.cast::<c_void>()) };
                ok = fres?;
            } else {
                // SAFETY: frees temporary buffer.
                unsafe { pfree(buf_data.cast::<c_void>()) };
            }
            if ok && has_time {
                // SAFETY: folds cold L1 days.
                ok = unsafe {
                    fold_cold_l1_days(
                        old,
                        r,
                        dirty_parts,
                        ndirty_parts,
                        shape,
                        dual,
                        kept_all,
                        kept_months,
                        kept_days,
                        kept_excl,
                        err,
                    )?
                };
            }
            if !ok {
                return Ok(false);
            }
        }
    } else {
        let mut any_blob_days = false;
        // SAFETY: `blob_sec` is valid.
        let bsec_len = unsafe { sift_f2a_section_len(blob_sec) };
        let bh_sz = size_of::<SiftScopePartContribBlobHdrC>();
        for i in lo..hi {
            let mut part_id = 0u64;
            let mut cube_off = 0u64;
            let mut cube_len = 0u32;
            // SAFETY: reads contribution entry `i`.
            let st = unsafe {
                v3_contrib_entry_at_inner(
                    old,
                    is_v3,
                    dir_off,
                    i,
                    &mut part_id,
                    &mut cube_off,
                    &mut cube_len,
                    err,
                )
            };
            if !st.is_ok() {
                return Err(st);
            }
            if u64_in_sorted(dirty_parts, ndirty_parts, part_id) {
                continue;
            }
            // SAFETY: initializes kept containers.
            let st = unsafe {
                pcontrib_init_kept(shape, has_time, kept_all, kept_months, kept_days, err)
            };
            if !st.is_ok() {
                return Err(st);
            }
            if cube_off > bsec_len || u64::from(cube_len) > bsec_len - cube_off {
                return Ok(false);
            }
            // SAFETY: views section bytes.
            let (owned, bytes) = unsafe {
                crate::f2a_cube_ffi::bytes_view(blob_sec, cube_off, u64::from(cube_len), err)?
            };
            if (cube_len as usize) >= bh_sz {
                let mut bhdr = SiftScopePartContribBlobHdrC::default();
                // SAFETY: copies header.
                unsafe {
                    ptr::copy_nonoverlapping(
                        bytes.cast::<u8>(),
                        ptr::from_mut(&mut bhdr).cast::<u8>(),
                        bh_sz,
                    );
                }
                if bhdr.days_len > 0 {
                    any_blob_days = true;
                }
            }
            // SAFETY: folds contribution blob.
            let fres = unsafe {
                pcontrib_fold_blob_inner(
                    bytes,
                    cube_len,
                    shape,
                    has_time,
                    dual,
                    *kept_all,
                    *kept_months,
                    *kept_days,
                    kept_excl,
                    err,
                )
            };
            if !owned.is_null() {
                // SAFETY: frees view buffer.
                unsafe { pfree(owned.cast::<c_void>()) };
            }
            if !fres? {
                return Ok(false);
            }
        }
        // SAFETY: `kept_all` is valid.
        if has_time && !any_blob_days && !unsafe { (*kept_all).is_null() } {
            // SAFETY: folds cold L1 days.
            if !unsafe {
                fold_cold_l1_days(
                    old,
                    r,
                    dirty_parts,
                    ndirty_parts,
                    shape,
                    dual,
                    kept_all,
                    kept_months,
                    kept_days,
                    kept_excl,
                    err,
                )?
            } {
                return Ok(false);
            }
        }
    }
    // SAFETY: sorts populated kept tables.
    unsafe {
        if !(*kept_months).is_null() {
            sift_smonth_sort(*kept_months);
        }
        if !(*kept_days).is_null() {
            sift_sday_sort(*kept_days);
        }
        if !(*kept_excl).is_null() {
            sift_smonth_sort(&(**kept_excl).months);
            sift_sday_sort(&(**kept_excl).days);
        }
    }
    Ok(true)
}

/// FFI entrypoint for `sift_pcontrib_load_cold`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_pcontrib_load_cold(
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
