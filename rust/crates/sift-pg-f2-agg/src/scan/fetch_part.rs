use crate::common::{err_failed, err_status, finish_out};
use crate::consts::{
    OFF_S_BOUND, OFF_S_BOUND_SINK_LEAF, OFF_S_BRIDGE, OFF_S_GRAN_ARG, OFF_S_GRAN_SINK, OFF_S_GRANS,
    OFF_S_NPRED, OFF_S_NRET, OFF_S_NSINK_LEAVES, OFF_S_NSKIP_GENS, OFF_S_PART_DICT_SINK,
    OFF_S_PART_SINK, OFF_S_PINNED_PLAN, OFF_S_PINWIN, OFF_S_PREDS, OFF_S_RET_LEAF, OFF_S_ROUTER,
    OFF_S_ROW_MASK, OFF_S_SINK, OFF_S_SINK_DICT, OFF_S_SINK_LEAVES, OFF_S_TID_RANGE,
    OFF_S_ZONE_SINK, OFF_SCAN_OPAQUE,
};
use crate::leaf::pg::{
    pdel_may_hit, sift_f2_pred_nleaves, sift_f2as_pg_pa_call_zone_sink, sift_f2as_pg_pin_aux,
};
use crate::scan::am_exec::{
    pa_deferred_leaf_zone_impl, pa_deferred_load_elems_impl, pa_part_dicts_answer_impl,
    pa_prefetch_window_impl, pa_zones_check_impl, scan_ambeginscan_impl, scan_amendscan_impl,
    scan_amgetbitmap_impl, scan_amrescan_impl, scan_sink_run_impl,
};
use crate::scan::bridge::CSiftTidIndexEntry;
use crate::scan::frontier::CSiftF2Bound;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostF2Scan, HostPendingIndex, HostRel, SiftErrBuf, SiftStatus};
use sift_f2_part::prune::SIFT_ZONE_NONE;
use sift_pg_agg_exec::f2_proj::CSiftPartDesc;
use sift_pg_f2_storage::storage::abi::structs::CSiftF2PartPin;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColPred, SiftZone};
use sift_pg_table::col::api::SiftColSchema;
const OFF_S_SINK_DEFERRED: usize = 117;
const OFF_S_BRIDGE_SEEN: usize = 3960;
const OFF_S_BRIDGE_SKIPPED: usize = 3968;
const OFF_S_TID_LO: usize = 3992;
const OFF_S_TID_HI: usize = 4000;
const OFF_S_SKIP_GENS: usize = 4056;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftF2PartZone {
    pub min: i64,
    pub max: i64,
}
#[inline]
unsafe fn scan_opaque(scan: *const c_void) -> *mut u8 {
    unsafe { ptr::read(scan.byte_add(OFF_SCAN_OPAQUE).cast::<*mut u8>()) }
}
#[inline]
unsafe fn set_at<T>(base: *mut u8, off: usize, v: T) {
    unsafe { ptr::write(base.add(off).cast::<T>(), v) };
}
#[inline]
unsafe fn get_at<T: Copy>(base: *const u8, off: usize) -> T {
    unsafe { ptr::read(base.add(off).cast::<T>()) }
}
use crate::scan::bridge::sift_cdi_map_remaps;
/* ---- 15 zero-hook direct F2Scan setter exports (`fetch.c`) ---- */
pub(crate) unsafe extern "C" fn sift_f2_scan_set_part_sink(
    scan: *mut c_void,
    part_sink: *const c_void,
) {
    unsafe { set_at(scan_opaque(scan), OFF_S_PART_SINK, part_sink) };
}
pub(crate) unsafe extern "C" fn sift_f2_scan_set_part_dict_sink(
    scan: *mut c_void,
    sink: *const c_void,
) {
    unsafe { set_at(scan_opaque(scan), OFF_S_PART_DICT_SINK, sink) };
}
pub(crate) unsafe extern "C" fn sift_f2_scan_set_zone_sink(
    scan: *mut c_void,
    zone_sink: *const c_void,
) {
    unsafe { set_at(scan_opaque(scan), OFF_S_ZONE_SINK, zone_sink) };
}
pub(crate) unsafe fn sift_f2_scan_set_bound(
    scan: *mut c_void,
    sink_leaf: c_int,
    bound: *const CSiftF2Bound,
) {
    unsafe {
        let s = scan_opaque(scan);
        set_at(s, OFF_S_BOUND, bound);
        set_at(s, OFF_S_BOUND_SINK_LEAF, sink_leaf);
    }
}
pub(crate) unsafe extern "C" fn sift_f2_scan_set_gran_sink(
    scan: *mut c_void,
    gran_sink: *const c_void,
    gran_arg: *mut c_void,
) {
    unsafe {
        let s = scan_opaque(scan);
        set_at(s, OFF_S_GRAN_SINK, gran_sink);
        set_at(s, OFF_S_GRAN_ARG, gran_arg);
    }
}
pub(crate) unsafe extern "C" fn sift_f2_scan_count_granules(
    scan: *mut c_void,
    counts: *mut c_void,
) {
    unsafe { set_at(scan_opaque(scan), OFF_S_GRANS, counts) };
}
pub(crate) unsafe extern "C" fn sift_f2_scan_set_pin_win(scan: *mut c_void, win: *mut c_void) {
    unsafe { set_at(scan_opaque(scan), OFF_S_PINWIN, win) };
}
pub(crate) unsafe extern "C" fn sift_f2_scan_set_dict_leaves(
    scan: *mut c_void,
    dict_leaf: *const bool,
) {
    unsafe { set_at(scan_opaque(scan), OFF_S_SINK_DICT, dict_leaf) };
}
pub(crate) unsafe extern "C" fn sift_f2_scan_set_deferred(scan: *mut c_void, deferred: bool) {
    unsafe { set_at(scan_opaque(scan), OFF_S_SINK_DEFERRED, deferred) };
}
pub unsafe extern "C" fn sift_f2_scan_set_bridge(
    scan: *mut c_void,
    bridge: *const c_void,
    seen: *mut u64,
    skipped: *mut u64,
) {
    unsafe {
        let s = scan_opaque(scan);
        set_at(s, OFF_S_BRIDGE, bridge);
        set_at(s, OFF_S_BRIDGE_SEEN, seen);
        set_at(s, OFF_S_BRIDGE_SKIPPED, skipped);
    }
}
pub(crate) unsafe extern "C" fn sift_f2_scan_set_tid_range(scan: *mut c_void, lo: u64, hi: u64) {
    unsafe {
        let s = scan_opaque(scan);
        set_at(s, OFF_S_TID_RANGE, true);
        set_at(s, OFF_S_TID_LO, lo);
        set_at(s, OFF_S_TID_HI, hi);
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_set_scope_router(scan: *mut c_void, router: *const c_void) {
    unsafe { set_at(scan_opaque(scan), OFF_S_ROUTER, router) };
}
pub(crate) unsafe extern "C" fn sift_f2_scan_set_row_mask(scan: *mut c_void, mask: *const c_void) {
    unsafe { set_at(scan_opaque(scan), OFF_S_ROW_MASK, mask) };
}
pub unsafe extern "C" fn sift_f2_scan_skip_parts(
    scan: *mut c_void,
    gens: *const u64,
    ngens: c_int,
) {
    unsafe {
        let s = scan_opaque(scan);
        set_at(s, OFF_S_SKIP_GENS, gens);
        set_at(s, OFF_S_NSKIP_GENS, ngens);
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_set_plan(scan: *mut c_void, plan: *const c_void) {
    unsafe { set_at(scan_opaque(scan), OFF_S_PINNED_PLAN, plan) };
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
        let base = s.cast::<u8>();
        let (preds, npreds, sink, nret, sink_leaves, nsink_leaves) = (
            get_at::<*const SiftColPred>(base, OFF_S_PREDS),
            get_at::<c_int>(base, OFF_S_NPRED),
            get_at::<*const c_void>(base, OFF_S_SINK),
            get_at::<c_int>(base, OFF_S_NRET),
            get_at::<*const c_int>(base, OFF_S_SINK_LEAVES),
            get_at::<c_int>(base, OFF_S_NSINK_LEAVES),
        );
        let (ret_leaf, sch) = (base.add(OFF_S_RET_LEAF).cast::<c_int>(), &*schema);
        let (cols, mut n) = (sch.cols, 0i32);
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
pub(crate) unsafe extern "C" fn sift_r3_rs_ambeginscan(
    index: *mut HostRel,
    nkeys: c_int,
    norderbys: c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _res = scan_ambeginscan_impl(index, nkeys, norderbys, err);
        finish_out(out, err, _res)
    }
}
pub(crate) unsafe extern "C" fn sift_r3_rs_amrescan(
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
pub(crate) unsafe extern "C" fn sift_r3_rs_scan_sink_run(
    scan: *mut HostF2Scan,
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
pub(crate) unsafe extern "C" fn sift_r3_rs_amgetbitmap(
    scan: *mut HostF2Scan,
    tbm: *mut c_void,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _res = scan_amgetbitmap_impl(scan, tbm, err);
        finish_out(out, err, _res)
    }
}
pub(crate) unsafe extern "C" fn sift_r3_rs_amendscan(
    scan: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { scan_amendscan_impl(scan, err) };
    err_status(err)
}
pub(crate) unsafe extern "C" fn sift_r3_rs_pa_deferred_leaf_zone(
    ctx: *mut c_void,
    leaf: c_int,
    zone_out: *mut SiftZone,
    nrows_out: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _res = pa_deferred_leaf_zone_impl(ctx, leaf, zone_out, nrows_out, err);
        finish_out(out, err, _res)
    }
}
pub(crate) unsafe extern "C" fn sift_r3_rs_pa_deferred_load_elems(
    ctx: *mut c_void,
    leaf: c_int,
    elems: *const u16,
    nelems: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pa_deferred_load_elems_impl(ctx, leaf, elems, nelems, err) };
    err_status(err)
}
pub(crate) unsafe extern "C" fn sift_r3_rs_pa_prefetch_window(
    rel: *mut HostRel,
    s: *mut HostF2Scan,
    pin: *mut c_void,
    pp: *const c_void,
    schema: *const SiftColSchema,
    dir: *const c_void,
    zones: *const *const SiftZone,
    bound_zones: *const SiftZone,
    g0: u32,
    w: *mut c_void,
    tix: *const CSiftTidIndexEntry,
    snap: *mut sift_abi::HostSnap,
    offer_zones: *mut *const SiftZone,
    offer_exc: *mut bool,
    px: *const HostPendingIndex,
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
pub(crate) unsafe extern "C" fn sift_r3_rs_pa_part_dicts_answer(
    rel: *mut HostRel,
    s: *mut HostF2Scan,
    has_col_delta: bool,
    pin: *mut c_void,
    px: *const HostPendingIndex,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _res = pa_part_dicts_answer_impl(rel, s, has_col_delta, pin, px, err);
        finish_out(out, err, _res)
    }
}
pub(crate) unsafe extern "C" fn sift_r3_rs_pa_zones_answer(
    rel: *mut HostRel,
    s: *mut HostF2Scan,
    pin: *mut c_void,
    has_col_delta: bool,
    d: *const CSiftPartDesc,
    px: *const HostPendingIndex,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _res: bool = 'body: {
            let mut ng = 0u32;
            if !pa_zones_check_impl(rel, s, pin, has_col_delta, d, px, &mut ng, err)
                || err_failed(err)
                || ng == 0
            {
                break 'body false;
            }
            let base = s.cast::<u8>();
            let nsink = get_at::<c_int>(base, OFF_S_NSINK_LEAVES);
            let sink_leaves = { get_at::<*const c_int>(base, OFF_S_SINK_LEAVES) };
            if nsink <= 0 || sink_leaves.is_null() {
                break 'body false;
            }
            let zbuf: *mut CSiftF2PartZone =
                crate::proj::sort_open::alloc_host_array(ptr::null_mut(), nsink as usize, 8, false);
            if zbuf.is_null() {
                break 'body false;
            }
            for (j, &leaf) in sift_pg_base::guard::opt_slice(sink_leaves, nsink as usize)
                .iter()
                .enumerate()
            {
                let z =
                    sift_f2as_pg_pin_aux(rel, pin.cast::<CSiftF2PartPin>(), 3, leaf as u32, err)
                        .cast::<SiftZone>();
                if err_failed(err) || z.is_null() {
                    break 'body false;
                }
                let mut mn = i64::MAX;
                let mut mx = i64::MIN;
                for zg in sift_pg_base::guard::opt_slice(z, ng as usize) {
                    if (zg.flags & SIFT_ZONE_NONE) != 0 {
                        break 'body false;
                    }
                    mn = mn.min(zg.min_bits as i64);
                    mx = mx.max(zg.max_bits as i64);
                }
                *zbuf.add(j) = CSiftF2PartZone { min: mn, max: mx };
            }
            sift_f2as_pg_pa_call_zone_sink(s, d.cast(), zbuf.cast(), err)
        };
        finish_out(out, err, _res)
    }
}
