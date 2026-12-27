use core::ffi::{c_int, c_void};
use core::ptr;

use crate::leaf::pg_req::rd_off;
use crate::scan::fetch_part::{
    sift_r3_rs_ambeginscan, sift_r3_rs_amendscan, sift_r3_rs_amgetbitmap, sift_r3_rs_amrescan,
    sift_r3_rs_pa_deferred_leaf_zone, sift_r3_rs_pa_deferred_load_elems,
    sift_r3_rs_pa_part_dicts_answer, sift_r3_rs_pa_prefetch_window, sift_r3_rs_pa_zones_answer,
    sift_r3_rs_scan_sink_run,
};
use crate::scan::frontier::{
    sift_r3_rs_scan_point, sift_r3_rs_scan_stride_begin, sift_r3_rs_scan_stride_mask,
    sift_r3_rs_scan_survey, sift_r3_rs_walk_units_frontier,
};
use crate::scan::frontier_pin::sift_r3_rs_scan_pinned_frontier;
use crate::scan::ord_stream::{
    sift_r3_rs_f2_ord_gettuple, sift_r3_rs_f2_ord_markpos, sift_r3_rs_f2_ord_restrpos,
    sift_r3_rs_f2_scan_sort_put,
};
use crate::sink::core::{sift_r3_rs_pull_begin, sift_r3_rs_pull_end};
use crate::sink::granule::sift_r3_rs_pull_next;
use crate::source::pred::CColView;
use crate::source::scan_arms::sift_r3_rs_agg_scan_run_arms;
use crate::source::store_ops_prefetch::{
    sift_r3_rs_store_prefetch_advance, sift_r3_rs_store_prefetch_close,
    sift_r3_rs_store_prefetch_morsel, sift_r3_rs_store_prefetch_window,
};
use crate::source::store_schema_ops::{sift_r3_rs_ops_leaf_holds, sift_r3_rs_ops_sorted_by};
use crate::source::table_arms::{
    sift_r3_rs_agg_fold_batch_scored, sift_r3_rs_agg_fold_begin, sift_r3_rs_agg_fold_end,
    sift_r3_rs_agg_scan_table,
};
use sift_pg_f2_storage::storage::abi::base::CGranuleDesc;
use sift_pg_f2_storage::storage::abi::structs::{
    CSiftColSchema, CSiftF2PartPin, CSiftPart, CSiftPartDesc, CSiftPartitionEntry,
};
use sift_pg_f2_storage::storage::common::pg_rs_call;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;

/* ---- AM / scan_fetch_part / scan_ord_stream / agg_qual_dim ---- */

pub unsafe extern "C" fn sift_f2_ambeginscan(
    index: *mut sift_abi::HostRel,
    nkeys: c_int,
    norderbys: c_int,
) -> *mut c_void {
    let mut r = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_ambeginscan(index, nkeys, norderbys, &mut r, eb)
        });
    }
    r
}

pub unsafe extern "C" fn sift_f2_amrescan(
    scan: *mut c_void,
    scankey: *mut c_void,
    nscankeys: c_int,
    orderbys: *mut c_void,
    norderbys: c_int,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_amrescan(scan, scankey, nscankeys, orderbys, norderbys, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_sink(
    scan: *mut sift_abi::HostF2Scan,
    sink: *const c_void,
    arg: *mut c_void,
    leaves: *const c_int,
    nleaves: c_int,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_scan_sink_run(scan, sink, arg, leaves, nleaves, false, eb)
        });
    }
}

pub unsafe extern "C" fn sift_f2_scan_sink_maybe(
    scan: *mut sift_abi::HostF2Scan,
    sink: *const c_void,
    arg: *mut c_void,
    leaves: *const c_int,
    nleaves: c_int,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_scan_sink_run(scan, sink, arg, leaves, nleaves, true, eb)
        });
    }
}

pub unsafe extern "C" fn sift_f2_amgetbitmap(
    scan: *mut sift_abi::HostF2Scan,
    tbm: *mut c_void,
) -> i64 {
    let mut r = 0i64;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_amgetbitmap(scan, tbm, &mut r, eb)
        });
    }
    r
}

pub unsafe extern "C" fn sift_f2_amendscan(scan: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| sift_r3_rs_amendscan(scan, eb));
    }
}

pub unsafe extern "C" fn sift_f2_deferred_leaf_zone(
    ctx: *mut c_void,
    leaf: c_int,
    z: *mut SiftZone,
    nr: *mut u32,
) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_pa_deferred_leaf_zone(ctx, leaf, z, nr, &mut r, eb)
        });
    }
    r
}

pub unsafe extern "C" fn sift_f2_deferred_load_elems(
    ctx: *mut c_void,
    leaf: c_int,
    elems: *const u16,
    nelems: c_int,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_pa_deferred_load_elems(ctx, leaf, elems, nelems, eb)
        });
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_prefetch_window(
    rel: *mut sift_abi::HostRel,
    s: *mut sift_abi::HostF2Scan,
    pin: *mut CSiftF2PartPin,
    pp: *const c_void,
    schema: *const CSiftColSchema,
    dir: *const CGranuleDesc,
    zones: *const *const SiftZone,
    bz: *const SiftZone,
    g0: u32,
    w: *mut c_void,
    tix: *const c_void,
    snap: *mut sift_abi::HostSnap,
    oz: *mut *const SiftZone,
    oe: *mut bool,
    px: *const sift_abi::HostPendingIndex,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_pa_prefetch_window(
                rel,
                s,
                pin.cast(),
                pp,
                schema.cast(),
                dir.cast(),
                zones,
                bz,
                g0,
                w,
                tix.cast(),
                snap,
                oz,
                oe,
                px,
                eb,
            )
        });
    }
}

pub unsafe extern "C" fn sift_f2_part_dicts_answer(
    rel: *mut sift_abi::HostRel,
    s: *mut sift_abi::HostF2Scan,
    _e: *const CSiftPartitionEntry,
    hcd: bool,
    pin: *mut CSiftF2PartPin,
    px: *const sift_abi::HostPendingIndex,
) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_pa_part_dicts_answer(rel, s, hcd, pin.cast(), px, &mut r, eb)
        });
    }
    r
}

pub unsafe extern "C" fn sift_f2_zones_answer(
    rel: *mut sift_abi::HostRel,
    s: *mut sift_abi::HostF2Scan,
    pin: *mut CSiftF2PartPin,
    _e: *const CSiftPartitionEntry,
    hcd: bool,
    d: *const CSiftPartDesc,
    px: *const sift_abi::HostPendingIndex,
) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_pa_zones_answer(rel, s, pin.cast(), hcd, d, px, &mut r, eb)
        });
    }
    r
}

pub unsafe extern "C" fn sift_f2_ord_gettuple(scan: *mut sift_abi::HostF2Scan, dir: c_int) -> bool {
    let s: *mut c_void = unsafe { rd_off(scan, 56) };
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_f2_ord_gettuple(scan, s, dir, &mut r, eb)
        });
    }
    r
}

pub unsafe extern "C" fn sift_f2_ord_markpos(scan: *mut c_void) {
    let s: *mut c_void = unsafe { rd_off(scan, 56) };
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| sift_r3_rs_f2_ord_markpos(s, eb));
    }
}

pub unsafe extern "C" fn sift_f2_ord_restrpos(scan: *mut sift_abi::HostF2Scan) {
    let s: *mut c_void = unsafe { rd_off(scan, 56) };
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_f2_ord_restrpos(scan, s, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_sort_put(
    s: *mut c_void,
    sc: *const CSiftColSchema,
    tid: u64,
    maybe: bool,
    v: *const CColView,
    r: c_int,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_f2_scan_sort_put(s, sc.cast(), tid, maybe, v.cast(), r, eb)
        });
    }
}

/* ---- agg_table_arms / agg_scan_arms / scan_frontier / store_ops_prefetch ---- */

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_agg_scan_table(
    sp: *const c_void,
    g: *mut c_void,
    rel: *mut sift_abi::HostRel,
    q: *const c_void,
    sn: *mut c_void,
    sk: *const u64,
    nsk: c_int,
    stats: *mut c_void,
    st: *mut c_void,
    nc: *const c_void,
    ca: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_agg_scan_table(
                sp,
                g,
                rel,
                q.cast(),
                sn.cast(),
                sk,
                nsk,
                stats,
                st,
                nc,
                ca,
                eb,
            )
        });
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_agg_fold_begin(
    sp: *const c_void,
    g: *mut c_void,
    h: *mut c_void,
    idx: *mut sift_abi::HostRel,
    sn: *mut sift_abi::HostSnap,
    st: *mut c_void,
    rc: *const c_void,
    ra: *mut c_void,
) -> *mut c_void {
    let mut f = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_agg_fold_begin(sp, g, h.cast(), idx, sn, st, rc, ra, &mut f, eb)
        });
    }
    f
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_agg_fold_batch_scored(
    s: *mut c_void,
    t: *const u64,
    l: *const u64,
    m: *const u64,
    v: *const c_void,
    sc: *const f32,
    tot: c_int,
    vt: *const c_void,
    va: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_agg_fold_batch_scored(s, t, l, m, v, sc, tot, vt, va, eb)
        });
    }
}

pub(crate) unsafe extern "C" fn sift_agg_fold_end(s: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| sift_r3_rs_agg_fold_end(s, eb));
    }
}

pub(crate) unsafe extern "C" fn sift_agg_scan_run_arms(
    c: *mut c_void,
    a: *const c_void,
    h: *mut c_void,
    idx: *mut sift_abi::HostRel,
    k: *mut c_void,
    nk: c_int,
    sn: *mut sift_abi::HostSnap,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_agg_scan_run_arms(c, a, h.cast(), idx, k, nk, sn, eb)
        });
    }
}

pub(crate) unsafe extern "C" fn sift_f2_scan_survey(scan: *mut sift_abi::HostF2Scan) -> u64 {
    let mut r = 0u64;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_scan_survey(scan, &mut r, eb)
        });
    }
    r
}

pub unsafe extern "C" fn sift_f2_scan_stride_begin(
    rel: *mut sift_abi::HostRel,
    s: *const sift_abi::HostF2Scan,
    pin: *mut CSiftF2PartPin,
    pp: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_scan_stride_begin(rel, s, pin.cast(), pp, eb)
        });
    }
}

pub unsafe extern "C" fn sift_f2_scan_stride_mask(
    rel: *mut sift_abi::HostRel,
    part: *const CSiftPart,
    pp: *const c_void,
    g: u32,
    nrows: c_int,
    active: *mut u64,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_scan_stride_mask(rel, part.cast(), pp, g, nrows, active, eb)
        });
    }
}

pub unsafe extern "C" fn sift_f2_scan_point(
    rel: *mut sift_abi::HostRel,
    s: *const sift_abi::HostF2Scan,
    schema: *const CSiftColSchema,
    pin: *mut CSiftF2PartPin,
    patched: bool,
    cands: *mut c_void,
) -> *mut c_void {
    let mut r = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_scan_point(
                rel,
                s,
                schema.cast(),
                pin.cast(),
                patched,
                cands,
                &mut r,
                eb,
            )
        });
    }
    r
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_walk_units_frontier(
    rel: *mut sift_abi::HostRel,
    s: *mut c_void,
    plan: *const c_void,
    snap: *mut sift_abi::HostSnap,
    staged: *const u64,
    nstaged: c_int,
    fn_cb: *const c_void,
    arg: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_walk_units_frontier(rel, s, plan, snap, staged, nstaged, fn_cb, arg, eb)
        });
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_scan_pinned_frontier(
    rel: *mut sift_abi::HostRel,
    s: *mut sift_abi::HostF2Scan,
    schema: *const CSiftColSchema,
    pin: *mut CSiftF2PartPin,
    pp: *const c_void,
    spans: *const c_void,
    nspans: c_int,
    px: *const sift_abi::HostPendingIndex,
    snap: *mut sift_abi::HostSnap,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_scan_pinned_frontier(
                rel,
                s,
                schema,
                pin.cast(),
                pp,
                spans,
                nspans,
                px,
                snap,
                eb,
            )
        });
    }
}

pub unsafe extern "C" fn sift_store_prefetch_window(p: *mut c_void, cur_g: u32) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_store_prefetch_window(p, cur_g, eb)
        });
    }
}

pub unsafe extern "C" fn sift_store_prefetch_morsel(p: *mut c_void, g_lo: u32, g_hi: u32) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_store_prefetch_morsel(p, g_lo, g_hi, eb)
        });
    }
}

pub unsafe extern "C" fn sift_store_prefetch_advance(p: *mut c_void, cur_g: u32) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_store_prefetch_advance(p, cur_g, eb)
        });
    }
}

pub unsafe extern "C" fn sift_store_prefetch_close(p: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| sift_r3_rs_store_prefetch_close(p, eb));
    }
}

/* ---- sink_ext / agg_read / store_schema_ops ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pull_begin(
    rel: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
    spec: *const c_void,
) -> *mut c_void {
    let mut r = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_pull_begin(rel, snap, spec.cast(), &mut r, eb)
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pull_end(p: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| sift_r3_rs_pull_end(p, eb));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pull_next(p: *mut c_void) -> *const c_void {
    let mut r = ptr::null();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| sift_r3_rs_pull_next(p, &mut r, eb));
    }
    r.cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_ops_leaf_holds(r: u32, t: bool, a: c_int, c: c_int) -> bool {
    let mut res = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_ops_leaf_holds(r, t, a, c, &mut res, eb)
        });
    }
    res
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_ops_sorted_by(r: u32, t: bool, a: *const c_int, n: c_int) -> bool {
    let mut res = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_ops_sorted_by(r, t, a, n, &mut res, eb)
        });
    }
    res
}
