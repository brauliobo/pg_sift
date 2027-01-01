use super::{LookupDamage, charge, hdr_stamp_bytes};
use crate::f2::storage::lookup::budget::PlanBudget;
use crate::host::SiftDerivedListPart;
#[cfg(feature = "testing")]
use crate::host::sift_preagg_refresh_stats;
use core::ffi::c_int;
use core::ptr;
use sift_abi::pg::BLCKSZ;
use sift_f2_derived::lookup::{
    SIFT_LOOKUP_IMPACT_ENTITY, SIFT_LOOKUP_IMPACT_FULL, SIFT_LOOKUP_IMPACT_MAPPING, SIFT_LOOKUP_IMPACT_ROUTE_ONLY,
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
                && (e.rdep_nchanged == 0 || !rdep_range_has_hit(&e.rdep_dirty_bm, phys_start, check_len))
            {
                (1, true, ptr::null())
            } else {
                let bm = if e.rdep_dirty_bm.is_empty() { ptr::null() } else { e.rdep_dirty_bm.as_ptr() };
                (2, e.rdep_ok, bm)
            }
        }
        _ => (0, false, ptr::null()),
    }
}
/// Charges the read of the dependencies: the section, or a page of the list.
fn charge_deps(budget: Option<&PlanBudget>, list: &SiftDerivedListPart) {
    let bytes = list.section().map_or(BLCKSZ as usize, |section| section.len());
    charge(budget, bytes as u64);
}

pub(super) unsafe fn plan_payload_range(
    pcache: &mut PlanPayloadCache,
    phys_ng: u32,
    dlp: *mut SiftDerivedListPart,
    range: &crate::host::DerivedPayloadRange,
    span: u32,
    cache: *mut sift_abi::HostLookupCache,
    budget: Option<&PlanBudget>,
    note_stats: bool,
    damage: &mut LookupDamage<'_>,
) {
    unsafe {
        let payload_id = range.payload_id;
        let check_len = if range.len > 0 { range.len } else { phys_ng };
        if u64::from(range.physical_start) + u64::from(check_len) > u64::from(phys_ng) {
            damage.mark(range.logical_start..range.logical_start + span, SIFT_LOOKUP_IMPACT_FULL);
            return;
        }
        {
            let list = &*dlp;
            let dh = &list.hdr;
            let (es, ls) = hdr_stamp_bytes(dh);
            let dirty = (crate::host::bindings().preagg.sift_derived_list_dirty_view)(cache, dh);
            let (mut rstate, mut rdep_ok, mut rdep_bm) =
                check_rdep_state(&*pcache, payload_id, &es, &ls, range.physical_start, check_len);
            if rstate == 0 {
                (crate::host::bindings().preagg.sift_derived_list_load_deps)(dlp);
                charge_deps(budget, list);
                if list.is_bypass_only() {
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
                    return;
                }
                let mut bits = vec![0; phys_ng.div_ceil(8) as usize];
                let found =
                    (crate::host::bindings().preagg.sift_lookup_rdep_dirty_granules)(list, phys_ng, dirty, &mut bits);
                let nchanged = found.unwrap_or(0);
                let (e, _) = (*pcache).get_or_insert(payload_id);
                e.bypass_only = false;
                e.rdep_ready = true;
                e.rdep_ok = found.is_some();
                e.rdep_nchanged = nchanged;
                e.rdep_dirty_bm = if found.is_some() { bits } else { Vec::new() };
                e.rdep_entity_stamp = es;
                e.rdep_lookup_stamp = ls;
                if !dirty.is_null() {
                    let b_cost =
                        u64::from((*dirty).entity_ids.n + (*dirty).map_hashes.n) * 64 + u64::from(nchanged) * 4;
                    charge(budget, b_cost);
                }
                (rstate, rdep_ok, rdep_bm) =
                    check_rdep_state(&*pcache, payload_id, &es, &ls, range.physical_start, check_len);
            }
            if rstate == 1 {
                #[cfg(feature = "testing")]
                if note_stats {
                    sift_preagg_refresh_stats.lookup_exact_matches += i64::from(check_len);
                }
                return;
            }
            if !list.deps_loaded() {
                (crate::host::bindings().preagg.sift_derived_list_load_deps)(dlp);
                charge_deps(budget, list);
            }
            for k in 0..check_len {
                let (pslot, lgran) = (range.physical_start + k, range.logical_start + k);
                if rdep_ok && !rdep_bm.is_null() && (*rdep_bm.add((pslot >> 3) as usize) & (1u8 << (pslot & 7))) == 0 {
                    #[cfg(feature = "testing")]
                    if note_stats {
                        sift_preagg_refresh_stats.lookup_exact_matches += 1;
                    }
                    continue;
                }
                let mut route_changed = false;
                let dep = (crate::host::bindings().preagg.sift_derived_list_granule_dependent)(list, pslot);
                let unchanged = !dep
                    || (crate::host::bindings().preagg.sift_derived_list_refs_match)(
                        list,
                        pslot,
                        cache,
                        Some(&mut route_changed),
                    );
                if list.stores_refs() {
                    charge(budget, list.refs_len(pslot) as u64 + 64);
                }
                (crate::host::bindings().preagg.sift_host_lookup_cache_reset_scratch)(cache);
                if unchanged && !route_changed {
                    #[cfg(feature = "testing")]
                    if note_stats {
                        sift_preagg_refresh_stats.lookup_exact_matches += 1;
                    }
                    continue;
                }
                let kinds = if unchanged {
                    damage.impact.route_only_granules += 1;
                    SIFT_LOOKUP_IMPACT_ROUTE_ONLY
                } else {
                    match dirty.as_ref().map(|dirty| (dirty.entity_unchanged, dirty.lookup_unchanged)) {
                        None | Some((true, true)) => SIFT_LOOKUP_IMPACT_FULL,
                        Some((false, true)) => SIFT_LOOKUP_IMPACT_ENTITY,
                        Some((true, false)) => SIFT_LOOKUP_IMPACT_MAPPING,
                        Some((false, false)) => SIFT_LOOKUP_IMPACT_ENTITY | SIFT_LOOKUP_IMPACT_MAPPING,
                    }
                };
                damage.mark(lgran..lgran + 1, kinds);
            }
        }
    }
}
