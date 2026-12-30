use super::abi::{
    ACCESS_SHARE_LOCK, CSiftAggBaseParts, CSiftDerivedBase, CSiftPlanSnapshot,
    CSiftPreaggIndexSpec, CSiftPreaggStored, CSiftPreaggVisibleParts, SIFT_AM_PREAGG,
    SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_BATCH_DV, SIFT_DERIVED_GRANULE_LINKS,
    SIFT_DERIVED_GRANULE_PAYLOAD, SIFT_DERIVED_PART_PARTIALS, SIFT_DERIVED_PAYLOAD_SLICE,
    SIFT_DERIVED_UNSETTLED_DV, SIFT_PREAGG_GRANULE, SIFT_PREAGG_PART, SIFT_PREAGG_UNIT_NONE,
    SIFT_PREAGG_UNIT_PER_GRANULE, SIFT_PREAGG_UNIT_SINGLE_GRAN, SIFT_PREAGG_UNIT_WHOLE_PART,
};
use super::host::{
    derived_base_of_store, list_append_oid_rs, pg_alloc_cur, pg_env, pg_list_append_ptr,
    pg_list_free, pg_list_len, pg_list_nth_oid, pp_index_close, pp_preagg_index_granularity,
    pp_preagg_index_prepare, pp_rel_index_list, pp_relid_relam, pp_try_index_open_nowait,
    pred_implied, rel_base_ok_rs, rel_info, run_pg_res, sift_derived_kind, sift_host_current_mcxt,
    sift_index_quarantined, sift_preagg_stored_oid_allowed, store_open,
};
use crate::common::{call_eb, host_free_ptr};
use crate::preagg::source_preds::CSiftPreaggBindLayout;
use crate::proj::host_store::sift_r3_rs_agg_host_base;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_agg::preagg::source_rank::{VisiblePartCand, select_and_sort_visible_parts};
use sift_host::SiftError;
use sift_pg_agg_plan_cold::plan::quarantine::orch::sift_quarantine_planned;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_scope::preagg::v2_join::sift_preagg_same_cube;
use sift_pg_f2_storage::storage::abi::SiftPartDesc;
use sift_pg_f2_storage::storage::derived::core::sift_proj_part_meets_pend;
#[inline]
pub(crate) const fn derived_is_slice(r: &SiftDerivedRecord) -> bool {
    (r.link.flags & SIFT_DERIVED_PAYLOAD_SLICE) != 0
}
#[inline]
pub(crate) const fn derived_slice_offset(r: &SiftDerivedRecord) -> u32 {
    if derived_is_slice(r) {
        r.payload_slice & 0xFFFF
    } else {
        0
    }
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
    let want_dv_gen = if desc.dv_blk == INVALID_BLOCK_NUMBER {
        0
    } else {
        desc.dv_gen
    };
    (r.link.flags & SIFT_DERIVED_UNSETTLED_DV) == 0
        && r.link.src_dv_gen == want_dv_gen
        && r.link.src_ndead == (desc.ndead as u32)
}
pub(crate) fn preagg_record_unit(
    stored: &CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    desc: *const SiftPartDesc,
) -> u32 {
    if record.is_null() || desc.is_null() {
        return SIFT_PREAGG_UNIT_NONE;
    }
    let (sr, rr, dr) = unsafe { (stored, &*record, &*desc) };
    if sr.granularity == SIFT_PREAGG_GRANULE || sr.has_lookup {
        return SIFT_PREAGG_UNIT_PER_GRANULE;
    }
    if sr.granularity != SIFT_PREAGG_PART {
        return SIFT_PREAGG_UNIT_NONE;
    }
    if derived_is_slice(rr) {
        return SIFT_PREAGG_UNIT_PER_GRANULE;
    }
    if ((rr.link.flags & SIFT_DERIVED_PART_PARTIALS) != 0
        || (rr.link.flags & SIFT_DERIVED_BATCH_DV) == 0)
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
    offer: &crate::views::OfferView<'_>,
) -> bool {
    if offer.gd().is_none()
        || stored.has_lookup
        || (record.link.flags & SIFT_DERIVED_PART_PARTIALS) == 0
    {
        return false;
    }
    if derived_is_slice(record) {
        return true;
    }
    let Some(desc) = offer.desc() else {
        return false;
    };
    preagg_record_unit(stored, record, ptr::from_ref(desc)) == SIFT_PREAGG_UNIT_WHOLE_PART as u32
        && (stored.ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS
            || !preagg_dv_current(record, desc)
            || (record.link.flags & SIFT_DERIVED_BATCH_CD) != 0)
}
#[inline]
pub(super) fn preagg_record_covers_offer(
    stored: &CSiftPreaggStored,
    record: &SiftDerivedRecord,
    offer: &crate::views::OfferView<'_>,
) -> bool {
    let unit = preagg_record_unit(
        stored,
        record,
        offer.desc().map_or(ptr::null(), ptr::from_ref),
    );
    if offer.gd().is_none() {
        unit == SIFT_PREAGG_UNIT_WHOLE_PART as u32 || unit == SIFT_PREAGG_UNIT_SINGLE_GRAN as u32
    } else {
        unit == SIFT_PREAGG_UNIT_PER_GRANULE
            || unit == SIFT_PREAGG_UNIT_SINGLE_GRAN as u32
            || preagg_offer_reads_partials(stored, record, offer)
    }
}
pub unsafe fn sift_preagg_bind_same_layout(
    layout: *const CSiftPreaggBindLayout,
    pp: *const super::abi::CSiftPreaggPart,
) -> bool {
    unsafe {
        let lr = &*layout;
        let pn = if pp.is_null() {
            0
        } else {
            c_int::from((*pp).ncubes)
        };
        if lr.ncubes != pn {
            return false;
        }
        for k in 0..(lr.ncubes.max(0) as usize) {
            if !sift_preagg_same_cube(ptr::from_ref(&lr.cube[k]), ptr::from_ref(&(*pp).cube[k])) {
                return false;
            }
        }
        true
    }
}
pub unsafe fn sift_preagg_bind_save_layout(
    layout: *mut CSiftPreaggBindLayout,
    pp: *const super::abi::CSiftPreaggPart,
) {
    unsafe {
        let lr = &mut *layout;
        lr.ncubes = if pp.is_null() {
            0
        } else {
            c_int::from((*pp).ncubes)
        };
        if !pp.is_null() && lr.ncubes > 0 {
            let n = lr.ncubes as usize;
            let src = &(*pp).cube;
            lr.cube[..n].copy_from_slice(&src[..n]);
        }
    }
}
pub unsafe extern "C" fn sift_agg_preagg_visible_parts(
    heap: *mut HostRel,
    base: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
    plan_p: *mut *const CSiftPlanSnapshot,
    att_bloom: u64,
) -> CSiftPreaggVisibleParts {
    let empty = CSiftPreaggVisibleParts {
        clean: ptr::null_mut(),
        cd_bloom: ptr::null_mut(),
        nclean: 0,
        nparts: 0,
    };
    unsafe {
        run_pg_res(empty, || {
            let mut parts = CSiftAggBaseParts::default();
            let host_s = super::abi::CSiftAggProjHost::for_base(
                if heap != base.cast() {
                    heap
                } else {
                    ptr::null_mut()
                },
                base,
                snap,
                ptr::null_mut(),
                att_bloom,
                ptr::null(),
                false,
            );
            call_eb(|eb| {
                sift_r3_rs_agg_host_base(
                    ptr::addr_of!(host_s).cast(),
                    plan_p.cast(),
                    false,
                    ptr::addr_of_mut!(parts).cast(),
                    &mut *eb,
                )
            })?;
            let n = parts.n.max(0) as usize;
            let alloc_n = n.max(1);
            let clean = pg_alloc_cur(alloc_n * size_of::<*const SiftPartDesc>(), false)
                .cast::<*const SiftPartDesc>();
            let cd_bloom = pg_alloc_cur(alloc_n * size_of::<u64>(), true).cast::<u64>();
            let mut cands = Vec::with_capacity(n);
            let plan_view = crate::views::PlanView::from_raw(*plan_p);
            let tails = plan_view.map_or(&[][..], |pv| pv.tails());
            for (i, p) in sift_pg_base::guard::opt_slice(parts.part, n)
                .iter()
                .enumerate()
            {
                let seg = *parts.part_seg.add(i) as usize;
                let pdel = *parts.seg_pdel.add(seg);
                let meets_pend = sift_proj_part_meets_pend(
                    (p as *const sift_pg_f2_storage::storage::abi::structs::CSiftPartDesc).cast(),
                    pdel.cast(),
                );
                let seg_has_pdel_and_cd =
                    !pdel.is_null() && tails.get(seg).is_some_and(|t| t.has_col_delta);
                cands.push(VisiblePartCand {
                    part_gen: p.part_gen,
                    level: p.level,
                    vis: *parts.vis.add(i),
                    cd_bloom: *parts.cd_bloom.add(i),
                    meets_pend,
                    seg_has_pdel_and_cd,
                });
            }
            let mut kept = vec![0u32; n];
            let nkept =
                select_and_sort_visible_parts(&cands, att_bloom, heap != base.cast(), &mut kept);
            for (i, &idx) in kept[..nkept].iter().enumerate() {
                *clean.add(i) = parts.part.add(idx as usize).cast();
                *cd_bloom.add(i) = *parts.cd_bloom.add(idx as usize);
            }
            Ok(CSiftPreaggVisibleParts {
                clean,
                cd_bloom,
                nclean: nkept as c_int,
                nparts: parts.n,
            })
        })
    }
}
pub(crate) unsafe fn stored_candidates_inner(
    heap: *mut HostRel,
    preferred: u32,
    veto: *const c_void,
) -> Result<*mut c_void, SiftError> {
    let am = pg_env().preagg_am;
    if am == 0 {
        return Ok(ptr::null_mut());
    }
    unsafe {
        let indexes = call_eb(|eb| pp_rel_index_list(heap, preferred, eb))?;
        let res = (|| -> Result<*mut c_void, SiftError> {
            let mut out = ptr::null_mut();
            let n = pg_list_len(indexes.cast());
            for i in 0..n {
                let oid = pg_list_nth_oid(indexes.cast(), i);
                let relam = call_eb(|eb| pp_relid_relam(oid, eb))?;
                if relam == am && sift_preagg_stored_oid_allowed(oid, veto.cast()) {
                    out = list_append_oid_rs(out, oid)?;
                }
            }
            Ok(out.cast())
        })();
        pg_list_free(indexes.cast());
        res
    }
}
pub unsafe extern "C" fn sift_preagg_stored_candidates(
    heap: *mut HostRel,
    preferred: u32,
    veto: *const sift_abi::PgList,
) -> *mut sift_abi::PgList {
    unsafe {
        run_pg_res(ptr::null_mut(), || {
            Ok(stored_candidates_inner(heap, preferred, veto.cast())?.cast())
        })
    }
}
pub(crate) unsafe fn stored_can_open_inner(
    heap: *mut HostRel,
    base: *mut u8,
    derived: *mut c_void,
    fact_quals: *const c_void,
    group_leaf: c_int,
) -> Result<Option<(CSiftDerivedBase, *const CSiftPreaggIndexSpec)>, SiftError> {
    unsafe {
        let di = rel_info(derived.cast(), false)?;
        let quar = sift_index_quarantined(derived.cast());
        if !di.indisvalid || sift_derived_kind(di.am) != SIFT_AM_PREAGG as u32 || quar {
            if quar {
                sift_quarantine_planned(derived.cast());
            }
            return Ok(None);
        }
        if !pred_implied(di.indpred, fact_quals.cast_mut().cast(), false)? {
            return Ok(None);
        }
        let mut b = CSiftDerivedBase::default();
        if rel_base_ok_rs(heap, base.cast())? {
            let st = store_open(base.cast())?;
            b = derived_base_of_store(heap, derived.cast(), base.cast(), st)?;
        }
        let sp: *const CSiftPreaggIndexSpec = if !b.rel.is_null() {
            call_eb(|eb| {
                pp_preagg_index_prepare(
                    heap.cast(),
                    derived.cast(),
                    ptr::from_mut(&mut b).cast(),
                    eb,
                )
            })?
            .map_or(ptr::null(), |p| p.cast())
        } else {
            ptr::null()
        };
        if sp.is_null() || (group_leaf >= 0 && (*sp).group_leaf != group_leaf) {
            return Ok(None);
        }
        Ok(Some((b, sp)))
    }
}
pub unsafe extern "C" fn sift_preagg_stored_can_open(
    heap: *mut HostRel,
    base: *mut sift_abi::HostRel,
    derived: *mut sift_abi::HostRel,
    fact_quals: *const sift_abi::PgList,
    group_leaf: c_int,
    binding: *mut CSiftDerivedBase,
    spec: *mut *const CSiftPreaggIndexSpec,
) -> bool {
    unsafe {
        run_pg_res(false, || {
            let Some((b, sp)) = stored_can_open_inner(
                heap,
                base.cast(),
                derived.cast(),
                fact_quals.cast(),
                group_leaf,
            )?
            else {
                return Ok(false);
            };
            sift_pg_base::guard::write_opt(binding, b);
            sift_pg_base::guard::write_opt(spec, sp);
            Ok(true)
        })
    }
}
pub(crate) unsafe fn stored_open_inner(
    stored: *mut CSiftPreaggStored,
    heap: *mut HostRel,
    base: *mut sift_abi::HostRel,
    indexoid: u32,
    fact_quals: *const c_void,
    group_leaf: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let derived = call_eb(|eb| pp_try_index_open_nowait(indexoid, ACCESS_SHARE_LOCK, eb))?;
        if derived.is_null() {
            return Ok(false);
        }
        let res = (|| -> Result<bool, SiftError> {
            let Some((binding, spec)) =
                stored_can_open_inner(heap, base.cast(), derived.cast(), fact_quals, group_leaf)?
            else {
                return Ok(false);
            };
            let mut gran = 0u32;
            call_eb(|eb| pp_preagg_index_granularity(derived.cast(), &mut gran, eb))?;
            let ri = rel_info(derived.cast(), true)?;
            let sr = &mut *stored;
            let sp = &*spec;
            sr.index = derived.cast();
            sr.heap = heap;
            sr.att_bloom = sp.att_bloom;
            sr.inputs = sp.input_leaves;
            sr.live = true;
            sr.binding = binding;
            sr.granularity = gran;
            sr.has_lookup = !sp.lookup_decl.is_null();
            sr.ndims = sp.plan.cube[0].ndims;
            sr.cell_size = sp.plan.cube[0].cell_size() as u32;
            let nc = sp.plan.ncubes.max(0) as usize;
            for k in 1..nc {
                let cs = sp.plan.cube[k].cell_size() as u32;
                if sp.plan.cube[k].ndims < sr.ndims {
                    sr.ndims = sp.plan.cube[k].ndims;
                }
                if cs < sr.cell_size {
                    sr.cell_size = cs;
                }
            }
            sr.nblocks = ri.nblocks;
            sr.plan_layout.ncubes = sp.plan.ncubes;
            sr.plan_layout.cube[..nc].copy_from_slice(&sp.plan.cube[..nc]);
            sr.open_cx = sift_host_current_mcxt();
            sr.ledger_loaded = false;
            sr.ledger_ready = false;
            Ok(true)
        })();
        if !matches!(res, Ok(true)) {
            let _ = call_eb(|eb| pp_index_close(derived.cast(), ACCESS_SHARE_LOCK, eb));
        }
        res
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
        run_pg_res(false, || {
            stored_open_inner(stored, heap, base, indexoid, fact_quals.cast(), group_leaf)
        })
    }
}
pub unsafe extern "C" fn sift_preagg_stored_open_shared(
    heap: *mut HostRel,
    base: *mut sift_abi::HostRel,
    fact_quals: *const sift_abi::PgList,
    group_leaf: c_int,
    vetos: *const *const sift_abi::PgList,
    nvetos: c_int,
) -> *mut sift_abi::PgList {
    if group_leaf < 0 {
        return ptr::null_mut();
    }
    unsafe {
        run_pg_res(ptr::null_mut(), || {
            let oids = stored_candidates_inner(heap, 0, ptr::null())?;
            let mut out: *mut c_void = ptr::null_mut();
            let res = (|| -> Result<*mut sift_abi::PgList, SiftError> {
                let n = pg_list_len(oids.cast());
                for idx in 0..n {
                    let oid = pg_list_nth_oid(oids.cast(), idx);
                    let allowed = nvetos <= 0
                        || (0..(nvetos.max(0) as usize))
                            .any(|i| sift_preagg_stored_oid_allowed(oid, (*vetos.add(i)).cast()));
                    if allowed {
                        let stored = pg_alloc_cur(size_of::<CSiftPreaggStored>(), true)
                            .cast::<CSiftPreaggStored>();
                        if stored_open_inner(
                            stored,
                            heap,
                            base,
                            oid,
                            fact_quals.cast(),
                            group_leaf,
                        )? {
                            out = pg_list_append_ptr(out.cast(), stored.cast()).cast();
                        } else {
                            host_free_ptr(stored);
                        }
                    }
                }
                Ok(out.cast())
            })();
            pg_list_free(oids.cast());
            if res.is_err() {
                let _ = stored_close_list_inner(out.cast());
            }
            res
        })
    }
}
pub(crate) use super::source_ledger::*;
pub(crate) use super::source_live::*;
