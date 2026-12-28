use super::abi::{
    CLivePart, CPartBind, CSiftAggPreagg, CSiftDerivedLeafInput, CSiftPlanSnapshot,
    CSiftPreaggGran, SIFT_COV_DIRECT, SIFT_COV_REFOLD, SIFT_DERIVED_BATCH_CD,
    SIFT_DERIVED_GLOBAL_GEN, SIFT_DERIVED_GLOBAL_MEMBER, SIFT_DERIVED_GRANULE_PAYLOAD,
    SIFT_DERIVED_UNSETTLED_DV, SIFT_PAG_WIRE_SOA, SIFT_PREAGG_FB_EMPTY_CELLS,
    SIFT_PREAGG_FB_FOLD_FAILED, SIFT_PREAGG_FB_LIVE_PREPARE_FAILED, SIFT_PREAGG_FB_NONE,
    SIFT_PREAGG_FB_PART_BIND_FAILED, SIFT_PREAGG_FB_PREDS_UNANSWERABLE, SIFT_PREAGG_GRANULE,
};
use super::host::{
    has_err, pg_alloc_cur, pg_bms_free, pg_mcxt_create_exact, pg_mcxt_parent, pg_mcxt_switch,
    pg_rel_info, sift_derived_classify_leaf, sift_f2_pin_unhold, sift_f2e_pg_bms_is_member,
    sift_host_check_interrupts, sift_pg_pp_call_c, sift_pg_pp_note_stat,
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
use crate::preagg::live::agg_preagg_live_inner;
use crate::preagg::soa::sift_agg_preagg_build_read_spec;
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
use sift_pg_f2_storage::storage::abi::SiftPartDesc;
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
struct EvalGranuleLiveCovArgs<'a0, 'a1> {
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
    direct_out: &'a0 mut bool,
    err: &'a1 mut SiftErrBuf,
}
unsafe fn eval_granule_live_cov(
    EvalGranuleLiveCovArgs {
        pa,
        o,
        baseline,
        prior_gm,
        has_applied,
        cd_matches,
        dv_diff,
        any_dead_delta,
        gran,
        base_cells,
        work_cap,
        cost,
        direct_out,
        err,
    }: EvalGranuleLiveCovArgs<'_, '_>,
) -> *const c_char {
    unsafe {
        let cov = sift_derived_classify_leaf(&CSiftDerivedLeafInput {
            pruned: false,
            has_derived: true,
            live_enabled: (*pa).stored.live,
            has_prior_cd: has_applied,
            cd_matches,
            prior_cd_ready: !prior_gm.is_null(),
            has_col_delta: !(*o).patch.is_null() && (!has_applied || !cd_matches),
            has_dv_delta: if has_applied { dv_diff } else { any_dead_delta },
            baseline_valid: true,
            has_rel_edit: false,
            delta_bounded: true,
        });
        *direct_out = cov == SIFT_COV_DIRECT;
        if *direct_out {
            return ptr::null();
        }
        if cov == SIFT_COV_REFOLD {
            return if !cd_matches {
                c"col_delta_mismatch".as_ptr()
            } else {
                c"col_delta_dv_mismatch".as_ptr()
            };
        }
        agg_preagg_live_inner(crate::preagg::live::pred_rows::AggPreaggLiveInnerArgs {
            pa: pa.cast(),
            o,
            baseline,
            prior_patch: prior_gm.cast(),
            gran: gran.cast(),
            base_cells,
            work_cap,
            cost: cost.cast(),
            err,
        })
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
pub(super) unsafe fn prior_cd_for_offer(
    pa: *const CSiftAggPreagg,
    o: *const CSiftF2GranOffer,
    applied: [u64; 3],
    err: *mut SiftErrBuf,
) -> *mut c_void {
    if applied[2] == 0 {
        return ptr::null_mut();
    }
    unsafe {
        let or = &*o;
        if or.rel.is_null() || or.desc.is_null() || or.snap.is_null() {
            return ptr::null_mut();
        }
        let mut plan: *const CSiftPlanSnapshot = ptr::null();
        sift_pg_pp_call_c(
            23,
            or.rel.cast(),
            ptr::null_mut(),
            ptr::addr_of_mut!(plan).cast(),
            ptr::null_mut(),
            0,
            crate::leaf::ops::preagg_planning::SiftPgPpCallCArgs { u1: 0, err },
        );
        if has_err(err) || plan.is_null() || (*plan).tails.is_null() {
            return ptr::null_mut();
        }
        let desc = &*or.desc.cast::<SiftPartDesc>();
        let pl = &*plan;
        for k in 0..(pl.npartitions.max(0) as usize) {
            let tail = pl.tails.add(k);
            if !(*tail).has_col_delta {
                continue;
            }
            let plist = &*pl.partlists.add(k);
            for j in 0..(plist.nparts.max(0) as usize) {
                if (*plist.parts.add(j)).part_gen == desc.part_gen {
                    let mut out: *mut c_void = ptr::null_mut();
                    let dg = [
                        applied[0],
                        applied[1],
                        applied[2],
                        pl.manifest_version,
                        desc.part_gen,
                        (or.snap) as usize as u64,
                        (pl.partitions.add(k).cast::<c_void>()) as usize as u64,
                    ];
                    let u1 = (u64::from(desc.ngranules) << 32) | u64::from(or.g);
                    sift_pg_pp_call_c(
                        35,
                        ptr::addr_of_mut!(out).cast(),
                        or.rel.cast(),
                        ptr::addr_of!((*pa).stored).cast_mut().cast(),
                        dg.as_ptr().cast_mut().cast(),
                        (tail.cast_mut().cast::<c_void>()) as usize as u64,
                        crate::leaf::ops::preagg_planning::SiftPgPpCallCArgs { u1, err },
                    );
                    return if has_err(err) { ptr::null_mut() } else { out };
                }
            }
        }
        ptr::null_mut()
    }
}
struct AdjustPartArgs<'a0, 'a1, 'a2> {
    pa: *mut CSiftAggPreagg,
    gran: *mut CSiftPreaggGran,
    base_cells: u32,
    work_cap: &'a0 mut u32,
    p: &'a1 CLivePart,
    filter: &'a2 CSiftF2GranOffer,
    cost: *mut CSiftDeltaStats,
    err: *mut SiftErrBuf,
}
unsafe fn adjust_part(
    AdjustPartArgs {
        pa,
        gran,
        base_cells,
        work_cap,
        p,
        filter,
        cost,
        err,
    }: AdjustPartArgs<'_, '_, '_>,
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
        let part_id = *p.entry.cast::<u32>();
        let mut pin: *mut c_void = ptr::null_mut();
        let mut part: *const c_void = ptr::null();
        let mut gdir: *const sift_abi::ffi::CSiftGranuleDesc = ptr::null();
        sift_pg_pp_call_c(
            29,
            o.rel.cast(),
            p.desc.cast_mut().cast(),
            ptr::addr_of_mut!(pin).cast(),
            ptr::addr_of_mut!(part).cast(),
            u64::from(part_id),
            crate::leaf::ops::preagg_planning::SiftPgPpCallCArgs {
                u1: ptr::addr_of_mut!(gdir) as usize as u64,
                err,
            },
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
            sift_pg_pp_call_c(
                32,
                reader.as_mut_ptr().cast(),
                o.rel.cast(),
                p.entry.cast_mut(),
                p.tail.cast_mut().cast(),
                p.version,
                crate::leaf::ops::preagg_planning::SiftPgPpCallCArgs {
                    u1: (part.cast_mut()) as usize as u64,
                    err,
                },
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
            sift_pg_pp_call_c(
                33,
                reader.as_mut_ptr().cast(),
                ptr::addr_of_mut!(patch).cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                u64::from(g),
                crate::leaf::ops::preagg_planning::SiftPgPpCallCArgs { u1: 0, err },
            );
            if has_err(err) {
                break;
            }
            o.patch = patch;
            let mut dead: *const c_void = ptr::null();
            o.pend_hit = sift_pg_pp_call_c(
                31,
                o.rel.cast(),
                pin,
                o.px.cast_mut().cast(),
                ptr::addr_of_mut!(dead).cast(),
                u64::from(g),
                crate::leaf::ops::preagg_planning::SiftPgPpCallCArgs {
                    u1: u64::from(!o.patch.is_null()),
                    err,
                },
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
                        sift_pg_pp_call_c(
                            35,
                            ptr::addr_of_mut!(prior_cd).cast(),
                            o.rel.cast(),
                            ptr::addr_of_mut!((*pa).stored).cast(),
                            dg.as_ptr().cast_mut().cast(),
                            (p.tail.cast_mut().cast::<c_void>()) as usize as u64,
                            crate::leaf::ops::preagg_planning::SiftPgPpCallCArgs { u1, err },
                        );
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
            reason = eval_granule_live_cov(EvalGranuleLiveCovArgs {
                pa,
                o: &o,
                baseline,
                prior_gm,
                has_applied,
                cd_matches,
                dv_diff,
                any_dead_delta: any_dead,
                gran,
                base_cells,
                work_cap,
                cost,
                direct_out: &mut direct,
                err: &mut *err,
            });
            if !prior_cd.is_null() {
                let mut fe = SiftErrBuf::default();
                sift_rs_col_delta_part_map_free(prior_cd.cast(), &mut fe);
            }
            g += 1;
        }
        let mut ce = SiftErrBuf::default();
        sift_pg_pp_call_c(
            34,
            reader.as_mut_ptr().cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            crate::leaf::ops::preagg_planning::SiftPgPpCallCArgs {
                u1: 0,
                err: &mut ce,
            },
        );
        sift_f2_pin_unhold(pin.cast());
        if before != (*cost).granules {
            (*cost).parts += 1;
        }
        reason
    }
}
pub(super) struct PrepareLiveArgs<'a0, 'a1> {
    pub(super) pa: *mut CSiftAggPreagg,
    pub(super) gran: &'a0 mut CSiftPreaggGran,
    pub(super) o: *const CSiftF2GranOffer,
    pub(super) record: *const SiftDerivedRecord,
    pub(super) parts: *const CLivePart,
    pub(super) count: c_int,
    pub(super) cost: &'a1 mut CSiftDeltaStats,
    pub(super) err: *mut SiftErrBuf,
}
pub(super) unsafe fn prepare_live(
    PrepareLiveArgs {
        pa,
        gran,
        o,
        record,
        parts,
        count,
        cost,
        err,
    }: PrepareLiveArgs<'_, '_>,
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
                    reason = adjust_part(AdjustPartArgs {
                        pa,
                        gran,
                        base_cells,
                        work_cap: &mut work_cap,
                        p,
                        filter: &*(o),
                        cost,
                        err,
                    });
                }
            }
        } else if !or.gd.is_null()
            && (*pa).stored.live
            && (!or.patch.is_null()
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
            reason = eval_granule_live_cov(EvalGranuleLiveCovArgs {
                pa,
                o,
                baseline,
                prior_gm,
                has_applied,
                cd_matches,
                dv_diff,
                any_dead_delta: !or.dead.is_null() || or.pend_hit || !baseline.is_null(),
                gran,
                base_cells: (*gran).ncells,
                work_cap: ptr::null_mut(),
                cost,
                direct_out: &mut direct,
                err: &mut *err,
            });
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
                    (*cost).granules != 0 && (*pa).last_corrected_gen != (*or.desc).part_gen,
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
pub(super) struct FoldDerivedArgs {
    pub(super) pa: *mut CSiftAggPreagg,
    pub(super) record: *const SiftDerivedRecord,
    pub(super) offer: *const CSiftF2GranOffer,
    pub(super) g: u32,
    pub(super) parts: *const CLivePart,
    pub(super) count: c_int,
    pub(super) ng: u64,
    pub(super) err: *mut SiftErrBuf,
}
pub(super) unsafe fn fold_derived(
    FoldDerivedArgs {
        pa,
        record,
        offer,
        g,
        parts,
        count,
        ng,
        err,
    }: FoldDerivedArgs,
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
        let action =
            partbind_slot_action(sift_f2_agg::preagg::source_rank::PartbindSlotActionArgs {
                cur_bound_derived: par.pb.bound && par.pb.derived,
                cur_gen: par.pb.r#gen,
                cur_part_gen: cg,
                cur_sec_tag: if !par.pb.pp.is_null() {
                    (*par.pb.pp).sec_tag
                } else {
                    0
                },
                cur_has_pp: !par.pb.pp.is_null(),
                cur_ngranules: cng,
                alt_bound_derived: par.pb_alt.bound && par.pb_alt.derived,
                alt_gen: par.pb_alt.r#gen,
                alt_part_gen: ag,
                alt_sec_tag: if !par.pb_alt.pp.is_null() {
                    (*par.pb_alt.pp).sec_tag
                } else {
                    0
                },
                alt_has_pp: !par.pb_alt.pp.is_null(),
                alt_ngranules: ang,
                offer_gen: (*(*offer).desc).part_gen,
                derived_gen: (*record).link.derived_gen,
                want_tag,
            });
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
        let old = pg_mcxt_switch(par.gcx);
        let need_live = if !parts.is_null() && count > 0 {
            let chk = fill_live_checks(opt_slice(parts, count as usize), count as usize);
            live_parts_need_overlay(&chk, (*record).link.src_gen == SIFT_DERIVED_GLOBAL_GEN)
        } else {
            !(*offer).gd.is_null()
                && par.stored.live
                && (!(*offer).patch.is_null()
                    || (*offer).pend_hit
                    || !(*offer).dead.is_null()
                    || (*record).link.src_ndead != 0
                    || ((*record).link.flags & SIFT_DERIVED_BATCH_CD) != 0)
        };
        let mut gran = CSiftPreaggGran::default();
        if !need_live && (*(*pb_ptr).pp).wire_layout == SIFT_PAG_WIRE_SOA {
            let mut rspec = [0u8; 840];
            sift_agg_preagg_build_read_spec(
                pa.cast(),
                pb_ptr.cast(),
                &bound,
                true,
                rspec.as_mut_ptr().cast(),
            );
            sift_pg_pp_call_c(
                44,
                (*pb_ptr).rel.cast(),
                (*pb_ptr).pp.cast_mut().cast(),
                rspec.as_mut_ptr().cast(),
                ptr::addr_of_mut!(gran).cast(),
                0,
                crate::leaf::ops::preagg_planning::SiftPgPpCallCArgs {
                    u1: (((*pb_ptr).cube as u64) << 32) | u64::from(g),
                    err,
                },
            );
        } else {
            sift_pg_pp_call_c(
                44,
                (*pb_ptr).rel.cast(),
                (*pb_ptr).pp.cast_mut().cast(),
                ptr::null_mut(),
                ptr::addr_of_mut!(gran).cast(),
                2,
                crate::leaf::ops::preagg_planning::SiftPgPpCallCArgs {
                    u1: (((*pb_ptr).cube as u64) << 32) | u64::from(g),
                    err,
                },
            );
        }
        let mut cost: CSiftDeltaStats = FromZeros::new_zeroed();
        let done = if has_err(err) {
            false
        } else if gran.pruned_all {
            true
        } else if gran.ncells == 0 {
            note_preagg_fallback(pa, SIFT_PREAGG_FB_EMPTY_CELLS);
            false
        } else if gran.soa.is_null()
            && !prepare_live(PrepareLiveArgs {
                pa,
                gran: &mut gran,
                o: offer,
                record,
                parts,
                count,
                cost: &mut cost,
                err,
            })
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
        pg_mcxt_switch(old);
        if done && !has_err(err) {
            cost.direct = ng.saturating_sub(cost.granules);
            let st = &mut *par.stats;
            merge_delta_stats(&mut st.coverage, &cost);
            if cost.parts != 0 && parts.is_null() {
                par.last_corrected_gen = (*(*offer).desc).part_gen;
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
