use super::{LookupDamage, charge, hdr_stamp_bytes};
use crate::f2::storage::lookup::budget::PlanBudget;
use crate::host::SiftDerivedListPart;
#[cfg(feature = "testing")]
use crate::host::sift_preagg_refresh_stats;
use sift_abi::pg::BLCKSZ;
use sift_f2_derived::lookup::{
    SIFT_LOOKUP_IMPACT_ENTITY, SIFT_LOOKUP_IMPACT_FULL, SIFT_LOOKUP_IMPACT_MAPPING, SIFT_LOOKUP_IMPACT_ROUTE_ONLY,
};
use sift_f2_part::lookup::cache::{GranuleChanges, PlanPayloadEntry};
/// Charges the read of the dependencies: the section, or a page of the list.
fn charge_deps(budget: Option<&PlanBudget>, list: &SiftDerivedListPart) {
    let bytes = list.section().map_or(BLCKSZ as usize, |section| section.len());
    charge(budget, bytes as u64);
}

pub(super) fn plan_payload_range(
    entry: &mut PlanPayloadEntry,
    list: &mut SiftDerivedListPart,
    range: &crate::host::DerivedPayloadRange,
    span: u32,
    cache: &sift_abi::HostLookupCache,
    budget: Option<&PlanBudget>,
    note_stats: bool,
    damage: &mut LookupDamage<'_>,
) {
    unsafe {
        let phys_ng = entry.phys_ng;
        let check_len = if range.len > 0 { range.len } else { phys_ng };
        if u64::from(range.physical_start) + u64::from(check_len) > u64::from(phys_ng) {
            damage.mark(range.logical_start..range.logical_start + span, SIFT_LOOKUP_IMPACT_FULL);
            return;
        }
        {
            let stamps = hdr_stamp_bytes(&list.hdr);
            let dirty = (crate::host::bindings().preagg.sift_derived_list_dirty_view)(
                core::ptr::from_ref(cache).cast_mut(),
                &list.hdr,
            );
            let changes = entry.changes(stamps, || {
                (crate::host::bindings().preagg.sift_derived_list_load_deps)(Some(list));
                charge_deps(budget, list);
                if list.is_bypass_only() {
                    return GranuleChanges::Clean;
                }
                let mut bits = vec![0; phys_ng.div_ceil(8) as usize];
                let found =
                    (crate::host::bindings().preagg.sift_lookup_rdep_dirty_granules)(list, phys_ng, dirty, &mut bits);
                if let Some(dirty) = dirty.as_ref() {
                    let keys = u64::from(dirty.entity_ids.n) + u64::from(dirty.map_hashes.n);
                    charge(budget, keys * 64 + u64::from(found.unwrap_or(0)) * 4);
                }
                match found {
                    None => GranuleChanges::Unknown,
                    Some(0) => GranuleChanges::Clean,
                    Some(_) => GranuleChanges::Dirty(bits),
                }
            });
            let _ = note_stats;
            if changes.clean(range.physical_start, check_len) {
                #[cfg(feature = "testing")]
                if note_stats {
                    sift_preagg_refresh_stats.lookup_exact_matches += i64::from(check_len);
                }
                return;
            }
            if !list.deps_loaded() {
                (crate::host::bindings().preagg.sift_derived_list_load_deps)(Some(list));
                charge_deps(budget, list);
            }
            for k in 0..check_len {
                let (pslot, lgran) = (range.physical_start + k, range.logical_start + k);
                if changes.clean(pslot, 1) {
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
                        core::ptr::from_ref(cache).cast_mut(),
                        Some(&mut route_changed),
                    );
                if list.stores_refs() {
                    charge(budget, list.refs_len(pslot) as u64 + 64);
                }
                (crate::host::bindings().preagg.sift_host_lookup_cache_reset_scratch)(
                    core::ptr::from_ref(cache).cast_mut(),
                );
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
