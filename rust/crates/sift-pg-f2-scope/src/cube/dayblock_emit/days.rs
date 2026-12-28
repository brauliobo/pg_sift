use super::*;
pub(super) struct PackDayTableArgs {
    pub(super) key_ord: u32,
    pub(super) dt: *const SiftScopeDayTableC,
    pub(super) out: *mut crate::cube::abi::SiftScopeWriteC,
    pub(super) base: u64,
    pub(super) entries: *mut *mut SiftScopeDayBlockEntryC,
    pub(super) ne: *mut u32,
    pub(super) cap: *mut u32,
    pub(super) dir_mcxt: *mut HostMemCtx,
    pub(super) err: *mut SiftErrBuf,
}
pub(super) unsafe fn pack_day_table(
    PackDayTableArgs {
        key_ord,
        dt,
        out,
        base,
        entries,
        ne,
        cap,
        dir_mcxt,
        err,
    }: PackDayTableArgs,
) -> SiftStatus {
    unsafe {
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
            let st = sift_rs_f2a_dayblock_pack_key(
                key_ord,
                dt,
                ptr::from_mut(&mut kp_si).cast::<c_void>(),
                &mut kp_entry,
                &mut kp_ok,
                err,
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
                    let st = dayblock_pack_month_vec(DayblockPackMonthVecArgs {
                        key_ord,
                        month_id: mid,
                        dtr,
                        start: k,
                        nentries: j - k,
                        out_off: off_now,
                        out_bytes: &mut pm_buf,
                        entry: &mut e,
                        err,
                    });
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
                    let mut wst = sift_f2a_scope_write(
                        out,
                        kp_si.data.cast::<c_void>(),
                        kp_si.len as u64,
                        err,
                    );
                    if wst.is_ok() {
                        wst = excl::dir_push(dir_mcxt, entries, ne, cap, 64, kp_entry, err);
                    }
                    wst
                } else {
                    let at = sift_f2a_write_len(out) - base;
                    let mut wst = if !pm_buf.is_empty() {
                        crate::f2::cube::write_bytes_st(out, &pm_buf, err)
                    } else {
                        SiftStatus::Ok
                    };
                    if wst.is_ok() {
                        for mut pme in pm_entries {
                            pme.off += at;
                            wst = excl::dir_push(dir_mcxt, entries, ne, cap, 64, pme, err);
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
            crate::try_status!(dayblock_pack_month_vec(DayblockPackMonthVecArgs {
                key_ord,
                month_id: mid,
                dtr,
                start: i,
                nentries: j - i,
                out_off: at,
                out_bytes: &mut buf,
                entry: &mut e,
                err
            }));
            crate::try_status!(crate::f2::cube::write_bytes_st(out, &buf, err));
            crate::try_status!(excl::dir_push(dir_mcxt, entries, ne, cap, 64, e, err));
            i = j;
        }
        SiftStatus::Ok
    }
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
#[derive(Debug)]
pub struct SiftRsF2aEmitDayblocksKeyArgs {
    pub cap: *mut u32,
    pub dir_mcxt: *mut HostMemCtx,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_rs_f2a_emit_dayblocks_key(
    key_ord: u32,
    r: *const SiftKeyRecC,
    out: *mut crate::cube::abi::SiftScopeWriteC,
    base: u64,
    entries: *mut *mut SiftScopeDayBlockEntryC,
    ne: *mut u32,
    SiftRsF2aEmitDayblocksKeyArgs { cap, dir_mcxt, err }: SiftRsF2aEmitDayblocksKeyArgs,
) -> SiftStatus {
    unsafe {
        let rr = &*r;
        if !rr.l2_days.is_null() {
            return pack_day_table(PackDayTableArgs {
                key_ord,
                dt: rr.l2_days,
                out,
                base,
                entries,
                ne,
                cap,
                dir_mcxt,
                err,
            });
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
                return copy_dayblock_run(crate::cube::dayblock_emit::CopyDayblockRunArgs {
                    s: dayblocks,
                    off,
                    cnt,
                    old_ord: rr.from_ord,
                    new_ord: key_ord,
                    out,
                    base,
                    entries,
                    ne,
                    cap,
                    dir_mcxt,
                    err,
                });
            }
        }
        SiftStatus::Ok
    }
}
pub unsafe extern "C" fn sift_rs_f2a_emit_dayblocks(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    recs: *mut SiftKeyRecC,
    nrecs: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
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
                    SiftRsF2aEmitDayblocksKeyArgs {
                        cap,
                        dir_mcxt: mcxt,
                        err,
                    },
                )
            },
        )
    }
}
