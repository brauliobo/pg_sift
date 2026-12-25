//! Split from `scan_frontier.rs` (`sift_r3_rs_scan_pinned_frontier`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scan::{FrontierGran, sort_frontier_grans};

use crate::f2_part_l0_ffi::zone_verdict::SiftZone;
use crate::f2d_storage_ffi::abi_structs::{CSiftColSchema as SiftColSchema, CSiftF2PartPin};
use crate::f2d_storage_ffi::part_pin_scan_ffi::sift_f2_exc_has;
use crate::r3_f2as_ffi::pg_leaf::{
    rd_off, sift_f2as_pg_frontier_scan_span, sift_f2as_pg_pin_aux, sift_f2as_pg_pin_exc, wr_off,
};
use crate::r3_f2as_ffi::scan_frontier::{
    CSiftF2Bound, OFF_S_BOUND, OFF_S_BOUND_SINK_LEAF, OFF_S_SINK_LEAVES, frontier_note_pruned,
    zone_ordered_range,
};
use crate::r3_f2as_ffi::{err_failed, err_status};

const OFF_S_SURVEY: usize = 4038;
const OFF_S_SURVEY_GRANULES: usize = 4040;

/// Rust worker behind `sift_f2_scan_pinned_frontier` (`frontier.c`).
///
/// # Safety
/// Pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_scan_pinned_frontier(
    rel: *mut c_void,
    s: *mut c_void,
    schema: *const SiftColSchema,
    pin: *mut c_void,
    pp: *const c_void,
    spans: *const c_void,
    nspans: c_int,
    px: *const c_void,
    snap: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    'body: {
        let b_ptr = unsafe { rd_off::<*const CSiftF2Bound>(s, OFF_S_BOUND) };
        let sl_arr = unsafe { rd_off::<*const c_int>(s, OFF_S_SINK_LEAVES) };
        let bsl = unsafe { rd_off::<c_int>(s, OFF_S_BOUND_SINK_LEAF) };
        let bleaf = if sl_arr.is_null() {
            -1
        } else {
            unsafe { *sl_arr.add(bsl as usize) }
        };
        let bound_zones = unsafe {
            sift_f2as_pg_pin_aux(rel, pin.cast::<CSiftF2PartPin>(), 3, bleaf as u32, err)
        }
        .cast::<SiftZone>();
        if err_failed(err) || b_ptr.is_null() {
            break 'body;
        }
        let mut nexc = 0i32;
        let exc = if !bound_zones.is_null() {
            unsafe { sift_f2as_pg_pin_exc(rel, pin.cast::<CSiftF2PartPin>(), &mut nexc, err) }
        } else {
            ptr::null()
        };
        if err_failed(err) {
            break 'body;
        }
        let sp_items: *const [u32; 2] = unsafe { rd_off(spans, 0) };
        let survey = unsafe { rd_off::<bool>(s, OFF_S_SURVEY) };
        if bound_zones.is_null() {
            for k in 0..nspans.max(0) as usize {
                let sp = unsafe { *sp_items.add(k) };
                if survey {
                    let sg = unsafe { rd_off::<u64>(s, OFF_S_SURVEY_GRANULES) };
                    unsafe { wr_off(s, OFF_S_SURVEY_GRANULES, sg + u64::from(sp[1] - sp[0])) };
                    continue;
                }
                unsafe {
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
        let part = unsafe { (*pin.cast::<CSiftF2PartPin>()).part };
        let ng: u32 = unsafe { rd_off(part.cast(), 48) };
        let mut total = 0usize;
        for k in 0..nspans.max(0) as usize {
            let sp = unsafe { *sp_items.add(k) };
            total += sp[1].saturating_sub(sp[0]) as usize;
        }
        let b0 = unsafe { *b_ptr }.to_frontier();
        let mut grans = Vec::with_capacity(total);
        for k in 0..nspans.max(0) as usize {
            let sp = unsafe { *sp_items.add(k) };
            for g in sp[0]..sp[1] {
                let has_exc = !exc.is_null()
                    && nexc > 0
                    && unsafe { sift_f2_exc_has(exc.cast(), nexc, g, bleaf) };
                let range = if !has_exc && g < ng {
                    zone_ordered_range(unsafe { &*bound_zones.add(g as usize) })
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
            let cur_b = unsafe { *b_ptr }.to_frontier();
            if fg.known && cur_b.excludes_val(fg.best_val) {
                unsafe { frontier_note_pruned(s, 1) };
                continue;
            }
            if survey {
                let sg = unsafe { rd_off::<u64>(s, OFF_S_SURVEY_GRANULES) };
                unsafe { wr_off(s, OFF_S_SURVEY_GRANULES, sg + 1) };
                continue;
            }
            unsafe {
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
