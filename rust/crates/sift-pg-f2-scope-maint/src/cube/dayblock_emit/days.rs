use super::*;
pub(super) unsafe fn pack_day_table(
    key_ord: u32,
    dt: *const SiftScopeDayTableC,
    out: *mut crate::cube::abi::SiftScopeWriteC,
    base: u64,
    entries: *mut *mut SiftScopeDayBlockEntryC,
    ne: *mut u32,
    cap: *mut u32,
    dir_mcxt: *mut HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        if dt.is_null() {
            return SiftStatus::Ok;
        }
        let dtr = &*dt;
        if dtr.n == 0 {
            return SiftStatus::Ok;
        }
        sift_sday_sort(dt);
        if !sift_test_scope_force_dense.load(core::sync::atomic::Ordering::Relaxed) {
            let kp_data = palloc(1024, false).cast::<c_char>();
            let mut kp_si = StringInfoDataC {
                data: kp_data,
                len: 0,
                maxlen: 1024,
                cursor: 0,
            };
            *kp_data = 0;
            let (mut kp_entry, mut kp_ok) = (SiftScopeDayBlockEntryC::default(), false);
            let st = crate::status_of(
                err,
                sift_rs_f2a_dayblock_pack_key(
                    key_ord,
                    dt,
                    ptr::from_mut(&mut kp_si).cast(),
                    &mut kp_entry,
                    &mut kp_ok,
                ),
            );
            if !st.is_ok() {
                pfree(kp_si.data);
                return st;
            }
            if kp_ok {
                let mut pm_buf = Vec::new();
                let mut pm_entries: Vec<SiftScopeDayBlockEntryC> = Vec::with_capacity(16);
                let mut k = 0u32;
                while k < dtr.n {
                    let (mid, j) = month_run_end(dtr, k);
                    let mut e = SiftScopeDayBlockEntryC::default();
                    let off_now = pm_buf.len() as u64;
                    let st = crate::status_of(
                        err,
                        dayblock_pack_month_vec(
                            key_ord,
                            mid,
                            dtr,
                            k,
                            j - k,
                            off_now,
                            &mut pm_buf,
                            &mut e,
                        ),
                    );
                    if !st.is_ok() {
                        pfree(kp_si.data);
                        return st;
                    }
                    pm_entries.push(e);
                    k = j;
                }
                let kp_cost = size_of::<SiftScopeDayBlockEntryC>() as u64 + kp_si.len as u64;
                let pm_cost = (pm_entries.len() as u64)
                    * (size_of::<SiftScopeDayBlockEntryC>() as u64)
                    + pm_buf.len() as u64;
                let st = if kp_cost < pm_cost {
                    kp_entry.off = sift_f2a_write_len(out) - base;
                    let mut wst = crate::status_of(
                        err,
                        sift_f2a_scope_write(out, kp_si.data.cast(), kp_si.len as u64),
                    );
                    if wst.is_ok() {
                        wst = crate::status_of(
                            err,
                            excl::dir_push(dir_mcxt, entries, ne, cap, 64, kp_entry),
                        );
                    }
                    wst
                } else {
                    let at = sift_f2a_write_len(out) - base;
                    let mut wst = if !pm_buf.is_empty() {
                        crate::status_of(err, crate::f2::cube::write_bytes_st(out, &pm_buf))
                    } else {
                        SiftStatus::Ok
                    };
                    if wst.is_ok() {
                        for mut pme in pm_entries {
                            pme.off += at;
                            wst = crate::status_of(
                                err,
                                excl::dir_push(dir_mcxt, entries, ne, cap, 64, pme),
                            );
                            if !wst.is_ok() {
                                break;
                            }
                        }
                    }
                    wst
                };
                pfree(kp_si.data);
                return st;
            }
            pfree(kp_si.data);
        }
        let mut i = 0u32;
        while i < dtr.n {
            let (mid, j) = month_run_end(dtr, i);
            let at = sift_f2a_write_len(out) - base;
            let (mut buf, mut e) = (Vec::new(), SiftScopeDayBlockEntryC::default());
            crate::try_status!(crate::status_of(
                err,
                dayblock_pack_month_vec(key_ord, mid, dtr, i, j - i, at, &mut buf, &mut e)
            ));
            crate::try_status!(crate::status_of(
                err,
                crate::f2::cube::write_bytes_st(out, &buf)
            ));
            crate::try_status!(crate::status_of(
                err,
                excl::dir_push(dir_mcxt, entries, ne, cap, 64, e)
            ));
            i = j;
        }
        SiftStatus::Ok
    })
}
fn month_run_end(dtr: &SiftScopeDayTableC, start: u32) -> (i32, u32) {
    unsafe {
        let mid = scope_month_of(sift_scope_day_start((*dtr.e.add(start as usize)).day_id));
        let mut j = start + 1;
        while j < dtr.n {
            let jm = scope_month_of(sift_scope_day_start((*dtr.e.add(j as usize)).day_id));
            if jm != mid {
                break;
            }
            j += 1;
        }
        (mid, j)
    }
}
pub unsafe fn sift_rs_f2a_emit_dayblocks_key(
    key_ord: u32,
    r: *const SiftKeyRecC,
    out: *mut crate::cube::abi::SiftScopeWriteC,
    base: u64,
    entries: *mut *mut SiftScopeDayBlockEntryC,
    ne: *mut u32,
    cap: *mut u32,
    dir_mcxt: *mut HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let rr = &*r;
        if !rr.l2_days.is_null() {
            return crate::status_of(
                err,
                pack_day_table(key_ord, rr.l2_days, out, base, entries, ne, cap, dir_mcxt),
            );
        }
        if !rr.from.is_null() {
            let (mut l2_year, mut dayblocks, mut excl) = (ptr::null(), ptr::null(), ptr::null());
            sift_f2a_meta_dayblock_emit_secs(rr.from, &mut l2_year, &mut dayblocks, &mut excl);
            if sift_f2a_section_len(dayblocks) == 0 {
                return SiftStatus::Ok;
            }
            let (mut cnt, mut pool, mut off) = (0u32, 0u64, 0u64);
            let ok = match read_sec_footer(
                dayblocks,
                size_of::<SiftScopeDayBlockEntryC>() as u64,
                &mut cnt,
                &mut pool,
                &mut off,
                err,
            ) {
                Ok(v) => v,
                Err(st) => return st,
            };
            if ok && cnt > 0 {
                return crate::status_of(
                    err,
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
                    ),
                );
            }
        }
        SiftStatus::Ok
    })
}
pub unsafe extern "C" fn sift_rs_f2a_emit_dayblocks(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    recs: *mut SiftKeyRecC,
    nrecs: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        emit_dir_section::<SiftScopeDayBlockEntryC>(out, nrecs, err, |i, b, d, n, c, m| {
            let rec = recs.add(i as usize);
            crate::status_of(
                err,
                sift_rs_f2a_emit_dayblocks_key(i, rec, out, b, d, n, c, m),
            )
        })
    }
}
