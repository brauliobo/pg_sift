use super::abi::{
    CLivePart, CSiftAggBaseParts, CSiftDerivedLeafInput, CSiftPlanSnapshot, CSiftPreaggStored,
    SEC_PREAGG, SEC_PREAGG_ROLLUP, SIFT_COV_CORRECT, SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_BATCH_DV,
    SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_GRANULE_PAYLOAD, SIFT_DERIVED_UNSETTLED_DV,
    SIFT_GRANULE_ROWS, SIFT_PREAGG_FB_COL_DELTA_MISMATCH, SIFT_PREAGG_FB_COL_DELTA_PENDING_DELETE,
    SIFT_PREAGG_FB_COL_DELTA_UNAPPLIED, SIFT_PREAGG_FB_DV_MISMATCH, SIFT_PREAGG_FB_DV_UNSETTLED,
    SIFT_PREAGG_FB_GRANULE_NOT_STORED, SIFT_PREAGG_FB_NONE, SIFT_PREAGG_FB_OPEN_FAILED,
    SIFT_PREAGG_FB_PART_NOT_STORED, SIFT_PREAGG_FB_PENDING_DELETE, SIFT_PREAGG_FB_RECORD_UNCOVERED,
    SIFT_PREAGG_GRANULE, SIFT_VIS_PART_SETTLED_DV, SPV_LIVE_DV,
};
use super::host::{
    pg_alloc_cur, pg_env, pg_snapshot_is_mvcc, pp_agg_note_preagg_used, pp_f2_deletes_heard,
    pp_preagg_cd_granule_digest, pp_preagg_part_open_section, rel_info, run_pg_res,
    sift_derived_classify_leaf, sift_pg_pp_note_stat, sift_preagg_cd_slot,
    sift_r3_pg_count_index_scan,
};
use super::source::{
    derived_payload_slot, preagg_dv_current, preagg_offer_reads_partials,
    preagg_record_covers_offer,
};
use super::source_ledger::{
    gran_baseline_inner, stored_cd_inner, stored_ensure_ledger_inner, stored_part_inner,
    stored_record, whole_part_ok,
};
use crate::abi_readers::part_hdr_dims;
use crate::common::call_eb;
use crate::preagg::elem_month::CSiftF2GranOffer;
use crate::proj::host_store::sift_r3_rs_agg_host_base;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::SIFT_DV_MASK_WORDS;
use sift_f2_agg::preagg::source_rank::{dv_masks_equal, live_part_eligible};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftDeltaStats;
use sift_pg_agg_plan_cold::plan::maint::inspect::sift_maint_rel_obs_note_preagg;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_scope::preagg::delta_rows_api::sift_preagg_has_pending_row;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_storage::storage::abi::SiftPartDesc;
use sift_pg_f2_storage::storage::derived::core::sift_proj_part_meets_pend;
use sift_pg_f2_storage::storage::l0::delvec::dv_exports::sift_r3_dv_mask64;
use sift_pg_f2_storage::storage::part::vis::{sift_vis_part_class, sift_vis_snap_xmin};
#[inline]
pub(crate) unsafe fn read_dv_mask64(
    dv: *const c_void,
    snap: *mut sift_abi::HostSnap,
    out: &mut [u64; SIFT_DV_MASK_WORDS],
) -> Result<u16, SiftError> {
    let mut n = 0u16;
    call_eb(|eb| unsafe {
        let _ = sift_r3_dv_mask64(dv.cast(), snap, out.as_mut_ptr(), &mut n, eb);
    })?;
    Ok(n)
}
pub(crate) unsafe fn cd_slot_digest(cd: *const u8, slot: u32) -> [u64; 3] {
    let d = unsafe { sift_preagg_cd_slot(cd.cast(), slot) };
    [d.h0, d.h1, d.delta_cut]
}
pub(crate) unsafe fn cd_granule_digest(
    patch: *const u8,
    bloom: u64,
    inputs: *const u8,
    store: *const u8,
) -> Result<[u64; 3], SiftError> {
    let mut d = super::host::CSiftPreaggCdDigest::default();
    call_eb(|eb| unsafe {
        pp_preagg_cd_granule_digest(
            patch.cast_mut().cast(),
            inputs.cast_mut().cast(),
            store.cast_mut().cast(),
            ptr::addr_of_mut!(d).cast(),
            bloom,
            eb,
        )
    })?;
    Ok([d.h0, d.h1, d.delta_cut])
}
#[inline]
pub(crate) const fn cd_is_zero(d: [u64; 3]) -> bool {
    d[0] == 0 && d[1] == 0
}
#[inline]
pub(crate) const fn cd_equal(a: [u64; 3], b: [u64; 3]) -> bool {
    a[0] == b[0] && a[1] == b[1]
}
pub(crate) unsafe fn cd_matches_offer_inner(
    stored: *mut CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
    att_bloom: u64,
    inputs: *const u8,
) -> Result<(bool, bool), SiftError> {
    unsafe {
        let or = &*o;
        let offer = crate::views::OfferView::from_ref(or);
        let applied = if let Some(rr) = record.as_ref()
            && (rr.link.flags & SIFT_DERIVED_BATCH_CD) != 0
        {
            let cd = stored_cd_inner(stored, record)?;
            cd_slot_digest(cd.cast(), derived_payload_slot(rr, or.g))
        } else {
            [0; 3]
        };
        let has_applied = !cd_is_zero(applied);
        let sr_opt = stored.as_ref();
        let eff_bloom = if has_applied || inputs.is_null() {
            sr_opt.map_or(0, |s| s.att_bloom)
        } else {
            att_bloom
        };
        let eff_inputs = if has_applied || inputs.is_null() {
            sr_opt.map_or(ptr::null(), |s| s.inputs)
        } else {
            inputs.cast()
        };
        let rel_patch = sr_opt.is_some() && (offer.patch_attnum_bloom() & eff_bloom) != 0;
        if !rel_patch && !has_applied {
            return Ok((true, false));
        }
        let cur = cd_granule_digest(
            or.patch.cast(),
            eff_bloom,
            eff_inputs.cast(),
            (*stored).binding.store.cast_const().cast(),
        )?;
        if !cd_equal(cur, applied) {
            return Ok((false, false));
        }
        Ok((true, has_applied))
    }
}
#[inline]
pub(crate) fn elem_gran_live_ok(
    sr: &CSiftPreaggStored,
    offer: &crate::views::OfferView<'_>,
) -> bool {
    sift_f2_agg::preagg::is_per_granule(sr.granularity, sr.has_lookup)
        || (sr.granularity == super::abi::SIFT_PREAGG_PART
            && offer.desc().is_some_and(|d| d.ngranules == 1))
}
pub unsafe extern "C" fn sift_preagg_gran_live_dirty(
    stored: *mut CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
    att_bloom: u64,
    inputs: *const u8,
) -> bool {
    unsafe {
        run_pg_res(false, || {
            let Some(offer) = crate::views::OfferView::from_raw(o) else {
                return Ok(false);
            };
            let Some(sr) = stored.as_ref() else {
                return Ok(false);
            };
            if !sr.live || !elem_gran_live_ok(sr, &offer) {
                return Ok(false);
            }
            if offer.pend_hit() || !cd_matches_offer_inner(stored, record, o, att_bloom, inputs)?.0
            {
                return Ok(true);
            }
            let or = offer.raw();
            let has_src_dead = record.as_ref().is_some_and(|r| r.link.src_ndead > 0);
            if !or.dead.is_null() || has_src_dead {
                let mut dead = [0u64; SIFT_DV_MASK_WORDS];
                let mut prior = [0u64; SIFT_DV_MASK_WORDS];
                let nwords = offer
                    .gd()
                    .map_or(SIFT_DV_MASK_WORDS, |gd| (usize::from(gd.nrows) + 63) / 64);
                if has_src_dead {
                    let rr = &*record;
                    if offer.gd().is_none()
                        || (rr.link.flags
                            & (SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_UNSETTLED_DV))
                            != 0
                    {
                        return Ok(true);
                    }
                    let Some(bg) = gran_baseline_inner(stored, record, o)? else {
                        return Ok(true);
                    };
                    if !bg.is_null() {
                        let _ = read_dv_mask64(bg, ptr::null_mut(), &mut prior)?;
                    }
                }
                if !or.dead.is_null() {
                    let _ = read_dv_mask64(or.dead, or.snap, &mut dead)?;
                }
                return Ok(dead[..nwords] != prior[..nwords]);
            }
            Ok(false)
        })
    }
}
unsafe fn packed_granule_current(
    stored: *mut CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
    mask: &[u64; SIFT_DV_MASK_WORDS],
    dead: u32,
) -> Result<bool, SiftError> {
    unsafe {
        let rr = &*record;
        if rr.link.src_ndead == 0 || (rr.link.flags & SIFT_DERIVED_UNSETTLED_DV) != 0 {
            return Ok(dead == 0);
        }
        let Some(dg) = gran_baseline_inner(stored, record, o)? else {
            // A SIFT_DERIVED_BATCH_DV slice with 0 dead rows in its own granule range
            // omits SEC_DELVEC even when the source part has dead rows in other granules.
            return Ok((rr.link.flags & SIFT_DERIVED_BATCH_DV) != 0
                && rr.part.ndead == 0
                && dead == 0);
        };
        if dg.is_null() {
            return Ok(dead == 0);
        }
        let mut baseline = [0u64; SIFT_DV_MASK_WORDS];
        let bn = read_dv_mask64(dg, ptr::null_mut(), &mut baseline)?;
        Ok(dv_masks_equal(u32::from(bn), &baseline, dead, mask))
    }
}
pub(crate) unsafe fn stored_granule_why_inner(
    stored: *mut CSiftPreaggStored,
    o: *const CSiftF2GranOffer,
) -> Result<(*const SiftDerivedRecord, u32), SiftError> {
    unsafe {
        let sr = &mut *stored;
        let or = &*o;
        let mut mask = [0u64; SIFT_DV_MASK_WORDS];
        let dead = if !or.dead.is_null() {
            u32::from(read_dv_mask64(or.dead, or.snap, &mut mask)?)
        } else {
            0
        };
        if sift_preagg_has_pending_row(o.cast()) {
            return Ok((ptr::null(), SIFT_PREAGG_FB_PENDING_DELETE));
        }
        let offer = crate::views::OfferView::from_ref(or);
        let patch_touches_stored = (offer.patch_attnum_bloom() & sr.att_bloom) != 0;
        if !or.px.is_null() && patch_touches_stored {
            return Ok((ptr::null(), SIFT_PREAGG_FB_COL_DELTA_PENDING_DELETE));
        }
        if !stored_ensure_ledger_inner(stored)? {
            return Ok((ptr::null(), SIFT_PREAGG_FB_OPEN_FAILED));
        }
        let Some(desc) = offer.desc() else {
            return Ok((ptr::null(), SIFT_PREAGG_FB_PART_NOT_STORED));
        };
        let rec = if sr.granularity != SIFT_PREAGG_GRANULE
            && sr.ledger.header.link_mode != SIFT_DERIVED_GRANULE_LINKS
        {
            let r = stored_record(stored, desc.part_gen, 0, false)?;
            let Some(rr) = r.as_ref().filter(|rr| rr.link.derived_gen != 0) else {
                return Ok((ptr::null(), SIFT_PREAGG_FB_PART_NOT_STORED));
            };
            if !preagg_record_covers_offer(&*stored, rr, &offer) {
                return Ok((ptr::null(), SIFT_PREAGG_FB_RECORD_UNCOVERED));
            }
            if offer.gd().is_none()
                || !((rr.link.flags & SIFT_DERIVED_BATCH_DV) != 0
                    || preagg_offer_reads_partials(&*stored, rr, &offer))
            {
                if patch_touches_stored {
                    return Ok((ptr::null(), SIFT_PREAGG_FB_COL_DELTA_UNAPPLIED));
                }
                if (rr.link.flags & SIFT_DERIVED_BATCH_CD) != 0 || !preagg_dv_current(rr, desc) {
                    return Ok((ptr::null(), SIFT_PREAGG_FB_PART_NOT_STORED));
                }
                return Ok((r, SIFT_PREAGG_FB_NONE));
            }
            r
        } else {
            let r = stored_record(stored, desc.part_gen, offer.g(), false)?;
            if r.as_ref().is_none_or(|rr| rr.link.derived_gen == 0) {
                return Ok((ptr::null(), SIFT_PREAGG_FB_GRANULE_NOT_STORED));
            }
            r
        };
        let rr = &*rec;
        if (rr.link.flags & SIFT_DERIVED_BATCH_CD) != 0 || patch_touches_stored {
            let cur = cd_granule_digest(
                or.patch.cast(),
                sr.att_bloom,
                sr.inputs.cast(),
                sr.binding.store.cast_const().cast(),
            )?;
            let cd = stored_cd_inner(stored, rec)?;
            let applied = cd_slot_digest(cd.cast(), derived_payload_slot(rr, offer.g()));
            if !cd_equal(cur, applied) {
                return Ok((ptr::null(), SIFT_PREAGG_FB_COL_DELTA_MISMATCH));
            }
        }
        if (rr.link.flags & SIFT_DERIVED_GRANULE_PAYLOAD) == 0 {
            if !packed_granule_current(stored, rec, o, &mask, dead)? {
                return Ok((ptr::null(), SIFT_PREAGG_FB_DV_MISMATCH));
            }
            return Ok((rec, SIFT_PREAGG_FB_NONE));
        }
        if rr.link.src_ndead != dead {
            return Ok((ptr::null(), SIFT_PREAGG_FB_DV_MISMATCH));
        }
        if dead != 0
            && (rr.link.src_dv_gen != desc.dv_gen
                || sift_vis_part_class(or.desc.cast(), false, sift_vis_snap_xmin(or.snap))
                    > SIFT_VIS_PART_SETTLED_DV)
        {
            return Ok((ptr::null(), SIFT_PREAGG_FB_DV_UNSETTLED));
        }
        Ok((rec, SIFT_PREAGG_FB_NONE))
    }
}
pub unsafe fn sift_preagg_record_section(
    stored: *const CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
) -> u16 {
    if let (Some(st), Some(rec), Some(offer)) = (
        unsafe { stored.as_ref() },
        unsafe { record.as_ref() },
        unsafe { crate::views::OfferView::from_raw(o) },
    ) && preagg_offer_reads_partials(st, rec, &offer)
    {
        SEC_PREAGG_ROLLUP
    } else {
        SEC_PREAGG
    }
}
pub unsafe extern "C" fn sift_preagg_record_open(
    stored: *const CSiftPreaggStored,
    rel: *mut HostRel,
    part: *const u8,
    record: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
) -> *mut c_void {
    unsafe {
        run_pg_res(ptr::null_mut(), || {
            let tag = sift_preagg_record_section(stored, record, o);
            Ok(call_eb(|eb| {
                pp_preagg_part_open_section(rel.cast(), part.cast_mut().cast(), u64::from(tag), eb)
            })?
            .map_or(ptr::null_mut(), |p| p.cast()))
        })
    }
}
pub unsafe extern "C" fn sift_preagg_elem_granule(
    stored: *mut CSiftPreaggStored,
    o: *const CSiftF2GranOffer,
) -> *const SiftDerivedRecord {
    unsafe {
        run_pg_res(ptr::null(), || {
            let (sr, or) = (&*stored, &*o);
            let offer = crate::views::OfferView::from_ref(or);
            let rel_patch = (offer.patch_attnum_bloom() & sr.att_bloom) != 0;
            let cov = sift_derived_classify_leaf(&CSiftDerivedLeafInput {
                pruned: false,
                has_derived: true,
                live_enabled: sr.live
                    && elem_gran_live_ok(sr, &offer)
                    && !pg_env().serializable
                    && pg_snapshot_is_mvcc(offer.snap()),
                has_prior_cd: false,
                cd_matches: false,
                prior_cd_ready: false,
                has_col_delta: rel_patch,
                has_dv_delta: !or.dead.is_null() || offer.pend_hit(),
                baseline_valid: true,
                has_rel_edit: false,
                delta_bounded: true,
            });
            if cov == SIFT_COV_CORRECT {
                let mut dummy: CSiftDeltaStats = FromZeros::new_zeroed();
                return live_record_inner(stored, or.desc.cast(), or.g, &mut dummy);
            }
            Ok(stored_granule_why_inner(stored, o)?.0)
        })
    }
}
pub(crate) unsafe fn stored_scan_inner(sr: &mut CSiftPreaggStored) -> Result<(), SiftError> {
    unsafe {
        if !sr.scanned {
            let oid = rel_info(sr.index, false)?.oid;
            sift_r3_pg_count_index_scan(sr.index);
            call_eb(|eb| pp_agg_note_preagg_used(u64::from(oid), eb))?;
            sift_maint_rel_obs_note_preagg(pg_env().dbid, oid, 1, 0, 0);
            sr.scanned = true;
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_preagg_stored_scan(stored: *mut CSiftPreaggStored) {
    unsafe { run_pg_res((), || stored_scan_inner(&mut *stored)) }
}
pub(crate) unsafe fn live_record_inner(
    stored: *mut CSiftPreaggStored,
    desc: *const SiftPartDesc,
    granule: u32,
    coverage: *mut CSiftDeltaStats,
) -> Result<*const SiftDerivedRecord, SiftError> {
    unsafe {
        let (sr, dr) = (&*stored, &*desc);
        let r = if sr.live {
            stored_record(stored, dr.part_gen, granule, false)?
        } else {
            stored_part_inner(stored, desc)?
        };
        if let Some(rr) = r.as_ref()
            && rr.link.derived_gen != 0
            && (sr.granularity == SIFT_PREAGG_GRANULE || sr.has_lookup || whole_part_ok(sr, rr, dr))
        {
            return Ok(r);
        }
        if dr.level > 0
            && let Some(cov) = coverage.as_mut()
        {
            copy_cstr_to_buf(&mut cov.reason, b"missing_generation");
        }
        Ok(ptr::null())
    }
}
pub(crate) fn copy_cstr_to_buf(dst: &mut [c_char; 40], src: &[u8]) {
    let n = src.len().min(dst.len() - 1);
    for (slot, &b) in dst.iter_mut().zip(src.iter()).take(n) {
        *slot = b as c_char;
    }
    dst[n] = 0;
}
pub(crate) unsafe fn live_parts_inner(
    stored: *mut CSiftPreaggStored,
    heap: *mut HostRel,
    base: *mut c_void,
    store: *mut sift_pg_table::types::CSiftF2Store,
    plan: *mut *const CSiftPlanSnapshot,
    filter: &CSiftF2GranOffer,
    coverage: *mut CSiftDeltaStats,
) -> Result<(*mut CLivePart, c_int, c_int), SiftError> {
    unsafe {
        if !stored_ensure_ledger_inner(stored)? {
            return Ok((ptr::null_mut(), 0, 0));
        }
        let sr = &*stored;
        let snap = filter.snap;
        let is_table = heap == base.cast();
        let host_s = super::abi::CSiftAggProjHost::for_base(
            if is_table { ptr::null_mut() } else { heap },
            base.cast(),
            snap,
            store,
            sr.att_bloom,
            ptr::from_ref(filter).cast(),
            sr.live,
        );
        let mut parts = CSiftAggBaseParts::default();
        call_eb(|eb| {
            sift_r3_rs_agg_host_base(
                ptr::addr_of!(host_s).cast(),
                plan.cast(),
                false,
                ptr::addr_of_mut!(parts).cast(),
                &mut *eb,
            )
        })?;
        sift_pg_pp_note_stat(105);
        let pn = parts.n.max(0) as usize;
        let units = pg_alloc_cur(pn.max(1) * size_of::<CLivePart>(), false).cast::<CLivePart>();
        let pl = &**plan;
        let plan_view = crate::views::PlanView::from_ref(pl);
        let mut n = 0usize;
        for i in 0..pn {
            let d = parts.part.add(i);
            let dr = &*d;
            let seg = *parts.part_seg.add(i) as usize;
            let px = *parts.seg_pdel.add(seg);
            let vis = *parts.vis.add(i);
            // A sift_table writes deletes directly into its own deletion vectors
            // (base == heap, rd_index == NULL); only a sift_col index needs
            // delete-tracking readiness on its heap.
            let del_heard = vis == SPV_LIVE_DV
                && (is_table
                    || call_eb(|eb| {
                        pp_f2_deletes_heard(base.cast(), heap.cast(), snap.cast(), eb)
                    })?);
            let meets_pend = !sr.live && sift_proj_part_meets_pend(d.cast(), px.cast());
            let tail_ref = plan_view.tail(seg);
            let has_pdel_and_cd =
                !is_table && !px.is_null() && tail_ref.is_some_and(|t| t.has_col_delta);
            if !live_part_eligible(
                dr.level,
                dr.nrows as u32,
                SIFT_GRANULE_ROWS as u32,
                u32::from(dr.flags),
                vis,
                sr.live,
                del_heard,
                *parts.cd_bloom.add(i),
                sr.att_bloom,
                meets_pend,
                has_pdel_and_cd,
            ) {
                continue;
            }
            let r = if !sr.cursor.is_null() {
                ptr::null()
            } else {
                live_record_inner(stored, d.cast(), 0, coverage)?
            };
            if sr.cursor.is_null() && r.is_null() {
                continue;
            }
            *units.add(n) = CLivePart {
                desc: d.cast(),
                record: r,
                entry: pl.partitions.add(seg).cast(),
                tail: if sr.live {
                    tail_ref.map_or(ptr::null(), ptr::from_ref)
                } else {
                    ptr::null()
                },
                pending: px,
                version: plan_view.manifest_version(),
            };
            n += 1;
        }
        Ok((units, parts.n, n as i32))
    }
}
pub(crate) unsafe fn part_hdr_ngranules(part: *const u8) -> u32 {
    unsafe { part_hdr_dims(part.cast()).1 }
}
