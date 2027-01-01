use super::abi::{
    CLivePart, CPartBind, CSiftAggPreagg, CSiftDerivedLeafInput, CSiftPlanSnapshot, SIFT_COV_DIRECT, SIFT_COV_REFOLD,
    SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_GLOBAL_GEN, SIFT_DERIVED_GLOBAL_MEMBER, SIFT_DERIVED_GRANULE_PAYLOAD,
    SIFT_DERIVED_UNSETTLED_DV, SIFT_PAG_WIRE_SOA, SIFT_PREAGG_FB_EMPTY_CELLS, SIFT_PREAGG_FB_FOLD_FAILED,
    SIFT_PREAGG_FB_LIVE_PREPARE_FAILED, SIFT_PREAGG_FB_PART_BIND_FAILED, SIFT_PREAGG_FB_PREDS_UNANSWERABLE,
    SIFT_PREAGG_GRANULE,
};
use super::granule::read_soa_gran;
use super::host::{
    mcxt_create_exact_rs, pg_bms_free, pg_mcxt_parent, pp_delta_changes, pp_delta_close, pp_delta_open,
    pp_f2_pin_dv_granule, pp_f2_pin_hold, pp_plan_cache_get, pp_preagg_cd_prior_granule, rel_info,
    sift_derived_classify_leaf, sift_f2_pin_unhold, sift_f2e_pg_bms_is_member, sift_host_check_interrupts,
    sift_pg_pp_note_stat,
};
use super::preagg_bind_part_inner;
use super::pred::sift_agg_preagg_preds_answerable;
use super::source::{derived_payload_slot, preagg_dv_current};
use super::source_ledger::{gran_baseline_inner, part_baseline_inner, stored_cd_inner};
use super::source_live::{
    cd_equal, cd_granule_digest, cd_is_zero, cd_slot_digest, copy_cstr_to_buf, read_dv_mask64,
    sift_preagg_record_section, stored_granule_why_inner, stored_scan_inner,
};
use super::stored::{merge_delta_stats, note_preagg_fallback};
use crate::common::closed;
use crate::map::dpred::sift_r3_pg_preagg_stored_implied_preds;
use crate::preagg::cells::sift_agg_preagg_fold_cells;
use crate::preagg::filter::zone::sift_agg_preagg_residual_empty;
use crate::preagg::live::elem::free_prior_cd;
use crate::preagg::live::{agg_preagg_live_inner, sift_col_delta_patch_next, sift_col_delta_patches_all};
use crate::preagg::time::sift_agg_preagg_quals_safe;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_DV_MASK_WORDS;
use sift_f2_agg::preagg::source_rank::{
    LivePartCheck, PartBindSlotAction, dv_masks_equal, live_parts_need_overlay, partbind_slot_action,
};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftDeltaStats;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::mcxt::host_mcxt_reset;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::manifest::col_delta_overlay::iter::sift_col_delta_gran_map;
use sift_pg_f2_storage::storage::abi::base;
use sift_pg_f2_storage::storage::compact::exec::CSiftDvGran;
use sift_pg_f2_storage::storage::l0::delvec::dv_exports::sift_dv_granule;
use sift_pg_f2_storage::storage::preagg::v2_read::section::PreaggSection;
use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggGran;
pub(super) unsafe fn fill_live_checks(parts: &[CLivePart], n: usize) -> Vec<LivePartCheck> {
    let mut out = Vec::with_capacity(n);
    unsafe {
        for p in parts {
            let (dr, rr) = (&*p.desc, &*p.record);
            out.push(LivePartCheck {
                part_gen: dr.part_gen,
                ngranules: dr.ngranules,
                rec_flags: rr.link.flags,
                has_tail: !p.tail.is_null(),
                has_col_delta: p.tail.as_ref().is_some_and(|t| t.has_col_delta),
                has_pending: !p.pending.is_null(),
                dv_current: preagg_dv_current(rr, dr),
            });
        }
    }
    out
}
unsafe fn count_unrelated_patch_rows(patch: *const crate::preagg::live::CLiveGranMap) -> u64 {
    unsafe {
        if patch.is_null() {
            return 0;
        }
        let mut seen = [0u64; SIFT_DV_MASK_WORDS];
        let mut it = FromZeros::new_zeroed();
        sift_col_delta_patches_all(&mut it, patch.cast());
        loop {
            let p = sift_col_delta_patch_next(&mut it);
            let Some(pr) = p.as_ref() else {
                break;
            };
            let r = pr.row_ordinal;
            seen[(r >> 6) as usize] |= 1u64 << (r & 63);
        }
        seen.iter().map(|w| u64::from(w.count_ones())).sum()
    }
}
unsafe fn eval_granule_live_cov(
    pa: *mut CSiftAggPreagg,
    o: &GranuleOffer<'_>,
    baseline: *const c_void,
    prior_gm: *const crate::preagg::live::CLiveGranMap,
    has_applied: bool,
    cd_matches: bool,
    dv_diff: bool,
    any_dead_delta: bool,
    gran: *mut CPreaggGran,
    base_cells: u32,
    work_cap: *mut u32,
    cost: *mut CSiftDeltaStats,
) -> Result<(*const c_char, bool), SiftError> {
    unsafe {
        let par = &*pa;
        let rel_patch = (o.patch_attnum_bloom() & par.stored.att_bloom) != 0;
        let cov = sift_derived_classify_leaf(&CSiftDerivedLeafInput {
            pruned: false,
            has_derived: true,
            live_enabled: par.stored.live,
            has_prior_cd: has_applied,
            cd_matches,
            prior_cd_ready: !prior_gm.is_null(),
            has_col_delta: rel_patch && (!has_applied || !cd_matches),
            has_dv_delta: if has_applied { dv_diff } else { any_dead_delta },
            baseline_valid: true,
            has_rel_edit: false,
            delta_bounded: true,
        });
        if cov == SIFT_COV_DIRECT {
            if o.has_patch()
                && !rel_patch
                && let Some(c) = cost.as_mut()
            {
                c.ignored += count_unrelated_patch_rows(o.patch_ptr());
            }
            return Ok((ptr::null(), true));
        }
        if cov == SIFT_COV_REFOLD {
            let why = if !cd_matches { c"col_delta_mismatch".as_ptr() } else { c"col_delta_dv_mismatch".as_ptr() };
            return Ok((why, false));
        }
        let reason = agg_preagg_live_inner(
            pa.cast(),
            o,
            baseline,
            prior_gm.cast(),
            gran.cast(),
            base_cells,
            work_cap,
            cost.cast(),
        )?;
        Ok((reason, false))
    }
}
unsafe fn dv_gran_matches(
    baseline: *const c_void,
    dead: *const c_void,
    snap: Option<&sift_abi::HostSnap>,
) -> Result<bool, SiftError> {
    let mut bm = [0u64; SIFT_DV_MASK_WORDS];
    let mut dm = [0u64; SIFT_DV_MASK_WORDS];
    let bn = if !baseline.is_null() { unsafe { read_dv_mask64(baseline, None, &mut bm)? } } else { 0 };
    let dn = if !dead.is_null() { unsafe { read_dv_mask64(dead, snap, &mut dm)? } } else { 0 };
    Ok(dv_masks_equal(u32::from(bn), &bm, u32::from(dn), &dm))
}
unsafe fn check_applied_cd_diff(
    stored: &super::abi::CSiftPreaggStored,
    o: &GranuleOffer<'_>,
    baseline: *const c_void,
    applied: [u64; 3],
) -> Result<(bool, bool), SiftError> {
    let cur = unsafe {
        cd_granule_digest(o.patch_ptr(), stored.att_bloom, stored.inputs.cast(), stored.binding.store.cast())?
    };
    let cd_matches = cd_equal(cur, applied);
    let dv_diff = o.pend_hit() || unsafe { !dv_gran_matches(baseline, o.dead(), o.snap().as_ref())? };
    Ok((cd_matches, dv_diff))
}
pub(crate) unsafe fn prior_cd_for_offer_stored(
    stored: &super::abi::CSiftPreaggStored,
    o: &GranuleOffer<'_>,
    applied: [u64; 3],
) -> Result<*mut sift_abi::handles::SiftColDeltaPartMap, SiftError> {
    if applied[2] == 0 {
        return Ok(ptr::null_mut());
    }
    unsafe {
        let Some(desc) = o.desc() else {
            return Ok(ptr::null_mut());
        };
        if o.rel().is_null() || o.snap().is_null() {
            return Ok(ptr::null_mut());
        }
        let plan_ptr: *const CSiftPlanSnapshot =
            pp_plan_cache_get(o.rel().cast(), ptr::null_mut(), false, false)?.cast();
        let Some(plan) = crate::views::PlanView::from_optional(plan_ptr.as_ref()) else {
            return Ok(ptr::null_mut());
        };
        if !plan.has_tails() || plan.partitions().is_empty() {
            return Ok(ptr::null_mut());
        }
        for (k, (tail, part_e)) in plan.tails().iter().zip(plan.partitions().iter()).enumerate() {
            if !tail.has_col_delta {
                continue;
            }
            if let core::ops::ControlFlow::Break(ptr) = plan.try_visit_parts(&*o.rel(), k, |lp| {
                if lp.part_gen == desc.part_gen {
                    let dg = [
                        applied[0],
                        applied[1],
                        applied[2],
                        plan.manifest_version(),
                        desc.part_gen,
                        o.snap() as usize as u64,
                        ptr::from_ref(part_e).cast::<c_void>() as usize as u64,
                    ];
                    let u1 = (u64::from(desc.ngranules) << 32) | u64::from(o.g());
                    let p = pp_preagg_cd_prior_granule(
                        o.rel().cast(),
                        ptr::from_ref(stored).cast(),
                        dg.as_ptr().cast(),
                        ptr::from_ref(tail).cast::<c_void>() as usize as u64,
                        u1,
                    )?;
                    return Ok(core::ops::ControlFlow::Break(p.cast()));
                }
                Ok(core::ops::ControlFlow::Continue(()))
            })? {
                return Ok(ptr);
            }
        }
        Ok(ptr::null_mut())
    }
}
unsafe fn adjust_part(
    pa: *mut CSiftAggPreagg,
    gran: *mut CPreaggGran,
    base_cells: u32,
    work_cap: &mut u32,
    p: &CLivePart,
    filter: &GranuleOffer<'_>,
    cost: &mut CSiftDeltaStats,
) -> Result<*const c_char, SiftError> {
    unsafe {
        sift_pg_pp_note_stat(100);
        let (desc, rec) = (&*p.desc, &*p.record);
        let has_cd = (rec.link.flags & SIFT_DERIVED_BATCH_CD) != 0;
        let Some(tail_ref) = p.tail.as_ref() else {
            return Ok(ptr::null());
        };
        if !has_cd && !tail_ref.has_col_delta && p.pending.is_null() && preagg_dv_current(rec, desc) {
            return Ok(ptr::null());
        }
        let mut record = *filter.record();
        let part_id = ptr::read_unaligned(p.entry.cast::<u32>());
        let (pin_p, part_p, gdir_p) = pp_f2_pin_hold(record.rel.cast(), p.desc.cast(), part_id)?;
        let pin: *mut c_void = pin_p.cast();
        let part: *const c_void = part_p.cast();
        let gdir: *const sift_abi::ffi::CSiftGranuleDesc = gdir_p.cast();
        record.part = part.cast();
        record.desc = p.desc.cast();
        record.px = p.pending.cast();
        let mut reader = [ptr::null_mut::<c_void>(); 3]; // SiftDeltaReader: snapshot@0, source@8
        reader[0] = record.snap.cast();
        let mut xc = [0u8; 536];
        let body = (|| -> Result<*const c_char, SiftError> {
            let par = &mut *pa;
            if tail_ref.has_col_delta {
                (crate::host().sift_xid_cache_init)(xc.as_mut_ptr().cast(), record.snap);
                reader[1] = xc.as_mut_ptr().cast();
                pp_delta_open(
                    reader.as_mut_ptr().cast(),
                    record.rel.cast(),
                    crate::common::host_arg(p.entry),
                    crate::common::host_arg(p.tail),
                    p.version,
                    part as usize as u64,
                )?;
            }
            let mut reason: *const c_char = ptr::null();
            let mut prior: *const c_void = ptr::null();
            if rec.link.src_ndead > 0 {
                prior = part_baseline_inner(&par.stored, p.record, gdir.cast(), desc.ngranules)?;
                if prior.is_null() {
                    reason = c"baseline_dv_unavailable".as_ptr();
                }
            }
            let cd_sec =
                if reason.is_null() && has_cd { stored_cd_inner(&mut par.stored, p.record)? } else { ptr::null() };
            let before = cost.granules;
            for g in 0..desc.ngranules {
                if !reason.is_null() {
                    break;
                }
                pg_try(|eb| sift_host_check_interrupts(eb))?;
                record.g = g;
                record.gd = gdir.add(g as usize).cast();
                record.patch = pp_delta_changes(reader.as_mut_ptr().cast(), u64::from(g))?.cast();
                let (pend_hit, dead_p) = pp_f2_pin_dv_granule(
                    record.rel.cast(),
                    pin.cast(),
                    crate::common::host_arg(record.px),
                    u64::from(g),
                    u64::from(!record.patch.is_null()),
                )?;
                let dead: *const c_void = dead_p.cast();
                record.pend_hit = pend_hit;
                record.dead = dead.cast();
                let o = GranuleOffer::new(record);
                let baseline = if !prior.is_null() { sift_dv_granule(prior.cast(), g).cast() } else { ptr::null() };
                let mut prior_cd: *mut c_void = ptr::null_mut();
                let mut prior_gm: *const c_void = ptr::null();
                let (mut has_applied, mut cd_matches, mut dv_diff) = (false, true, false);
                if has_cd {
                    let applied = cd_slot_digest(cd_sec.cast(), g);
                    if !cd_is_zero(applied) {
                        has_applied = true;
                        (cd_matches, dv_diff) = check_applied_cd_diff(&par.stored, &o, baseline, applied)?;
                        if !cd_matches || dv_diff {
                            let dg = [
                                applied[0],
                                applied[1],
                                applied[2],
                                p.version,
                                desc.part_gen,
                                o.snap() as usize as u64,
                                p.entry as usize as u64,
                            ];
                            let u1 = (u64::from(desc.ngranules) << 32) | u64::from(g);
                            prior_cd = pp_preagg_cd_prior_granule(
                                o.rel().cast(),
                                ptr::addr_of!(par.stored).cast(),
                                dg.as_ptr().cast(),
                                p.tail as usize as u64,
                                u1,
                            )?
                            .cast();
                            if !prior_cd.is_null() {
                                prior_gm = sift_col_delta_gran_map(prior_cd.cast(), g).cast();
                            }
                        }
                    }
                }
                let any_dead = o.dead::<CSiftDvGran>().as_ref().is_some_and(|d| d.ndead > 0)
                    || !baseline.is_null()
                    || o.pend_hit();
                let ev_res = eval_granule_live_cov(
                    pa,
                    &o,
                    baseline,
                    prior_gm.cast(),
                    has_applied,
                    cd_matches,
                    dv_diff,
                    any_dead,
                    gran,
                    base_cells,
                    work_cap,
                    cost,
                );
                let ev_res = closed(ev_res, free_prior_cd(prior_cd.cast()));
                reason = ev_res?.0;
            }
            if before != cost.granules {
                cost.parts += 1;
            }
            Ok(reason)
        })();
        let body = closed(body, pp_delta_close(reader.as_mut_ptr().cast()));
        sift_f2_pin_unhold(pin.cast());
        body
    }
}
pub(super) unsafe fn prepare_live(
    pa: *mut CSiftAggPreagg,
    gran: &mut CPreaggGran,
    o: &GranuleOffer<'_>,
    record: *const SiftDerivedRecord,
    parts: Option<&[CLivePart]>,
    cost: &mut CSiftDeltaStats,
) -> Result<bool, SiftError> {
    unsafe {
        sift_pg_pp_note_stat(109);
        let par = &mut *pa;
        let mut reason: *const c_char = ptr::null();
        let (rr, or) = (&*record, o);
        let offer = or;
        if !parts.is_none() {
            let (base_cells, mut work_cap) = (gran.ncells, 0u32);
            for p in parts.unwrap_or_default() {
                if !reason.is_null() {
                    break;
                }
                if rr.link.src_gen != SIFT_DERIVED_GLOBAL_GEN
                    || ((*p.record).link.flags & SIFT_DERIVED_GLOBAL_MEMBER) != 0
                {
                    reason = adjust_part(pa, gran, base_cells, &mut work_cap, p, or, cost)?;
                }
            }
        } else if offer.gd().is_some()
            && par.stored.live
            && ((offer.patch_attnum_bloom() & par.stored.att_bloom) != 0
                || offer.pend_hit()
                || or.has_dead()
                || rr.link.src_ndead != 0
                || (rr.link.flags & SIFT_DERIVED_BATCH_CD) != 0)
        {
            let mut baseline: *const c_void = ptr::null();
            if rr.link.src_ndead != 0 {
                let bg = if par.stored.granularity != SIFT_PREAGG_GRANULE
                    || (rr.link.flags & (SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_UNSETTLED_DV)) != 0
                {
                    None
                } else {
                    gran_baseline_inner(&mut par.stored, record, o)?
                };
                let Some(bg) = bg else {
                    let (r, why) = stored_granule_why_inner(&mut par.stored, o)?;
                    if !r.is_null() {
                        return Ok(true);
                    }
                    note_preagg_fallback(pa, why);
                    return Ok(false);
                };
                baseline = bg;
            }
            let mut prior_cd: *mut c_void = ptr::null_mut();
            let mut prior_gm: *const c_void = ptr::null();
            let (mut has_applied, mut cd_matches, mut dv_diff) = (false, true, false);
            if (rr.link.flags & SIFT_DERIVED_BATCH_CD) != 0 {
                let pb = &par.pb;
                let cd = if pb.bound
                    && pb.derived
                    && !pb.part.is_null()
                    && (*pb.part.cast::<base::CPartHeaderData>()).part_gen == rr.link.derived_gen
                {
                    pb.cd
                } else {
                    stored_cd_inner(&mut par.stored, record)?
                };
                let applied = cd_slot_digest(cd.cast(), derived_payload_slot(rr, or.g()));
                if !cd_is_zero(applied) {
                    has_applied = true;
                    (cd_matches, dv_diff) = check_applied_cd_diff(&par.stored, or, baseline, applied)?;
                    if !cd_matches || dv_diff {
                        prior_cd = prior_cd_for_offer_stored(&par.stored, o, applied)?.cast();
                        if !prior_cd.is_null() {
                            prior_gm = sift_col_delta_gran_map(prior_cd.cast(), or.g()).cast();
                        }
                    }
                }
            }
            let ev_res = eval_granule_live_cov(
                pa,
                o,
                baseline,
                prior_gm.cast(),
                has_applied,
                cd_matches,
                dv_diff,
                or.has_dead() || or.pend_hit() || !baseline.is_null(),
                gran,
                gran.ncells,
                ptr::null_mut(),
                cost,
            );
            let ev_res = closed(ev_res, free_prior_cd(prior_cd.cast()));
            let (ev_reason, direct) = ev_res?;
            if direct {
                return Ok(true);
            }
            reason = ev_reason;
            if reason.is_null() {
                cost.parts =
                    u64::from(cost.granules != 0 && offer.desc().is_some_and(|d| par.last_corrected_gen != d.part_gen));
            }
        }
        if !reason.is_null() {
            let bytes = core::ffi::CStr::from_ptr(reason).to_bytes();
            copy_cstr_to_buf(&mut (*par.stats).coverage.reason, bytes);
            return Ok(false);
        }
        Ok(true)
    }
}
pub(super) unsafe fn fold_derived(
    pa: *mut CSiftAggPreagg,
    record: *const SiftDerivedRecord,
    offer: &GranuleOffer<'_>,
    g: u32,
    parts: *const CLivePart,
    count: c_int,
    ng: u64,
) -> Result<bool, SiftError> {
    unsafe {
        let par = &mut *pa;
        let or = offer;
        let rr = &*record;
        let offer_view = or;
        let mut kept;
        let mut bound = or.unmapped();
        if (*par.spec).derived_quals_implied {
            bound = bound.with_preds(&[]);
        } else if !bound.preds().is_empty() && rel_info(par.stored.index.as_ref(), false)?.has_pred {
            let implied = sift_r3_pg_preagg_stored_implied_preds(
                ptr::addr_of!(par.stored).cast(),
                bound.rel().cast(),
                bound.columns(),
                bound.preds(),
            )?;
            if !implied.is_null() {
                kept = bound.keep_preds(|k| !sift_f2e_pg_bms_is_member(k as c_int, implied));
                bound = bound.with_kept(&mut kept);
                pg_bms_free(implied);
            }
        }
        let want_tag = sift_preagg_record_section(Some(&par.stored), record.as_ref(), offer);
        let pb_part_gen = |pb: &CPartBind| -> (u64, u32) {
            if pb.part.is_null() {
                (0, 0)
            } else {
                let h = &*pb.part.cast::<base::CPartHeaderData>();
                (h.part_gen, h.ngranules)
            }
        };
        let (cg, cng) = pb_part_gen(&par.pb);
        let (ag, ang) = pb_part_gen(&par.pb_alt);
        let action = partbind_slot_action(
            par.pb.bound && par.pb.derived,
            par.pb.r#gen,
            cg,
            par.pb.pp.as_ref().map_or(0, |p| p.sec_tag),
            !par.pb.pp.is_null(),
            cng,
            par.pb_alt.bound && par.pb_alt.derived,
            par.pb_alt.r#gen,
            ag,
            par.pb_alt.pp.as_ref().map_or(0, |p| p.sec_tag),
            !par.pb_alt.pp.is_null(),
            ang,
            offer_view.desc().map_or(0, |d| d.part_gen),
            rr.link.derived_gen,
            want_tag,
        );
        if matches!(action, PartBindSlotAction::SwapHitAlt | PartBindSlotAction::SwapAndBind) {
            if par.pcx_alt.is_null() {
                par.pcx_alt = mcxt_create_exact_rs(pg_mcxt_parent(par.pcx).as_ref(), c"sift agg preagg part")?;
            }
            core::mem::swap(&mut par.pb, &mut par.pb_alt);
            core::mem::swap(&mut par.pcx, &mut par.pcx_alt);
        }
        if matches!(action, PartBindSlotAction::SwapAndBind | PartBindSlotAction::BindCur)
            && !preagg_bind_part_inner(pa, &bound, record)?
        {
            note_preagg_fallback(pa, SIFT_PREAGG_FB_PART_BIND_FAILED);
            return Ok(false);
        }
        let pb = &par.pb;
        let pb_ptr = ptr::from_ref(pb);
        if !pb.usable
            || !sift_agg_preagg_preds_answerable(pb_ptr.cast(), &bound)
            || !sift_agg_preagg_quals_safe(pb_ptr.cast(), &bound)?
        {
            note_preagg_fallback(pa, SIFT_PREAGG_FB_PREDS_UNANSWERABLE);
            return Ok(false);
        }
        if pb.residual_fclause_mask != 0 && !sift_agg_preagg_residual_empty(pa.cast(), &*pb_ptr.cast(), offer)? {
            return Ok(false);
        }
        host_mcxt_reset(par.gcx)?;
        let old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(par.gcx);
        let mut cost: CSiftDeltaStats = FromZeros::new_zeroed();
        let fold_res = (|| -> Result<bool, SiftError> {
            let need_live = if !parts.is_null() && count > 0 {
                let chk = fill_live_checks(opt_slice(parts, count as usize), count as usize);
                live_parts_need_overlay(&chk, rr.link.src_gen == SIFT_DERIVED_GLOBAL_GEN)
            } else {
                offer_view.gd().is_some()
                    && par.stored.live
                    && ((offer_view.patch_attnum_bloom() & par.stored.att_bloom) != 0
                        || offer_view.pend_hit()
                        || or.has_dead()
                        || rr.link.src_ndead != 0
                        || (rr.link.flags & SIFT_DERIVED_BATCH_CD) != 0)
            };
            let mut gran;
            if !need_live && (*pb.pp).wire_layout == SIFT_PAG_WIRE_SOA {
                gran = read_soa_gran(pa, pb, &*pb.rel, &bound, g)?;
            } else {
                gran = PreaggSection::new(sift_pg_base::pg::held(pb.rel), &*pb.pp.cast())
                    .granule(pb.cube, g, false, None)?;
            }
            if !need_live && parts.is_null() && offer_view.gd().is_some() && par.stored.live && offer_view.has_patch() {
                cost.ignored += count_unrelated_patch_rows(or.patch_ptr());
            }
            if gran.pruned_all {
                return Ok(true);
            }
            if gran.ncells == 0 {
                note_preagg_fallback(pa, SIFT_PREAGG_FB_EMPTY_CELLS);
                return Ok(false);
            }
            if gran.soa.is_null()
                && !prepare_live(
                    pa,
                    &mut gran,
                    offer,
                    record,
                    sift_pg_base::guard::some_slice(parts, count.max(0) as usize),
                    &mut cost,
                )?
            {
                note_preagg_fallback(pa, SIFT_PREAGG_FB_LIVE_PREPARE_FAILED);
                return Ok(false);
            }
            if !sift_agg_preagg_fold_cells(pa.cast(), &*pb_ptr.cast(), &bound, ptr::addr_of!(gran).cast())? {
                note_preagg_fallback(pa, SIFT_PREAGG_FB_FOLD_FAILED);
                return Ok(false);
            }
            Ok(true)
        })();
        drop(old_mcxt);
        let done = fold_res?;
        if done {
            cost.direct = ng.saturating_sub(cost.granules);
            let st = &mut *par.stats;
            merge_delta_stats(&mut st.coverage, &cost);
            if cost.parts != 0
                && parts.is_null()
                && let Some(d) = offer_view.desc()
            {
                par.last_corrected_gen = d.part_gen;
            }
            stored_scan_inner(&mut par.stored)?;
            let oid = par.stored.index.as_ref().map_or(0, RelFields::oid);
            st.derived_preagg_used = true;
            st.derived_preagg_oid = oid;
            st.derived_preagg_cube = pb.cube as i16;
            st.derived_preagg_cube_set = true;
        }
        Ok(done)
    }
}
