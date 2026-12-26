//! C-ABI FFI cutover for `src/col/f2/scan/bridge.c` (`col/f2/scan/int.h`):
//! TID bridge and ctid-range pruning/probing on Format 2 index scans.

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::{
    sift_f2e_pg_bridge_load_tids, sift_f2e_pg_f2scan_bridge_view,
    sift_f2e_pg_f2scan_note_bridge_probe, sift_f2e_pg_f2scan_note_pruned_search,
    sift_f2e_pg_f2scan_set_bscores, sift_f2e_pg_lg_nrows, sift_f2e_pg_scan_set_ext_preds,
    sift_f2e_pg_scan_set_ext_recheck, sift_f2e_pg_scan_set_heap_decide,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::HostMemCtx;

use crate::agg_exec_f2_ffi::f2_proj::CSiftPartDesc;
use crate::f2_part_l0_ffi::zone_verdict::SiftColPred;
use crate::f2e_f2agg_ffi::{host_alloc_in, host_free_ptr};
use crate::flip5_agg_exec::f2_bridge_stream::{
    sift_f2_bridge_granule_excluded, sift_f2_bridge_slab_rows,
};
use crate::flip5_agg_exec::f2_bridge_stream::{
    sift_f2_bridge_part_excluded, sift_f2_bridge_probe_rows, sift_f2_tid_range_excludes,
};
use sift_abi::format::SIFT_DV_MASK_WORDS;

use sift_abi::SiftErrBuf;
pub use sift_abi::ffi::CSiftTidIndexEntry;

const _: () = {
    assert!(size_of::<CSiftTidIndexEntry>() == 24);
};

/// Extracted view of the `F2Scan` bridge fields.
#[repr(C)]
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
    fn load(s: *const c_void) -> Option<Self> {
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
        // SAFETY: non-throwing accessor.
        unsafe { sift_f2e_pg_f2scan_bridge_view(s, &mut bv) };
        Some(bv)
    }
}

#[inline]
unsafe fn sift_f2e_pg_pdel_idx_has(px: *const c_void, tid: u64) -> bool {
    unsafe { crate::f2::agg::common::sift_f2e_pg_pdel_idx_has(px, tid) }
}

#[inline]
unsafe fn sift_cdi_map_remaps(cd_map: *const c_void, g: u32) -> bool {
    unsafe { crate::f2::storage::col_delta::srv_scan::sift_cdi_map_remaps(cd_map.cast(), g) }
}

unsafe extern "C" fn pend_dead_cb(arg: *mut c_void, tid: u64) -> bool {
    // SAFETY: `arg` is a valid `SiftPendDelIndex`.
    unsafe { sift_f2e_pg_pdel_idx_has(arg, tid) }
}

/// Checks whether the scan's TID bridge excludes part `d` (`sift_f2_scan_bridge_part_skip`).
///
/// # Safety
/// `s` and `d` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_bridge_part_skip(
    s: *mut c_void,
    has_col_delta: bool,
    d: *const CSiftPartDesc,
) -> bool {
    if s.is_null() || d.is_null() {
        return false;
    }
    let Some(bv) = CF2ScanBridgeView::load(s) else {
        return Default::default();
    };
    if bv.bridge.is_null() {
        return false;
    }
    // SAFETY: `d` is valid.
    let dr = unsafe { &*d };
    // SAFETY: checks bridge exclusion.
    if !unsafe { sift_f2_bridge_part_excluded(bv.bridge, dr.tid_min, dr.tid_max, has_col_delta) } {
        return false;
    }
    if !bv.bridge_parts_skipped.is_null() {
        // SAFETY: increments counter.
        unsafe { *bv.bridge_parts_skipped += 1 };
    }
    true
}

/// Checks whether the scan's TID bridge excludes granule `g` (`sift_f2_scan_bridge_granule_miss`).
///
/// # Safety
/// `s` and `tix` (when non-null, covering `g`) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_bridge_granule_miss(
    s: *mut c_void,
    cd_map: *const c_void,
    g: u32,
    tix: *const CSiftTidIndexEntry,
) -> bool {
    if s.is_null() || tix.is_null() {
        return false;
    }
    let Some(bv) = CF2ScanBridgeView::load(s) else {
        return Default::default();
    };
    // SAFETY: `g` indexes `tix`.
    let te = unsafe { &*tix.add(g as usize) };
    // SAFETY: checks col_delta remap flag.
    let remapped = unsafe { sift_cdi_map_remaps(cd_map, g) };
    // SAFETY: checks bridge granule exclusion.
    if !unsafe {
        sift_f2_bridge_granule_excluded(bv.bridge, remapped, te.tid_min, te.tid_max, te.blk_bloom)
    } {
        return false;
    }
    // SAFETY: increments `s->grans->pruned_search` if non-null.
    unsafe { sift_f2e_pg_f2scan_note_pruned_search(s) };
    if !bv.bridge_skipped.is_null() {
        // SAFETY: increments counter.
        unsafe { *bv.bridge_skipped += 1 };
    }
    true
}

fn tid_range_excludes_bounds(s: *const c_void, remapped: bool, tid_min: u64, tid_max: u64) -> bool {
    let Some(bv) = CF2ScanBridgeView::load(s) else {
        return false;
    };
    if !bv.tid_range {
        return false;
    }
    sift_f2_tid_range_excludes(bv.tid_lo, bv.tid_hi, remapped, tid_min, tid_max)
}

/// Checks whether the scan's ctid range excludes part `d` (`sift_f2_scan_tid_part_skip`).
///
/// # Safety
/// `s` and `d` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_tid_part_skip(
    s: *const c_void,
    has_col_delta: bool,
    d: *const CSiftPartDesc,
) -> bool {
    if s.is_null() || d.is_null() {
        return false;
    }
    // SAFETY: `d` is valid.
    let dr = unsafe { &*d };
    tid_range_excludes_bounds(s, has_col_delta, dr.tid_min, dr.tid_max)
}

/// Checks whether the scan's ctid range excludes granule `g` (`sift_f2_scan_tid_granule_miss`).
///
/// # Safety
/// `s` and `tix` (covering `g`) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_tid_granule_miss(
    s: *const c_void,
    cd_map: *const c_void,
    g: u32,
    tix: *const CSiftTidIndexEntry,
) -> bool {
    if s.is_null() || tix.is_null() {
        return false;
    }
    // SAFETY: `g` indexes `tix`.
    let te = unsafe { &*tix.add(g as usize) };
    // SAFETY: checks remap flag.
    let remapped = unsafe { sift_cdi_map_remaps(cd_map, g) };
    tid_range_excludes_bounds(s, remapped, te.tid_min, te.tid_max)
}

/// Probes granule `_tid` chunk against `s->bridge` (`sift_f2_scan_bridge_probe`).
///
/// # Safety
/// All pointers must match `sift_f2_scan_bridge_probe`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_scan_bridge_probe(
    rel: *mut c_void,
    s: *mut c_void,
    cd_map: *const c_void,
    g: u32,
    lg: *mut c_void,
    v: *const c_void,
    dg: *const c_void,
    px: *const c_void,
    pend_hit: bool,
    snap: *mut c_void,
    active: *mut u64,
    tids_out: *mut *mut u64,
    dead_out: *mut u64,
    any_dead_out: *mut bool,
    dv_done_out: *mut bool,
) -> c_int {
    if !tids_out.is_null() {
        // SAFETY: `tids_out` is valid.
        unsafe { *tids_out = ptr::null_mut() };
    }
    if !any_dead_out.is_null() {
        // SAFETY: `any_dead_out` is valid.
        unsafe { *any_dead_out = false };
    }
    if !dv_done_out.is_null() {
        // SAFETY: `dv_done_out` is valid.
        unsafe { *dv_done_out = false };
    }
    let Some(bv) = CF2ScanBridgeView::load(s) else {
        return Default::default();
    };
    // SAFETY: non-throwing accessor.
    let n = unsafe { sift_f2e_pg_lg_nrows(lg) };
    if bv.bridge.is_null() {
        if bv.preloaded.is_null() {
            // SAFETY: updates scan granule counters.
            unsafe { sift_f2e_pg_f2scan_note_bridge_probe(s, 0, n, true) };
        }
        return n;
    }

    let nalloc = n.max(1) as usize;
    // SAFETY: allocates `tids` in `CurrentMemoryContext`.
    let tids = unsafe { host_alloc_in(ptr::null_mut(), nalloc * size_of::<u64>(), 8, false) }
        .cast::<u64>();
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
    let mut bytes_comp = 0u64;
    let mut any_dead = false;
    // SAFETY: PG_TRY-guarded C hook loads `_tid` chunk, decodes TIDs, remaps col_delta, and builds DV mask.
    unsafe {
        sift_f2e_pg_bridge_load_tids(
            rel,
            cd_map,
            g,
            lg,
            v,
            dg,
            snap,
            tids,
            dead,
            &mut loaded_n,
            &mut bytes_comp,
            &mut any_dead,
            SiftErrBuf::uninit_header().as_mut_ptr(),
        );
    }
    if !any_dead_out.is_null() {
        // SAFETY: `any_dead_out` is valid.
        unsafe { *any_dead_out = any_dead };
    }
    if !dv_done_out.is_null() {
        // SAFETY: `dv_done_out` is valid.
        unsafe { *dv_done_out = true };
    }
    // SAFETY: allocates `bscores` in `CurrentMemoryContext`.
    let bscores = unsafe { host_alloc_in(ptr::null_mut(), nalloc * size_of::<f32>(), 4, false) }
        .cast::<f32>();
    // SAFETY: stores `bscores` on `s`.
    unsafe { sift_f2e_pg_f2scan_set_bscores(s, bscores) };
    let cb = if pend_hit {
        Some(pend_dead_cb as _)
    } else {
        None
    };
    // SAFETY: probes TIDs against bridge.
    let kept = unsafe {
        sift_f2_bridge_probe_rows(
            bv.bridge,
            tids,
            loaded_n,
            if any_dead { dead } else { ptr::null() },
            cb,
            px.cast_mut(),
            active,
            bscores,
        )
    };
    // SAFETY: updates scan granule counters.
    unsafe { sift_f2e_pg_f2scan_note_bridge_probe(s, bytes_comp, kept, false) };
    if kept == 0 && !bv.bridge_skipped.is_null() {
        // SAFETY: increments counter.
        unsafe { *bv.bridge_skipped += 1 };
    }
    if kept > 0 && !tids_out.is_null() {
        // SAFETY: `tids_out` is valid.
        unsafe { *tids_out = tids };
    } else {
        // SAFETY: frees temporary `tids`.
        unsafe { host_free_ptr(tids.cast::<c_void>()) };
    }
    kept
}

/// Probes slab TIDs against `s->bridge` (`sift_f2_scan_slab_bridge`).
///
/// # Safety
/// `s` and `tids` (`n` entries) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_slab_bridge(
    s: *mut c_void,
    tids: *const u64,
    n: c_int,
) -> *mut u64 {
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
    // SAFETY: allocates in `bv.cx`.
    let mask = unsafe { host_alloc_in(bv.cx, mwords * size_of::<u64>(), 8, false) }.cast::<u64>();
    // SAFETY: allocates in `bv.cx`.
    let bscores = unsafe { host_alloc_in(bv.cx, (n.max(1) as usize) * size_of::<f32>(), 4, false) }
        .cast::<f32>();
    // SAFETY: stores `bscores` on `s`.
    unsafe { sift_f2e_pg_f2scan_set_bscores(s, bscores) };
    // SAFETY: probes slab rows against bridge.
    let _ = unsafe { sift_f2_bridge_slab_rows(bv.bridge, tids, n, mask, bscores) };
    mask
}

/// Appends hybrid ext predicates after `s->preds[0..kept]` (`sift_f2_scan_append_ext`).
///
/// # Safety
/// `s->preds` must have space for `kept + s->n_ext_preds`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_append_ext(s: *mut c_void, kept: c_int) -> c_int {
    if s.is_null() {
        return kept;
    }
    let Some(bv) = CF2ScanBridgeView::load(s) else {
        return Default::default();
    };
    if bv.n_ext_preds > 0 && !bv.preds.is_null() && !bv.ext_preds.is_null() {
        // SAFETY: caller reserved space for `n_ext_preds` after `kept`.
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

/// Sets hybrid ext predicates on `scan` (`sift_f2_scan_set_ext_preds`).
///
/// # Safety
/// `scan` must be a valid `IndexScanDesc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_set_ext_preds(
    scan: *mut c_void,
    preds: *const SiftColPred,
    npreds: c_int,
    parts_skipped: *mut u64,
) {
    // SAFETY: non-throwing C setter.
    unsafe { sift_f2e_pg_scan_set_ext_preds(scan, preds, npreds, parts_skipped) };
}

pub(crate) unsafe fn scan_set_ext_preds_impl(
    scan: *mut c_void,
    preds: *const SiftColPred,
    npreds: c_int,
    parts_skipped: *mut u64,
) {
    // SAFETY: non-throwing C setter.
    unsafe { sift_f2e_pg_scan_set_ext_preds(scan, preds, npreds, parts_skipped) };
}

/// Enables `ext_recheck` on `scan` (`sift_f2_scan_set_ext_recheck`).
///
/// # Safety
/// `scan` must be a valid `IndexScanDesc`.
pub(crate) unsafe fn scan_set_ext_recheck_impl(scan: *mut c_void) {
    // SAFETY: non-throwing C setter.
    unsafe { sift_f2e_pg_scan_set_ext_recheck(scan) };
}

/// Enables `heap_decide` on `scan` (`sift_f2_scan_set_heap_decide`).
///
/// # Safety
/// `scan` must be a valid `IndexScanDesc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_set_heap_decide(scan: *mut c_void) {
    // SAFETY: non-throwing C setter.
    unsafe { sift_f2e_pg_scan_set_heap_decide(scan) };
}
