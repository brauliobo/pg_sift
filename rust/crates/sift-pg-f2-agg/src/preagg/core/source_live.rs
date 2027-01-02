use super::abi::{
    CLivePart, CSiftDerivedLeafInput, CSiftPlanSnapshot, CSiftPreaggStored, SEC_PREAGG, SEC_PREAGG_ROLLUP,
    SIFT_COV_CORRECT, SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_BATCH_DV, SIFT_DERIVED_GRANULE_LINKS,
    SIFT_DERIVED_GRANULE_PAYLOAD, SIFT_DERIVED_UNSETTLED_DV, SIFT_GRANULE_ROWS, SIFT_PREAGG_FB_COL_DELTA_MISMATCH,
    SIFT_PREAGG_FB_COL_DELTA_PENDING_DELETE, SIFT_PREAGG_FB_COL_DELTA_UNAPPLIED, SIFT_PREAGG_FB_DV_MISMATCH,
    SIFT_PREAGG_FB_DV_UNSETTLED, SIFT_PREAGG_FB_GRANULE_NOT_STORED, SIFT_PREAGG_FB_NONE, SIFT_PREAGG_FB_OPEN_FAILED,
    SIFT_PREAGG_FB_PART_NOT_STORED, SIFT_PREAGG_FB_PENDING_DELETE, SIFT_PREAGG_FB_RECORD_UNCOVERED,
    SIFT_PREAGG_GRANULE, SIFT_VIS_PART_SETTLED_DV, SPV_LIVE_DV,
};
use super::host::{
    pg_env, pg_snapshot_is_mvcc, pp_agg_note_preagg_used, pp_f2_deletes_heard, run_pg_res, sift_derived_classify_leaf,
    sift_pg_pp_note_stat, sift_r3_pg_count_index_scan,
};
use super::source::{derived_payload_slot, preagg_dv_current, preagg_offer_reads_partials, preagg_record_covers_offer};
use super::source_ledger::GranuleBaseline;
use super::source_ledger::{
    gran_baseline_inner, stored_cd_inner, stored_ensure_ledger_inner, stored_part_inner, stored_record, whole_part_ok,
};
use super::views::{StoreView, StoredView, StoredViewMut};
use crate::proj::host::sift_r3_pg_host_base_build;
use core::ffi::{c_char, c_int, c_void};

use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::SIFT_DV_MASK_WORDS;
use sift_f2_agg::preagg::source_rank::{dv_masks_equal, live_part_eligible};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftDeltaStats;
use sift_pg_agg_plan_cold::plan::maint::inspect::sift_maint_rel_obs_note_preagg;
use sift_pg_base::pg::RelFields;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_scope::preagg::delta_rows_api::sift_preagg_has_pending_row;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::abi::SiftPartDesc;
use sift_pg_f2_storage::storage::derived::core::sift_proj_part_meets_pend;
use sift_pg_f2_storage::storage::l0::delvec::CDvGran;
use sift_pg_f2_storage::storage::l0::delvec::dv_exports::sift_r3_dv_mask64;
use sift_pg_f2_storage::storage::part::vis::{sift_vis_part_class, sift_vis_snap_xmin};
use sift_pg_f2_storage::storage::preagg::v2_read::section::open_section;
#[inline]
pub(crate) fn read_dv_mask64(
    dv: &CDvGran,
    snap: Option<&sift_abi::HostSnap>,
    out: &mut [u64; SIFT_DV_MASK_WORDS],
) -> Result<u16, SiftError> {
    Ok(sift_r3_dv_mask64(dv, snap, out))
}
use sift_f2_preagg::cd_stamp::CdDigest;
use sift_pg_f2_scope::preagg::api::cd_stamp::{sift_preagg_cd_granule_digest, stamp_at};
pub(crate) fn cd_granule_digest(
    stored: StoredView<'_>,
    o: &GranuleOffer<'_>,
    selection: Option<(u64, &sift_abi::PgBitmapset)>,
) -> Result<CdDigest, SiftError> {
    let (bloom, inputs) = selection.map_or((stored.att_bloom, stored.inputs), |(b, i)| (b, ptr::from_ref(i)));
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            sift_preagg_cd_granule_digest(o.record().patch.cast(), bloom, inputs, stored.binding.store.cast())
        })
    }
}
pub(crate) const fn cd_equal(a: CdDigest, b: CdDigest) -> bool {
    a.h0 == b.h0 && a.h1 == b.h1
}
pub(crate) fn cd_matches_offer_inner(
    mut stored: StoredViewMut<'_>,
    record: Option<&SiftDerivedRecord>,
    o: &GranuleOffer<'_>,
    att_bloom: u64,
    inputs: Option<&sift_abi::PgBitmapset>,
) -> Result<(bool, bool), SiftError> {
    let applied = if let Some(rr) = record {
        stamp_at(stored_cd_inner(stored.reborrow(), rr)?, derived_payload_slot(rr, o.g()))
    } else {
        CdDigest::default()
    };
    let has_applied = !applied.is_zero();
    let selection = if has_applied { None } else { inputs.map(|i| (att_bloom, i)) };
    if !has_applied && o.patch_attnum_bloom() & selection.map_or(stored.att_bloom, |s| s.0) == 0 {
        return Ok((true, false));
    }
    let matches = cd_equal(cd_granule_digest(stored.as_ref(), o, selection)?, applied);
    Ok((matches, matches && has_applied))
}
#[inline]
pub(crate) fn elem_gran_live_ok(sr: &CSiftPreaggStored, offer: &GranuleOffer<'_>) -> bool {
    sift_f2_agg::preagg::is_per_granule(sr.granularity, sr.has_lookup)
        || (sr.granularity == super::abi::SIFT_PREAGG_PART && offer.desc().is_some_and(|d| d.ngranules == 1))
}
pub extern "C" fn sift_preagg_gran_live_dirty(
    stored: Option<&mut CSiftPreaggStored>,
    record: Option<&SiftDerivedRecord>,
    o: &GranuleOffer<'_>,
    att_bloom: u64,
    inputs: Option<&sift_abi::PgBitmapset>,
) -> bool {
    unsafe {
        run_pg_res(false, || {
            let Some(sr) = stored else {
                return Ok(false);
            };
            if !sr.live || !elem_gran_live_ok(sr, &o) {
                return Ok(false);
            }
            if o.pend_hit() || !cd_matches_offer_inner(StoredViewMut::new(sr), record, o, att_bloom, inputs)?.0 {
                return Ok(true);
            }
            let has_src_dead = record.is_some_and(|r| r.link.src_ndead > 0);
            if o.has_dead() || has_src_dead {
                let mut dead = [0u64; SIFT_DV_MASK_WORDS];
                let mut prior = [0u64; SIFT_DV_MASK_WORDS];
                let nwords = o.gd().map_or(SIFT_DV_MASK_WORDS, |gd| (usize::from(gd.nrows) + 63) / 64);
                if let Some(rr) = record.filter(|r| r.link.src_ndead > 0) {
                    if o.gd().is_none()
                        || (rr.link.flags & (SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_UNSETTLED_DV)) != 0
                    {
                        return Ok(true);
                    }
                    let GranuleBaseline::Available(bg) = gran_baseline_inner(StoredViewMut::new(sr), rr, o)? else {
                        return Ok(true);
                    };
                    if let Some(bg) = bg {
                        let _ = read_dv_mask64(bg.as_ref(), None, &mut prior)?;
                    }
                }
                if let Some(dv) = o.dead() {
                    let _ = read_dv_mask64(dv, o.snap(), &mut dead)?;
                }
                return Ok(dead[..nwords] != prior[..nwords]);
            }
            Ok(false)
        })
    }
}
fn packed_granule_current(
    stored: StoredViewMut<'_>,
    rr: &SiftDerivedRecord,
    o: &GranuleOffer<'_>,
    mask: &[u64; SIFT_DV_MASK_WORDS],
    dead: u32,
) -> Result<bool, SiftError> {
    unsafe {
        if rr.link.src_ndead == 0 || (rr.link.flags & SIFT_DERIVED_UNSETTLED_DV) != 0 {
            return Ok(dead == 0);
        }
        let GranuleBaseline::Available(dg) = gran_baseline_inner(stored, rr, o)? else {
            // A SIFT_DERIVED_BATCH_DV slice with 0 dead rows in its own granule range
            // omits SEC_DELVEC even when the source part has dead rows in other granules.
            return Ok((rr.link.flags & SIFT_DERIVED_BATCH_DV) != 0 && rr.part.ndead == 0 && dead == 0);
        };
        let Some(dg) = dg else { return Ok(dead == 0) };
        let mut baseline = [0u64; SIFT_DV_MASK_WORDS];
        let bn = read_dv_mask64(dg.as_ref(), None, &mut baseline)?;
        Ok(dv_masks_equal(u32::from(bn), &baseline, dead, mask))
    }
}
pub(crate) fn stored_granule_why_inner(
    mut stored: StoredViewMut<'_>,
    o: &GranuleOffer<'_>,
) -> Result<(Option<SiftDerivedRecord>, u32), SiftError> {
    unsafe {
        let mut mask = [0u64; SIFT_DV_MASK_WORDS];
        let dead = if let Some(dv) = o.dead() { u32::from(read_dv_mask64(dv, o.snap(), &mut mask)?) } else { 0 };
        if sift_preagg_has_pending_row(core::ptr::from_ref(o.record()).cast()) {
            return Ok((None, SIFT_PREAGG_FB_PENDING_DELETE));
        }
        let patch_touches_stored = (o.patch_attnum_bloom() & stored.att_bloom) != 0;
        if !o.record().px.is_null() && patch_touches_stored {
            return Ok((None, SIFT_PREAGG_FB_COL_DELTA_PENDING_DELETE));
        }
        if !stored_ensure_ledger_inner(stored.reborrow())? {
            return Ok((None, SIFT_PREAGG_FB_OPEN_FAILED));
        }
        let Some(desc) = o.desc() else {
            return Ok((None, SIFT_PREAGG_FB_PART_NOT_STORED));
        };
        let rec = if stored.granularity != SIFT_PREAGG_GRANULE
            && stored.ledger.header.link_mode != SIFT_DERIVED_GRANULE_LINKS
        {
            let Some(r) =
                stored_record(stored.reborrow(), desc.part_gen, 0, false, |_, r| r.link.derived_gen != 0)?.copied()
            else {
                return Ok((None, SIFT_PREAGG_FB_PART_NOT_STORED));
            };
            let rr = &r;
            if !preagg_record_covers_offer(&stored, rr, &o) {
                return Ok((None, SIFT_PREAGG_FB_RECORD_UNCOVERED));
            }
            if o.gd().is_none()
                || !((rr.link.flags & SIFT_DERIVED_BATCH_DV) != 0 || preagg_offer_reads_partials(&stored, rr, &o))
            {
                if patch_touches_stored {
                    return Ok((None, SIFT_PREAGG_FB_COL_DELTA_UNAPPLIED));
                }
                if (rr.link.flags & SIFT_DERIVED_BATCH_CD) != 0 || !preagg_dv_current(rr, desc) {
                    return Ok((None, SIFT_PREAGG_FB_PART_NOT_STORED));
                }
                return Ok((Some(r), SIFT_PREAGG_FB_NONE));
            }
            r
        } else {
            let Some(r) =
                stored_record(stored.reborrow(), desc.part_gen, o.g(), false, |_, r| r.link.derived_gen != 0)?.copied()
            else {
                return Ok((None, SIFT_PREAGG_FB_GRANULE_NOT_STORED));
            };
            r
        };
        let rr = &rec;
        if (rr.link.flags & SIFT_DERIVED_BATCH_CD) != 0 || patch_touches_stored {
            let cur = cd_granule_digest(stored.as_ref(), o, None)?;
            let applied = stamp_at(stored_cd_inner(stored.reborrow(), rr)?, derived_payload_slot(rr, o.g()));
            if !cd_equal(cur, applied) {
                return Ok((None, SIFT_PREAGG_FB_COL_DELTA_MISMATCH));
            }
        }
        if (rr.link.flags & SIFT_DERIVED_GRANULE_PAYLOAD) == 0 {
            if !packed_granule_current(stored, rr, o, &mask, dead)? {
                return Ok((None, SIFT_PREAGG_FB_DV_MISMATCH));
            }
            return Ok((Some(rec), SIFT_PREAGG_FB_NONE));
        }
        if rr.link.src_ndead != dead {
            return Ok((None, SIFT_PREAGG_FB_DV_MISMATCH));
        }
        if dead != 0
            && (rr.link.src_dv_gen != desc.dv_gen
                || sift_vis_part_class(&*o.record().desc.cast(), false, sift_vis_snap_xmin(o.record().snap))
                    > SIFT_VIS_PART_SETTLED_DV)
        {
            return Ok((None, SIFT_PREAGG_FB_DV_UNSETTLED));
        }
        Ok((Some(rec), SIFT_PREAGG_FB_NONE))
    }
}
pub(crate) fn sift_preagg_record_section(
    stored: Option<&CSiftPreaggStored>,
    record: Option<&SiftDerivedRecord>,
    o: &GranuleOffer<'_>,
) -> u16 {
    if let (Some(st), Some(rec)) = (stored, record)
        && preagg_offer_reads_partials(st, rec, o)
    {
        SEC_PREAGG_ROLLUP
    } else {
        SEC_PREAGG
    }
}
pub extern "C" fn sift_preagg_record_open(
    stored: Option<&CSiftPreaggStored>,
    rel: &HostRel,
    part: Option<&sift_pg_f2_storage::storage::abi::structs::CSiftPart>,
    record: Option<&SiftDerivedRecord>,
    o: &GranuleOffer<'_>,
) -> *mut c_void {
    unsafe {
        sift_pg_base::pg::frame::global::result_out(ptr::null_mut(), |out| {
            let Some(part) = part else { return Ok(()) };
            let section = sift_preagg_record_section(stored, record, o);
            if let Some(open) =
                open_section(sift_pg_base::pg::held(rel.as_ptr()), &*ptr::from_ref(part).cast(), section)?
            {
                *out = ptr::from_mut(open).cast();
            }
            Ok(())
        })
    }
}
pub extern "C" fn sift_preagg_elem_granule(
    stored: Option<&mut CSiftPreaggStored>,
    o: &GranuleOffer<'_>,
) -> *const SiftDerivedRecord {
    unsafe {
        sift_pg_base::pg::frame::global::result_out(ptr::null(), |out| {
            let Some(sr) = stored else { return Ok(()) };
            let Some(desc) = o.desc() else { return Ok(()) };
            let rel_patch = (o.patch_attnum_bloom() & sr.att_bloom) != 0;
            let cov = sift_derived_classify_leaf(&CSiftDerivedLeafInput {
                pruned: false,
                has_derived: true,
                live_enabled: sr.live
                    && elem_gran_live_ok(sr, o)
                    && !pg_env().serializable
                    && pg_snapshot_is_mvcc(o.snap()),
                has_prior_cd: false,
                cd_matches: false,
                prior_cd_ready: false,
                has_col_delta: rel_patch,
                has_dv_delta: o.has_dead() || o.pend_hit(),
                baseline_valid: true,
                has_rel_edit: false,
                delta_bounded: true,
            });
            let found = if cov == SIFT_COV_CORRECT {
                let mut dummy: CSiftDeltaStats = FromZeros::new_zeroed();
                live_record_inner(StoredViewMut::new(sr), desc, o.g(), &mut dummy)?
            } else {
                let Some(record) = stored_granule_why_inner(StoredViewMut::new(sr), o)?.0 else { return Ok(()) };
                stored_record(StoredViewMut::new(sr), record.link.src_gen, record.granule, false, |_, _| true)?
            };
            if let Some(record) = found {
                *out = ptr::from_ref(record);
            }
            Ok(())
        })
    }
}
pub(crate) fn stored_scan_inner(sr: &mut CSiftPreaggStored) -> Result<(), SiftError> {
    unsafe {
        if !sr.scanned {
            let oid = sr.index.as_ref().map_or(0, RelFields::oid);
            sift_r3_pg_count_index_scan(sr.index);
            pp_agg_note_preagg_used(u64::from(oid))?;
            sift_maint_rel_obs_note_preagg(pg_env().dbid, oid, 1, 0, 0);
            sr.scanned = true;
        }
        Ok(())
    }
}
pub extern "C" fn sift_preagg_stored_scan(stored: Option<&mut CSiftPreaggStored>) {
    let Some(stored) = stored else { return };
    run_pg_res((), || stored_scan_inner(stored))
}
pub(crate) fn live_record_inner<'a>(
    stored: StoredViewMut<'a>,
    dr: &SiftPartDesc,
    granule: u32,
    coverage: &mut CSiftDeltaStats,
) -> Result<Option<&'a SiftDerivedRecord>, SiftError> {
    let r = if stored.live {
        stored_record(stored, dr.part_gen, granule, false, |st, rr| {
            rr.link.derived_gen != 0
                && (st.granularity == SIFT_PREAGG_GRANULE || st.has_lookup || whole_part_ok(st, rr, dr))
        })?
    } else {
        stored_part_inner(stored, dr)?
    };
    if r.is_some() {
        return Ok(r);
    }
    if dr.level > 0 {
        copy_cstr_to_buf(&mut coverage.reason, b"missing_generation");
    }
    Ok(None)
}
pub(crate) fn copy_cstr_to_buf(dst: &mut [c_char; 40], src: &[u8]) {
    let n = src.len().min(dst.len() - 1);
    for (slot, &b) in dst.iter_mut().zip(src.iter()).take(n) {
        *slot = b as c_char;
    }
    dst[n] = 0;
}
pub(crate) fn live_parts_inner(
    mut stored: StoredViewMut<'_>,
    heap: &HostRel,
    base: &HostRel,
    store: StoreView<'_>,
    plan: Option<ptr::NonNull<CSiftPlanSnapshot>>,
    filter: &GranuleOffer<'_>,
    coverage: &mut CSiftDeltaStats,
) -> Result<Option<(Vec<CLivePart>, c_int, ptr::NonNull<CSiftPlanSnapshot>)>, SiftError> {
    unsafe {
        if !stored_ensure_ledger_inner(stored.reborrow())? {
            return Ok(None);
        }
        let snap = filter.snap();
        let is_table = ptr::eq(heap, base);
        let host_s = super::abi::CSiftAggProjHost::for_base(
            (!is_table).then_some(heap),
            base,
            snap,
            Some(ptr::NonNull::from(store.raw())),
            stored.att_bloom,
            Some(filter),
            stored.live,
        );

        let mut plan = plan.map_or(ptr::null(), |p| p.as_ptr().cast_const());
        let parts = sift_r3_pg_host_base_build(&host_s, (&raw mut plan).cast(), false)?;
        sift_pg_pp_note_stat(105);
        let pn = parts.n.max(0) as usize;
        let mut units = Vec::with_capacity(pn);
        let Some(plan) = ptr::NonNull::new(plan.cast_mut()) else { return Ok(None) };
        let pl = plan.as_ref();
        let plan_view = crate::views::PlanView::from_ref(pl);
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
                    || pp_f2_deletes_heard(base.as_ptr().cast(), heap.as_ptr().cast(), filter.record().snap.cast())?);
            let meets_pend =
                !stored.live && sift_proj_part_meets_pend(&*d.cast(), (!px.is_null()).then(|| &*px.cast()));
            let tail_ref = plan_view.tail(seg);
            let has_pdel_and_cd = !is_table && !px.is_null() && tail_ref.is_some_and(|t| t.has_col_delta);
            if !live_part_eligible(
                dr.level,
                dr.nrows as u32,
                SIFT_GRANULE_ROWS as u32,
                u32::from(dr.flags),
                vis,
                stored.live,
                del_heard,
                *parts.cd_bloom.add(i),
                stored.att_bloom,
                meets_pend,
                has_pdel_and_cd,
            ) {
                continue;
            }
            let r = if !stored.cursor.is_null() {
                ptr::null()
            } else {
                let Some(record) = live_record_inner(stored.reborrow(), &*d.cast(), 0, coverage)? else { continue };
                ptr::from_ref(record)
            };
            units.push(CLivePart {
                desc: d.cast(),
                record: r,
                entry: core::ptr::from_ref(&pl.partitions()[seg]).cast(),
                tail: if stored.live { tail_ref.map_or(ptr::null(), ptr::from_ref) } else { ptr::null() },
                pending: px,
                version: plan_view.manifest_version(),
            });
        }
        Ok(Some((units, parts.n, plan)))
    }
}
