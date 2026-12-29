use super::layout::ScanState;
use crate::common::err_failed;
use crate::leaf::pg::{
    pdel_may_hit, sift_f2_pred_nleaves, sift_f2as_pg_pa_call_zone_sink, sift_f2as_pg_pin_aux,
};
use crate::scan::am_exec::pa_zones_check_impl;
use crate::scan::bridge::CSiftTidIndexEntry;
use crate::scan::frontier::CSiftF2Bound;
use crate::scan::layout::IndexScanPrefix;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostF2Scan, HostPendingIndex, HostRel, SiftErrBuf};
use sift_f2_part::prune::SIFT_ZONE_NONE;
use sift_pg_agg_exec::f2_proj::CSiftPartDesc;
use sift_pg_f2_storage::storage::abi::structs::CSiftF2PartPin;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;
use sift_pg_table::col::api::SiftColSchema;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftF2PartZone {
    pub min: i64,
    pub max: i64,
}
#[inline]
unsafe fn scan_opaque(scan: *const sift_abi::HostIndexScan) -> *mut ScanState {
    let index_scan = scan.cast::<IndexScanPrefix>();
    unsafe { (*index_scan).opaque.cast() }
}
use crate::scan::bridge::sift_cdi_map_remaps;
/* ---- 15 zero-hook direct F2Scan setter exports (`fetch.c`) ---- */
pub(crate) unsafe fn sift_f2_scan_set_part_sink(
    scan: *mut sift_abi::HostIndexScan,
    part_sink: *const c_void,
) {
    unsafe { (*scan_opaque(scan)).part_sink = part_sink };
}
pub(crate) unsafe fn sift_f2_scan_set_part_dict_sink(
    scan: *mut sift_abi::HostIndexScan,
    sink: *const c_void,
) {
    unsafe { (*scan_opaque(scan)).part_dict_sink = sink };
}
pub(crate) unsafe fn sift_f2_scan_set_zone_sink(
    scan: *mut sift_abi::HostIndexScan,
    zone_sink: *const c_void,
) {
    unsafe { (*scan_opaque(scan)).zone_sink = zone_sink };
}
pub(crate) unsafe fn sift_f2_scan_set_bound(
    scan: *mut sift_abi::HostIndexScan,
    sink_leaf: c_int,
    bound: *const CSiftF2Bound,
) {
    unsafe {
        let s = scan_opaque(scan);
        (*s).bound = bound;
        (*s).bound_sink_leaf = sink_leaf;
    }
}
pub(crate) unsafe fn sift_f2_scan_set_gran_sink(
    scan: *mut sift_abi::HostIndexScan,
    gran_sink: *const c_void,
    gran_arg: *mut c_void,
) {
    unsafe {
        let s = scan_opaque(scan);
        (*s).gran_sink = gran_sink;
        (*s).gran_arg = gran_arg;
    }
}
pub(crate) unsafe fn sift_f2_scan_count_granules(
    scan: *mut sift_abi::HostIndexScan,
    counts: *mut c_void,
) {
    unsafe { (*scan_opaque(scan)).grans = counts.cast() };
}
pub(crate) unsafe fn sift_f2_scan_set_pin_win(
    scan: *mut sift_abi::HostIndexScan,
    win: *mut c_void,
) {
    unsafe { (*scan_opaque(scan)).pinwin = win };
}
pub(crate) unsafe fn sift_f2_scan_set_dict_leaves(
    scan: *mut sift_abi::HostIndexScan,
    dict_leaf: *const bool,
) {
    unsafe { (*scan_opaque(scan)).sink_dict = dict_leaf };
}
pub(crate) unsafe fn sift_f2_scan_set_deferred(scan: *mut sift_abi::HostIndexScan, deferred: bool) {
    unsafe { (*scan_opaque(scan)).sink_deferred = deferred };
}
pub unsafe fn sift_f2_scan_set_bridge(
    scan: *mut c_void,
    bridge: *const c_void,
    seen: *mut u64,
    skipped: *mut u64,
) {
    unsafe {
        let s = scan_opaque(scan.cast());
        (*s).bridge = bridge;
        (*s).bridge_seen = seen;
        (*s).bridge_skipped = skipped;
    }
}
pub(crate) unsafe fn sift_f2_scan_set_tid_range(
    scan: *mut sift_abi::HostIndexScan,
    lo: u64,
    hi: u64,
) {
    unsafe {
        let s = scan_opaque(scan);
        (*s).tid_range = true;
        (*s).tid_lo = lo;
        (*s).tid_hi = hi;
    }
}
pub unsafe extern "C" fn sift_f2_scan_set_scope_router(scan: *mut c_void, router: *const c_void) {
    unsafe { (*scan_opaque(scan.cast())).router = router };
}
pub(crate) unsafe fn sift_f2_scan_set_row_mask(
    scan: *mut sift_abi::HostIndexScan,
    mask: *const c_void,
) {
    unsafe { (*scan_opaque(scan)).row_mask = mask };
}
pub unsafe fn sift_f2_scan_skip_parts(scan: *mut c_void, gens: *const u64, ngens: c_int) {
    unsafe {
        let s = scan_opaque(scan.cast());
        (*s).skip_gens = gens;
        (*s).nskip_gens = ngens;
    }
}
pub unsafe extern "C" fn sift_f2_scan_set_plan(scan: *mut c_void, plan: *const c_void) {
    unsafe { (*scan_opaque(scan.cast())).pinned_plan = plan };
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
        let base = s.cast::<ScanState>();
        let (preds, npreds, sink, nret, sink_leaves, nsink_leaves) = (
            (*base).preds,
            (*base).npred,
            (*base).sink,
            (*base).nret,
            (*base).sink_leaves,
            (*base).nsink_leaves,
        );
        let (ret_leaf, sch) = ((&raw const (*base).ret_leaf).cast::<c_int>(), &*schema);
        let cols = sch.cols;
        let mut n = 0i32;
        for k in 0..npreds.max(0) as usize {
            let pred = preds.add(k);
            let col = (*pred).col;
            let nl = sift_f2_pred_nleaves(cols, pred);
            for c in col..(col + nl) {
                let slot = &mut *used.add(c as usize);
                if !*slot {
                    *slot = true;
                    n += 1;
                }
            }
        }
        if sink.is_null() {
            for j in 0..nret.max(0) as usize {
                let c = (*ret_leaf.add(j)) as usize;
                let slot = &mut *used.add(c);
                if !*slot {
                    *slot = true;
                    n += 1;
                }
            }
        }
        for j in 0..nsink_leaves.max(0) as usize {
            let c = (*sink_leaves.add(j)) as usize;
            let slot = &mut *used.add(c);
            if !*slot {
                *slot = true;
                n += 1;
            }
        }
        for c in 0..sch.ncols.max(0) as usize {
            if *used.add(c) {
                let par = (*cols.add(c)).parent;
                if par >= 0 {
                    let slot = &mut *used.add(par as usize);
                    if !*slot {
                        *slot = true;
                        n += 1;
                    }
                }
            }
        }
        *all_used = n == sch.ncols;
        n
    }
}
/* ---- Guarded Rust workers for `am.c`, `fetch.c`, `part_answer.c` ---- */
pub(crate) unsafe fn pa_zones_answer_impl(
    rel: *mut HostRel,
    s: *mut HostF2Scan,
    pin: *mut c_void,
    has_col_delta: bool,
    d: *const CSiftPartDesc,
    px: *const HostPendingIndex,
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        let mut ng = 0u32;
        if !pa_zones_check_impl(rel, s, pin, has_col_delta, d, px, &mut ng, err)
            || err_failed(err)
            || ng == 0
        {
            return false;
        }
        let base = s.cast::<ScanState>();
        let nsink = (*base).nsink_leaves;
        let sink_leaves = (*base).sink_leaves;
        if nsink <= 0 || sink_leaves.is_null() {
            return false;
        }
        let zbuf: *mut CSiftF2PartZone =
            crate::proj::sort_open::alloc_host_array(ptr::null_mut(), nsink as usize, 8, false);
        if zbuf.is_null() {
            return false;
        }
        for (j, &leaf) in sift_pg_base::guard::opt_slice(sink_leaves, nsink as usize)
            .iter()
            .enumerate()
        {
            let z = sift_f2as_pg_pin_aux(rel, pin.cast::<CSiftF2PartPin>(), 3, leaf as u32, err)
                .cast::<SiftZone>();
            if err_failed(err) || z.is_null() {
                return false;
            }
            let mut mn = i64::MAX;
            let mut mx = i64::MIN;
            for zg in sift_pg_base::guard::opt_slice(z, ng as usize) {
                if (zg.flags & SIFT_ZONE_NONE) != 0 {
                    return false;
                }
                mn = mn.min(zg.min_bits as i64);
                mx = mx.max(zg.max_bits as i64);
            }
            *zbuf.add(j) = CSiftF2PartZone { min: mn, max: mx };
        }
        sift_f2as_pg_pa_call_zone_sink(s, d.cast(), zbuf.cast(), &mut *err) && !err_failed(err)
    }
}
