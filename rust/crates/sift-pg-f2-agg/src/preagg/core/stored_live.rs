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
    cd_equal, cd_granule_digest, copy_cstr_to_buf, read_dv_mask64, sift_preagg_record_section,
    stored_granule_why_inner, stored_scan_inner,
};
use super::stored::{merge_delta_stats, note_preagg_fallback};
use super::views::{DvGranRef, LiveGranMapRef, PreaggGranMut, StoredView};
use crate::common::closed;
use crate::map::dpred::sift_r3_pg_preagg_stored_implied_preds;
use crate::preagg::cells::sift_agg_preagg_fold_cells;
use crate::preagg::filter::zone::sift_agg_preagg_residual_empty;
use crate::preagg::live::elem::PriorCdGuard;
use crate::preagg::live::{agg_preagg_live_inner, sift_col_delta_patch_next, sift_col_delta_patches_all};
use crate::preagg::time::sift_agg_preagg_quals_safe;
use core::ffi::CStr;
use core::ffi::{c_int, c_void};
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
use sift_pg_f2_storage::storage::l0::delvec::dv_exports::sift_dv_granule;
use sift_pg_f2_storage::storage::preagg::v2_read::section::PreaggSection;
pub(super) fn fill_live_checks(parts: &[CLivePart]) -> Vec<LivePartCheck> {
    let mut out = Vec::with_capacity(parts.len());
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
fn count_unrelated_patch_rows(patch: Option<LiveGranMapRef<'_>>) -> u64 {
    unsafe {
        let Some(patch) = patch else { return 0 };
        let mut seen = [0u64; SIFT_DV_MASK_WORDS];
        let mut it = FromZeros::new_zeroed();
        sift_col_delta_patches_all(&mut it, patch.raw());
        while let Some(pr) = sift_col_delta_patch_next(&mut it) {
            let r = pr.row_ordinal;
            seen[(r >> 6) as usize] |= 1u64 << (r & 63);
        }
        seen.iter().map(|w| u64::from(w.count_ones())).sum()
    }
}
fn eval_granule_live_cov(
    par: &mut CSiftAggPreagg,
    o: &GranuleOffer<'_>,
    baseline: Option<DvGranRef<'_>>,
    prior_gm: Option<LiveGranMapRef<'_>>,
    has_applied: bool,
    cd_matches: bool,
    dv_diff: bool,
    any_dead_delta: bool,
    gran: PreaggGranMut<'_>,
    base_cells: u32,
    work_cap: Option<&mut u32>,
    cost: &mut CSiftDeltaStats,
) -> Result<(Option<&'static CStr>, bool), SiftError> {
    let rel_patch = (o.patch_attnum_bloom() & par.stored.att_bloom) != 0;
    let cov = sift_derived_classify_leaf(&CSiftDerivedLeafInput {
        pruned: false,
        has_derived: true,
        live_enabled: par.stored.live,
        has_prior_cd: has_applied,
        cd_matches,
        prior_cd_ready: prior_gm.is_some(),
        has_col_delta: rel_patch && (!has_applied || !cd_matches),
        has_dv_delta: if has_applied { dv_diff } else { any_dead_delta },
        baseline_valid: true,
        has_rel_edit: false,
        delta_bounded: true,
    });
    if cov == SIFT_COV_DIRECT {
        if o.has_patch() && !rel_patch {
            cost.ignored += count_unrelated_patch_rows(LiveGranMapRef::from_offer(o));
        }
        return Ok((None, true));
    }
    if cov == SIFT_COV_REFOLD {
        let why = if !cd_matches { Some(c"col_delta_mismatch") } else { Some(c"col_delta_dv_mismatch") };
        return Ok((why, false));
    }
    let reason = agg_preagg_live_inner(par, o, baseline, prior_gm, gran, base_cells, work_cap, cost)?;
    Ok((reason, false))
}
fn dv_gran_matches(
    baseline: Option<DvGranRef<'_>>,
    dead: Option<DvGranRef<'_>>,
    snap: Option<&sift_abi::HostSnap>,
) -> Result<bool, SiftError> {
    let mut bm = [0u64; SIFT_DV_MASK_WORDS];
    let mut dm = [0u64; SIFT_DV_MASK_WORDS];
    let bn = if let Some(baseline) = baseline { read_dv_mask64(baseline.raw(), None, &mut bm)? } else { 0 };
    let dn = if let Some(dead) = dead { read_dv_mask64(dead.raw(), snap, &mut dm)? } else { 0 };
    Ok(dv_masks_equal(u32::from(bn), &bm, u32::from(dn), &dm))
}
fn check_applied_cd_diff(
    stored: StoredView<'_>,
    o: &GranuleOffer<'_>,
    baseline: Option<DvGranRef<'_>>,
    applied: sift_f2_preagg::cd_stamp::CdDigest,
) -> Result<(bool, bool), SiftError> {
    let cur = cd_granule_digest(stored, o, None)?;
    let cd_matches = cd_equal(cur, applied);
    let dv_diff = o.pend_hit() || !dv_gran_matches(baseline, DvGranRef::from_offer_dead(o), o.snap())?;
    Ok((cd_matches, dv_diff))
}
pub(crate) fn prior_cd_for_offer_stored(
    stored: StoredView<'_>,
    o: &GranuleOffer<'_>,
    applied: sift_f2_preagg::cd_stamp::CdDigest,
) -> Result<Option<ptr::NonNull<sift_abi::handles::SiftColDeltaPartMap>>, SiftError> {
    if applied.delta_cut == 0 {
        return Ok(None);
    }
    unsafe {
        let Some(desc) = o.desc() else {
            return Ok(None);
        };
        if o.record().rel.is_null() || o.record().snap.is_null() {
            return Ok(None);
        }
        let plan_ptr: *const CSiftPlanSnapshot =
            pp_plan_cache_get(o.record().rel.cast(), ptr::null_mut(), false, false)?.cast();
        let Some(plan) = crate::views::PlanView::from_optional(plan_ptr.as_ref()) else {
            return Ok(None);
        };
        if !plan.has_tails() || plan.partitions().is_empty() {
            return Ok(None);
        }
        for (k, (tail, part_e)) in plan.tails().iter().zip(plan.partitions().iter()).enumerate() {
            if !tail.has_col_delta {
                continue;
            }
            if let core::ops::ControlFlow::Break(ptr) = plan.try_visit_parts(&*o.record().rel, k, |lp| {
                if lp.part_gen == desc.part_gen {
                    let dg = [
                        applied.h0,
                        applied.h1,
                        applied.delta_cut,
                        plan.manifest_version(),
                        desc.part_gen,
                        o.record().snap as usize as u64,
                        ptr::from_ref(part_e).cast::<c_void>() as usize as u64,
                    ];
                    let u1 = (u64::from(desc.ngranules) << 32) | u64::from(o.g());
                    let p = pp_preagg_cd_prior_granule(
                        o.record().rel.cast(),
                        ptr::from_ref(stored.raw()).cast(),
                        dg.as_ptr().cast(),
                        ptr::from_ref(tail).cast::<c_void>() as usize as u64,
                        u1,
                    )?;
                    return Ok(core::ops::ControlFlow::Break(p.cast()));
                }
                Ok(core::ops::ControlFlow::Continue(()))
            })? {
                return Ok(ptr::NonNull::new(ptr));
            }
        }
        Ok(None)
    }
}
fn adjust_part(
    par: &mut CSiftAggPreagg,
    mut gran: PreaggGranMut<'_>,
    base_cells: u32,
    work_cap: &mut u32,
    p: &CLivePart,
    filter: &GranuleOffer<'_>,
    cost: &mut CSiftDeltaStats,
) -> Result<Option<&'static CStr>, SiftError> {
    unsafe {
        sift_pg_pp_note_stat(100);
        let (desc, rec) = (&*p.desc, &*p.record);
        let has_cd = (rec.link.flags & SIFT_DERIVED_BATCH_CD) != 0;
        let Some(tail_ref) = p.tail.as_ref() else {
            return Ok(None);
        };
        if !has_cd && !tail_ref.has_col_delta && p.pending.is_null() && preagg_dv_current(rec, desc) {
            return Ok(None);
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
        let body = (|| -> Result<Option<&'static CStr>, SiftError> {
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
            let mut reason = None;
            let mut prior: *const c_void = ptr::null();
            if rec.link.src_ndead > 0 {
                prior = part_baseline_inner(par.stored_view(), rec, opt_slice(gdir, desc.ngranules as usize))?
                    .map_or(ptr::null(), |p| p.as_ptr().cast());
                if prior.is_null() {
                    reason = Some(c"baseline_dv_unavailable");
                }
            }
            let cd_sec = if reason.is_none() && has_cd {
                super::source_ledger::load_stored_cd(par.stored_view_mut(), rec)?;
                sift_pg_f2_storage::storage::part::granule_state::GranuleStates::from_section(
                    sift_pg_base::pg::borrow::PgRef::from_raw(par.stored.cd.cast()),
                )
            } else {
                None
            };
            let before = cost.granules;
            for g in 0..desc.ngranules {
                if reason.is_some() {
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
                let baseline =
                    if !prior.is_null() { sift_dv_granule(&*prior.cast(), g).map(|d| DvGranRef::new(d)) } else { None };
                let mut prior_cd: *mut c_void = ptr::null_mut();
                let mut prior_gm = None;
                let (mut has_applied, mut cd_matches, mut dv_diff) = (false, true, false);
                if has_cd {
                    let applied = sift_pg_f2_scope::preagg::api::cd_stamp::stamp_at(cd_sec, g);
                    if !applied.is_zero() {
                        has_applied = true;
                        (cd_matches, dv_diff) = check_applied_cd_diff(par.stored_view(), &o, baseline, applied)?;
                        if !cd_matches || dv_diff {
                            let dg = [
                                applied.h0,
                                applied.h1,
                                applied.delta_cut,
                                p.version,
                                desc.part_gen,
                                o.record().snap as usize as u64,
                                p.entry as usize as u64,
                            ];
                            let u1 = (u64::from(desc.ngranules) << 32) | u64::from(g);
                            prior_cd = pp_preagg_cd_prior_granule(
                                o.record().rel.cast(),
                                ptr::addr_of!(par.stored).cast(),
                                dg.as_ptr().cast(),
                                p.tail as usize as u64,
                                u1,
                            )?
                            .cast();
                            if !prior_cd.is_null() {
                                prior_gm = sift_col_delta_gran_map(prior_cd.cast(), g)
                                    .cast::<crate::preagg::live::CLiveGranMap>()
                                    .as_ref()
                                    .map(|gm| LiveGranMapRef::new(gm));
                            }
                        }
                    }
                }
                let any_dead = o.dead().is_some_and(|d| d.ndead > 0) || baseline.is_some() || o.pend_hit();
                let ev_res = eval_granule_live_cov(
                    par,
                    &o,
                    baseline,
                    prior_gm,
                    has_applied,
                    cd_matches,
                    dv_diff,
                    any_dead,
                    gran.reborrow(),
                    base_cells,
                    Some(work_cap),
                    cost,
                );
                let ev_res = closed(
                    ev_res,
                    PriorCdGuard::from_opt(prior_cd.cast::<sift_abi::handles::SiftColDeltaPartMap>().as_mut()).close(),
                );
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
pub(super) fn prepare_live(
    par: &mut CSiftAggPreagg,
    mut gran: PreaggGranMut<'_>,
    o: &GranuleOffer<'_>,
    rr: &SiftDerivedRecord,
    parts: &[CLivePart],
    cost: &mut CSiftDeltaStats,
) -> Result<bool, SiftError> {
    unsafe {
        sift_pg_pp_note_stat(109);
        let mut reason = None;
        let or = o;
        let offer = or;
        if !parts.is_empty() {
            let (base_cells, mut work_cap) = (gran.ncells, 0u32);
            for p in parts {
                if reason.is_some() {
                    break;
                }
                if rr.link.src_gen != SIFT_DERIVED_GLOBAL_GEN
                    || ((*p.record).link.flags & SIFT_DERIVED_GLOBAL_MEMBER) != 0
                {
                    reason = adjust_part(par, gran.reborrow(), base_cells, &mut work_cap, p, or, cost)?;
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
            let mut baseline = None;
            if rr.link.src_ndead != 0 {
                let bg = if par.stored.granularity != SIFT_PREAGG_GRANULE
                    || (rr.link.flags & (SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_UNSETTLED_DV)) != 0
                {
                    super::source_ledger::GranuleBaseline::Unavailable
                } else {
                    gran_baseline_inner(par.stored_view_mut(), rr, o)?
                };
                let super::source_ledger::GranuleBaseline::Available(bg) = bg else {
                    let (r, why) = stored_granule_why_inner(par.stored_view_mut(), o)?;
                    if r.is_some() {
                        return Ok(true);
                    }
                    note_preagg_fallback(par, why);
                    return Ok(false);
                };
                baseline = bg.map(|g| DvGranRef::new(g.as_ref()));
            }
            let mut prior_cd: *mut c_void = ptr::null_mut();
            let mut prior_gm = None;
            let (mut has_applied, mut cd_matches, mut dv_diff) = (false, true, false);
            if (rr.link.flags & SIFT_DERIVED_BATCH_CD) != 0 {
                let pb = &par.pb;
                let cd = if pb.bound
                    && pb.derived
                    && !pb.part.is_null()
                    && (*pb.part.cast::<base::CPartHeaderData>()).part_gen == rr.link.derived_gen
                {
                    sift_pg_f2_storage::storage::part::granule_state::GranuleStates::from_section(
                        sift_pg_base::pg::borrow::PgRef::from_raw(pb.cd.cast()),
                    )
                } else {
                    stored_cd_inner(par.stored_view_mut(), rr)?
                };
                let applied = sift_pg_f2_scope::preagg::api::cd_stamp::stamp_at(cd, derived_payload_slot(rr, or.g()));
                if !applied.is_zero() {
                    has_applied = true;
                    (cd_matches, dv_diff) = check_applied_cd_diff(par.stored_view(), or, baseline, applied)?;
                    if !cd_matches || dv_diff {
                        prior_cd = prior_cd_for_offer_stored(par.stored_view(), o, applied)?
                            .map_or(ptr::null_mut(), |m| m.as_ptr().cast());
                        if !prior_cd.is_null() {
                            prior_gm = sift_col_delta_gran_map(prior_cd.cast(), or.g())
                                .cast::<crate::preagg::live::CLiveGranMap>()
                                .as_ref()
                                .map(|gm| LiveGranMapRef::new(gm));
                        }
                    }
                }
            }
            let ncells = gran.ncells;
            let ev_res = eval_granule_live_cov(
                par,
                o,
                baseline,
                prior_gm,
                has_applied,
                cd_matches,
                dv_diff,
                or.has_dead() || or.pend_hit() || baseline.is_some(),
                gran,
                ncells,
                None,
                cost,
            );
            let ev_res = closed(
                ev_res,
                PriorCdGuard::from_opt(prior_cd.cast::<sift_abi::handles::SiftColDeltaPartMap>().as_mut()).close(),
            );
            let (ev_reason, direct) = ev_res?;
            if direct {
                return Ok(true);
            }
            reason = ev_reason;
            if reason.is_none() {
                cost.parts =
                    u64::from(cost.granules != 0 && offer.desc().is_some_and(|d| par.last_corrected_gen != d.part_gen));
            }
        }
        if let Some(reason) = reason {
            let bytes = reason.to_bytes();
            copy_cstr_to_buf(&mut (*par.stats).coverage.reason, bytes);
            return Ok(false);
        }
        Ok(true)
    }
}
pub(super) fn fold_derived(
    par: &mut CSiftAggPreagg,
    rr: &SiftDerivedRecord,
    offer: &GranuleOffer<'_>,
    g: u32,
    parts: &[CLivePart],
    ng: u64,
) -> Result<bool, SiftError> {
    unsafe {
        let pa = ptr::from_mut(par);
        let or = offer;

        let offer_view = or;
        let mut kept;
        let mut bound = or.unmapped();
        if (*par.spec).derived_quals_implied {
            bound = bound.with_preds(&[]);
        } else if !bound.preds().is_empty() && rel_info(par.stored.index.as_ref(), false)?.has_pred {
            let implied = sift_r3_pg_preagg_stored_implied_preds(
                ptr::addr_of!(par.stored).cast(),
                bound.record().rel.cast(),
                bound.columns(),
                bound.preds(),
            )?;
            if !implied.is_null() {
                kept = bound.keep_preds(|k| !sift_f2e_pg_bms_is_member(k as c_int, implied));
                bound = bound.with_kept(&mut kept);
                pg_bms_free(implied);
            }
        }
        let want_tag = sift_preagg_record_section(Some(&par.stored), Some(rr), offer);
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
                par.pcx_alt = mcxt_create_exact_rs(pg_mcxt_parent(par.pcx).as_ref(), c"sift agg preagg part")?.as_ptr();
            }
            core::mem::swap(&mut par.pb, &mut par.pb_alt);
            core::mem::swap(&mut par.pcx, &mut par.pcx_alt);
        }
        if matches!(action, PartBindSlotAction::SwapAndBind | PartBindSlotAction::BindCur)
            && !preagg_bind_part_inner(par, &bound, Some(rr))?
        {
            note_preagg_fallback(par, SIFT_PREAGG_FB_PART_BIND_FAILED);
            return Ok(false);
        }
        let pb = &par.pb;
        let cube = pb.cube;
        if !pb.usable || !sift_agg_preagg_preds_answerable(pb, &bound) || !sift_agg_preagg_quals_safe(pb, &bound)? {
            note_preagg_fallback(par, SIFT_PREAGG_FB_PREDS_UNANSWERABLE);
            return Ok(false);
        }
        if pb.residual_fclause_mask != 0 && !sift_agg_preagg_residual_empty(par, offer)? {
            return Ok(false);
        }
        host_mcxt_reset(par.gcx)?;
        let old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(par.gcx);
        let mut cost: CSiftDeltaStats = FromZeros::new_zeroed();
        let fold_res = (|| -> Result<bool, SiftError> {
            let need_live = if !parts.is_empty() {
                let chk = fill_live_checks(parts);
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
            if !need_live && (*par.pb.pp).wire_layout == SIFT_PAG_WIRE_SOA {
                gran = read_soa_gran(par, &*par.pb.rel, &bound, g)?;
            } else {
                gran = PreaggSection::new(sift_pg_base::pg::held(par.pb.rel), &*par.pb.pp.cast())
                    .granule(cube, g, false, None)?;
            }
            if !need_live && parts.is_empty() && offer_view.gd().is_some() && par.stored.live && offer_view.has_patch()
            {
                cost.ignored += count_unrelated_patch_rows(LiveGranMapRef::from_offer(or));
            }
            if gran.pruned_all {
                return Ok(true);
            }
            if gran.ncells == 0 {
                note_preagg_fallback(par, SIFT_PREAGG_FB_EMPTY_CELLS);
                return Ok(false);
            }
            if gran.soa.is_null() && !prepare_live(par, PreaggGranMut::new(&mut gran), offer, rr, parts, &mut cost)? {
                note_preagg_fallback(par, SIFT_PREAGG_FB_LIVE_PREPARE_FAILED);
                return Ok(false);
            }
            if !sift_agg_preagg_fold_cells(
                &*pa.cast(),
                &*ptr::from_ref(&par.pb).cast(),
                &bound,
                super::views::PreaggGranRef::new(&gran),
                0,
            )? {
                note_preagg_fallback(par, SIFT_PREAGG_FB_FOLD_FAILED);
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
                && parts.is_empty()
                && let Some(d) = offer_view.desc()
            {
                par.last_corrected_gen = d.part_gen;
            }
            stored_scan_inner(&mut par.stored)?;
            let oid = par.stored.index.as_ref().map_or(0, RelFields::oid);
            st.derived_preagg_used = true;
            st.derived_preagg_oid = oid;
            st.derived_preagg_cube = cube as i16;
            st.derived_preagg_cube_set = true;
        }
        Ok(done)
    }
}
