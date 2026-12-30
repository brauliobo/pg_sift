use super::patch_sec::build_patched_pcontrib_pool;
use super::*;
use crate::f2::cube::abi::{SIFT_SMETA_EM_DAY_MASKS, SIFT_SMETA_ENTITY_MONTH};
use crate::f2::cube::ent_month_read::sift_rs_f2a_em_has_unowned;
use sift_pg_base::zero::FromZeros;
unsafe fn concat_sec_vals(
    out: *mut SiftScopeWriteC,
    dir: *mut SiftScopeSecEntryC,
    nsec: &mut u32,
    tag: u16,
    old_s: &SiftScopeSectionC,
    old_len: u64,
    pat_s: &SiftScopeSectionC,
    pat_len: u64,
) -> Result<(u64, u64, u64), sift_host::SiftError> {
    let (mut s0, mut delta, mut pool) = (0u64, 0u64, 0u64);
    unsafe {
        begin_concat_sec(
            out, dir, nsec, tag, old_s, old_len, pat_s, pat_len, &mut s0, &mut delta, &mut pool,
        )?;
    }
    Ok((s0, delta, pool))
}
unsafe fn stream_sec_recs(
    out: *mut SiftScopeWriteC,
    sec: *const SiftScopeSectionC,
    roff: u64,
    first: u32,
    count: u32,
    rec_sz: u64,
) -> Result<(), sift_host::SiftError> {
    if count == 0 {
        return Ok(());
    }
    unsafe {
        sift_rs_f2a_scope_stream_range(
            out,
            sec,
            roff + u64::from(first) * rec_sz,
            u64::from(count) * rec_sz,
        )
    }
}
unsafe fn end_sec_footer(
    out: *mut SiftScopeWriteC,
    dir: *mut SiftScopeSecEntryC,
    nsec: &mut u32,
    s: u64,
    cnt: u32,
    flags: u32,
    pool_len: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let st = crate::f2::cube::write_sec_footer_st(out, cnt, flags, pool_len);
        if st.is_ok() {
            sift_emit_end_section(out, dir, nsec, s);
        }
        st
    }
}
unsafe fn sum_sec_recs<T: Copy + Default>(
    sec: &SiftScopeSectionC,
    roff: u64,
    nrec: u32,
    mut f: impl FnMut(&T) -> u64,
) -> Result<u64, sift_host::SiftError> {
    let rsz = size_of::<T>() as u64;
    let mut buf = [T::default(); 256];
    let mut sum = 0u64;
    let mut pos = 0u32;
    while pos < nrec {
        let take = (nrec - pos).min(256);
        unsafe {
            sift_f2a_bytes_read(
                ptr::from_ref(sec),
                roff + u64::from(pos) * rsz,
                u64::from(take) * rsz,
                buf.as_mut_ptr().cast(),
            )?;
        }
        for r in buf.iter().take(take as usize) {
            sum += f(r);
        }
        pos += take;
    }
    Ok(sum)
}
/// Rejects append-only patching once accumulated dead L1 nodes or dayblock pool
/// bytes exceed 12.5% of live data, forcing a streaming refresh to reclaim space.
pub(crate) unsafe fn try_patch_old_bloated(
    oldr: &SiftScopeMetaC,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let (mut old_nnodes, mut old_l1_roff, mut old_l1_pool, mut f1) = (0u32, 0u64, 0u64, false);
        let (mut old_nl2, mut old_l2_roff, mut old_l2_pool, mut f2) = (0u32, 0u64, 0u64, false);
        let _ = read_sec_footer(
            &oldr.l1,
            size_of::<SiftScopeL1NodeC>() as u32,
            &mut old_nnodes,
            &mut old_l1_roff,
            &mut old_l1_pool,
            None,
            &mut f1,
        );
        let _ = read_sec_footer(
            &oldr.l2,
            size_of::<SiftScopeL2RootC>() as u32,
            &mut old_nl2,
            &mut old_l2_roff,
            &mut old_l2_pool,
            None,
            &mut f2,
        );
        if f1 && f2 && old_nnodes > 0 && old_nl2 > 0 {
            let live_nnodes =
                sum_sec_recs(&oldr.l2, old_l2_roff, old_nl2, |r: &SiftScopeL2RootC| {
                    u64::from(r.l1_count)
                })?;
            if u64::from(old_nnodes) * 8 > live_nnodes * 9 {
                return Ok(true);
            }
        }
        if oldr.dayblocks.len > 0 {
            let (mut ndb, mut db_roff, mut db_pool, mut fdb) = (0u32, 0u64, 0u64, false);
            let _ = read_sec_footer(
                &oldr.dayblocks,
                size_of::<SiftScopeDayBlockEntryC>() as u32,
                &mut ndb,
                &mut db_roff,
                &mut db_pool,
                None,
                &mut fdb,
            );
            if fdb && db_pool > 0 && ndb > 0 {
                let live_db = sum_sec_recs(
                    &oldr.dayblocks,
                    db_roff,
                    ndb,
                    |e: &SiftScopeDayBlockEntryC| u64::from(e.len),
                )?;
                if db_pool * 8 > live_db * 9 {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}
pub(crate) unsafe fn sift_rs_f2a_refresh_try_patch(
    job: *mut crate::cube::abi::RustRefreshJob,
    old: *const SiftScopeMetaC,
    fresh: *const SiftScopeMetaC,
    em: *mut SiftEmitC,
    renumber: bool,
    track_pcontrib: bool,
    wide: bool,
    pool_inline: u64,
    patched_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *patched_out = false;
        let mut snap: SiftRefreshJobSnapC = FromZeros::new_zeroed();
        let mut sinfo: SiftRefreshSpecInfoC = FromZeros::new_zeroed();
        let (snap, sinfo) = {
            sift_f2a_rjob_get(&*job, &raw mut snap);
            sift_f2a_rjob_spec_info(job, &raw mut sinfo);
            (snap, sinfo)
        };
        let out = sinfo.output;
        let (oldr, freshr, emr) = (&*old, &*fresh, &mut *em);
        let eligible = !out.is_null()
            && sift_f2_cube::pcontrib_order::try_patch_eligible(
                sift_f2_cube::pcontrib_order::TryPatchEligibility {
                    has_borrow: !(*out).borrow.is_null() && !(*out).borrow_source.is_null(),
                    legacy_f2: sinfo.legacy_f2,
                    renumber,
                    nretired_gens: snap.nretired_gens,
                    nchanged: snap.nchanged,
                    track_pcontrib,
                    has_delta_overlay: !oldr.delta_overlay.is_null(),
                    old_nkeys: oldr.hdr.nkeys,
                    nplans: snap.nplans,
                    old_pcontrib_len: oldr.part_contrib.len,
                    old_part_cubes_len: oldr.part_cubes.len,
                    old_key_part_route_len: oldr.key_part_route.len,
                    old_excl_len: oldr.excl.len,
                    fresh_excl_len: freshr.excl.len,
                    old_em_len: oldr.entity_month.len,
                    fresh_em_len: freshr.entity_month.len,
                    off64: (oldr.hdr.flags & (SIFT_SMETA_L1_OFF64 | SIFT_SMETA_OFF64)) != 0,
                },
            );
        if !eligible {
            return Ok(());
        }
        if (oldr.hdr.flags & SIFT_SMETA_ENTITY_MONTH) != 0 && oldr.entity_month.len > 0 {
            let mut has_unowned = false;
            sift_rs_f2a_em_has_unowned(&oldr.entity_month, &mut has_unowned)?;
            if has_unowned {
                return Ok(());
            }
        }
        for ip in 0..snap.nplans {
            let pl = &*snap.plans.add(ip as usize);
            if pl.old.is_null() || pl.from_overlay || pl.old_ord >= oldr.hdr.nkeys {
                return Ok(());
            }
            if ip > 0 {
                let prev = &*snap.plans.add((ip - 1) as usize);
                if pl.old_ord <= prev.old_ord {
                    return Ok(());
                }
            }
        }
        let cur_cx = sift_host_current_mcxt();
        let use_opt = !emr.legacy_f2
            && !emr.no_opt_streams
            && (emr.ndims_meta > 0
                || emr.nrollups_meta > 0
                || (emr.hdr.flags & SIFT_SMETA_DSETS) != 0);
        let mut opt_wr: SiftOptWritersC = FromZeros::new_zeroed();
        if use_opt {
            sift_opt_writers_init(&raw mut opt_wr, cur_cx, pool_inline, ptr::null_mut());
            (*&raw mut opt_wr).v2 = emr.opt_stream_v2;
            if oldr.dset_streams.len > 0 || oldr.lazy_groups.len > 0 {
                sift_rs_f2a_opt_writers_seed(&raw mut opt_wr, old)?;
            }
        }
        let mut pat_pool: SiftScopePoolC = FromZeros::new_zeroed();
        sift_rs_f2a_scpool_init(&raw mut pat_pool, cur_cx, pool_inline)?;
        let mut pat_wr = crate::f2::cube::pool_writer(&raw mut pat_pool, false);
        let zero_sec = crate::f2::cube::empty_section();
        let mut pat_em = *emr;
        pat_em.l0 = zero_sec;
        pat_em.l0_entries = ptr::null();
        pat_em.l0_entries_sec = zero_sec;
        pat_em.l0_nentries = 0;
        pat_em.pairs = ptr::null();
        pat_em.pair_ckpt_v2 = zero_sec;
        pat_em.route_merge = false;
        pat_em.member_postings = zero_sec;
        pat_em.entity_month = zero_sec;
        pat_em.no_opt_streams = true;
        let mut pst = ptr::null_mut();
        sift_rs_f2a_emit_stream_begin(
            ptr::null_mut(),
            &mut pat_wr,
            &pat_em,
            pool_inline,
            cur_cx,
            &mut pst,
        )?;
        if use_opt {
            sift_emit_stream_set_opt(pst, &raw mut opt_wr);
        }
        let mut pat_pcw = SiftPartContribWriterC::default();
        let mut old_pcur: SiftPcontribCursorC = FromZeros::new_zeroed();
        let mut fresh_pcur: SiftPcontribCursorC = FromZeros::new_zeroed();
        if track_pcontrib {
            sift_rs_f2a_pcw_init_budget(&raw mut pat_pcw, cur_cx, pool_inline, ptr::null_mut())?;
            sift_rs_f2a_pcw_set_borrow_source(&raw mut pat_pcw, out);
            sift_rs_f2a_pcontrib_cursor_init(&raw mut old_pcur, old)?;
            sift_rs_f2a_pcontrib_cursor_init(&raw mut fresh_pcur, fresh)?;
        }
        let mut key_cx = ptr::null_mut();
        sift_f2a_allocset_create(cur_cx, c"scope patch key".as_ptr(), &mut key_cx)?;
        let mut fresh_ik = 0u32;
        let mut status: Result<(), sift_host::SiftError> = Ok(());
        for pl in sift_pg_base::guard::opt_slice(snap.plans, snap.nplans.max(0) as usize) {
            let mut kp = *pl;
            let prev_cx = sift_f2a_mcxt_switch(key_cx);
            let mut fbuf = SiftScopeL2RootC::default();
            let has_f = match crate::call_host_val(|err| {
                crate::f2::cube::assemble::seek_fresh_key(fresh, &mut fresh_ik, pl.key, &mut fbuf)
                    .map_err(|e| crate::status_of(err, Err(e)))
            }) {
                Ok(v) => v,
                Err(e) => {
                    status = Err(e);
                    false
                }
            };
            if status.is_ok() {
                status = sift_rs_f2a_refresh_kept_load(job, &mut kp);
            }
            if status.is_ok() {
                if !has_f && pl.ndrop == 0 && kp.kept_cube.is_null() {
                    status = sift_rs_f2a_join_rec_copy_stream(
                        pst,
                        old,
                        pl.old_ord,
                        pl.old,
                        ptr::null(),
                        ptr::null_mut(),
                    );
                    if status.is_ok() && track_pcontrib {
                        status = sift_rs_f2a_pcw_copy_key_filtered(
                            &raw mut pat_pcw,
                            pl.old_ord,
                            old,
                            pl.old,
                            pl.old_ord,
                            ptr::null(),
                            0,
                            &raw mut old_pcur,
                            true,
                        );
                    }
                } else {
                    let mut emitted = false;
                    status = crate::f2::cube::assemble::join_key_plain(
                        pst,
                        &*job,
                        fresh,
                        &kp,
                        pl.old_ord,
                        has_f.then_some(&fbuf),
                        wide,
                        track_pcontrib,
                        &mut emitted,
                    );
                    if status.is_ok() && emitted && track_pcontrib {
                        status = sift_rs_f2a_pcw_copy_key_filtered(
                            &raw mut pat_pcw,
                            pl.old_ord,
                            old,
                            pl.old,
                            pl.old_ord,
                            pl.rebuilt_parts,
                            pl.nrebuilt_parts,
                            &raw mut old_pcur,
                            !has_f && pl.npatched_pcontrib == 0,
                        );
                        if status.is_ok() {
                            for pc in sift_pg_base::guard::opt_slice(
                                pl.patched_pcontrib,
                                pl.npatched_pcontrib as usize,
                            ) {
                                status = sift_rs_f2a_pcw_add_bytes(
                                    &raw mut pat_pcw,
                                    pl.old_ord,
                                    pc.part_id,
                                    pc.bytes,
                                    pc.len,
                                );
                                if !status.is_ok() {
                                    break;
                                }
                            }
                        }
                        if status.is_ok() && has_f {
                            let mut ford = 0u32;
                            status = sift_rs_f2a_scope_root_ordinal(&*fresh, &fbuf, &mut ford);
                            if status.is_ok() {
                                status = sift_rs_f2a_pcw_copy_key_filtered(
                                    &raw mut pat_pcw,
                                    pl.old_ord,
                                    fresh,
                                    &fbuf,
                                    ford,
                                    ptr::null(),
                                    0,
                                    &raw mut fresh_pcur,
                                    false,
                                );
                            }
                        }
                    }
                }
            }
            sift_f2a_mcxt_switch(prev_cx);
            sift_f2a_mcxt_reset(key_cx);
            if !status.is_ok() {
                break;
            }
        }
        sift_f2a_mcxt_delete(key_cx);
        if use_opt {
            sift_emit_stream_set_opt(pst, ptr::null_mut());
        }
        if !status.is_ok() {
            if track_pcontrib {
                let _ = sift_rs_f2a_pcw_close(&raw mut pat_pcw);
            }
            return status;
        }
        sift_rs_f2a_emit_stream_finish(pst, &mut pat_em)?;
        let pat_sec = sift_scpool_section(&raw const pat_pool);
        let mut patched: SiftScopeMetaC = FromZeros::new_zeroed();
        let mut open_ok = false;
        sift_rs_f2a_scope_meta_open_range(&raw mut patched, &pat_sec, 0, &mut open_ok)?;
        let patched = &mut patched;
        let (mut can_append, mut old_nnodes, mut pat_nnodes) = (false, 0u32, 0u32);
        let (mut old_nl2, mut pat_nl2, mut old_l1_roff) = (0u32, 0u32, 0u64);
        let (mut old_l1_pool, mut pat_l1_roff, mut pat_l1_pool) = (0u64, 0u64, 0u64);
        let (mut old_l2_roff, mut old_l2_pool, mut pat_l2_roff) = (0u64, 0u64, 0u64);
        let (mut pat_l2_pool, mut old_l1_off64, mut pat_l1_off64) = (0u64, false, false);
        let (mut f1, mut f2, mut f3, mut f4) = (false, false, false, false);
        if open_ok && patched.hdr.nkeys == snap.nplans {
            sift_rs_f2a_scope_topk_can_append(old, patched.topk.len, &mut can_append)?;
            if can_append {
                let l1sz = size_of::<SiftScopeL1NodeC>() as u32;
                let l2sz = size_of::<SiftScopeL2RootC>() as u32;
                type FooterTarget<'a> = (
                    *const SiftScopeSectionC,
                    u32,
                    &'a mut u32,
                    &'a mut u64,
                    &'a mut u64,
                    Option<&'a mut bool>,
                    &'a mut bool,
                );
                let footers: [FooterTarget<'_>; 4] = [
                    (
                        &oldr.l1,
                        l1sz,
                        &mut old_nnodes,
                        &mut old_l1_roff,
                        &mut old_l1_pool,
                        Some(&mut old_l1_off64),
                        &mut f1,
                    ),
                    (
                        &patched.l1,
                        l1sz,
                        &mut pat_nnodes,
                        &mut pat_l1_roff,
                        &mut pat_l1_pool,
                        Some(&mut pat_l1_off64),
                        &mut f2,
                    ),
                    (
                        &oldr.l2,
                        l2sz,
                        &mut old_nl2,
                        &mut old_l2_roff,
                        &mut old_l2_pool,
                        None,
                        &mut f3,
                    ),
                    (
                        &patched.l2,
                        l2sz,
                        &mut pat_nl2,
                        &mut pat_l2_roff,
                        &mut pat_l2_pool,
                        None,
                        &mut f4,
                    ),
                ];
                for (sec, sz, nrec, roff, pool, hi, ok_f) in footers {
                    let _ = read_sec_footer(sec, sz, nrec, roff, pool, hi, ok_f);
                }
            }
        }
        if !open_ok
            || patched.hdr.nkeys != snap.nplans
            || !can_append
            || !f1
            || !f2
            || !f3
            || !f4
            || old_l1_off64
            || pat_l1_off64
            || (oldr.l2_year.len > 0) != (patched.l2_year.len > 0)
            || (oldr.dayblocks.len > 0) != (patched.dayblocks.len > 0)
            || old_l1_pool + pat_l1_pool + 64 > u64::from(u32::MAX)
            || old_l2_pool + pat_l2_pool + 64 > u64::from(u32::MAX)
        {
            {
                if track_pcontrib {
                    let _ = sift_rs_f2a_pcw_close(&raw mut pat_pcw);
                }
                if use_opt {
                    let _ = sift_rs_f2a_opt_writers_close(&mut *&raw mut opt_wr, false);
                }
                let _ = sift_rs_f2a_scope_meta_close(patched);
                sift_scpool_close(&raw mut pat_pool);
            }
            return Ok(());
        }
        let mut dir = [SiftScopeSecEntryC::default(); SIFT_SCOPE_SECTIONS_CAP];
        let (mut nsec, mut l0_off64) = (0u32, false);
        sift_rs_f2a_emit_l0_section(out, dir.as_mut_ptr(), &mut nsec, em, &mut l0_off64)?;
        let (mut s, l1_delta, pool_l1) = concat_sec_vals(
            out,
            dir.as_mut_ptr(),
            &mut nsec,
            SEC_SCOPE_L1,
            &oldr.l1,
            old_l1_pool,
            &patched.l1,
            pat_l1_pool,
        )?;
        let l1sz = size_of::<SiftScopeL1NodeC>() as u64;
        stream_sec_recs(out, &oldr.l1, old_l1_roff, 0, old_nnodes, l1sz)?;
        for j in 0..pat_nnodes {
            let mut d: SiftScopeL1NodeC = crate::call_host_val(|err| {
                crate::f2::cube::read_pod(
                    ptr::from_ref(&patched.l1),
                    pat_l1_roff + u64::from(j) * l1sz,
                )
                .map_err(|e| crate::status_of(err, Err(e)))
            })?;
            let mut b = 0u64;
            sift_rs_f2a_scope_l1_base(patched, &d, &mut b)?;
            let at = l1_delta + b;
            let old_base = if (d.flags & SIFT_L1_REL_OFF) != 0 {
                0
            } else {
                d.ref_off
            };
            d.node_id = old_nnodes + j;
            d.key_ordinal = (*snap.plans.add(d.key_ordinal as usize)).old_ord;
            sift_emit_relocate_l1_node(&mut d, old_base, at);
            crate::f2::cube::write_pod_st(out, &d)?;
        }
        end_sec_footer(
            out,
            dir.as_mut_ptr(),
            &mut nsec,
            s,
            old_nnodes + pat_nnodes,
            0,
            pool_l1,
        )?;
        let (mut topk_flags, mut topk_delta) = (0u16, 0u64);
        sift_rs_f2a_emit_begin_section(out, dir.as_mut_ptr(), &mut nsec, SEC_SCOPE_TOPK, &mut s)?;
        sift_rs_f2a_scope_topk_append_blocks(
            old,
            &patched.topk,
            out,
            &mut topk_flags,
            &mut topk_delta,
        )?;
        dir[nsec as usize].flags = topk_flags;
        sift_emit_end_section(out, dir.as_mut_ptr(), &mut nsec, s);
        let (s_mm, mm_delta, _) = concat_sec_vals(
            out,
            dir.as_mut_ptr(),
            &mut nsec,
            SEC_SCOPE_MONTHMAP,
            &oldr.monthmap,
            oldr.monthmap.len,
            &patched.monthmap,
            patched.monthmap.len,
        )?;
        s = s_mm;
        sift_emit_end_section(out, dir.as_mut_ptr(), &mut nsec, s);
        let (s_l2, l2_delta, pool_l2) = concat_sec_vals(
            out,
            dir.as_mut_ptr(),
            &mut nsec,
            SEC_SCOPE_L2,
            &oldr.l2,
            old_l2_pool,
            &patched.l2,
            pat_l2_pool,
        )?;
        s = s_l2;
        let l2sz = size_of::<SiftScopeL2RootC>() as u64;
        let mut cur = 0u32;
        for ip in 0..snap.nplans {
            let ord = (*snap.plans.add(ip as usize)).old_ord;
            stream_sec_recs(
                out,
                &oldr.l2,
                old_l2_roff,
                cur,
                ord.saturating_sub(cur),
                l2sz,
            )?;
            let mut r: SiftScopeL2RootC = match crate::call_host_val(|err| {
                crate::f2::cube::read_pod_at(&patched.l2, pat_l2_roff, ip)
                    .map_err(|e| crate::status_of(err, Err(e)))
            }) {
                Ok(v) => v,
                Err(st) => return Err(st),
            };
            let at = l2_delta + scope_l2_base(&r);
            let old_base = if (r.flags & SIFT_L2_REL_OFF) != 0 {
                0
            } else {
                r.all_cube_off
            };
            let mdir_rel = r.month_dir_off.wrapping_sub(old_base);
            r.l1_first += old_nnodes;
            r.flags = (r.flags & !SIFT_L2_REL_OFF) | SIFT_L2_CELL_REL;
            r.all_cube_off = at as u32;
            if r.nmonths > 0 {
                r.month_dir_off = (at + u64::from(mdir_rel)) as u32;
            }
            r.reserved1[1] &= 0xFFFF_FFFF;
            if (r.flags & SIFT_L2_HAS_MONTHMAP) != 0 {
                let moff = scope_monthmap_offset(patched, &r) + mm_delta;
                r.monthmap_off = moff as u32;
                r.reserved1[1] = (r.reserved1[1] & !0xFFFF_FFFF) | (moff >> 32);
            }
            if (r.flags & SIFT_L2_HAS_TOPK) != 0 {
                let toff = scope_ring_offset(&r) + topk_delta;
                r.topk_off = toff as u32;
                r.reserved0 = (toff >> 32) as u32;
            }
            crate::f2::cube::write_pod_st(out, &r)?;
            cur = ord + 1;
        }
        stream_sec_recs(
            out,
            &oldr.l2,
            old_l2_roff,
            cur,
            old_nl2.saturating_sub(cur),
            l2sz,
        )?;
        end_sec_footer(out, dir.as_mut_ptr(), &mut nsec, s, old_nl2, 0, pool_l2)?;
        for (tag, old_s, pat_s, rsz, is_yr) in [
            (
                SEC_SCOPE_L2_YEAR,
                &oldr.l2_year as *const SiftScopeSectionC,
                &patched.l2_year as *const SiftScopeSectionC,
                size_of::<SiftScopeYearCellC>() as u32,
                true,
            ),
            (
                SEC_SCOPE_DAYBLOCKS,
                &oldr.dayblocks as *const SiftScopeSectionC,
                &patched.dayblocks as *const SiftScopeSectionC,
                size_of::<SiftScopeDayBlockEntryC>() as u32,
                false,
            ),
        ] {
            if (*old_s).len > 0 && (*pat_s).len > 0 {
                patch_desc_section(
                    out,
                    dir.as_mut_ptr(),
                    &mut nsec,
                    tag,
                    old_s,
                    pat_s,
                    &snap,
                    rsz,
                    is_yr,
                )?;
            }
        }
        let mut hdr = emr.hdr;
        hdr.flags = (if wide {
            hdr.flags | SIFT_SMETA_TOPK_WIDE
        } else {
            hdr.flags & !SIFT_SMETA_TOPK_WIDE
        }) | SIFT_SMETA_VAR_TOPK
            | SIFT_SMETA_TOPK_DELTA;
        let any_off64 = l0_off64
            || (oldr.hdr.flags & SIFT_SMETA_OFF64) != 0
            || oldr.monthmap.len.saturating_add(patched.monthmap.len) > u64::from(u32::MAX)
            || topk_delta.saturating_add(patched.topk.len) > u64::from(u32::MAX);
        hdr.flags = (hdr.flags & !(SIFT_SMETA_OFF64 | SIFT_SMETA_L0_OFF64 | SIFT_SMETA_L1_OFF64))
            | if any_off64 { SIFT_SMETA_OFF64 } else { 0 }
            | if l0_off64 { SIFT_SMETA_L0_OFF64 } else { 0 };
        let nkeydir = (oldr.keydir.len / 8) as u32;
        let mut keydir = vec![0i64; (nkeydir as usize).max(1)];
        if nkeydir > 0 {
            sift_f2a_bytes_read(
                ptr::from_ref(&oldr.keydir),
                0,
                u64::from(nkeydir) * 8,
                keydir.as_mut_ptr().cast(),
            )?;
        }
        let mut mp_pool: SiftScopePoolC = FromZeros::new_zeroed();
        sift_rs_f2a_scpool_init(&raw mut mp_pool, cur_cx, pool_inline)?;
        let mut pc_pool: SiftScopePoolC = FromZeros::new_zeroed();
        let mut pc_pool_inited = false;
        let mut em_pool: SiftScopePoolC = FromZeros::new_zeroed();
        let mut have_em_pool = false;
        let mut status = crate::f2::cube::assemble::merge_mpost_checked(
            old,
            fresh,
            job,
            &raw mut mp_pool,
            &mut emr.member_postings,
        );
        if status.is_ok() && (oldr.hdr.flags & SIFT_SMETA_ENTITY_MONTH) != 0 {
            let added_grans = u64::from(snap.all_hi - snap.all_lo);
            let old_dm = (oldr.hdr.flags & SIFT_SMETA_EM_DAY_MASKS) != 0;
            let fresh_dm = (freshr.hdr.flags & SIFT_SMETA_EM_DAY_MASKS) != 0;
            let fresh_has_em = (freshr.hdr.flags & SIFT_SMETA_ENTITY_MONTH) != 0;
            if added_grans == 0 {
                emr.entity_month = oldr.entity_month;
            } else if fresh_has_em {
                if freshr.entity_month.len > 0 && oldr.entity_month.len > 0 {
                    let em_secs = [oldr.entity_month, freshr.entity_month];
                    status = sift_rs_f2a_scpool_init(&raw mut em_pool, cur_cx, pool_inline);
                    if status.is_ok() {
                        em_pool.borrow_source = (*out).borrow_source;
                        have_em_pool = true;
                        let mut em_wr = crate::f2::cube::pool_writer(&raw mut em_pool, true);
                        status = sift_rs_f2a_em_merge_sections(
                            em_secs.as_ptr(),
                            2,
                            ptr::from_mut(&mut em_wr),
                        );
                        if status.is_ok() {
                            emr.entity_month = sift_scpool_section(&raw const em_pool);
                            if !(old_dm && fresh_dm) {
                                hdr.flags &= !SIFT_SMETA_EM_DAY_MASKS;
                            }
                        }
                    }
                } else if freshr.entity_month.len > 0 {
                    emr.entity_month = freshr.entity_month;
                    if fresh_dm {
                        hdr.flags |= SIFT_SMETA_EM_DAY_MASKS;
                    } else {
                        hdr.flags &= !SIFT_SMETA_EM_DAY_MASKS;
                    }
                } else {
                    emr.entity_month = oldr.entity_month;
                }
            } else {
                hdr.flags &= !(SIFT_SMETA_ENTITY_MONTH | SIFT_SMETA_EM_DAY_MASKS);
            }
        }
        if status.is_ok() && track_pcontrib {
            let mut pat_pcontrib = crate::f2::cube::empty_section();
            status = sift_rs_f2a_pcw_finish(
                &raw mut pat_pcw,
                sinfo.shape,
                sinfo.time_leaf >= 0,
                (oldr.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0,
                true,
                &mut pat_pcontrib,
            );
            if status.is_ok() {
                status = sift_rs_f2a_scpool_init(&raw mut pc_pool, cur_cx, pool_inline);
                if status.is_ok() {
                    pc_pool_inited = true;
                    pc_pool.borrow_source = (*out).borrow_source;
                    status = crate::call_host_ptr(|err| {
                        build_patched_pcontrib_pool(
                            old,
                            &pat_pcontrib,
                            &snap,
                            &raw mut pc_pool,
                            &mut emr.part_contrib,
                            err,
                        )
                    });
                }
            }
        }
        if status.is_ok() {
            status = sift_rs_f2a_emit_tail_sections(
                out,
                dir.as_mut_ptr(),
                &mut nsec,
                em,
                &mut hdr,
                old_nl2,
                old_nnodes + pat_nnodes,
                keydir.as_ptr(),
                nkeydir,
                if use_opt {
                    &raw mut opt_wr
                } else {
                    ptr::null_mut()
                },
                &[],
            );
        }
        emr.part_contrib = zero_sec;
        emr.entity_month = zero_sec;
        {
            if have_em_pool {
                sift_scpool_close(&raw mut em_pool);
            }
            if pc_pool_inited {
                sift_scpool_close(&raw mut pc_pool);
            }
            if track_pcontrib {
                let _ = sift_rs_f2a_pcw_close(&raw mut pat_pcw);
            }
            sift_scpool_close(&raw mut mp_pool);
            let _ = sift_rs_f2a_scope_meta_close(patched);
            sift_scpool_close(&raw mut pat_pool);
        }
        if status.is_ok() {
            *patched_out = true;
        }
        status
    }
}
