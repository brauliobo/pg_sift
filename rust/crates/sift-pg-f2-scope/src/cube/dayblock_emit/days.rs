use super::*;

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn pack_day_table(
    key_ord: u32,
    dt: *const SiftScopeDayTableC,
    out: *mut c_void,
    base: u64,
    entries: *mut *mut SiftScopeDayBlockEntryC,
    ne: *mut u32,
    cap: *mut u32,
    dir_mcxt: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if dt.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: `dt` is non-null.
    let dtr = unsafe { &*dt };
    if dtr.n == 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: sorts `dt`.
    unsafe { sift_sday_sort(dt) };
    if !sift_test_scope_force_dense.load(core::sync::atomic::Ordering::Relaxed) {
        // SAFETY: allocates temporary StringInfo buffer for key-pack attempt.
        let kp_data = unsafe { palloc(1024, false) }.cast::<c_char>();
        let mut kp_si = StringInfoDataC {
            data: kp_data,
            len: 0,
            maxlen: 1024,
            cursor: 0,
        };
        // SAFETY: NUL-terminates empty StringInfo.
        unsafe { *kp_data = 0 };
        let mut kp_entry = SiftScopeDayBlockEntryC::default();
        let mut kp_ok = false;
        // SAFETY: attempts key-pack encoding.
        let st = unsafe {
            sift_rs_f2a_dayblock_pack_key(
                key_ord,
                dt,
                ptr::from_mut(&mut kp_si).cast::<c_void>(),
                &mut kp_entry,
                &mut kp_ok,
                err,
            )
        };
        if !st.is_ok() {
            // SAFETY: frees temporary buffer.
            unsafe { pfree(kp_si.data.cast::<c_void>()) };
            return st;
        }
        if kp_ok {
            let mut pm_buf = Vec::new();
            let mut pm_entries: Vec<SiftScopeDayBlockEntryC> = Vec::with_capacity(16);
            let mut k = 0u32;
            while k < dtr.n {
                // SAFETY: finds contiguous day range for one month.
                let (mid, j) = unsafe { month_run_end(dtr, k) };
                let mut e = SiftScopeDayBlockEntryC::default();
                let off_now = pm_buf.len() as u64;
                let st = dayblock_pack_month_vec(
                    key_ord,
                    mid,
                    dtr,
                    k,
                    j - k,
                    off_now,
                    &mut pm_buf,
                    &mut e,
                    err,
                );
                if !st.is_ok() {
                    // SAFETY: frees temporary buffer.
                    unsafe { pfree(kp_si.data.cast::<c_void>()) };
                    return st;
                }
                pm_entries.push(e);
                k = j;
            }
            let kp_cost = size_of::<SiftScopeDayBlockEntryC>() as u64 + kp_si.len as u64;
            let pm_cost = (pm_entries.len() as u64) * (size_of::<SiftScopeDayBlockEntryC>() as u64)
                + pm_buf.len() as u64;
            let st = if kp_cost < pm_cost {
                // SAFETY: reads write offset.
                kp_entry.off = unsafe { sift_f2a_write_len(out.cast()) } - base;
                // SAFETY: writes key-packed bytes.
                let mut wst = unsafe {
                    sift_f2a_scope_write(out, kp_si.data.cast::<c_void>(), kp_si.len as u64, err)
                };
                if wst.is_ok() {
                    // SAFETY: appends entry to `entries`.
                    wst = unsafe { excl::dir_push(dir_mcxt, entries, ne, cap, 64, kp_entry, err) };
                }
                wst
            } else {
                // SAFETY: reads write offset.
                let at = unsafe { sift_f2a_write_len(out.cast()) } - base;
                let mut wst = if !pm_buf.is_empty() {
                    // SAFETY: writes per-month buffer.
                    unsafe { crate::f2::cube::write_bytes_st(out, &pm_buf, err) }
                } else {
                    SiftStatus::Ok
                };
                if wst.is_ok() {
                    for mut pme in pm_entries {
                        pme.off += at;
                        // SAFETY: appends entry to `entries`.
                        wst = unsafe { excl::dir_push(dir_mcxt, entries, ne, cap, 64, pme, err) };
                        if !wst.is_ok() {
                            break;
                        }
                    }
                }
                wst
            };
            // SAFETY: frees temporary key-pack buffer.
            unsafe { pfree(kp_si.data.cast::<c_void>()) };
            return st;
        }
        // SAFETY: frees temporary key-pack buffer.
        unsafe { pfree(kp_si.data.cast::<c_void>()) };
    }
    let mut i = 0u32;
    while i < dtr.n {
        // SAFETY: finds contiguous day range for one month.
        let (mid, j) = unsafe { month_run_end(dtr, i) };
        // SAFETY: reads write offset.
        let at = unsafe { sift_f2a_write_len(out.cast()) } - base;
        let mut buf = Vec::new();
        let mut e = SiftScopeDayBlockEntryC::default();
        crate::try_status!(dayblock_pack_month_vec(
            key_ord,
            mid,
            dtr,
            i,
            j - i,
            at,
            &mut buf,
            &mut e,
            err
        ));
        // SAFETY: writes month dayblock.
        crate::try_status!(unsafe { crate::f2::cube::write_bytes_st(out, &buf, err) });
        // SAFETY: appends entry to `entries`.
        crate::try_status!(unsafe { excl::dir_push(dir_mcxt, entries, ne, cap, 64, e, err) });
        i = j;
    }
    SiftStatus::Ok
}

unsafe fn month_run_end(dtr: &SiftScopeDayTableC, start: u32) -> (i32, u32) {
    // SAFETY: `start < dtr.n`.
    let mid = scope_month_of(sift_scope_day_start(unsafe {
        (*dtr.e.add(start as usize)).day_id
    }));
    let mut j = start + 1;
    while j < dtr.n {
        // SAFETY: `j < dtr.n`.
        let jm = scope_month_of(sift_scope_day_start(unsafe {
            (*dtr.e.add(j as usize)).day_id
        }));
        if jm != mid {
            break;
        }
        j += 1;
    }
    (mid, j)
}

/// FFI entrypoint for `sift_emit_dayblocks_key`.
///
/// # Safety
/// Pointers must be valid for their roles.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_f2a_emit_dayblocks_key(
    key_ord: u32,
    r: *const SiftKeyRecC,
    out: *mut c_void,
    base: u64,
    entries: *mut *mut SiftScopeDayBlockEntryC,
    ne: *mut u32,
    cap: *mut u32,
    dir_mcxt: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `r` is valid.
    let rr = unsafe { &*r };
    if !rr.l2_days.is_null() {
        // SAFETY: packs day table.
        return unsafe {
            pack_day_table(
                key_ord, rr.l2_days, out, base, entries, ne, cap, dir_mcxt, err,
            )
        };
    }
    if !rr.from.is_null() {
        let mut l2_year: *const c_void = ptr::null();
        let mut dayblocks: *const c_void = ptr::null();
        let mut excl: *const c_void = ptr::null();
        // SAFETY: queries sections from `rr.from`.
        unsafe {
            sift_f2a_meta_dayblock_emit_secs(
                rr.from.cast(),
                &mut l2_year,
                &mut dayblocks,
                &mut excl,
            )
        };
        // SAFETY: `dayblocks` is valid.
        if unsafe { sift_f2a_section_len(dayblocks.cast()) } == 0 {
            return SiftStatus::Ok;
        }
        let mut cnt = 0u32;
        let mut pool = 0u64;
        let mut off = 0u64;
        // SAFETY: reads dayblocks footer.
        let ok = match unsafe {
            read_sec_footer(
                dayblocks,
                size_of::<SiftScopeDayBlockEntryC>() as u64,
                &mut cnt,
                &mut pool,
                &mut off,
                err,
            )
        } {
            Ok(v) => v,
            Err(st) => return st,
        };
        if ok && cnt > 0 {
            // SAFETY: copies dayblock run.
            return unsafe {
                copy_dayblock_run(
                    dayblocks,
                    off,
                    cnt,
                    rr.from_ord,
                    key_ord,
                    out,
                    base,
                    entries,
                    ne,
                    cap,
                    dir_mcxt,
                    err,
                )
            };
        }
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_emit_dayblocks`.
///
/// # Safety
/// `out` and `recs` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_emit_dayblocks(
    out: *mut c_void,
    recs: *mut SiftKeyRecC,
    nrecs: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: emits dayblocks section for all keys and writes directory tail.
    unsafe {
        emit_dir_section::<SiftScopeDayBlockEntryC>(
            out,
            nrecs,
            err,
            |i, base, dir, n, cap, mcxt| {
                sift_rs_f2a_emit_dayblocks_key(
                    i,
                    recs.add(i as usize),
                    out,
                    base,
                    dir,
                    n,
                    cap,
                    mcxt,
                    err,
                )
            },
        )
    }
}
