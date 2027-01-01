use super::*;
pub(super) unsafe fn pack_day_table(
    key_ord: u32,
    dt: Option<&mut SiftScopeDayTableC>,
    out: &mut dyn ScopeOut,
    base: u64,
    entries: &mut *mut SiftScopeDayBlockEntryC,
    ne: &mut u32,
    cap: &mut u32,
    dir_mcxt: &HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let Some(dt) = dt else {
            return Ok(());
        };
        let dtr = dt;
        if dtr.n == 0 {
            return Ok(());
        }
        sift_sday_sort(dtr);
        if !sift_test_scope_force_dense.load(core::sync::atomic::Ordering::Relaxed) {
            let mut kp_block = Vec::new();
            let (mut kp_entry, mut kp_ok) = (SiftScopeDayBlockEntryC::default(), false);
            sift_rs_f2a_dayblock_pack_key(key_ord, dtr, &mut kp_block, &mut kp_entry, &mut kp_ok)?;
            let day_entries = dtr.entries();
            if kp_ok {
                let mut pm_buf = Vec::new();
                let mut pm_entries: Vec<SiftScopeDayBlockEntryC> = Vec::with_capacity(16);
                let mut k = 0u32;
                for run in day_entries.chunk_by(|a, b| {
                    scope_month_of(sift_scope_day_start(a.day_id)) == scope_month_of(sift_scope_day_start(b.day_id))
                }) {
                    let mid = scope_month_of(sift_scope_day_start(run[0].day_id));
                    let run_len = run.len() as u32;
                    let mut e = SiftScopeDayBlockEntryC::default();
                    let off_now = pm_buf.len() as u64;
                    dayblock_pack_month_vec(key_ord, mid, dtr, k, run_len, off_now, &mut pm_buf, &mut e)?;
                    pm_entries.push(e);
                    k += run_len;
                }
                let kp_cost = size_of::<SiftScopeDayBlockEntryC>() as u64 + kp_block.len() as u64;
                let pm_cost =
                    (pm_entries.len() as u64) * (size_of::<SiftScopeDayBlockEntryC>() as u64) + pm_buf.len() as u64;
                if kp_cost < pm_cost {
                    kp_entry.off = out.len() - base;
                    out.append(&kp_block)?;
                    return excl::dir_push(dir_mcxt, entries, &mut *ne, &mut *cap, 64, kp_entry);
                }
                let at = out.len() - base;
                if !pm_buf.is_empty() {
                    out.append(&pm_buf)?;
                }
                for mut pme in pm_entries {
                    pme.off += at;
                    excl::dir_push(dir_mcxt, entries, &mut *ne, &mut *cap, 64, pme)?;
                }
                return Ok(());
            }
        }
        let day_entries = dtr.entries();
        let mut i = 0u32;
        for run in day_entries.chunk_by(|a, b| {
            scope_month_of(sift_scope_day_start(a.day_id)) == scope_month_of(sift_scope_day_start(b.day_id))
        }) {
            let mid = scope_month_of(sift_scope_day_start(run[0].day_id));
            let run_len = run.len() as u32;
            let at = out.len() - base;
            let (mut buf, mut e) = (Vec::new(), SiftScopeDayBlockEntryC::default());
            dayblock_pack_month_vec(key_ord, mid, dtr, i, run_len, at, &mut buf, &mut e)?;
            out.append(&buf)?;
            excl::dir_push(dir_mcxt, entries, &mut *ne, &mut *cap, 64, e)?;
            i += run_len;
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_emit_dayblocks_key(
    key_ord: u32,
    r: &SiftKeyRecC,
    out: &mut dyn ScopeOut,
    base: u64,
    entries: &mut *mut SiftScopeDayBlockEntryC,
    ne: &mut u32,
    cap: &mut u32,
    dir_mcxt: &HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let rr = &*r;
        if !rr.l2_days.is_null() {
            return pack_day_table(key_ord, rr.l2_days.as_mut(), out, base, entries, ne, cap, dir_mcxt);
        }
        if !rr.from.is_null() {
            let (_, dayblocks, _) = ((*rr.from).l2_year.get(), (*rr.from).dayblocks.get(), (*rr.from).excl.get());
            if dayblocks.len() == 0 {
                return Ok(());
            }
            let (mut cnt, mut pool, mut off) = (0u32, 0u64, 0u64);
            let ok =
                read_sec_footer(dayblocks, size_of::<SiftScopeDayBlockEntryC>() as u64, &mut cnt, &mut pool, &mut off)?;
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
pub(crate) unsafe fn sift_rs_f2a_emit_dayblocks(
    out: &mut dyn ScopeOut,
    recs: *mut SiftKeyRecC,
    nrecs: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        emit_dir_section::<SiftScopeDayBlockEntryC>(out, nrecs, |out, i, b, d, n, c, m| {
            let rec = recs.add(i as usize);
            sift_rs_f2a_emit_dayblocks_key(i, &*rec, out, b, &mut *d, &mut *n, &mut *c, sift_pg_base::pg::context(m))
        })
    }
}
