use super::layout::ScanState;
use crate::common::{err_failed, err_status};
use crate::leaf::pg::{sift_f2as_pg_frontier_scan_span, sift_f2as_pg_pin_aux};
use crate::scan::frontier::{frontier_bound, frontier_note_pruned, zone_ordered_range};
use core::ffi::{c_int, c_void};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_agg::scan::{FrontierGran, sort_frontier_grans};
use sift_pg_f2_storage::storage::abi::structs::{CSiftColSchema as SiftColSchema, CSiftF2PartPin};
use sift_pg_f2_storage::storage::build::scan::types::CPartPreds;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;
use sift_pg_f2_storage::storage::part::pin_scan::sift_f2_exc_has;
pub(crate) unsafe fn sift_r3_rs_scan_pinned_frontier(
    rel: *mut HostRel,
    s: *mut sift_abi::HostF2Scan,
    schema: *const SiftColSchema,
    pin: *mut c_void,
    pp: *const c_void,
    spans: *const c_void,
    nspans: c_int,
    px: *const sift_abi::HostPendingIndex,
    snap: *mut sift_abi::HostSnap,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let f2_part_pin = pin.cast::<CSiftF2PartPin>();
    unsafe {
        let state = s.cast::<ScanState>();
        'body: {
            let (b_ptr, bleaf) = frontier_bound(s.cast());
            let bound_zones =
                { sift_f2as_pg_pin_aux(rel, f2_part_pin, 3, bleaf as u32, err) }.cast::<SiftZone>();
            if err_failed(err) || b_ptr.is_null() {
                break 'body;
            }
            let predicates = &*pp.cast::<CPartPreds>();
            let sp_items: *const [u32; 2] =
                (*spans.cast::<sift_pg_f2_storage::storage::part::prune::CF2Spans>()).items;
            let survey = (*state).survey;
            if bound_zones.is_null() {
                for &sp in sift_pg_base::guard::opt_slice(sp_items, nspans.max(0) as usize) {
                    if survey {
                        let sg = (*state).survey_granules;
                        (*state).survey_granules = sg + u64::from(sp[1] - sp[0]);
                        continue;
                    }
                    {
                        sift_f2as_pg_frontier_scan_span(
                            rel,
                            s,
                            schema.cast(),
                            pin,
                            pp,
                            sp[0],
                            sp[1],
                            px,
                            snap,
                            err,
                        );
                    }
                    if err_failed(err) {
                        break 'body;
                    }
                }
                break 'body;
            }
            let part = (*f2_part_pin).part;
            let ng = (*part).hdr.ngranules;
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
                        grans.push(FrontierGran {
                            g,
                            known: true,
                            best_val: best,
                            rank: b0.rank_for(best),
                        });
                    } else {
                        grans.push(FrontierGran {
                            g,
                            known: false,
                            best_val: 0,
                            rank: 0,
                        });
                    }
                }
            }
            sort_frontier_grans(&mut grans);
            for fg in &grans {
                let cur_b = (*b_ptr).to_frontier();
                if fg.known && cur_b.excludes_val(fg.best_val) {
                    frontier_note_pruned(s.cast(), 1);
                    continue;
                }
                if survey {
                    let sg = (*state).survey_granules;
                    (*state).survey_granules = sg + 1;
                    continue;
                }
                {
                    sift_f2as_pg_frontier_scan_span(
                        rel,
                        s,
                        schema.cast(),
                        pin,
                        pp,
                        fg.g,
                        fg.g + 1,
                        px,
                        snap,
                        err,
                    );
                }
                if err_failed(err) {
                    break 'body;
                }
            }
        };
        err_status(err)
    }
}
