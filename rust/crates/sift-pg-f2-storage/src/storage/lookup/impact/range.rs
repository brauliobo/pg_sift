use super::{
    CDerivedPayloadRange, CLookupPartImpact, hdr_of_part, hdr_stamp_bytes, mark_bit, mark_range,
    sift_derived_list_dirty_view, sift_host_lookup_cache_reset_scratch,
};
use crate::guard::opt_slice;
#[cfg(feature = "testing")]
use crate::host::sift_preagg_refresh_stats;
use crate::host::{SiftDerivedListPart, sift_lookup_rdep_dirty_granules};
use crate::host::{SiftPlanBudget, sift_plan_budget_charge};
use crate::host::{
    sift_derived_list_granule_dependent, sift_derived_list_load_deps, sift_derived_list_refs_match,
};
use core::ffi::c_int;
use core::ptr;
use sift_abi::pg::BLCKSZ;
use sift_f2_derived::lookup::{
    SIFT_LDEP_HDR_BYPASS_ONLY, SIFT_LOOKUP_IMPACT_ENTITY, SIFT_LOOKUP_IMPACT_FULL,
    SIFT_LOOKUP_IMPACT_MAPPING, SIFT_LOOKUP_IMPACT_ROUTE_ONLY,
};
use sift_f2_part::lookup::cache::{PlanPayloadCache, rdep_range_has_hit};
fn check_rdep_state(
    pcache: &PlanPayloadCache,
    payload_id: u64,
    es: &[u8; 16],
    ls: &[u8; 16],
    phys_start: u32,
    check_len: u32,
) -> (c_int, bool, *const u8) {
    match pcache.get(payload_id) {
        Some(e) if e.rdep_ready && e.rdep_entity_stamp == *es && e.rdep_lookup_stamp == *ls => {
            if e.bypass_only {
                (1, true, ptr::null())
            } else if e.rdep_ok
                && (e.rdep_nchanged == 0
                    || !rdep_range_has_hit(&e.rdep_dirty_bm, phys_start, check_len))
            {
                (1, true, ptr::null())
            } else {
                let bm = if e.rdep_dirty_bm.is_empty() {
                    ptr::null()
                } else {
                    e.rdep_dirty_bm.as_ptr()
                };
                (2, e.rdep_ok, bm)
            }
        }
        _ => (0, false, ptr::null()),
    }
}
pub(super) struct PlanPayloadRangeArgs<'a0, 'a1, 'a2> {
    pub(super) pcache: &'a0 mut PlanPayloadCache,
    pub(super) payload_id: u64,
    pub(super) phys_ng: u32,
    pub(super) dlp: *mut SiftDerivedListPart,
    pub(super) range: &'a1 CDerivedPayloadRange,
    pub(super) span: u32,
    pub(super) cache: *mut sift_abi::HostLookupCache,
    pub(super) budget: *mut SiftPlanBudget,
    pub(super) stop_on_first_dirty: bool,
    pub(super) note_stats: bool,
    pub(super) dirty_bits: *mut u64,
    pub(super) impact: &'a2 mut CLookupPartImpact,
}
pub(super) unsafe fn plan_payload_range(
    PlanPayloadRangeArgs {
        pcache,
        payload_id,
        phys_ng,
        dlp,
        range,
        span,
        cache,
        budget,
        stop_on_first_dirty,
        note_stats,
        dirty_bits,
        impact,
    }: PlanPayloadRangeArgs<'_, '_, '_>,
) -> bool {
    unsafe {
        let check_len = if range.len > 0 { range.len } else { phys_ng };
        if u64::from(range.physical_start) + u64::from(check_len) > u64::from(phys_ng) {
            impact.dirty_granules += span;
            impact.kinds |= SIFT_LOOKUP_IMPACT_FULL;
            mark_range(dirty_bits, range.logical_start, span);
            return stop_on_first_dirty;
        }
        {
            let dh = &*hdr_of_part(dlp);
            let (es, ls) = hdr_stamp_bytes(dh);
            let dirty = sift_derived_list_dirty_view(cache, dh);
            let (mut rstate, mut rdep_ok, mut rdep_bm) = check_rdep_state(
                &*pcache,
                payload_id,
                &es,
                &ls,
                range.physical_start,
                check_len,
            );
            if rstate == 0 {
                sift_derived_list_load_deps(dlp);
                let charge = if (*dlp).deps_v2_len > 0 {
                    (*dlp).deps_v2_len
                } else {
                    BLCKSZ as u64
                };
                let _ = sift_plan_budget_charge(budget, charge);
                if !(*dlp).deps_v2_hdr.is_null()
                    && ((*(*dlp).deps_v2_hdr).flags & SIFT_LDEP_HDR_BYPASS_ONLY) != 0
                {
                    let (e, _) = (*pcache).get_or_insert(payload_id);
                    e.bypass_only = true;
                    e.rdep_ready = true;
                    e.rdep_ok = true;
                    e.rdep_nchanged = 0;
                    e.rdep_dirty_bm.clear();
                    e.rdep_entity_stamp = es;
                    e.rdep_lookup_stamp = ls;
                    #[cfg(feature = "testing")]
                    if note_stats {
                        sift_preagg_refresh_stats.lookup_exact_matches += i64::from(check_len);
                    }
                    let _ = note_stats;
                    return false;
                }
                let (mut tmp_bm, mut nchanged) = (ptr::null_mut(), 0u32);
                let ok = sift_lookup_rdep_dirty_granules(
                    dlp,
                    phys_ng,
                    dirty,
                    &mut tmp_bm,
                    &mut nchanged,
                );
                let bm_slice = if !tmp_bm.is_null() {
                    opt_slice(tmp_bm, (phys_ng as usize) / 8 + 1)
                } else {
                    &[]
                };
                let (e, _) = (*pcache).get_or_insert(payload_id);
                e.bypass_only = false;
                e.rdep_ready = true;
                e.rdep_ok = ok;
                e.rdep_nchanged = nchanged;
                e.rdep_dirty_bm.clear();
                e.rdep_dirty_bm.extend_from_slice(bm_slice);
                e.rdep_entity_stamp = es;
                e.rdep_lookup_stamp = ls;
                sift_pg_base::guard::free_opt(tmp_bm);
                if !dirty.is_null() {
                    let b_cost = u64::from((*dirty).entity_ids.n + (*dirty).map_hashes.n) * 64
                        + u64::from(nchanged) * 4;
                    let _ = sift_plan_budget_charge(budget, b_cost);
                }
                (rstate, rdep_ok, rdep_bm) = check_rdep_state(
                    &*pcache,
                    payload_id,
                    &es,
                    &ls,
                    range.physical_start,
                    check_len,
                );
            }
            if rstate == 1 {
                #[cfg(feature = "testing")]
                if note_stats {
                    sift_preagg_refresh_stats.lookup_exact_matches += i64::from(check_len);
                }
                return false;
            }
            if !(*dlp).deps_loaded {
                sift_derived_list_load_deps(dlp);
                let charge = if (*dlp).deps_v2_len > 0 {
                    (*dlp).deps_v2_len
                } else {
                    BLCKSZ as u64
                };
                let _ = sift_plan_budget_charge(budget, charge);
            }
            for k in 0..check_len {
                let (pslot, lgran) = (range.physical_start + k, range.logical_start + k);
                if rdep_ok
                    && !rdep_bm.is_null()
                    && (*rdep_bm.add((pslot >> 3) as usize) & (1u8 << (pslot & 7))) == 0
                {
                    #[cfg(feature = "testing")]
                    if note_stats {
                        sift_preagg_refresh_stats.lookup_exact_matches += 1;
                    }
                    continue;
                }
                let mut route_changed = false;
                let dep = sift_derived_list_granule_dependent(dlp, pslot);
                let unchanged =
                    !dep || sift_derived_list_refs_match(dlp, pslot, cache, &mut route_changed);
                if !(*dlp).deps_v2_slots.is_null() {
                    let rlen = (*(*dlp).deps_v2_slots.add(pslot as usize)).refs_len;
                    let _ = sift_plan_budget_charge(budget, u64::from(rlen) + 64);
                } else if !(*dlp).refs.is_null() {
                    let rlen = (*(*dlp).refs.add(pslot as usize)).len;
                    let _ = sift_plan_budget_charge(budget, u64::from(rlen) + 64);
                }
                sift_host_lookup_cache_reset_scratch(cache);
                if unchanged && !route_changed {
                    #[cfg(feature = "testing")]
                    if note_stats {
                        sift_preagg_refresh_stats.lookup_exact_matches += 1;
                    }
                    continue;
                }
                impact.dirty_granules += 1;
                mark_bit(dirty_bits, lgran);
                if unchanged && route_changed {
                    impact.route_only_granules += 1;
                    impact.kinds |= SIFT_LOOKUP_IMPACT_ROUTE_ONLY;
                } else if dirty.is_null() {
                    impact.kinds |= SIFT_LOOKUP_IMPACT_FULL;
                } else {
                    if !(*dirty).entity_unchanged {
                        impact.kinds |= SIFT_LOOKUP_IMPACT_ENTITY;
                    }
                    if !(*dirty).lookup_unchanged {
                        impact.kinds |= SIFT_LOOKUP_IMPACT_MAPPING;
                    }
                    if (*dirty).entity_unchanged && (*dirty).lookup_unchanged {
                        impact.kinds |= SIFT_LOOKUP_IMPACT_FULL;
                    }
                }
                if stop_on_first_dirty {
                    return true;
                }
            }
        }
        false
    }
}
