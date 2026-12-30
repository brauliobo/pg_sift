use super::*;
use crate::f2::cube::abi::SiftScopeWriteC;
use crate::f2::cube::emit_stream::sift_emit_stream_abort;
use crate::f2::cube::views::MetaView;
use crate::f2::cube::wire::si_append;
use sift_f2_scope_store::delta_journal::{BoundedDeltaBuf, dj_max_raw_bytes, dj_should_compact};
use sift_pg_base::zero::FromZeros;
unsafe extern "C" fn dj_write_cb(arg: *mut u8, src: *const u8, len: u64) {
    if arg.is_null() || src.is_null() || len == 0 {
        return;
    }
    let buf = unsafe { &mut *arg.cast::<BoundedDeltaBuf>() };
    let slice = unsafe { sift_pg_base::guard::opt_slice(src, len as usize) };
    let _ = buf.append(slice);
}
#[inline]
unsafe fn reset_delta_out(out: &mut StringInfoDataC) {
    unsafe {
        out.len = 0;
        out.cursor = 0;
        if !out.data.is_null() {
            *out.data = 0;
        }
    }
}
pub(super) unsafe fn refresh_try_delta_journal(
    job: *mut crate::cube::abi::RustRefreshJob,
    snap: &SiftRefreshJobSnapC,
    sinfo: &SiftRefreshSpecInfoC,
    old: *const SiftScopeMetaC,
    fresh: *const SiftScopeMetaC,
    em: &SiftEmitC,
    renumber: bool,
    track_pcontrib: bool,
    wide: bool,
    pool_inline: u64,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let (oldr, freshr) = (&*old, &*fresh);
        let ov = MetaView::new(oldr).delta_overlay();
        let ov_nkeys = ov.map_or(0, |m| m.hdr.nkeys);
        let max_keys = ((u64::from(oldr.hdr.nkeys) * 15) / 100) as u32;
        if !track_pcontrib
            || !sinfo.delta_journal_ok
            || sinfo.delta_out.is_null()
            || sinfo.legacy_f2
            || renumber
            || snap.nretired_gens != 0
            || snap.new_l0_slices != 0
            || freshr.hdr.nl0_slices != 0
            || oldr.hdr.nkeys < 32
            || snap.nplans == 0
            || ov_nkeys + snap.nplans > max_keys
            || oldr.excl.len != 0
            || freshr.excl.len != 0
        {
            return Ok(false);
        }
        if oldr.delta_base_nbytes > 0
            && dj_should_compact(oldr.delta_journal_bytes, u64::from(oldr.delta_base_nbytes))
        {
            return Ok(false);
        }
        let plans = sift_pg_base::guard::opt_slice(snap.plans, snap.nplans as usize);
        for (i, pl) in plans.iter().enumerate() {
            if pl.old.is_null() || pl.from_overlay || pl.old_ord >= oldr.hdr.nkeys {
                return Ok(false);
            }
            if i > 0 && pl.old_ord <= plans[i - 1].old_ord {
                return Ok(false);
            }
            if let Some(ov_meta) = ov {
                let mut tmp_r = SiftScopeL2RootC::default();
                let mut tmp_o = 0u32;
                let mut found_p = ptr::null();
                sift_rs_f2a_scope_l2_find_ord(
                    ov_meta,
                    pl.key,
                    &mut tmp_r,
                    &mut tmp_o,
                    &mut found_p,
                )?;
                if !found_p.is_null() {
                    return Ok(false);
                }
            }
        }
        reset_delta_out(&mut *sinfo.delta_out);
        let zero_sec = crate::f2::cube::empty_section();
        let mut delta_em = *em;
        delta_em.l0 = zero_sec;
        delta_em.l0_entries = ptr::null();
        delta_em.l0_entries_sec = zero_sec;
        delta_em.l0_nentries = 0;
        delta_em.pairs = ptr::null();
        delta_em.pair_ckpt_v2 = zero_sec;
        delta_em.route = ptr::null();
        delta_em.route_len = 0;
        delta_em.route_merge = false;
        delta_em.route_nunion = 0;
        delta_em.member_postings = zero_sec;
        delta_em.entity_month = zero_sec;
        delta_em.part_contrib = zero_sec;
        delta_em.no_opt_streams = true;
        delta_em.opt_stream_v2 = false;
        delta_em.hdr.flags &= !(SIFT_SMETA_ENTITY_MONTH | SIFT_SMETA_EM_DAY_MASKS);
        if delta_em.part_owners.is_null() {
            delta_em.hdr.flags &= !(SIFT_SMETA_PART_ALIGNED | SIFT_SMETA_NATIVE_V3);
        }
        let cur_cx = sift_host_current_mcxt();
        let mut delta_pcw: SiftPartContribWriterC = FromZeros::new_zeroed();
        sift_rs_f2a_pcw_init_budget(&raw mut delta_pcw, cur_cx, pool_inline, ptr::null_mut())?;
        let delta_pcw = &mut delta_pcw;
        let mut ov_pcur: SiftPcontribCursorC = FromZeros::new_zeroed();
        let mut old_pcur: SiftPcontribCursorC = FromZeros::new_zeroed();
        let mut fresh_pcur: SiftPcontribCursorC = FromZeros::new_zeroed();
        let ov_ptr = ov.map_or(ptr::null(), ptr::from_ref);
        if let Some(ov_meta) = ov {
            sift_rs_f2a_pcontrib_cursor_init(&raw mut ov_pcur, ov_meta)?;
        }
        sift_rs_f2a_pcontrib_cursor_init(&raw mut old_pcur, old)?;
        sift_rs_f2a_pcontrib_cursor_init(&raw mut fresh_pcur, fresh)?;
        let base_nbytes = if oldr.len > 0 {
            oldr.len
        } else {
            u64::from(oldr.delta_base_nbytes)
        };
        let mut dj_state = BoundedDeltaBuf::new(dj_max_raw_bytes(base_nbytes));
        let mut dj_wr = SiftScopeWriteC::default();
        dj_wr.append = (dj_write_cb as *const u8).cast();
        dj_wr.arg = ptr::from_mut(&mut dj_state).cast();
        let mut dst = ptr::null_mut();
        sift_rs_f2a_emit_stream_begin(
            ptr::null_mut(),
            &raw mut dj_wr,
            &delta_em,
            pool_inline,
            cur_cx,
            &mut dst,
        )?;
        let mut key_cx = ptr::null_mut();
        sift_f2a_allocset_create(cur_cx, c"scope delta journal key".as_ptr(), &mut key_cx)?;
        let (mut ovi, mut ip, mut fresh_ik, mut out_keys) = (0u32, 0u32, 0u32, 0u32);
        let mut res: Result<(), sift_host::SiftError> = Ok(());
        while res.is_ok() && !dj_state.exceeded() && (ovi < ov_nkeys || ip < snap.nplans) {
            let mut ovbuf = SiftScopeL2RootC::default();
            let (_, step) =
                match peek_merge_step(ov_ptr, ovi, ov_nkeys, &mut ovbuf, ip, snap, key_cx) {
                    Ok(v) => v,
                    Err(e) => {
                        res = Err(e);
                        break;
                    }
                };
            let prev_cx = step.prev_cx;
            res = step.res.and_then(|()| {
                if step.take_left {
                    let pcw_opt = Some((ptr::from_mut(delta_pcw), out_keys, &raw mut ov_pcur));
                    copy_key_and_pcontrib(dst, (ov_ptr, ovi, &ovbuf), None, pcw_opt)?;
                    out_keys += 1;
                    ovi += 1;
                } else {
                    let pl = &sift_pg_base::guard::opt_slice(snap.plans, snap.nplans as usize)
                        [ip as usize];
                    let mut fbuf = SiftScopeL2RootC::default();
                    let has_f = seek_fresh_key(fresh, &mut fresh_ik, pl.key, &mut fbuf)?;
                    ip += 1;
                    let mut kp = *pl;
                    sift_rs_f2a_refresh_kept_load(job, &mut kp)?;
                    let mut emitted = false;
                    join_key_plain(
                        dst,
                        &*job,
                        fresh,
                        &kp,
                        pl.old_ord,
                        has_f.then_some(&fbuf),
                        wide,
                        track_pcontrib,
                        &mut emitted,
                    )?;
                    if emitted {
                        sift_rs_f2a_pcw_copy_key_filtered(
                            delta_pcw,
                            out_keys,
                            old,
                            pl.old,
                            pl.old_ord,
                            pl.rebuilt_parts,
                            pl.nrebuilt_parts,
                            &raw mut old_pcur,
                            !has_f && pl.npatched_pcontrib == 0,
                        )?;
                        for pc in sift_pg_base::guard::opt_slice(
                            pl.patched_pcontrib,
                            pl.npatched_pcontrib as usize,
                        ) {
                            sift_rs_f2a_pcw_add_bytes(
                                delta_pcw, out_keys, pc.part_id, pc.bytes, pc.len,
                            )?;
                        }
                        if has_f {
                            let mut ford = 0u32;
                            sift_rs_f2a_scope_root_ordinal(&*fresh, &fbuf, &mut ford)?;
                            sift_rs_f2a_pcw_copy_key_filtered(
                                delta_pcw,
                                out_keys,
                                fresh,
                                &fbuf,
                                ford,
                                ptr::null(),
                                0,
                                &raw mut fresh_pcur,
                                false,
                            )?;
                        }
                        out_keys += 1;
                    }
                }
                Ok(())
            });
            drop(prev_cx);
            sift_f2a_mcxt_reset(key_cx);
        }
        sift_f2a_mcxt_delete(key_cx);
        if res.is_err() || dj_state.exceeded() {
            sift_emit_stream_abort(dst);
            let _ = sift_rs_f2a_pcw_close(delta_pcw);
            reset_delta_out(&mut *sinfo.delta_out);
            return res.map(|()| false);
        }
        let pcw_res = sift_rs_f2a_pcw_finish(
            delta_pcw,
            sinfo.shape,
            sinfo.time_leaf >= 0,
            (oldr.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0,
            true,
            &mut delta_em.part_contrib,
        );
        if let Err(e) = pcw_res {
            sift_emit_stream_abort(dst);
            let _ = sift_rs_f2a_pcw_close(delta_pcw);
            reset_delta_out(&mut *sinfo.delta_out);
            return Err(e);
        }
        let fin_res = sift_rs_f2a_emit_stream_finish(dst, &mut delta_em);
        let _ = sift_rs_f2a_pcw_close(delta_pcw);
        fin_res?;
        let raw_buf = dj_state.as_slice();
        if dj_state.exceeded() || out_keys == 0 || raw_buf.is_empty() {
            reset_delta_out(&mut *sinfo.delta_out);
            return Ok(false);
        }
        si_append(sinfo.delta_out.cast(), raw_buf)?;
        Ok(true)
    }
}
