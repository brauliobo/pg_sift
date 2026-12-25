//! C-ABI FFI cutover for:
//! - `src/col/f2/scan/am.c`
//! - `src/col/f2/scan/fetch.c` (15 zero-hook direct setters + bitmap/tuple/sink/endscan)
//! - `src/col/f2/scan/part_answer.c`

use core::ffi::{c_int, c_void};
use core::ptr;

use crate::agg_exec_f2_ffi::f2_proj::CSiftPartDesc;
use crate::am_table_ffi::col_api::SiftColSchema;
use crate::f2_part_l0_ffi::zone_verdict::{SiftColDef, SiftColPred, SiftZone};
use crate::f2d_storage_ffi::abi_structs::CSiftF2PartPin;
use crate::f2e_f2agg_ffi::scan_bridge::CSiftTidIndexEntry;
use crate::r3_f2as_ffi::pg_leaf::{
    CSiftTidIndexEntry as PgTidIndexEntry, pdel_may_hit, sift_f2_pred_nleaves,
    sift_f2as_pg_pa_call_zone_sink, sift_f2as_pg_pin_aux,
};
use crate::r3_f2as_ffi::scan_am_exec::{
    pa_deferred_leaf_zone_impl, pa_deferred_load_elems_impl, pa_part_dicts_answer_impl,
    pa_prefetch_window_impl, pa_zones_check_impl, scan_ambeginscan_impl, scan_amendscan_impl,
    scan_amgetbitmap_impl, scan_amrescan_impl, scan_sink_run_impl,
};
use crate::r3_f2as_ffi::scan_frontier::CSiftF2Bound;
use crate::r3_f2as_ffi::{err_failed, err_status, finish_out};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_part::prune::SIFT_ZONE_NONE;

// Verified byte offsets in `IndexScanDescData` and `F2Scan` (`col/f2/scan/int.h`).
const OFF_SCAN_OPAQUE: usize = 56;
const OFF_S_SINK: usize = 8;
const OFF_S_PART_SINK: usize = 24;
const OFF_S_PART_DICT_SINK: usize = 32;
const OFF_S_ZONE_SINK: usize = 40;
const OFF_S_BOUND: usize = 48;
const OFF_S_BOUND_SINK_LEAF: usize = 56;
const OFF_S_GRAN_ARG: usize = 64;
const OFF_S_GRAN_SINK: usize = 72;
const OFF_S_SINK_LEAVES: usize = 104;
const OFF_S_NSINK_LEAVES: usize = 112;
const OFF_S_SINK_DEFERRED: usize = 117;
const OFF_S_SINK_DICT: usize = 120;
const OFF_S_PREDS: usize = 152;
const OFF_S_NPRED: usize = 168;
const OFF_S_NRET: usize = 2076;
const OFF_S_RET_LEAF: usize = 2208;
const OFF_S_BRIDGE: usize = 3952;
const OFF_S_BRIDGE_SEEN: usize = 3960;
const OFF_S_BRIDGE_SKIPPED: usize = 3968;
const OFF_S_TID_RANGE: usize = 3984;
const OFF_S_TID_LO: usize = 3992;
const OFF_S_TID_HI: usize = 4000;
const OFF_S_ROUTER: usize = 4008;
const OFF_S_SKIP_GENS: usize = 4056;
const OFF_S_NSKIP_GENS: usize = 4064;
const OFF_S_ROW_MASK: usize = 4072;
const OFF_S_PINNED_PLAN: usize = 4080;
const OFF_S_GRANS: usize = 5512;
const OFF_S_PINWIN: usize = 5528;

/// C-ABI mirror of `SiftF2PartZone` (`src/col/f2/sink/sink.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftF2PartZone {
    pub min: i64,
    pub max: i64,
}

#[inline]
unsafe fn scan_opaque(scan: *const c_void) -> *mut u8 {
    // SAFETY: `IndexScanDescData.opaque` sits at verified offset `OFF_SCAN_OPAQUE`.
    unsafe { ptr::read(scan.cast::<u8>().add(OFF_SCAN_OPAQUE).cast::<*mut u8>()) }
}

#[inline]
unsafe fn set_at<T>(base: *mut u8, off: usize, v: T) {
    // SAFETY: caller ensures `base` is a live `F2Scan *` and `off` matches C layout.
    unsafe { ptr::write(base.add(off).cast::<T>(), v) };
}

#[inline]
unsafe fn get_at<T: Copy>(base: *const u8, off: usize) -> T {
    // SAFETY: caller ensures `base` is a live `F2Scan *` and `off` matches C layout.
    unsafe { ptr::read(base.add(off).cast::<T>()) }
}

unsafe extern "C" {
    fn sift_cdi_map_remaps(cd_map: *const c_void, g: u32) -> bool;
}

/* ---- 15 zero-hook direct F2Scan setter exports (`fetch.c`) ---- */

/// # Safety
/// `scan` must be a valid `IndexScanDesc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_set_part_sink(scan: *mut c_void, part_sink: *const c_void) {
    // SAFETY: writes `s->part_sink`.
    unsafe { set_at(scan_opaque(scan), OFF_S_PART_SINK, part_sink) };
}

/// # Safety
/// `scan` must be a valid `IndexScanDesc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_set_part_dict_sink(scan: *mut c_void, sink: *const c_void) {
    // SAFETY: writes `s->part_dict_sink`.
    unsafe { set_at(scan_opaque(scan), OFF_S_PART_DICT_SINK, sink) };
}

/// # Safety
/// `scan` must be a valid `IndexScanDesc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_set_zone_sink(scan: *mut c_void, zone_sink: *const c_void) {
    // SAFETY: writes `s->zone_sink`.
    unsafe { set_at(scan_opaque(scan), OFF_S_ZONE_SINK, zone_sink) };
}

/// # Safety
/// `scan` must be a valid `IndexScanDesc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_set_bound(
    scan: *mut c_void,
    sink_leaf: c_int,
    bound: *const CSiftF2Bound,
) {
    // SAFETY: writes `s->bound` and `s->bound_sink_leaf`.
    unsafe {
        let s = scan_opaque(scan);
        set_at(s, OFF_S_BOUND, bound);
        set_at(s, OFF_S_BOUND_SINK_LEAF, sink_leaf);
    }
}

/// # Safety
/// `scan` must be a valid `IndexScanDesc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_set_gran_sink(
    scan: *mut c_void,
    gran_sink: *const c_void,
    gran_arg: *mut c_void,
) {
    // SAFETY: writes `s->gran_sink` and `s->gran_arg`.
    unsafe {
        let s = scan_opaque(scan);
        set_at(s, OFF_S_GRAN_SINK, gran_sink);
        set_at(s, OFF_S_GRAN_ARG, gran_arg);
    }
}

/// # Safety
/// `scan` must be a valid `IndexScanDesc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_count_granules(scan: *mut c_void, counts: *mut c_void) {
    // SAFETY: writes `s->grans`.
    unsafe { set_at(scan_opaque(scan), OFF_S_GRANS, counts) };
}

/// # Safety
/// `scan` must be a valid `IndexScanDesc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_set_pin_win(scan: *mut c_void, win: *mut c_void) {
    // SAFETY: writes `s->pinwin`.
    unsafe { set_at(scan_opaque(scan), OFF_S_PINWIN, win) };
}

/// # Safety
/// `scan` must be a valid `IndexScanDesc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_set_dict_leaves(scan: *mut c_void, dict_leaf: *const bool) {
    // SAFETY: writes `s->sink_dict`.
    unsafe { set_at(scan_opaque(scan), OFF_S_SINK_DICT, dict_leaf) };
}

/// # Safety
/// `scan` must be a valid `IndexScanDesc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_set_deferred(scan: *mut c_void, deferred: bool) {
    // SAFETY: writes `s->sink_deferred`.
    unsafe { set_at(scan_opaque(scan), OFF_S_SINK_DEFERRED, deferred) };
}

/// # Safety
/// `scan` must be a valid `IndexScanDesc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_set_bridge(
    scan: *mut c_void,
    bridge: *const c_void,
    seen: *mut u64,
    skipped: *mut u64,
) {
    // SAFETY: writes bridge fields on `F2Scan`.
    unsafe {
        let s = scan_opaque(scan);
        set_at(s, OFF_S_BRIDGE, bridge);
        set_at(s, OFF_S_BRIDGE_SEEN, seen);
        set_at(s, OFF_S_BRIDGE_SKIPPED, skipped);
    }
}

/// # Safety
/// `scan` must be a valid `IndexScanDesc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_set_tid_range(scan: *mut c_void, lo: u64, hi: u64) {
    // SAFETY: writes TID range fields on `F2Scan`.
    unsafe {
        let s = scan_opaque(scan);
        set_at(s, OFF_S_TID_RANGE, true);
        set_at(s, OFF_S_TID_LO, lo);
        set_at(s, OFF_S_TID_HI, hi);
    }
}

/// # Safety
/// `scan` must be a valid `IndexScanDesc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_set_scope_router(scan: *mut c_void, router: *const c_void) {
    // SAFETY: writes `s->router`.
    unsafe { set_at(scan_opaque(scan), OFF_S_ROUTER, router) };
}

/// # Safety
/// `scan` must be a valid `IndexScanDesc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_set_row_mask(scan: *mut c_void, mask: *const c_void) {
    // SAFETY: writes `s->row_mask`.
    unsafe { set_at(scan_opaque(scan), OFF_S_ROW_MASK, mask) };
}

/// # Safety
/// `scan` must be a valid `IndexScanDesc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_skip_parts(
    scan: *mut c_void,
    gens: *const u64,
    ngens: c_int,
) {
    // SAFETY: writes `s->skip_gens` and `s->nskip_gens`.
    unsafe {
        let s = scan_opaque(scan);
        set_at(s, OFF_S_SKIP_GENS, gens);
        set_at(s, OFF_S_NSKIP_GENS, ngens);
    }
}

/// # Safety
/// `scan` must be a valid `IndexScanDesc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_set_plan(scan: *mut c_void, plan: *const c_void) {
    // SAFETY: writes `s->pinned_plan`.
    unsafe { set_at(scan_opaque(scan), OFF_S_PINNED_PLAN, plan) };
}

/* ---- Direct exports from `part_answer.c` ---- */

/// Direct export of `sift_f2_pending_granule` (`part_answer.c`).
///
/// # Safety
/// Pointers must be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pending_granule(
    cd_map: *const c_void,
    g: u32,
    px: *const c_void,
    tix: *const CSiftTidIndexEntry,
) -> bool {
    if px.is_null() {
        return false;
    }
    if tix.is_null() {
        return true;
    }
    // SAFETY: pure non-throwing checks.
    unsafe { sift_cdi_map_remaps(cd_map, g) || pdel_may_hit(px, tix.cast::<PgTidIndexEntry>()) }
}

/// Direct export of `sift_f2_scan_used_cols` (`part_answer.c`).
///
/// # Safety
/// `s`, `schema`, `used`, and `all_used` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_used_cols(
    s: *const c_void,
    schema: *const SiftColSchema,
    used: *mut bool,
    all_used: *mut bool,
) -> c_int {
    if s.is_null() || schema.is_null() || used.is_null() || all_used.is_null() {
        return 0;
    }
    let base = s.cast::<u8>();
    // SAFETY: reads verified `F2Scan` offsets.
    let (preds, npreds, sink, nret, sink_leaves, nsink_leaves) = unsafe {
        (
            get_at::<*const SiftColPred>(base, OFF_S_PREDS),
            get_at::<c_int>(base, OFF_S_NPRED),
            get_at::<*const c_void>(base, OFF_S_SINK),
            get_at::<c_int>(base, OFF_S_NRET),
            get_at::<*const c_int>(base, OFF_S_SINK_LEAVES),
            get_at::<c_int>(base, OFF_S_NSINK_LEAVES),
        )
    };
    // SAFETY: `ret_leaf` array sits at `OFF_S_RET_LEAF`.
    let ret_leaf = unsafe { base.add(OFF_S_RET_LEAF).cast::<c_int>() };
    // SAFETY: `schema` is valid.
    let sch = unsafe { &*schema };
    let cols = sch.cols.cast::<SiftColDef>();
    let mut n = 0i32;

    for k in 0..npreds.max(0) as usize {
        // SAFETY: `k < npreds`.
        let pred = unsafe { preds.add(k) };
        // SAFETY: `pred` is valid.
        let col = unsafe { (*pred).col };
        // SAFETY: pure leaf count lookup.
        let nl = unsafe { sift_f2_pred_nleaves(cols, pred) };
        for c in col..(col + nl) {
            // SAFETY: `c` indexes `used`.
            let slot = unsafe { &mut *used.add(c as usize) };
            if !*slot {
                *slot = true;
                n += 1;
            }
        }
    }
    if sink.is_null() {
        for j in 0..nret.max(0) as usize {
            // SAFETY: `j < nret`.
            let c = unsafe { *ret_leaf.add(j) } as usize;
            // SAFETY: `c` indexes `used`.
            let slot = unsafe { &mut *used.add(c) };
            if !*slot {
                *slot = true;
                n += 1;
            }
        }
    }
    for j in 0..nsink_leaves.max(0) as usize {
        // SAFETY: `j < nsink_leaves`.
        let c = unsafe { *sink_leaves.add(j) } as usize;
        // SAFETY: `c` indexes `used`.
        let slot = unsafe { &mut *used.add(c) };
        if !*slot {
            *slot = true;
            n += 1;
        }
    }
    for c in 0..sch.ncols.max(0) as usize {
        // SAFETY: `c < sch.ncols`.
        if unsafe { *used.add(c) } {
            // SAFETY: `c < sch.ncols`.
            let par = unsafe { (*cols.add(c)).parent };
            if par >= 0 {
                // SAFETY: `par` indexes `used`.
                let slot = unsafe { &mut *used.add(par as usize) };
                if !*slot {
                    *slot = true;
                    n += 1;
                }
            }
        }
    }
    // SAFETY: `all_used` is valid.
    unsafe { *all_used = n == sch.ncols };
    n
}

/* ---- Guarded Rust workers for `am.c`, `fetch.c`, `part_answer.c` ---- */

/// # Safety
/// Pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_ambeginscan(
    index: *mut c_void,
    nkeys: c_int,
    norderbys: c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res = unsafe { scan_ambeginscan_impl(index, nkeys, norderbys, err) };
    unsafe { finish_out(out, err, _res) }
}

/// # Safety
/// Pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_amrescan(
    scan: *mut c_void,
    scankey: *mut c_void,
    nscankeys: c_int,
    orderbys: *mut c_void,
    norderbys: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { scan_amrescan_impl(scan, scankey, nscankeys, orderbys, norderbys, err) };
    err_status(err)
}

/// # Safety
/// Pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_scan_sink_run(
    scan: *mut c_void,
    sink: *const c_void,
    arg: *mut c_void,
    leaves: *const c_int,
    nleaves: c_int,
    maybe: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { scan_sink_run_impl(scan, sink, arg, leaves, nleaves, maybe, err) };
    err_status(err)
}

/// # Safety
/// Pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_amgetbitmap(
    scan: *mut c_void,
    tbm: *mut c_void,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res = unsafe { scan_amgetbitmap_impl(scan, tbm, err) };
    unsafe { finish_out(out, err, _res) }
}

/// # Safety
/// Pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_amendscan(
    scan: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { scan_amendscan_impl(scan, err) };
    err_status(err)
}

/// # Safety
/// Pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_pa_deferred_leaf_zone(
    ctx: *mut c_void,
    leaf: c_int,
    zone_out: *mut SiftZone,
    nrows_out: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res = unsafe { pa_deferred_leaf_zone_impl(ctx, leaf, zone_out, nrows_out, err) };
    unsafe { finish_out(out, err, _res) }
}

/// # Safety
/// Pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_pa_deferred_load_elems(
    ctx: *mut c_void,
    leaf: c_int,
    elems: *const u16,
    nelems: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pa_deferred_load_elems_impl(ctx, leaf, elems, nelems, err) };
    err_status(err)
}

/// # Safety
/// Pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_pa_prefetch_window(
    rel: *mut c_void,
    s: *mut c_void,
    pin: *mut c_void,
    pp: *const c_void,
    schema: *const SiftColSchema,
    dir: *const c_void,
    zones: *const *const SiftZone,
    bound_zones: *const SiftZone,
    g0: u32,
    w: *mut c_void,
    tix: *const CSiftTidIndexEntry,
    snap: *mut c_void,
    offer_zones: *mut *const SiftZone,
    offer_exc: *mut bool,
    px: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pa_prefetch_window_impl(
            rel,
            s,
            pin,
            pp,
            schema,
            dir,
            zones,
            bound_zones,
            g0,
            w,
            tix,
            snap,
            offer_zones,
            offer_exc,
            px,
            err,
        );
    }
    err_status(err)
}

/// # Safety
/// Pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_pa_part_dicts_answer(
    rel: *mut c_void,
    s: *mut c_void,
    has_col_delta: bool,
    pin: *mut c_void,
    px: *const c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res = unsafe { pa_part_dicts_answer_impl(rel, s, has_col_delta, pin, px, err) };
    unsafe { finish_out(out, err, _res) }
}

/// # Safety
/// Pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_pa_zones_answer(
    rel: *mut c_void,
    s: *mut c_void,
    pin: *mut c_void,
    has_col_delta: bool,
    d: *const CSiftPartDesc,
    px: *const c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res: bool = 'body: {
        let mut ng = 0u32;
        if unsafe { !pa_zones_check_impl(rel, s, pin, has_col_delta, d, px, &mut ng, err) }
            || err_failed(err)
            || ng == 0
        {
            break 'body false;
        }
        let base = s.cast::<u8>();
        let nsink = unsafe { get_at::<c_int>(base, OFF_S_NSINK_LEAVES) };
        let sink_leaves = unsafe { get_at::<*const c_int>(base, OFF_S_SINK_LEAVES) };
        if nsink <= 0 || sink_leaves.is_null() {
            break 'body false;
        }
        let zbuf: *mut CSiftF2PartZone = unsafe {
            super::proj_sort_open::alloc_host_array(ptr::null_mut(), nsink as usize, 8, false)
        };
        if zbuf.is_null() {
            break 'body false;
        }
        for j in 0..nsink as usize {
            let leaf = unsafe { *sink_leaves.add(j) };
            let z = unsafe {
                sift_f2as_pg_pin_aux(rel, pin.cast::<CSiftF2PartPin>(), 3, leaf as u32, err)
            }
            .cast::<SiftZone>();
            if err_failed(err) || z.is_null() {
                break 'body false;
            }
            let mut mn = i64::MAX;
            let mut mx = i64::MIN;
            for g in 0..ng as usize {
                let zg = unsafe { &*z.add(g) };
                if (zg.flags & SIFT_ZONE_NONE) != 0 {
                    break 'body false;
                }
                mn = mn.min(zg.min_bits as i64);
                mx = mx.max(zg.max_bits as i64);
            }
            unsafe { *zbuf.add(j) = CSiftF2PartZone { min: mn, max: mx } };
        }
        unsafe { sift_f2as_pg_pa_call_zone_sink(s, d.cast(), zbuf.cast(), err) }
    };
    unsafe { finish_out(out, err, _res) }
}
