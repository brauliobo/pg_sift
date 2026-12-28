use crate::common::{host_alloc_in, host_free_ptr};
pub(crate) use crate::leaf::ops::{
    SiftF2ePgBridgeLoadTidsArgs, sift_f2e_pg_bridge_load_tids, sift_f2e_pg_f2scan_bridge_view,
    sift_f2e_pg_f2scan_note_bridge_probe, sift_f2e_pg_f2scan_note_pruned_search,
    sift_f2e_pg_f2scan_set_bscores, sift_f2e_pg_lg_nrows, sift_f2e_pg_scan_set_ext_preds,
    sift_f2e_pg_scan_set_ext_recheck, sift_f2e_pg_scan_set_heap_decide,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftErrBuf;
pub use sift_abi::ffi::CSiftTidIndexEntry;
use sift_abi::format::SIFT_DV_MASK_WORDS;
use sift_abi::{HostMemCtx, HostRel};
use sift_pg_agg_exec::f2_bridge_stream::{
    SiftF2BridgeProbeRowsArgs, sift_f2_bridge_granule_excluded, sift_f2_bridge_part_excluded,
    sift_f2_bridge_probe_rows, sift_f2_bridge_slab_rows, sift_f2_tid_range_excludes,
};
use sift_pg_agg_exec::f2_proj::CSiftPartDesc;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColPred;
const _: () = {
    assert!(size_of::<CSiftTidIndexEntry>() == 24);
};
#[derive(Copy, Clone, Debug)]
pub struct CF2ScanBridgeView {
    pub bridge: *const c_void,
    pub bridge_skipped: *mut u64,
    pub bridge_parts_skipped: *mut u64,
    pub tid_range: bool,
    pub tid_lo: u64,
    pub tid_hi: u64,
    pub preloaded: *const c_void,
    pub cx: *mut HostMemCtx,
    pub preds: *mut SiftColPred,
    pub ext_preds: *const SiftColPred,
    pub n_ext_preds: c_int,
}
impl CF2ScanBridgeView {
    fn load(s: *const sift_abi::HostF2Scan) -> Option<Self> {
        if s.is_null() {
            return None;
        }
        let mut bv = Self {
            bridge: ptr::null(),
            bridge_skipped: ptr::null_mut(),
            bridge_parts_skipped: ptr::null_mut(),
            tid_range: false,
            tid_lo: 0,
            tid_hi: 0,
            preloaded: ptr::null(),
            cx: ptr::null_mut(),
            preds: ptr::null_mut(),
            ext_preds: ptr::null(),
            n_ext_preds: 0,
        };
        unsafe { sift_f2e_pg_f2scan_bridge_view(s, &mut bv) };
        Some(bv)
    }
}
use crate::common::sift_f2e_pg_pdel_idx_has;
#[inline]
pub(crate) unsafe fn sift_cdi_map_remaps(cd_map: *const c_void, g: u32) -> bool {
    unsafe {
        sift_pg_f2_storage::storage::col_delta::srv_scan::sift_cdi_map_remaps(cd_map.cast(), g)
    }
}
unsafe extern "C" fn pend_dead_cb(arg: *mut c_void, tid: u64) -> bool {
    unsafe { sift_f2e_pg_pdel_idx_has(arg.cast(), tid) }
}
pub unsafe fn sift_f2_scan_bridge_part_skip(
    s: *mut sift_abi::HostF2Scan,
    has_col_delta: bool,
    d: *const CSiftPartDesc,
) -> bool {
    unsafe {
        if s.is_null() || d.is_null() {
            return false;
        }
        let Some(bv) = CF2ScanBridgeView::load(s) else {
            return Default::default();
        };
        if bv.bridge.is_null() {
            return false;
        }
        let dr = &*d;
        if !sift_f2_bridge_part_excluded(bv.bridge, dr.tid_min, dr.tid_max, has_col_delta) {
            return false;
        }
        if !bv.bridge_parts_skipped.is_null() {
            *bv.bridge_parts_skipped += 1;
        }
        true
    }
}
pub unsafe fn sift_f2_scan_bridge_granule_miss(
    s: *mut sift_abi::HostF2Scan,
    cd_map: *const c_void,
    g: u32,
    tix: *const CSiftTidIndexEntry,
) -> bool {
    unsafe {
        if s.is_null() || tix.is_null() {
            return false;
        }
        let Some(bv) = CF2ScanBridgeView::load(s) else {
            return Default::default();
        };
        let te = &*tix.add(g as usize);
        let remapped = sift_cdi_map_remaps(cd_map, g);
        if !sift_f2_bridge_granule_excluded(
            bv.bridge,
            remapped,
            te.tid_min,
            te.tid_max,
            te.blk_bloom,
        ) {
            return false;
        }
        sift_f2e_pg_f2scan_note_pruned_search(s);
        if !bv.bridge_skipped.is_null() {
            *bv.bridge_skipped += 1;
        }
        true
    }
}
fn tid_range_excludes_bounds(
    s: *const sift_abi::HostF2Scan,
    remapped: bool,
    tid_min: u64,
    tid_max: u64,
) -> bool {
    let Some(bv) = CF2ScanBridgeView::load(s) else {
        return false;
    };
    if !bv.tid_range {
        return false;
    }
    sift_f2_tid_range_excludes(bv.tid_lo, bv.tid_hi, remapped, tid_min, tid_max)
}
pub unsafe fn sift_f2_scan_tid_part_skip(
    s: *const sift_abi::HostF2Scan,
    has_col_delta: bool,
    d: *const CSiftPartDesc,
) -> bool {
    if s.is_null() || d.is_null() {
        return false;
    }
    let dr = unsafe { &*d };
    tid_range_excludes_bounds(s, has_col_delta, dr.tid_min, dr.tid_max)
}
pub unsafe fn sift_f2_scan_tid_granule_miss(
    s: *const sift_abi::HostF2Scan,
    cd_map: *const c_void,
    g: u32,
    tix: *const CSiftTidIndexEntry,
) -> bool {
    unsafe {
        if s.is_null() || tix.is_null() {
            return false;
        }
        let te = &*tix.add(g as usize);
        let remapped = sift_cdi_map_remaps(cd_map, g);
        tid_range_excludes_bounds(s, remapped, te.tid_min, te.tid_max)
    }
}
#[derive(Debug)]
pub struct SiftF2ScanBridgeProbeArgs {
    pub rel: *mut HostRel,
    pub s: *mut sift_abi::HostF2Scan,
    pub cd_map: *const c_void,
    pub g: u32,
    pub lg: *mut c_void,
    pub v: *const c_void,
    pub dg: *const c_void,
    pub px: *const sift_abi::HostPendingIndex,
    pub pend_hit: bool,
    pub snap: *mut sift_abi::HostSnap,
    pub active: *mut u64,
    pub tids_out: *mut *mut u64,
    pub dead_out: *mut u64,
    pub any_dead_out: *mut bool,
    pub dv_done_out: *mut bool,
}
pub unsafe fn sift_f2_scan_bridge_probe(
    SiftF2ScanBridgeProbeArgs {
        rel,
        s,
        cd_map,
        g,
        lg,
        v,
        dg,
        px,
        pend_hit,
        snap,
        active,
        tids_out,
        dead_out,
        any_dead_out,
        dv_done_out,
    }: SiftF2ScanBridgeProbeArgs,
) -> c_int {
    unsafe {
        sift_pg_base::guard::write_opt(tids_out, ptr::null_mut());
        sift_pg_base::guard::write_opt(any_dead_out, false);
        sift_pg_base::guard::write_opt(dv_done_out, false);
        let Some(bv) = CF2ScanBridgeView::load(s) else {
            return Default::default();
        };
        let n = sift_f2e_pg_lg_nrows(lg);
        if bv.bridge.is_null() {
            if bv.preloaded.is_null() {
                sift_f2e_pg_f2scan_note_bridge_probe(s, 0, n, true);
            }
            return n;
        }
        let nalloc = n.max(1) as usize;
        let tids =
            host_alloc_in(ptr::null_mut(), nalloc * size_of::<u64>(), 8, false).cast::<u64>();
        if tids.is_null() {
            return 0;
        }
        let mut dead_local = [0u64; SIFT_DV_MASK_WORDS];
        let dead = if dead_out.is_null() {
            dead_local.as_mut_ptr()
        } else {
            dead_out
        };
        let mut loaded_n = n;
        let (mut bytes_comp, mut any_dead) = (0u64, false);
        sift_f2e_pg_bridge_load_tids(SiftF2ePgBridgeLoadTidsArgs {
            rel,
            cd_map,
            g,
            lg,
            v,
            dg,
            snap,
            tids,
            dead,
            n_out: &mut loaded_n,
            bytes_out: &mut bytes_comp,
            any_dead_out: &mut any_dead,
            err: SiftErrBuf::uninit_header().as_mut_ptr(),
        });
        sift_pg_base::guard::write_opt(any_dead_out, any_dead);
        sift_pg_base::guard::write_opt(dv_done_out, true);
        let bscores =
            host_alloc_in(ptr::null_mut(), nalloc * size_of::<f32>(), 4, false).cast::<f32>();
        sift_f2e_pg_f2scan_set_bscores(s, bscores);
        let cb = if pend_hit {
            Some(pend_dead_cb as _)
        } else {
            None
        };
        let kept = sift_f2_bridge_probe_rows(SiftF2BridgeProbeRowsArgs {
            br: bv.bridge,
            tids,
            n: loaded_n,
            dead: if any_dead { dead } else { ptr::null() },
            pend_dead: cb,
            pend_arg: px.cast_mut().cast(),
            active,
            scores: bscores,
        });
        sift_f2e_pg_f2scan_note_bridge_probe(s, bytes_comp, kept, false);
        if kept == 0 && !bv.bridge_skipped.is_null() {
            *bv.bridge_skipped += 1;
        }
        if kept > 0 && !tids_out.is_null() {
            *tids_out = tids;
        } else {
            host_free_ptr(tids);
        }
        kept
    }
}
pub unsafe fn sift_f2_scan_slab_bridge(
    s: *mut sift_abi::HostF2Scan,
    tids: *const u64,
    n: c_int,
) -> *mut u64 {
    unsafe {
        if s.is_null() {
            return ptr::null_mut();
        }
        let Some(bv) = CF2ScanBridgeView::load(s) else {
            return Default::default();
        };
        if bv.bridge.is_null() {
            return ptr::null_mut();
        }
        let mwords = ((n.max(0) as usize).div_ceil(64)) + 1;
        let mask = host_alloc_in(bv.cx, mwords * size_of::<u64>(), 8, false).cast::<u64>();
        let bscores =
            host_alloc_in(bv.cx, (n.max(1) as usize) * size_of::<f32>(), 4, false).cast::<f32>();
        sift_f2e_pg_f2scan_set_bscores(s, bscores);
        let _ = sift_f2_bridge_slab_rows(bv.bridge, tids, n, mask, bscores);
        mask
    }
}
pub unsafe extern "C" fn sift_f2_scan_append_ext(
    s: *mut sift_abi::HostF2Scan,
    kept: c_int,
) -> c_int {
    if s.is_null() {
        return kept;
    }
    let Some(bv) = CF2ScanBridgeView::load(s) else {
        return Default::default();
    };
    if bv.n_ext_preds > 0 && !bv.preds.is_null() && !bv.ext_preds.is_null() {
        unsafe {
            ptr::copy_nonoverlapping(
                bv.ext_preds,
                bv.preds.add(kept.max(0) as usize),
                bv.n_ext_preds as usize,
            );
        }
    }
    kept + bv.n_ext_preds
}
pub unsafe fn sift_f2_scan_set_ext_preds(
    scan: *mut sift_abi::HostIndexScan,
    preds: *const SiftColPred,
    npreds: c_int,
    parts_skipped: *mut u64,
) {
    unsafe { sift_f2e_pg_scan_set_ext_preds(scan, preds, npreds, parts_skipped) };
}
pub(crate) unsafe fn scan_set_ext_preds_impl(
    scan: *mut sift_abi::HostIndexScan,
    preds: *const SiftColPred,
    npreds: c_int,
    parts_skipped: *mut u64,
) {
    unsafe { sift_f2e_pg_scan_set_ext_preds(scan, preds, npreds, parts_skipped) };
}
pub(crate) unsafe fn scan_set_ext_recheck_impl(scan: *mut sift_abi::HostIndexScan) {
    unsafe { sift_f2e_pg_scan_set_ext_recheck(scan) };
}
pub unsafe fn sift_f2_scan_set_heap_decide(scan: *mut sift_abi::HostIndexScan) {
    unsafe { sift_f2e_pg_scan_set_heap_decide(scan) };
}
