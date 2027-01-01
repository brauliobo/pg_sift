use super::layout::{PartPin, ScanState};
use crate::common::call_eb;
use crate::leaf::pg::{sift_f2as_pg_frontier_scan_span, sift_f2as_pg_pin_aux};
use crate::scan::frontier::{frontier_bound, frontier_note_pruned, zone_ordered_range};
use core::ffi::{c_int, c_void};
use sift_abi::HostRel;
use sift_f2_agg::scan::{FrontierGran, sort_frontier_grans};
use sift_pg_f2_storage::storage::abi::structs::CSiftColSchema as SiftColSchema;
use sift_pg_f2_storage::storage::build::scan::types::CPartPreds;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;
use sift_pg_f2_storage::storage::part::pin_scan::sift_f2_exc_has;
pub(crate) unsafe fn sift_r3_rs_scan_pinned_frontier(
    rel: &HostRel,
    state: &ScanState,
    schema: Option<&SiftColSchema>,
    pin: PartPin,
    pp: *const c_void,
    spans: *const c_void,
    nspans: c_int,
    px: Option<&sift_abi::HostPendingIndex>,
    snap: Option<&sift_abi::HostSnap>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (b_ptr, bleaf) = frontier_bound(state);
        let bound_zones =
            call_eb(|eb| sift_f2as_pg_pin_aux(rel.as_ptr(), pin.as_ptr(), 3, bleaf as u32, eb))?.cast::<SiftZone>();
        if b_ptr.is_null() {
            return Ok(());
        }
        let predicates = &*pp.cast::<CPartPreds>();
        let sp_items: *const [u32; 2] = (*spans.cast::<sift_pg_f2_storage::storage::part::prune::CF2Spans>()).items;
        let survey = state.survey.get();
        let scan_span = |lo, hi| {
            call_eb(|eb| {
                sift_f2as_pg_frontier_scan_span(
                    rel.as_ptr(),
                    state.raw(),
                    schema.map_or(core::ptr::null(), |s| core::ptr::from_ref(s).cast()),
                    pin.as_ptr().cast(),
                    pp,
                    lo,
                    hi,
                    px.map_or(core::ptr::null_mut(), |h| h.as_ptr()),
                    snap.map_or(core::ptr::null_mut(), sift_abi::HostSnap::as_ptr),
                    eb,
                )
            })
        };
        if bound_zones.is_null() {
            for &sp in sift_pg_base::guard::opt_slice(sp_items, nspans.max(0) as usize) {
                if survey {
                    let sg = state.survey_granules.get();
                    state.survey_granules.set(sg + u64::from(sp[1] - sp[0]));
                    continue;
                }
                scan_span(sp[0], sp[1])?;
            }
            return Ok(());
        }
        let part = pin.as_ref().part_ptr();
        let ng = (*part).hdr().ngranules;
        let mut total = 0usize;
        for &sp in sift_pg_base::guard::opt_slice(sp_items, nspans.max(0) as usize) {
            total += sp[1].saturating_sub(sp[0]) as usize;
        }
        let b0 = (*b_ptr).to_frontier();
        let mut grans = Vec::with_capacity(total);
        for &sp in sift_pg_base::guard::opt_slice(sp_items, nspans.max(0) as usize) {
            for g in sp[0]..sp[1] {
                let has_exc = sift_f2_exc_has(predicates.exc, predicates.nexc, g, bleaf);
                let range = if !has_exc && g < ng {
                    zone_ordered_range(&*bound_zones.add(g as usize), b0.nulls_first)
                } else {
                    None
                };
                if let Some((mn, mx)) = range {
                    let best = if b0.desc { mx } else { mn };
                    grans.push(FrontierGran { g, known: true, best_val: best, rank: b0.rank_for(best) });
                } else {
                    grans.push(FrontierGran { g, known: false, best_val: 0, rank: 0 });
                }
            }
        }
        sort_frontier_grans(&mut grans);
        for fg in &grans {
            let cur_b = (*b_ptr).to_frontier();
            if fg.known && cur_b.excludes_val(fg.best_val) {
                frontier_note_pruned(state, 1);
                continue;
            }
            if survey {
                let sg = state.survey_granules.get();
                state.survey_granules.set(sg + 1);
                continue;
            }
            scan_span(fg.g, fg.g + 1)?;
        }
    }
    Ok(())
}
