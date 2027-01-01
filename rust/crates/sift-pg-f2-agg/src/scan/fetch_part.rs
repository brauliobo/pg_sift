use super::layout::{ScanState, scan_state};
use crate::common::err_failed;
use crate::leaf::pg::{pdel_may_hit, sift_f2_pred_nleaves, sift_f2as_pg_pa_call_zone_sink, sift_f2as_pg_pin_aux};
use crate::scan::am_exec::pa_zones_check_impl;
use crate::scan::bridge::CSiftTidIndexEntry;
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostF2Scan, HostPendingIndex, HostRel, SiftErrBuf};
use sift_f2_part::prune::SIFT_ZONE_NONE;
use sift_pg_agg_exec::f2_proj::CSiftPartDesc;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_f2_storage::storage::abi::structs::CSiftF2PartPin;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;
use sift_pg_table::col::api::SiftColSchema;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftF2PartZone {
    pub min: i64,
    pub max: i64,
}
use crate::scan::bridge::sift_cdi_map_remaps;
pub unsafe fn sift_f2_scan_set_bridge(scan: *mut c_void, bridge: *const c_void, seen: *mut u64, skipped: *mut u64) {
    unsafe {
        let s = scan_state(scan.cast());
        s.bridge.set(bridge);
        s.bridge_seen.set(seen);
        s.bridge_skipped.set(skipped);
    }
}
pub unsafe extern "C" fn sift_f2_scan_set_scope_router(scan: *mut c_void, router: *const c_void) {
    unsafe { scan_state(scan.cast()).router.set(router) };
}
pub unsafe fn sift_f2_scan_skip_parts(scan: *mut c_void, gens: *const u64, ngens: c_int) {
    unsafe {
        let s = scan_state(scan.cast());
        s.skip_gens.set(gens);
        s.nskip_gens.set(ngens);
    }
}
pub unsafe extern "C" fn sift_f2_scan_set_plan(scan: *mut c_void, plan: *const c_void) {
    unsafe { scan_state(scan.cast()).pinned_plan.set(plan) };
}
/* ---- Direct exports from `part_answer.c` ---- */
pub unsafe fn sift_f2_pending_granule(
    cd_map: *const c_void,
    g: u32,
    px: *const HostPendingIndex,
    tix: *const CSiftTidIndexEntry,
) -> bool {
    if px.is_null() {
        return false;
    }
    if tix.is_null() {
        return true;
    }
    unsafe { sift_cdi_map_remaps(cd_map, g) || pdel_may_hit(px, tix) }
}
pub unsafe fn sift_f2_scan_used_cols(
    s: *const HostF2Scan,
    schema: *const SiftColSchema,
    used: *mut bool,
    all_used: *mut bool,
) -> c_int {
    unsafe {
        if s.is_null() || schema.is_null() || used.is_null() || all_used.is_null() {
            return 0;
        }
        let base = ScanState::of(s);
        let (preds, npreds, sink, nret, sink_leaves, nsink_leaves) = (
            base.preds.get(),
            base.npred.get(),
            base.sink.get(),
            base.nret.get(),
            base.sink_leaves.get(),
            base.nsink_leaves.get(),
        );
        let sch = &*schema;
        let ncols = sch.ncols();
        let cols_sl = opt_slice(sch.cols_ptr(), ncols);
        let used_sl = opt_slice_mut(used, ncols);
        let mut n = 0i32;
        let mut mark = |idx: usize| {
            if !used_sl[idx] {
                used_sl[idx] = true;
                n += 1;
            }
        };
        for pred in opt_slice(preds, npreds.max(0) as usize) {
            let col = pred.col;
            let nl = sift_f2_pred_nleaves(sch.cols_ptr(), pred);
            for c in col..(col + nl) {
                mark(c as usize);
            }
        }
        if sink.is_null() {
            for rl in base.ret_leaf[..nret.max(0) as usize].iter().map(Cell::get) {
                mark(rl as usize);
            }
        }
        for &sl in opt_slice(sink_leaves, nsink_leaves.max(0) as usize) {
            mark(sl as usize);
        }
        for c in 0..ncols {
            if used_sl[c] {
                let par = cols_sl[c].parent;
                if par >= 0 {
                    let pu = par as usize;
                    if !used_sl[pu] {
                        used_sl[pu] = true;
                        n += 1;
                    }
                }
            }
        }
        *all_used = n == sch.ncols_raw();
        n
    }
}
/* ---- Guarded Rust workers for `am.c`, `fetch.c`, `part_answer.c` ---- */
pub(crate) unsafe fn pa_zones_answer_impl(
    rel: *mut HostRel,
    base: &ScanState,
    pin: *mut c_void,
    has_col_delta: bool,
    d: *const CSiftPartDesc,
    px: *const HostPendingIndex,
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        let mut ng = 0u32;
        if !pa_zones_check_impl(rel, base.raw(), pin, has_col_delta, d, px, &mut ng, err) || err_failed(err) || ng == 0
        {
            return false;
        }
        let nsink = base.nsink_leaves.get();
        let sink_leaves = base.sink_leaves.get();
        if nsink <= 0 || sink_leaves.is_null() {
            return false;
        }
        let nsu = nsink as usize;
        let zbuf: *mut CSiftF2PartZone =
            crate::common::or_err(err, sift_pg_base::pg::mem::alloc_typed(nsu, false), ptr::null_mut());
        if zbuf.is_null() {
            return false;
        }
        let zbuf_sl = opt_slice_mut(zbuf, nsu);
        for (j, &leaf) in opt_slice(sink_leaves, nsu).iter().enumerate() {
            let z = sift_f2as_pg_pin_aux(rel, pin.cast::<CSiftF2PartPin>(), 3, leaf as u32, err).cast::<SiftZone>();
            if err_failed(err) || z.is_null() {
                return false;
            }
            let mut mn = i64::MAX;
            let mut mx = i64::MIN;
            for zg in opt_slice(z, ng as usize) {
                if (zg.flags & SIFT_ZONE_NONE) != 0 {
                    return false;
                }
                mn = mn.min(zg.min_bits as i64);
                mx = mx.max(zg.max_bits as i64);
            }
            zbuf_sl[j] = CSiftF2PartZone { min: mn, max: mx };
        }
        sift_f2as_pg_pa_call_zone_sink(base.raw(), d.cast(), zbuf.cast(), &mut *err) && !err_failed(err)
    }
}
