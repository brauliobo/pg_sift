use super::abi::{
    ACCESS_SHARE_LOCK, CSiftDerivedBase, CSiftPlanSnapshot, CSiftPreaggIndexSpec, CSiftPreaggStored,
    CSiftPreaggVisibleParts, SIFT_AM_PREAGG, SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_BATCH_DV, SIFT_DERIVED_GRANULE_LINKS,
    SIFT_DERIVED_GRANULE_PAYLOAD, SIFT_DERIVED_PART_PARTIALS, SIFT_DERIVED_PAYLOAD_SLICE, SIFT_DERIVED_UNSETTLED_DV,
    SIFT_PREAGG_GRANULE, SIFT_PREAGG_PART, SIFT_PREAGG_UNIT_NONE, SIFT_PREAGG_UNIT_PER_GRANULE,
    SIFT_PREAGG_UNIT_SINGLE_GRAN, SIFT_PREAGG_UNIT_WHOLE_PART,
};
use super::host::{
    derived_base_of_store, pg_alloc_cur, pg_env, pg_lappend, pg_list_free, pp_index_close, pp_preagg_index_granularity,
    pp_preagg_index_prepare, pp_rel_index_list, pp_relid_relam, pp_try_index_open_nowait, pred_implied, rel_base_ok_rs,
    rel_info, run_pg_res, sift_derived_kind, sift_host_current_mcxt, sift_index_quarantined,
    sift_preagg_stored_oid_allowed, store_open,
};
use crate::common::{closed, host_free_ptr};
use crate::preagg::source_preds::CSiftPreaggBindLayout;
use crate::proj::host::sift_r3_pg_host_base_build;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_agg::preagg::source_rank::{VisiblePartCand, select_and_sort_visible_parts};
use sift_host::SiftError;
use sift_pg_agg_plan_cold::plan::quarantine::orch::sift_quarantine_planned;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_scope::preagg::v2_join::sift_preagg_same_cube;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::abi::SiftPartDesc;
use sift_pg_f2_storage::storage::derived::core::sift_proj_part_meets_pend;
#[inline]
pub(crate) const fn derived_is_slice(r: &SiftDerivedRecord) -> bool {
    (r.link.flags & SIFT_DERIVED_PAYLOAD_SLICE) != 0
}
#[inline]
pub(crate) const fn derived_slice_offset(r: &SiftDerivedRecord) -> u32 {
    if derived_is_slice(r) { r.payload_slice & 0xFFFF } else { 0 }
}
#[inline]
pub(crate) const fn derived_granule_span(r: &SiftDerivedRecord) -> u32 {
    if (r.link.flags & SIFT_DERIVED_GRANULE_PAYLOAD) != 0 {
        return 1;
    }
    if derived_is_slice(r) {
        return r.payload_slice >> 16;
    }
    r.part.ngranules
}
#[inline]
pub(crate) const fn derived_payload_base_granule(r: &SiftDerivedRecord) -> u32 {
    r.granule.wrapping_sub(derived_slice_offset(r))
}
#[inline]
pub(crate) const fn derived_payload_slot(r: &SiftDerivedRecord, g: u32) -> u32 {
    derived_slice_offset(r).wrapping_add(g.wrapping_sub(r.granule))
}
#[inline]
pub(crate) const fn preagg_dv_current(r: &SiftDerivedRecord, desc: &SiftPartDesc) -> bool {
    let want_dv_gen = if desc.dv_blk == INVALID_BLOCK_NUMBER { 0 } else { desc.dv_gen };
    (r.link.flags & SIFT_DERIVED_UNSETTLED_DV) == 0
        && r.link.src_dv_gen == want_dv_gen
        && r.link.src_ndead == (desc.ndead as u32)
}
pub(crate) fn preagg_record_unit(
    stored: &CSiftPreaggStored,
    record: Option<&SiftDerivedRecord>,
    desc: Option<&SiftPartDesc>,
) -> u32 {
    let (Some(rr), Some(dr)) = (record, desc) else {
        return SIFT_PREAGG_UNIT_NONE;
    };
    let sr = stored;
    if sr.granularity == SIFT_PREAGG_GRANULE || sr.has_lookup {
        return SIFT_PREAGG_UNIT_PER_GRANULE;
    }
    if sr.granularity != SIFT_PREAGG_PART {
        return SIFT_PREAGG_UNIT_NONE;
    }
    if derived_is_slice(rr) {
        return SIFT_PREAGG_UNIT_PER_GRANULE;
    }
    if ((rr.link.flags & SIFT_DERIVED_PART_PARTIALS) != 0 || (rr.link.flags & SIFT_DERIVED_BATCH_DV) == 0)
        && rr.granule == 0
        && derived_granule_span(rr) == dr.ngranules
    {
        return if dr.ngranules == 1 {
            SIFT_PREAGG_UNIT_SINGLE_GRAN as u32
        } else {
            SIFT_PREAGG_UNIT_WHOLE_PART as u32
        };
    }
    if sr.ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS {
        return if rr.part.ngranules == 1 && dr.ngranules == 1 {
            SIFT_PREAGG_UNIT_SINGLE_GRAN as u32
        } else {
            SIFT_PREAGG_UNIT_PER_GRANULE
        };
    }
    if rr.part.ngranules == 1 && dr.ngranules == 1 {
        return SIFT_PREAGG_UNIT_SINGLE_GRAN as u32;
    }
    if rr.part.ngranules == 1 {
        return SIFT_PREAGG_UNIT_WHOLE_PART as u32;
    }
    if rr.part.ngranules == dr.ngranules {
        return SIFT_PREAGG_UNIT_PER_GRANULE;
    }
    SIFT_PREAGG_UNIT_NONE
}
#[inline]
pub(crate) fn preagg_offer_reads_partials(
    stored: &CSiftPreaggStored,
    record: &SiftDerivedRecord,
    offer: &GranuleOffer<'_>,
) -> bool {
    if offer.gd().is_none() || stored.has_lookup || (record.link.flags & SIFT_DERIVED_PART_PARTIALS) == 0 {
        return false;
    }
    if derived_is_slice(record) {
        return true;
    }
    let Some(desc) = offer.desc() else {
        return false;
    };
    preagg_record_unit(stored, Some(record), Some(desc)) == SIFT_PREAGG_UNIT_WHOLE_PART as u32
        && (stored.ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS
            || !preagg_dv_current(record, desc)
            || (record.link.flags & SIFT_DERIVED_BATCH_CD) != 0)
}
#[inline]
pub(super) fn preagg_record_covers_offer(
    stored: &CSiftPreaggStored,
    record: &SiftDerivedRecord,
    offer: &GranuleOffer<'_>,
) -> bool {
    let unit = preagg_record_unit(stored, Some(record), offer.desc());
    if offer.gd().is_none() {
        unit == SIFT_PREAGG_UNIT_WHOLE_PART as u32 || unit == SIFT_PREAGG_UNIT_SINGLE_GRAN as u32
    } else {
        unit == SIFT_PREAGG_UNIT_PER_GRANULE
            || unit == SIFT_PREAGG_UNIT_SINGLE_GRAN as u32
            || preagg_offer_reads_partials(stored, record, offer)
    }
}
pub(crate) fn sift_preagg_bind_same_layout(
    layout: &CSiftPreaggBindLayout,
    part: Option<&super::abi::CSiftPreaggPart>,
) -> bool {
    let Some(part) = part else { return layout.ncubes == 0 };
    layout.ncubes == c_int::from(part.ncubes)
        && (0..part.ncubes as usize).all(|k| sift_preagg_same_cube(&layout.cube[k], &part.cube[k]))
}
pub fn sift_preagg_bind_save_layout(layout: &mut CSiftPreaggBindLayout, part: Option<&super::abi::CSiftPreaggPart>) {
    layout.ncubes = part.map_or(0, |p| c_int::from(p.ncubes));
    if let Some(part) = part {
        let n = part.ncubes as usize;
        layout.cube[..n].copy_from_slice(&part.cube[..n]);
    }
}
pub fn sift_agg_preagg_visible_parts(
    heap: &HostRel,
    base: &HostRel,
    snap: Option<&sift_abi::HostSnap>,
    plan: Option<ptr::NonNull<CSiftPlanSnapshot>>,
    att_bloom: u64,
) -> Result<(CSiftPreaggVisibleParts, Option<ptr::NonNull<CSiftPlanSnapshot>>), SiftError> {
    unsafe {
        let mut plan = plan.map_or(ptr::null(), |p| p.as_ptr().cast_const());
        let host_s = super::abi::CSiftAggProjHost::for_base(
            (!ptr::eq(heap, base)).then_some(heap),
            base,
            snap,
            None,
            att_bloom,
            None,
            false,
        );
        let parts = sift_r3_pg_host_base_build(&host_s, (&raw mut plan).cast(), false)?;
        let n = parts.n.max(0) as usize;
        let alloc_n = n.max(1);
        let clean = pg_alloc_cur(alloc_n * size_of::<*const SiftPartDesc>(), false)?.cast::<*const SiftPartDesc>();
        let cd_bloom = pg_alloc_cur(alloc_n * size_of::<u64>(), true)?.cast::<u64>();
        let mut cands = Vec::with_capacity(n);
        let plan_view = crate::views::PlanView::from_optional(plan.as_ref());
        let tails = plan_view.map_or(&[][..], |pv| pv.tails());
        let (parts_sl, segs_sl, vis_sl, cd_sl) = (
            opt_slice(parts.part, n),
            opt_slice(parts.part_seg, n),
            opt_slice(parts.vis, n),
            opt_slice(parts.cd_bloom, n),
        );
        for (i, p) in parts_sl.iter().enumerate() {
            let seg = segs_sl[i] as usize;
            let pdel = opt_slice(parts.seg_pdel, seg + 1)[seg];
            let meets_pend = sift_proj_part_meets_pend(
                &*(p as *const sift_pg_f2_storage::storage::abi::structs::CSiftPartDesc).cast(),
                (!pdel.is_null()).then(|| &*pdel.cast()),
            );
            let seg_has_pdel_and_cd = !pdel.is_null() && tails.get(seg).is_some_and(|t| t.has_col_delta);
            cands.push(VisiblePartCand {
                part_gen: p.part_gen,
                level: p.level,
                vis: vis_sl[i],
                cd_bloom: cd_sl[i],
                meets_pend,
                seg_has_pdel_and_cd,
            });
        }
        let mut kept = vec![0u32; n];
        let nkept = select_and_sort_visible_parts(&cands, att_bloom, !ptr::eq(heap, base), &mut kept);
        let (clean_sl, bloom_sl) = (opt_slice_mut(clean, nkept), opt_slice_mut(cd_bloom, nkept));
        for (i, &idx) in kept[..nkept].iter().enumerate() {
            clean_sl[i] = ptr::from_ref(&parts_sl[idx as usize]).cast();
            bloom_sl[i] = cd_sl[idx as usize];
        }
        Ok((
            CSiftPreaggVisibleParts { clean, cd_bloom, nclean: nkept as c_int, nparts: parts.n },
            ptr::NonNull::new(plan.cast_mut()),
        ))
    }
}
fn stored_candidates_inner(
    heap: &HostRel,
    preferred: u32,
    veto: Option<&sift_abi::PgList>,
) -> Result<Vec<u32>, SiftError> {
    let am = pg_env().preagg_am;
    let mut out = Vec::new();
    if am != 0 {
        unsafe {
            let indexes = pp_rel_index_list(heap, preferred)?;
            let res = sift_pg_base::pg::ast::list_iter_oid(indexes.cast()).try_for_each(|oid| {
                if pp_relid_relam(oid)? == am && sift_preagg_stored_oid_allowed(oid, veto) {
                    out.push(oid);
                }
                Ok::<_, SiftError>(())
            });
            pg_list_free(indexes.cast());
            res?;
        }
    }
    Ok(out)
}
pub unsafe extern "C" fn sift_preagg_stored_candidates(
    heap: *mut HostRel,
    preferred: u32,
    veto: *const sift_abi::PgList,
) -> *mut sift_abi::PgList {
    unsafe {
        run_pg_res(ptr::null_mut(), || {
            let mut list = ptr::null_mut();
            for oid in stored_candidates_inner(&*heap, preferred, veto.as_ref())? {
                list = sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::server::lappend_oid(list, oid))?;
            }
            Ok(list.cast())
        })
    }
}
fn stored_can_open_inner<'index>(
    heap: &HostRel,
    base: &HostRel,
    derived: &'index HostRel,
    fact_quals: Option<&sift_abi::PgList>,
    group_leaf: c_int,
) -> Result<Option<(CSiftDerivedBase, &'index CSiftPreaggIndexSpec)>, SiftError> {
    unsafe {
        let di = rel_info(Some(derived), false)?;
        let quar = sift_index_quarantined(derived.as_ptr().cast());
        if !di.indisvalid || sift_derived_kind(di.am) != SIFT_AM_PREAGG as u32 || quar {
            if quar {
                sift_quarantine_planned(derived.as_ptr().cast());
            }
            return Ok(None);
        }
        if !pred_implied(di.indpred.cast::<sift_abi::PgList>().as_ref(), fact_quals)? {
            return Ok(None);
        }
        let mut b = CSiftDerivedBase::default();
        if rel_base_ok_rs(heap, base)? {
            let st = store_open(base)?;
            b = derived_base_of_store(heap, derived, base, st.map(|s| super::views::StoreView::new(s.as_ref())))?;
        }
        if b.rel.is_null() {
            return Ok(None);
        }
        let sp: *const CSiftPreaggIndexSpec = pp_preagg_index_prepare(heap, derived, &mut b)?.cast();
        let Some(sp) = sp.as_ref() else { return Ok(None) };
        if group_leaf >= 0 && sp.group_leaf != group_leaf {
            return Ok(None);
        }
        Ok(Some((b, sp)))
    }
}
pub extern "C" fn sift_preagg_stored_can_open(
    heap: &HostRel,
    base: &sift_abi::HostRel,
    derived: &sift_abi::HostRel,
    fact_quals: Option<&sift_abi::PgList>,
    group_leaf: c_int,
    binding: Option<&mut CSiftDerivedBase>,
    spec: Option<&mut *const CSiftPreaggIndexSpec>,
) -> bool {
    run_pg_res(false, || {
        let Some((b, sp)) = stored_can_open_inner(heap, base, derived, fact_quals, group_leaf)? else {
            return Ok(false);
        };
        if let Some(binding) = binding {
            *binding = b;
        }
        if let Some(spec) = spec {
            *spec = sp;
        }
        Ok(true)
    })
}
pub(crate) fn stored_open_inner(
    stored: &mut CSiftPreaggStored,
    heap: &HostRel,
    base: &sift_abi::HostRel,
    indexoid: u32,
    fact_quals: Option<&sift_abi::PgList>,
    group_leaf: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let derived = pp_try_index_open_nowait(indexoid, ACCESS_SHARE_LOCK)?;
        if derived.is_null() {
            return Ok(false);
        }
        let res = (|| -> Result<bool, SiftError> {
            let Some((binding, sp)) = stored_can_open_inner(heap, base, &*derived.cast(), fact_quals, group_leaf)?
            else {
                return Ok(false);
            };
            let gran = pp_preagg_index_granularity(&*derived)?;
            let ri = rel_info(derived.cast::<sift_abi::HostRel>().as_ref(), true)?;
            stored.index = derived.cast();
            stored.heap = heap.as_ptr();
            stored.att_bloom = sp.att_bloom;
            stored.inputs = sp.input_leaves;
            stored.live = true;
            stored.binding = binding;
            stored.granularity = gran;
            stored.has_lookup = !sp.lookup_decl.is_null();
            stored.ndims = sp.plan.cube[0].ndims;
            stored.cell_size = sp.plan.cube[0].cell_size() as u32;
            let nc = sp.plan.ncubes.max(0) as usize;
            for k in 1..nc {
                let cs = sp.plan.cube[k].cell_size() as u32;
                if sp.plan.cube[k].ndims < stored.ndims {
                    stored.ndims = sp.plan.cube[k].ndims;
                }
                if cs < stored.cell_size {
                    stored.cell_size = cs;
                }
            }
            stored.nblocks = ri.nblocks;
            stored.plan_layout.ncubes = sp.plan.ncubes;
            stored.plan_layout.cube[..nc].copy_from_slice(&sp.plan.cube[..nc]);
            stored.open_cx = sift_host_current_mcxt();
            stored.ledger_loaded = false;
            stored.ledger_ready = false;
            Ok(true)
        })();
        if matches!(res, Ok(true)) {
            return res;
        }
        closed(res, pp_index_close(&*derived, ACCESS_SHARE_LOCK))
    }
}
pub unsafe extern "C" fn sift_preagg_stored_open(
    stored: *mut CSiftPreaggStored,
    heap: *mut HostRel,
    base: *mut sift_abi::HostRel,
    indexoid: u32,
    fact_quals: *const sift_abi::PgList,
    group_leaf: c_int,
) -> bool {
    unsafe {
        run_pg_res(false, || stored_open_inner(&mut *stored, &*heap, &*base, indexoid, fact_quals.as_ref(), group_leaf))
    }
}
pub unsafe extern "C" fn sift_preagg_stored_open_shared(
    heap: &HostRel,
    base: &sift_abi::HostRel,
    fact_quals: Option<&sift_abi::PgList>,
    group_leaf: c_int,
    vetos: *const *const sift_abi::PgList,
    nvetos: c_int,
) -> *mut sift_abi::PgList {
    if group_leaf < 0 {
        return ptr::null_mut();
    }
    unsafe {
        run_pg_res(ptr::null_mut(), || {
            let oids = stored_candidates_inner(heap, 0, None)?;
            let mut out: *mut c_void = ptr::null_mut();
            let res = (|| -> Result<*mut sift_abi::PgList, SiftError> {
                for oid in oids {
                    let allowed = nvetos <= 0
                        || (0..(nvetos.max(0) as usize)).any(|i| {
                            sift_preagg_stored_oid_allowed(
                                oid,
                                opt_slice(vetos, i + 1)[i].cast::<sift_abi::PgList>().as_ref(),
                            )
                        });
                    if allowed {
                        let stored = pg_alloc_cur(size_of::<CSiftPreaggStored>(), true)?.cast::<CSiftPreaggStored>();
                        if stored_open_inner(&mut *stored, heap, base, oid, fact_quals, group_leaf)? {
                            out =
                                pg_lappend(out.cast::<sift_abi::PgList>().as_mut(), ptr::NonNull::new(stored.cast()))?
                                    .map_or(ptr::null_mut(), |p| p.as_ptr().cast());
                        } else {
                            host_free_ptr(stored);
                        }
                    }
                }
                Ok(out.cast())
            })();

            if res.is_err() {
                return closed(res, stored_close_list_inner(out.cast::<sift_abi::PgList>().as_ref()));
            }
            res
        })
    }
}
pub(crate) use super::source_ledger::*;
pub(crate) use super::source_live::*;
