use super::abi::{
    CLivePart, CPartBind, CSiftAggPreagg, CSiftDerivedLeafInput, CSiftPlanSnapshot,
    CSiftPreaggGran, SIFT_COV_DIRECT, SIFT_COV_REFOLD, SIFT_DERIVED_BATCH_CD,
    SIFT_DERIVED_GLOBAL_GEN, SIFT_DERIVED_GLOBAL_MEMBER, SIFT_DERIVED_GRANULE_PAYLOAD,
    SIFT_DERIVED_UNSETTLED_DV, SIFT_PAG_WIRE_SOA, SIFT_PREAGG_FB_EMPTY_CELLS,
    SIFT_PREAGG_FB_FOLD_FAILED, SIFT_PREAGG_FB_LIVE_PREPARE_FAILED, SIFT_PREAGG_FB_NONE,
    SIFT_PREAGG_FB_PART_BIND_FAILED, SIFT_PREAGG_FB_PREDS_UNANSWERABLE, SIFT_PREAGG_GRANULE,
};
use super::host::{
    has_err, pg_alloc_cur, pg_bms_free, pg_mcxt_create_exact, pg_mcxt_parent,
    pg_rel_info, pp_delta_changes, pp_delta_close, pp_delta_open, pp_f2_pin_dv_granule,
    pp_f2_pin_hold, pp_plan_cache_get, pp_preagg_cd_prior_granule, pp_preagg_gran_read,
    sift_derived_classify_leaf, sift_f2_pin_unhold, sift_f2e_pg_bms_is_member,
    sift_host_check_interrupts, sift_pg_pp_note_stat,
};
use super::preagg_bind_part_inner;
use super::pred::sift_agg_preagg_preds_answerable;
use super::source::{derived_payload_slot, preagg_dv_current};
use super::source_ledger::{gran_baseline_inner, part_baseline_inner, stored_cd_inner};
use super::source_live::{
    cd_equal, cd_granule_digest, cd_is_zero, cd_slot_digest, copy_cstr_to_buf,
    sift_preagg_record_section, stored_granule_why_inner, stored_scan_inner,
};
use super::stored::{merge_delta_stats, note_preagg_fallback};
use crate::common::sift_host_pg_mcxt_reset;
use crate::preagg::cells::sift_agg_preagg_fold_cells;
use crate::preagg::elem_month::CSiftF2GranOffer;
use crate::preagg::filter::zone::sift_agg_preagg_residual_empty;
use crate::preagg::live::{
    agg_preagg_live_inner, sift_col_delta_patch_next, sift_col_delta_patches_all,
};
use crate::preagg::soa::{SoaReadSpecScratch, sift_agg_preagg_build_read_spec};
use crate::preagg::time::sift_agg_preagg_quals_safe;
use crate::source::pred::CSiftPredSet;
use crate::source::qual_dim::sift_r3_rs_preagg_stored_implied_preds;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftErrBuf;
use sift_abi::format::SIFT_DV_MASK_WORDS;
use sift_f2_agg::preagg::source_rank::{
    LivePartCheck, PartBindSlotAction, dv_masks_equal, live_parts_need_overlay,
    partbind_slot_action,
};
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftDeltaStats;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_storage::manifest::col_delta_overlay::iter::{
    sift_col_delta_gran_map, sift_rs_col_delta_part_map_free,
};
use sift_pg_f2_storage::storage::abi::base;
use sift_pg_f2_storage::storage::compact::exec::CSiftDvGran;
use sift_pg_f2_storage::storage::l0::delvec::dv_exports::{sift_dv_granule, sift_r3_dv_mask64};
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColPred, SiftZone};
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
                has_col_delta: !p.tail.is_null() && (*p.tail).has_col_delta,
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
            if p.is_null() {
                break;
            }
            let r = (*p).row_ordinal;
            seen[(r >> 6) as usize] |= 1u64 << (r & 63);
        }
        seen.iter().map(|w| u64::from(w.count_ones())).sum()
    }
}
unsafe fn eval_granule_live_cov(
    pa: *mut CSiftAggPreagg,
    o: *const CSiftF2GranOffer,
    baseline: *const c_void,
    prior_gm: *const c_void,
    has_applied: bool,
    cd_matches: bool,
    dv_diff: bool,
    any_dead_delta: bool,
    gran: *mut CSiftPreaggGran,
    base_cells: u32,
    work_cap: *mut u32,
    cost: *mut CSiftDeltaStats,
    direct_out: &mut bool,
    err: &mut SiftErrBuf,
) -> *const c_char {
    unsafe {
        let rel_patch = !(*o).patch.is_null()
            && ((*(*o).patch.cast::<crate::preagg::live::CLiveGranMap>()).attnum_bloom
                & (*pa).stored.att_bloom)
                != 0;
        let cov = sift_derived_classify_leaf(&CSiftDerivedLeafInput {
            pruned: false,
            has_derived: true,
            live_enabled: (*pa).stored.live,
            has_prior_cd: has_applied,
            cd_matches,
            prior_cd_ready: !prior_gm.is_null(),
            has_col_delta: rel_patch && (!has_applied || !cd_matches),
            has_dv_delta: if has_applied { dv_diff } else { any_dead_delta },
            baseline_valid: true,
            has_rel_edit: false,
            delta_bounded: true,
        });
        *direct_out = cov == SIFT_COV_DIRECT;
        if *direct_out {
            if !(*o).patch.is_null() && !rel_patch && !cost.is_null() {
                (*cost).ignored += count_unrelated_patch_rows((*o).patch.cast());
            }
            return ptr::null();
        }
        if cov == SIFT_COV_REFOLD {
            return if !cd_matches {
                c"col_delta_mismatch".as_ptr()
            } else {
                c"col_delta_dv_mismatch".as_ptr()
            };
        }
        agg_preagg_live_inner(
            pa.cast(),
            o,
            baseline,
            prior_gm.cast(),
            gran.cast(),
            base_cells,
            work_cap,
            cost.cast(),
            err,
        )
    }
}
unsafe fn dv_gran_matches(
    baseline: *const c_void,
    dead: *const c_void,
    snap: *mut sift_abi::HostSnap,
    err: *mut SiftErrBuf,
) -> bool {
    let mut bm = [0u64; SIFT_DV_MASK_WORDS];
    let mut dm = [0u64; SIFT_DV_MASK_WORDS];
    let (mut bn, mut dn) = (0u16, 0u16);
    unsafe {
        if !baseline.is_null() {
            sift_r3_dv_mask64(
                baseline.cast(),
                ptr::null_mut(),
                bm.as_mut_ptr(),
                &mut bn,
                err,
            );
            return_on_error!(err, false);
        }
        if !dead.is_null() {
            sift_r3_dv_mask64(dead.cast(), snap, dm.as_mut_ptr(), &mut dn, err);
            return_on_error!(err, false);
        }
    }
    dv_masks_equal(u32::from(bn), &bm, u32::from(dn), &dm)
}
pub(crate) unsafe fn prior_cd_for_offer_stored(
    stored: *const super::abi::CSiftPreaggStored,
    o: *const CSiftF2GranOffer,
    applied: [u64; 3],
    err: *mut SiftErrBuf,
) -> *mut sift_abi::handles::SiftColDeltaPartMap {
    if applied[2] == 0 || stored.is_null() {
        return ptr::null_mut();
    }
    unsafe {
        let Some(offer) = crate::views::OfferView::from_raw(o) else {
            return ptr::null_mut();
        };
        let Some(desc) = offer.desc() else {
            return ptr::null_mut();
        };
        if offer.rel().is_null() || offer.snap().is_null() {
            return ptr::null_mut();
        }
        let mut plan_ptr: *const CSiftPlanSnapshot = ptr::null();
        {
            if let Some(__p) =
                pp_plan_cache_get(offer.rel().cast(), ptr::null_mut(), (0) != 0, (0) != 0, err)
            {
                *(ptr::addr_of_mut!(plan_ptr)).cast::<*const u8>() = __p;
                true
            } else {
                false
            }
        };
        if has_err(err) {
            return ptr::null_mut();
        }
        let Some(plan) = crate::views::PlanView::from_raw(plan_ptr) else {
            return ptr::null_mut();
        };
        if !plan.has_tails() || plan.partlists().is_empty() || plan.partitions().is_empty() {
            return ptr::null_mut();
        }
        for (k, (tail, part_e)) in plan
            .tails()
            .iter()
            .zip(plan.partitions().iter())
            .enumerate()
        {
            if !tail.has_col_delta {
                continue;
            }
            for lp in plan.part_descs(k) {
                if lp.part_gen == desc.part_gen {
                    let mut out: *mut sift_abi::handles::SiftColDeltaPartMap = ptr::null_mut();
                    let dg = [
                        applied[0],
                        applied[1],
                        applied[2],
                        plan.manifest_version(),
                        desc.part_gen,
                        (offer.snap()) as usize as u64,
                        (ptr::from_ref(part_e).cast::<c_void>()) as usize as u64,
                    ];
                    let u1 = (u64::from(desc.ngranules) << 32) | u64::from(offer.g());
                    {
                        if let Some(__p) = pp_preagg_cd_prior_granule(
                            offer.rel().cast(),
                            stored.cast_mut().cast(),
                            dg.as_ptr().cast_mut().cast(),
                            (core::ptr::from_ref(tail).cast_mut().cast::<c_void>()) as usize as u64,
                            u1,
                            err,
                        ) {
                            *(ptr::addr_of_mut!(out)).cast::<*mut u8>() = __p;
                            true
                        } else {
                            false
                        }
                    };
                    return if has_err(err) { ptr::null_mut() } else { out };
                }
            }
        }
        ptr::null_mut()
    }
}
pub(super) unsafe fn prior_cd_for_offer(
    pa: *const CSiftAggPreagg,
    o: *const CSiftF2GranOffer,
    applied: [u64; 3],
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe { prior_cd_for_offer_stored(ptr::addr_of!((*pa).stored), o, applied, err).cast() }
}
unsafe fn adjust_part(
    pa: *mut CSiftAggPreagg,
    gran: *mut CSiftPreaggGran,
    base_cells: u32,
    work_cap: &mut u32,
    p: &CLivePart,
    filter: &CSiftF2GranOffer,
    cost: *mut CSiftDeltaStats,
    err: *mut SiftErrBuf,
) -> *const c_char {
    unsafe {
        sift_pg_pp_note_stat(100);
        let (desc, rec) = (&*p.desc, &*p.record);
        let has_cd = (rec.link.flags & SIFT_DERIVED_BATCH_CD) != 0;
        if p.tail.is_null()
            || (!has_cd
                && !(*p.tail).has_col_delta
                && p.pending.is_null()
                && preagg_dv_current(rec, desc))
        {
            return ptr::null();
        }
        let mut o = *filter;
        let part_id = ptr::read_unaligned(p.entry.cast::<u32>());
        let mut pin: *mut c_void = ptr::null_mut();
        let mut part: *const c_void = ptr::null();
        let mut gdir: *const sift_abi::ffi::CSiftGranuleDesc = ptr::null();
        pp_f2_pin_hold(
            o.rel.cast(),
            p.desc.cast_mut().cast(),
            (u64::from(part_id)) as u32,
            (ptr::addr_of_mut!(pin)).cast(),
            (ptr::addr_of_mut!(part)).cast(),
            (ptr::addr_of_mut!(gdir) as usize as u64) as usize as *mut *const u8,
            err,
        );
        return_on_error!(err, ptr::null());
        o.part = part.cast();
        o.desc = p.desc.cast();
        o.px = p.pending.cast();
        let mut reader = [ptr::null_mut::<c_void>(); 3]; // SiftDeltaReader: snapshot@0, source@8
        reader[0] = (o.snap).cast();
        let mut xc = [0u8; 536];
        if (*p.tail).has_col_delta {
            (crate::host().sift_xid_cache_init)(xc.as_mut_ptr().cast(), o.snap);
            reader[1] = xc.as_mut_ptr().cast();
            pp_delta_open(
                reader.as_mut_ptr().cast(),
                o.rel.cast(),
                p.entry.cast_mut().cast(),
                p.tail.cast_mut().cast(),
                p.version,
                (part.cast_mut()) as usize as u64,
                err,
            );
        }
        let mut reason: *const c_char = ptr::null();
        let mut prior: *const c_void = ptr::null();
        if !has_err(err) && rec.link.src_ndead > 0 {
            prior = part_baseline_inner(&(*pa).stored, p.record, gdir.cast(), desc.ngranules, err);
            if !has_err(err) && prior.is_null() {
                reason = c"baseline_dv_unavailable".as_ptr();
            }
        }
        let mut cd_sec: *const c_void = ptr::null();
        if !has_err(err) && reason.is_null() && has_cd {
            cd_sec = stored_cd_inner(&mut (*pa).stored, p.record, err);
        }
        let (before, mut g) = ((*cost).granules, 0u32);
        while !has_err(err) && reason.is_null() && g < desc.ngranules {
            sift_host_check_interrupts(err);
            if has_err(err) {
                break;
            }
            o.g = g;
            o.gd = gdir.add(g as usize).cast();
            let mut patch: *const c_void = ptr::null();
            {
                if let Some(__p) = pp_delta_changes(reader.as_mut_ptr().cast(), u64::from(g), err) {
                    *(ptr::addr_of_mut!(patch)).cast::<*const u8>() = __p;
                    true
                } else {
                    false
                }
            };
            if has_err(err) {
                break;
            }
            o.patch = patch;
            let mut dead: *const c_void = ptr::null();
            o.pend_hit = pp_f2_pin_dv_granule(
                o.rel.cast(),
                pin.cast(),
                o.px.cast_mut().cast(),
                u64::from(g),
                u64::from(!o.patch.is_null()),
                (ptr::addr_of_mut!(dead)).cast(),
                err,
            );
            o.dead = dead;
            if has_err(err) {
                break;
            }
            let baseline = if !prior.is_null() {
                sift_dv_granule(prior.cast(), g).cast()
            } else {
                ptr::null()
            };
            let mut prior_cd: *mut c_void = ptr::null_mut();
            let mut prior_gm: *const c_void = ptr::null();
            let (mut has_applied, mut cd_matches, mut dv_diff) = (false, true, false);
            if has_cd {
                let applied = cd_slot_digest(cd_sec.cast(), g);
                if !cd_is_zero(applied) {
                    let cur = cd_granule_digest(
                        o.patch.cast(),
                        (*pa).stored.att_bloom,
                        (*pa).stored.inputs.cast(),
                        (*pa).stored.binding.store.cast(),
                        &mut *err,
                    );
                    if has_err(err) {
                        break;
                    }
                    has_applied = true;
                    cd_matches = cd_equal(cur, applied);
                    dv_diff = o.pend_hit || !dv_gran_matches(baseline, o.dead, o.snap, err);
                    if has_err(err) {
                        break;
                    }
                    if !cd_matches || dv_diff {
                        let dg = [
                            applied[0],
                            applied[1],
                            applied[2],
                            p.version,
                            desc.part_gen,
                            (o.snap) as usize as u64,
                            (p.entry.cast_mut()) as usize as u64,
                        ];
                        let u1 = (u64::from(desc.ngranules) << 32) | u64::from(g);
                        {
                            if let Some(__p) = pp_preagg_cd_prior_granule(
                                o.rel.cast(),
                                ptr::addr_of_mut!((*pa).stored).cast(),
                                dg.as_ptr().cast_mut().cast(),
                                (p.tail.cast_mut().cast::<c_void>()) as usize as u64,
                                u1,
                                err,
                            ) {
                                *(ptr::addr_of_mut!(prior_cd)).cast::<*mut u8>() = __p;
                                true
                            } else {
                                false
                            }
                        };
                        if has_err(err) {
                            break;
                        }
                        if !prior_cd.is_null() {
                            prior_gm = sift_col_delta_gran_map(prior_cd.cast(), g).cast();
                        }
                    }
                }
            }
            let any_dead = (!o.dead.is_null() && (*o.dead.cast::<CSiftDvGran>()).ndead > 0)
                || !baseline.is_null()
                || o.pend_hit;
            let mut direct = false;
            reason = eval_granule_live_cov(
                pa,
                &o,
                baseline,
                prior_gm,
                has_applied,
                cd_matches,
                dv_diff,
                any_dead,
                gran,
                base_cells,
                work_cap,
                cost,
                &mut direct,
                &mut *err,
            );
            if !prior_cd.is_null() {
                let mut fe = SiftErrBuf::default();
                sift_rs_col_delta_part_map_free(prior_cd.cast(), &mut fe);
            }
            g += 1;
        }
        let mut ce = SiftErrBuf::default();
        pp_delta_close(reader.as_mut_ptr().cast(), &mut ce);
        sift_f2_pin_unhold(pin.cast());
        if before != (*cost).granules {
            (*cost).parts += 1;
        }
        reason
    }
}
pub(super) unsafe fn prepare_live(
    pa: *mut CSiftAggPreagg,
    gran: &mut CSiftPreaggGran,
    o: *const CSiftF2GranOffer,
    record: *const SiftDerivedRecord,
    parts: *const CLivePart,
    count: c_int,
    cost: &mut CSiftDeltaStats,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        sift_pg_pp_note_stat(109);
        let mut reason: *const c_char = ptr::null();
        let (rr, or) = (&*record, &*o);
        if !parts.is_null() {
            let (base_cells, mut work_cap) = ((*gran).ncells, 0u32);
            for i in 0..(count.max(0) as usize) {
                if !reason.is_null() || has_err(err) {
                    break;
                }
                let p = &*parts.add(i);
                if rr.link.src_gen != SIFT_DERIVED_GLOBAL_GEN
                    || ((*p.record).link.flags & SIFT_DERIVED_GLOBAL_MEMBER) != 0
                {
                    reason = adjust_part(pa, gran, base_cells, &mut work_cap, p, &*(o), cost, err);
                }
            }
        } else if !or.gd.is_null()
            && (*pa).stored.live
            && ((!or.patch.is_null()
                && ((*or.patch.cast::<crate::preagg::live::CLiveGranMap>()).attnum_bloom
                    & (*pa).stored.att_bloom)
                    != 0)
                || or.pend_hit
                || !or.dead.is_null()
                || rr.link.src_ndead != 0
                || (rr.link.flags & SIFT_DERIVED_BATCH_CD) != 0)
        {
            let mut baseline: *const c_void = ptr::null();
            if rr.link.src_ndead != 0 {
                let bg = if (*pa).stored.granularity != SIFT_PREAGG_GRANULE
                    || (rr.link.flags & (SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_UNSETTLED_DV))
                        != 0
                {
                    None
                } else {
                    gran_baseline_inner(&mut (*pa).stored, record, o, err)
                };
                return_on_error!(err, false);
                let Some(bg) = bg else {
                    let mut why = SIFT_PREAGG_FB_NONE;
                    let r = stored_granule_why_inner(&mut (*pa).stored, o, &mut why, err);
                    return_on_error!(err, false);
                    if !r.is_null() {
                        return true;
                    }
                    note_preagg_fallback(pa, why);
                    return false;
                };
                baseline = bg;
            }
            let mut prior_cd: *mut c_void = ptr::null_mut();
            let mut prior_gm: *const c_void = ptr::null();
            let (mut has_applied, mut cd_matches, mut dv_diff) = (false, true, false);
            if (rr.link.flags & SIFT_DERIVED_BATCH_CD) != 0 {
                let pb = &(*pa).pb;
                let cd = if pb.bound
                    && pb.derived
                    && !pb.part.is_null()
                    && (*pb.part.cast::<base::CPartHeaderData>()).part_gen == rr.link.derived_gen
                {
                    pb.cd
                } else {
                    stored_cd_inner(&mut (*pa).stored, record, err)
                };
                return_on_error!(err, false);
                let applied = cd_slot_digest(cd.cast(), derived_payload_slot(rr, or.g));
                if !cd_is_zero(applied) {
                    let cur = cd_granule_digest(
                        or.patch.cast(),
                        (*pa).stored.att_bloom,
                        (*pa).stored.inputs.cast(),
                        (*pa).stored.binding.store.cast(),
                        &mut *err,
                    );
                    return_on_error!(err, false);
                    has_applied = true;
                    cd_matches = cd_equal(cur, applied);
                    dv_diff = or.pend_hit || !dv_gran_matches(baseline, or.dead, or.snap, err);
                    return_on_error!(err, false);
                    if !cd_matches || dv_diff {
                        prior_cd = prior_cd_for_offer(pa, o, applied, err);
                        return_on_error!(err, false);
                        if !prior_cd.is_null() {
                            prior_gm = sift_col_delta_gran_map(prior_cd.cast(), or.g).cast();
                        }
                    }
                }
            }
            let mut direct = false;
            reason = eval_granule_live_cov(
                pa,
                o,
                baseline,
                prior_gm,
                has_applied,
                cd_matches,
                dv_diff,
                !or.dead.is_null() || or.pend_hit || !baseline.is_null(),
                gran,
                (*gran).ncells,
                ptr::null_mut(),
                cost,
                &mut direct,
                &mut *err,
            );
            if !prior_cd.is_null() {
                let mut fe = SiftErrBuf::default();
                sift_rs_col_delta_part_map_free(prior_cd.cast(), &mut fe);
            }
            return_on_error!(err, false);
            if direct {
                return true;
            }
            if reason.is_null() {
                (*cost).parts = u64::from(
                    (*cost).granules != 0
                        && or
                            .desc
                            .as_ref()
                            .is_some_and(|d| (*pa).last_corrected_gen != d.part_gen),
                );
            }
        }
        return_on_error!(err, false);
        if !reason.is_null() {
            let bytes = core::ffi::CStr::from_ptr(reason).to_bytes();
            copy_cstr_to_buf(&mut (*(*pa).stats).coverage.reason, bytes);
            return false;
        }
        true
    }
}
pub(super) unsafe fn fold_derived(
    pa: *mut CSiftAggPreagg,
    record: *const SiftDerivedRecord,
    offer: *const CSiftF2GranOffer,
    g: u32,
    parts: *const CLivePart,
    count: c_int,
    ng: u64,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let par = &mut *pa;
        let mut bound = *offer;
        bound.phys = ptr::null();
        if (*par.spec).derived_quals_implied {
            bound.npreds = 0;
        } else if bound.npreds > 0 && pg_rel_info(par.stored.index, false, err).has_pred {
            return_on_error!(err, false);
            let mut implied = ptr::null_mut();
            sift_r3_rs_preagg_stored_implied_preds(
                ptr::addr_of!(par.stored).cast(),
                bound.rel.cast(),
                bound.schema.cast(),
                bound.preds.cast(),
                bound.npreds,
                &mut implied,
                &mut *err,
            );
            return_on_error!(err, false);
            if !implied.is_null() {
                let np = bound.npreds as usize;
                let kept = pg_alloc_cur(np * size_of::<SiftColPred>(), false).cast::<SiftColPred>();
                let kept_ps = if !bound.psets.is_null() {
                    pg_alloc_cur(np * size_of::<CSiftPredSet>(), false).cast::<CSiftPredSet>()
                } else {
                    ptr::null_mut()
                };
                let kept_dec = if !bound.decided.is_null() {
                    pg_alloc_cur(np, false).cast::<bool>()
                } else {
                    ptr::null_mut()
                };
                let kept_z = if !bound.zones.is_null() {
                    pg_alloc_cur(np * size_of::<*const SiftZone>(), false).cast::<*const SiftZone>()
                } else {
                    ptr::null_mut()
                };
                let kept_exc = if !bound.exceptions.is_null() {
                    pg_alloc_cur(np, false).cast::<bool>()
                } else {
                    ptr::null_mut()
                };
                let mut nkept = 0usize;
                for k in 0..np {
                    if !sift_f2e_pg_bms_is_member(k as i32, implied) {
                        *kept.add(nkept) = *bound.preds.add(k);
                        if !kept_ps.is_null() {
                            *kept_ps.add(nkept) = *bound.psets.cast::<CSiftPredSet>().add(k);
                        }
                        if !kept_dec.is_null() {
                            *kept_dec.add(nkept) = *bound.decided.add(k);
                        }
                        if !kept_z.is_null() {
                            *kept_z.add(nkept) = *bound.zones.add(k);
                        }
                        if !kept_exc.is_null() {
                            *kept_exc.add(nkept) = *bound.exceptions.add(k);
                        }
                        nkept += 1;
                    }
                }
                bound.preds = kept;
                bound.psets = kept_ps.cast();
                bound.decided = kept_dec;
                bound.zones = kept_z;
                bound.exceptions = kept_exc;
                bound.npreds = nkept as i32;
                pg_bms_free(implied);
            }
        }
        return_on_error!(err, false);
        let want_tag = sift_preagg_record_section(&par.stored, record, offer);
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
            if !par.pb.pp.is_null() {
                (*par.pb.pp).sec_tag
            } else {
                0
            },
            !par.pb.pp.is_null(),
            cng,
            par.pb_alt.bound && par.pb_alt.derived,
            par.pb_alt.r#gen,
            ag,
            if !par.pb_alt.pp.is_null() {
                (*par.pb_alt.pp).sec_tag
            } else {
                0
            },
            !par.pb_alt.pp.is_null(),
            ang,
            (*offer).desc.as_ref().map_or(0, |d| d.part_gen),
            (*record).link.derived_gen,
            want_tag,
        );
        if matches!(
            action,
            PartBindSlotAction::SwapHitAlt | PartBindSlotAction::SwapAndBind
        ) {
            if par.pcx_alt.is_null() {
                par.pcx_alt = pg_mcxt_create_exact(
                    pg_mcxt_parent(par.pcx),
                    c"sift agg preagg part".as_ptr(),
                    &mut *err,
                );
                return_on_error!(err, false);
            }
            core::mem::swap(&mut par.pb, &mut par.pb_alt);
            core::mem::swap(&mut par.pcx, &mut par.pcx_alt);
        }
        if matches!(
            action,
            PartBindSlotAction::SwapAndBind | PartBindSlotAction::BindCur
        ) && (!preagg_bind_part_inner(pa, &bound, record, err) || has_err(err))
        {
            if !has_err(err) {
                note_preagg_fallback(pa, SIFT_PREAGG_FB_PART_BIND_FAILED);
            }
            return false;
        }
        let pb_ptr: *const CPartBind = &par.pb;
        if !(*pb_ptr).usable
            || !sift_agg_preagg_preds_answerable(pb_ptr.cast(), &bound)
            || !sift_agg_preagg_quals_safe(pb_ptr.cast(), &bound)
        {
            note_preagg_fallback(pa, SIFT_PREAGG_FB_PREDS_UNANSWERABLE);
            return false;
        }
        if (*pb_ptr).residual_fclause_mask != 0
            && !sift_agg_preagg_residual_empty(pa.cast(), pb_ptr.cast(), offer)
        {
            return false;
        }
        sift_host_pg_mcxt_reset(par.gcx, err);
        return_on_error!(err, false);
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(par.gcx);
        let need_live = if !parts.is_null() && count > 0 {
            let chk = fill_live_checks(opt_slice(parts, count as usize), count as usize);
            live_parts_need_overlay(&chk, (*record).link.src_gen == SIFT_DERIVED_GLOBAL_GEN)
        } else {
            !(*offer).gd.is_null()
                && par.stored.live
                && ((!(*offer).patch.is_null()
                    && ((*(*offer).patch.cast::<crate::preagg::live::CLiveGranMap>())
                        .attnum_bloom
                        & par.stored.att_bloom)
                        != 0)
                    || (*offer).pend_hit
                    || !(*offer).dead.is_null()
                    || (*record).link.src_ndead != 0
                    || ((*record).link.flags & SIFT_DERIVED_BATCH_CD) != 0)
        };
        let mut gran = CSiftPreaggGran::default();
        if !need_live && (*(*pb_ptr).pp).wire_layout == SIFT_PAG_WIRE_SOA {
            let mut rspec = [0u8; 840];
            let mut rscratch = SoaReadSpecScratch::default();
            sift_agg_preagg_build_read_spec(
                pa.cast(),
                pb_ptr.cast(),
                &bound,
                true,
                rspec.as_mut_ptr().cast(),
                &mut rscratch,
            );
            pp_preagg_gran_read(
                (*pb_ptr).rel.cast(),
                (*pb_ptr).pp.cast_mut().cast(),
                rspec.as_mut_ptr().cast(),
                ptr::addr_of_mut!(gran).cast(),
                0,
                (((*pb_ptr).cube as u64) << 32) | u64::from(g),
                err,
            );
        } else {
            pp_preagg_gran_read(
                (*pb_ptr).rel.cast(),
                (*pb_ptr).pp.cast_mut().cast(),
                ptr::null_mut(),
                ptr::addr_of_mut!(gran).cast(),
                2,
                (((*pb_ptr).cube as u64) << 32) | u64::from(g),
                err,
            );
        }
        let mut cost: CSiftDeltaStats = FromZeros::new_zeroed();
        if !need_live
            && parts.is_null()
            && !(*offer).gd.is_null()
            && par.stored.live
            && !(*offer).patch.is_null()
        {
            cost.ignored += count_unrelated_patch_rows((*offer).patch.cast());
        }
        let done = if has_err(err) {
            false
        } else if gran.pruned_all {
            true
        } else if gran.ncells == 0 {
            note_preagg_fallback(pa, SIFT_PREAGG_FB_EMPTY_CELLS);
            false
        } else if gran.soa.is_null()
            && !prepare_live(pa, &mut gran, offer, record, parts, count, &mut cost, err)
        {
            if !has_err(err) {
                note_preagg_fallback(pa, SIFT_PREAGG_FB_LIVE_PREPARE_FAILED);
            }
            false
        } else if has_err(err) {
            false
        } else if !sift_agg_preagg_fold_cells(
            pa.cast(),
            pb_ptr.cast(),
            &bound,
            ptr::addr_of!(gran).cast(),
        ) {
            note_preagg_fallback(pa, SIFT_PREAGG_FB_FOLD_FAILED);
            false
        } else {
            true
        };
        drop(_old_mcxt);
        if done && !has_err(err) {
            cost.direct = ng.saturating_sub(cost.granules);
            let st = &mut *par.stats;
            merge_delta_stats(&mut st.coverage, &cost);
            if cost.parts != 0 && parts.is_null() {
                if let Some(d) = (*offer).desc.as_ref() {
                    par.last_corrected_gen = d.part_gen;
                }
            }
            stored_scan_inner(&mut par.stored, err);
            if !has_err(err) {
                let oid = pg_rel_info(par.stored.index, false, err).oid;
                st.derived_preagg_used = true;
                st.derived_preagg_oid = oid;
                st.derived_preagg_cube = (*pb_ptr).cube as i16;
                st.derived_preagg_cube_set = true;
            }
        }
        done && !has_err(err)
    }
}
