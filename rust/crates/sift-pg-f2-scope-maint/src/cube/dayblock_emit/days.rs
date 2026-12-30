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
    unsafe {
        if dt.is_null() {
            return Ok(());
        }
        let dtr = &*dt;
        if dtr.n == 0 {
            return Ok(());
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
            let st = sift_rs_f2a_dayblock_pack_key(
                key_ord,
                dt,
                ptr::from_mut(&mut kp_si).cast(),
                &mut kp_entry,
                &mut kp_ok,
            );
            if !st.is_ok() {
                pfree(kp_si.data);
                return st;
            }
            let day_entries = sift_pg_base::guard::opt_slice(dtr.e, dtr.n as usize);
            if kp_ok {
                let mut pm_buf = Vec::new();
                let mut pm_entries: Vec<SiftScopeDayBlockEntryC> = Vec::with_capacity(16);
                let mut k = 0u32;
                for run in day_entries.chunk_by(|a, b| {
                    scope_month_of(sift_scope_day_start(a.day_id))
                        == scope_month_of(sift_scope_day_start(b.day_id))
                }) {
                    let mid = scope_month_of(sift_scope_day_start(run[0].day_id));
                    let run_len = run.len() as u32;
                    let mut e = SiftScopeDayBlockEntryC::default();
                    let off_now = pm_buf.len() as u64;
                    let st = dayblock_pack_month_vec(
                        key_ord,
                        mid,
                        dtr,
                        k,
                        run_len,
                        off_now,
                        &mut pm_buf,
                        &mut e,
                    );
                    if !st.is_ok() {
                        pfree(kp_si.data);
                        return st;
                    }
                    pm_entries.push(e);
                    k += run_len;
                }
                let kp_cost = size_of::<SiftScopeDayBlockEntryC>() as u64 + kp_si.len as u64;
                let pm_cost = (pm_entries.len() as u64)
                    * (size_of::<SiftScopeDayBlockEntryC>() as u64)
                    + pm_buf.len() as u64;
                let st = if kp_cost < pm_cost {
                    kp_entry.off = sift_f2a_write_len(out) - base;
                    let mut wst = sift_f2a_scope_write(out, kp_si.data.cast(), kp_si.len as u64);
                    if wst.is_ok() {
                        wst = excl::dir_push(dir_mcxt, entries, ne, cap, 64, kp_entry);
                    }
                    wst
                } else {
                    let at = sift_f2a_write_len(out) - base;
                    let mut wst = if !pm_buf.is_empty() {
                        crate::f2::cube::write_bytes_st(out, &pm_buf)
                    } else {
                        Ok(())
                    };
                    if wst.is_ok() {
                        for mut pme in pm_entries {
                            pme.off += at;
                            wst = excl::dir_push(dir_mcxt, entries, ne, cap, 64, pme);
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
        let day_entries = sift_pg_base::guard::opt_slice(dtr.e, dtr.n as usize);
        let mut i = 0u32;
        for run in day_entries.chunk_by(|a, b| {
            scope_month_of(sift_scope_day_start(a.day_id))
                == scope_month_of(sift_scope_day_start(b.day_id))
        }) {
            let mid = scope_month_of(sift_scope_day_start(run[0].day_id));
            let run_len = run.len() as u32;
            let at = sift_f2a_write_len(out) - base;
            let (mut buf, mut e) = (Vec::new(), SiftScopeDayBlockEntryC::default());
            dayblock_pack_month_vec(key_ord, mid, dtr, i, run_len, at, &mut buf, &mut e)?;
            crate::f2::cube::write_bytes_st(out, &buf)?;
            excl::dir_push(dir_mcxt, entries, ne, cap, 64, e)?;
            i += run_len;
        }
        Ok(())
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
    unsafe {
        let rr = &*r;
        if !rr.l2_days.is_null() {
            return pack_day_table(key_ord, rr.l2_days, out, base, entries, ne, cap, dir_mcxt);
        }
        if !rr.from.is_null() {
            let (mut l2_year, mut dayblocks, mut excl) = (ptr::null(), ptr::null(), ptr::null());
            sift_f2a_meta_dayblock_emit_secs(rr.from, &mut l2_year, &mut dayblocks, &mut excl);
            if sift_f2a_section_len(dayblocks) == 0 {
                return Ok(());
            }
            let (mut cnt, mut pool, mut off) = (0u32, 0u64, 0u64);
            let ok = read_sec_footer(
                dayblocks,
                size_of::<SiftScopeDayBlockEntryC>() as u64,
                &mut cnt,
                &mut pool,
                &mut off,
            )?;
            if ok && cnt > 0 {
                return copy_dayblock_run(
                    dayblocks,
                    off,
                    cnt,
                    rr.from_ord,
                    key_ord,
                    &mut *out,
                    base,
                    entries,
                    ne,
                    cap,
                    dir_mcxt,
                );
            }
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_rs_f2a_emit_dayblocks(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    recs: *mut SiftKeyRecC,
    nrecs: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    sift_pg_base::ffi_guard!(err, {
        unsafe {
            emit_dir_section::<SiftScopeDayBlockEntryC>(
                &mut *out,
                nrecs,
                |out, i, b, d, n, c, m| {
                    let rec = recs.add(i as usize);
                    sift_rs_f2a_emit_dayblocks_key(i, rec, out, b, d, n, c, m)
                },
            )
        }
    })
}
