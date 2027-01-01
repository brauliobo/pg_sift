use super::*;
use crate::cube::abi::Section;
use crate::cube::native_v3_read::ContribCursor;
use crate::cube::out::ScopeOut;
use crate::f2::cube::emit_stream::sift_emit_stream_abort;
use crate::f2::cube::views::MetaView;
use sift_f2_scope_store::delta_journal::{BoundedDeltaBuf, dj_max_raw_bytes, dj_should_compact};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::PgBytes;
use sift_pg_base::zero::FromZeros;
/// Counts all bytes, also those that a journal beyond its limit no longer keeps.
struct JournalOut {
    kept: BoundedDeltaBuf,
    len: u64,
}
impl ScopeOut for JournalOut {
    fn append(&mut self, bytes: &[u8]) -> Result<(), sift_host::SiftError> {
        self.kept.append(bytes);
        self.len += bytes.len() as u64;
        Ok(())
    }
    fn len(&self) -> u64 {
        self.len
    }
}
pub(super) unsafe fn refresh_try_delta_journal(
    job: *mut crate::cube::abi::RustRefreshJob,
    snap: &SiftRefreshJobSnapC,
    sinfo: &SiftRefreshSpecInfoC,
    old: &SiftScopeMetaC,
    fresh: &SiftScopeMetaC,
    em: &SiftEmitC,
    renumber: bool,
    track_pcontrib: bool,
    wide: bool,
    pool_inline: u64,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let (oldr, freshr) = (old, fresh);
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
            || oldr.excl.len() != 0
            || freshr.excl.len() != 0
        {
            return Ok(false);
        }
        if oldr.delta_base_nbytes > 0 && dj_should_compact(oldr.delta_journal_bytes, u64::from(oldr.delta_base_nbytes))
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
            if let Some(ov_meta) = ov
                && sift_rs_f2a_scope_l2_find_ord(ov_meta, pl.key)?.is_some()
            {
                return Ok(false);
            }
        }
        PgBytes::from_mut(sinfo.delta_out.cast()).clear();
        let zero_sec = Section::EMPTY;
        let mut delta_em = em.alias();
        delta_em.l0.set(zero_sec);
        delta_em.l0_entries = ptr::null();
        delta_em.l0_entries_sec.set(zero_sec);
        delta_em.l0_nentries = 0;
        delta_em.pairs = ptr::null();
        delta_em.pair_ckpt_v2.set(zero_sec);
        delta_em.route = ptr::null();
        delta_em.route_len = 0;
        delta_em.route_merge = false;
        delta_em.route_nunion = 0;
        delta_em.member_postings.set(zero_sec);
        delta_em.entity_month.set(zero_sec);
        delta_em.part_contrib.set(zero_sec);
        delta_em.no_opt_streams = true;
        delta_em.opt_stream_v2 = false;
        delta_em.hdr.flags &= !(SIFT_SMETA_ENTITY_MONTH | SIFT_SMETA_EM_DAY_MASKS);
        if delta_em.part_owners.is_null() {
            delta_em.hdr.flags &= !(SIFT_SMETA_PART_ALIGNED | SIFT_SMETA_NATIVE_V3);
        }
        let cur_cx = sift_host_current_mcxt();
        let mut delta_pcw: SiftPartContribWriterC = FromZeros::new_zeroed();
        sift_rs_f2a_pcw_init_budget(
            &raw mut delta_pcw,
            sift_pg_base::pg::context(cur_cx),
            pool_inline,
            ptr::null_mut(),
        )?;
        let delta_pcw = &mut delta_pcw;
        let mut ov_pcur = ContribCursor::default();
        if let Some(ov_meta) = ov {
            ov_pcur = ContribCursor::open(ov_meta)?;
        }
        let mut old_pcur = ContribCursor::open(old)?;
        let mut fresh_pcur = ContribCursor::open(fresh)?;
        let base_nbytes = if oldr.len > 0 { oldr.len } else { u64::from(oldr.delta_base_nbytes) };
        let mut journal = JournalOut { kept: BoundedDeltaBuf::new(dj_max_raw_bytes(base_nbytes)), len: 0 };
        let mut dst = ptr::null_mut();
        sift_rs_f2a_emit_stream_begin(
            &mut journal,
            &delta_em,
            pool_inline,
            sift_pg_base::pg::context(cur_cx),
            &mut dst,
        )?;
        let mut key_cx = ptr::null_mut();
        sift_f2a_allocset_create(sift_pg_base::pg::context(cur_cx), c"scope delta journal key".as_ptr(), &mut key_cx)?;
        let (mut ovi, mut ip, mut fresh_ik, mut out_keys) = (0u32, 0u32, 0u32, 0u32);
        let mut res: Result<(), sift_host::SiftError> = Ok(());
        while res.is_ok() && !journal.kept.exceeded() && (ovi < ov_nkeys || ip < snap.nplans) {
            let mut ovbuf = SiftScopeL2RootC::default();
            let (_, step) = match peek_merge_step(ov, ovi, &mut ovbuf, ip, snap, sift_pg_base::pg::context(key_cx)) {
                Ok(v) => v,
                Err(e) => {
                    res = Err(e);
                    break;
                }
            };
            let prev_cx = step.prev_cx;
            res = step.res.and_then(|()| {
                if step.take_left {
                    let pcw_opt = Some((ptr::from_mut(delta_pcw), out_keys, &mut ov_pcur));
                    copy_key_and_pcontrib(&mut *dst, (ov, ovi, &ovbuf), None, pcw_opt)?;
                    out_keys += 1;
                    ovi += 1;
                } else {
                    let pl = &sift_pg_base::guard::opt_slice(snap.plans, snap.nplans as usize)[ip as usize];
                    let mut fbuf = SiftScopeL2RootC::default();
                    let has_f = seek_fresh_key(fresh, &mut fresh_ik, pl.key, &mut fbuf)?;
                    ip += 1;
                    let mut kp = *pl;
                    sift_rs_f2a_refresh_kept_load(job, &mut kp)?;
                    let mut emitted = false;
                    crate::cube::assemble::sift_rs_f2a_refresh_join_key_stream(
                        dst,
                        &*job,
                        fresh,
                        &kp,
                        pl.old_ord,
                        (has_f.then_some(&fbuf)).map_or(core::ptr::null(), core::ptr::from_ref),
                        wide,
                        track_pcontrib,
                        None,
                        &mut emitted,
                    )?;
                    if emitted {
                        sift_rs_f2a_pcw_copy_key_filtered(
                            delta_pcw,
                            out_keys,
                            old,
                            pl.old,
                            pl.old_ord,
                            opt_slice(pl.rebuilt_parts, pl.nrebuilt_parts as usize),
                            Some(&mut old_pcur),
                            !has_f && pl.npatched_pcontrib == 0,
                        )?;
                        for pc in sift_pg_base::guard::opt_slice(pl.patched_pcontrib, pl.npatched_pcontrib as usize) {
                            sift_rs_f2a_pcw_add_bytes(delta_pcw, out_keys, pc.part_id, pc.bytes, pc.len)?;
                        }
                        if has_f {
                            let ford = sift_rs_f2a_scope_root_ordinal(fresh, &fbuf)?;
                            sift_rs_f2a_pcw_copy_key_filtered(
                                delta_pcw,
                                out_keys,
                                fresh,
                                &fbuf,
                                ford,
                                &[],
                                Some(&mut fresh_pcur),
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
        if res.is_err() || journal.kept.exceeded() {
            sift_emit_stream_abort(dst.as_mut());
            let _ = sift_rs_f2a_pcw_close(delta_pcw);
            PgBytes::from_mut(sinfo.delta_out.cast()).clear();
            return res.map(|()| false);
        }
        let pcw_res = sift_rs_f2a_pcw_finish(
            delta_pcw,
            sinfo.shape,
            sinfo.time_leaf >= 0,
            (oldr.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0,
            true,
        );
        match pcw_res {
            Ok(sec) => delta_em.part_contrib.set(sec),
            Err(e) => {
                sift_emit_stream_abort(dst.as_mut());
                let _ = sift_rs_f2a_pcw_close(delta_pcw);
                PgBytes::from_mut(sinfo.delta_out.cast()).clear();
                return Err(e);
            }
        }
        let fin_res = sift_rs_f2a_emit_stream_finish(dst, &mut delta_em);
        let _ = sift_rs_f2a_pcw_close(delta_pcw);
        fin_res?;
        let raw_buf = journal.kept.as_slice();
        if journal.kept.exceeded() || out_keys == 0 || raw_buf.is_empty() {
            PgBytes::from_mut(sinfo.delta_out.cast()).clear();
            return Ok(false);
        }
        PgBytes::from_mut(sinfo.delta_out.cast()).append(raw_buf)?;
        Ok(true)
    }
}
