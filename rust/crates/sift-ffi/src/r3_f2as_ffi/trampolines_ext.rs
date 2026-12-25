//! Direct C-ABI `#[unsafe(no_mangle)]` entrypoints (Part 2: AM, scan, frontier,
//! prefetch, sink_ext, agg_read, store_schema_ops) backed by `pg_rs_call`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::HostMemCtx;

use super::agg_qual_dim::{sift_r3_rs_agg_scan_set_dyn, sift_r3_rs_map_dim_eval_resid};
use super::agg_read::{
    sift_r3_rs_f2agg_begin, sift_r3_rs_f2agg_end, sift_r3_rs_f2agg_entry_meets_time,
    sift_r3_rs_f2agg_granule, sift_r3_rs_f2agg_granule_begin, sift_r3_rs_f2agg_granule_tids_rows,
    sift_r3_rs_f2agg_granule_views_rows, sift_r3_rs_f2agg_part_close,
    sift_r3_rs_f2agg_part_meets_time, sift_r3_rs_f2agg_part_open, sift_r3_rs_f2agg_pending,
    sift_r3_rs_f2agg_time_window,
};
use super::agg_read_ext::{
    sift_r3_rs_f2agg_fetch, sift_r3_rs_f2agg_slab, sift_r3_rs_f2agg_vet, sift_r3_rs_f2agg_zones,
};
use super::agg_scan_arms::{sift_r3_rs_agg_scan_run_arms, sift_r3_rs_agg_scan_set_rows_bound};
use super::agg_table_arms::{
    sift_r3_rs_agg_fold_batch_scored, sift_r3_rs_agg_fold_begin, sift_r3_rs_agg_fold_end,
    sift_r3_rs_agg_scan_table, sift_r3_rs_agg_scan_table_morsels, sift_r3_rs_agg_scan_table_run,
};
use super::pg_req::rd_off;
use super::scan_fetch_part::{
    sift_r3_rs_ambeginscan, sift_r3_rs_amendscan, sift_r3_rs_amgetbitmap, sift_r3_rs_amrescan,
    sift_r3_rs_pa_deferred_leaf_zone, sift_r3_rs_pa_deferred_load_elems,
    sift_r3_rs_pa_part_dicts_answer, sift_r3_rs_pa_prefetch_window, sift_r3_rs_pa_zones_answer,
    sift_r3_rs_scan_sink_run,
};
use super::scan_frontier::{
    sift_r3_rs_scan_point, sift_r3_rs_scan_stride_begin, sift_r3_rs_scan_stride_mask,
    sift_r3_rs_scan_survey, sift_r3_rs_walk_units_frontier,
};
use super::scan_frontier_pin::sift_r3_rs_scan_pinned_frontier;
use super::scan_ord_stream::{
    sift_r3_rs_f2_ord_gettuple, sift_r3_rs_f2_ord_markpos, sift_r3_rs_f2_ord_restrpos,
    sift_r3_rs_f2_scan_sort_put,
};
use super::sink_ext_core::{
    sift_r3_rs_pull_begin, sift_r3_rs_pull_begin_units, sift_r3_rs_pull_end, sift_r3_rs_pull_unit,
};
use super::sink_ext_granule::{sift_r3_rs_pull_next, sift_r3_rs_pull_payload};
use super::store_ops_prefetch::{
    sift_r3_rs_store_prefetch_advance, sift_r3_rs_store_prefetch_close,
    sift_r3_rs_store_prefetch_morsel, sift_r3_rs_store_prefetch_window,
};
use super::store_schema_ops::{sift_r3_rs_ops_leaf_holds, sift_r3_rs_ops_sorted_by};
use crate::f2_part_l0_ffi::zone_verdict::SiftZone;
use crate::f2d_storage_ffi::abi::CGranuleDesc;
use crate::f2d_storage_ffi::abi_structs::{
    CSiftColSchema, CSiftF2PartPin, CSiftPart, CSiftPartDesc, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::prune_ffi::CF2TimeWin;
use crate::f2e_f2agg_ffi::pred::CColView;
use crate::r3_f2_pc_ffi::pg_rs_call;

/* ---- AM / scan_fetch_part / scan_ord_stream / agg_qual_dim ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_ambeginscan(
    index: *mut c_void,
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

#[unsafe(no_mangle)]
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
    scan: *mut c_void,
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_sink_maybe(
    scan: *mut c_void,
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_amgetbitmap(scan: *mut c_void, tbm: *mut c_void) -> i64 {
    let mut r = 0i64;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_amgetbitmap(scan, tbm, &mut r, eb)
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_amendscan(scan: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| sift_r3_rs_amendscan(scan, eb));
    }
}

#[unsafe(no_mangle)]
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

#[unsafe(no_mangle)]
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

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_prefetch_window(
    rel: *mut c_void,
    s: *mut c_void,
    pin: *mut CSiftF2PartPin,
    pp: *const c_void,
    schema: *const CSiftColSchema,
    dir: *const CGranuleDesc,
    zones: *const *const SiftZone,
    bz: *const SiftZone,
    g0: u32,
    w: *mut c_void,
    tix: *const c_void,
    snap: *mut c_void,
    oz: *mut *const SiftZone,
    oe: *mut bool,
    px: *const c_void,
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_part_dicts_answer(
    rel: *mut c_void,
    s: *mut c_void,
    _e: *const CSiftPartitionEntry,
    hcd: bool,
    pin: *mut CSiftF2PartPin,
    px: *const c_void,
) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_pa_part_dicts_answer(rel, s, hcd, pin.cast(), px, &mut r, eb)
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_zones_answer(
    rel: *mut c_void,
    s: *mut c_void,
    pin: *mut CSiftF2PartPin,
    _e: *const CSiftPartitionEntry,
    hcd: bool,
    d: *const CSiftPartDesc,
    px: *const c_void,
) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_pa_zones_answer(rel, s, pin.cast(), hcd, d.cast(), px, &mut r, eb)
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_ord_gettuple(scan: *mut c_void, dir: c_int) -> bool {
    let s: *mut c_void = unsafe { rd_off(scan, 56) };
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_f2_ord_gettuple(scan, s, dir, &mut r, eb)
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_ord_markpos(scan: *mut c_void) {
    let s: *mut c_void = unsafe { rd_off(scan, 56) };
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| sift_r3_rs_f2_ord_markpos(s, eb));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_ord_restrpos(scan: *mut c_void) {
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_agg_scan_set_dyn(
    scan: *mut c_void,
    sp: *const c_void,
    idx: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_agg_scan_set_dyn(scan, sp, idx, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_map_dim_eval_resid(m: *mut c_void, bs: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_map_dim_eval_resid(m, bs, eb)
        });
    }
}

/* ---- agg_table_arms / agg_scan_arms / scan_frontier / store_ops_prefetch ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_agg_scan_table_morsels(
    s: *mut c_void,
    rel: *mut c_void,
    q: *const c_void,
    sn: *mut c_void,
    st: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_agg_scan_table_morsels(s, rel, q.cast(), sn, st, eb)
        });
    }
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_agg_scan_table_run(
    s: *mut c_void,
    rel: *mut c_void,
    q: *const c_void,
    sn: *mut c_void,
    sk: *const u64,
    nsk: c_int,
    st: *mut c_void,
    nc: *const c_void,
    ca: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_agg_scan_table_run(s, rel, q.cast(), sn, sk, nsk, st, nc, ca, eb)
        });
    }
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_scan_table(
    sp: *const c_void,
    g: *mut c_void,
    rel: *mut c_void,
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
            sift_r3_rs_agg_scan_table(sp, g, rel, q.cast(), sn, sk, nsk, stats, st, nc, ca, eb)
        });
    }
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_fold_begin(
    sp: *const c_void,
    g: *mut c_void,
    h: *mut c_void,
    idx: *mut c_void,
    sn: *mut c_void,
    st: *mut c_void,
    rc: *const c_void,
    ra: *mut c_void,
) -> *mut c_void {
    let mut f = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_agg_fold_begin(sp, g, h, idx, sn, st, rc, ra, &mut f, eb)
        });
    }
    f
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_fold_batch_scored(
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fold_end(s: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| sift_r3_rs_agg_fold_end(s, eb));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scan_run_arms(
    c: *mut c_void,
    a: *const c_void,
    h: *mut c_void,
    idx: *mut c_void,
    k: *mut c_void,
    nk: c_int,
    sn: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_agg_scan_run_arms(c, a, h, idx, k, nk, sn, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_agg_scan_set_rows_bound(s: *const c_void, scan: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_agg_scan_set_rows_bound(s, scan, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_survey(scan: *mut c_void) -> u64 {
    let mut r = 0u64;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_scan_survey(scan, &mut r, eb)
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_stride_begin(
    rel: *mut c_void,
    s: *const c_void,
    pin: *mut CSiftF2PartPin,
    pp: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_scan_stride_begin(rel, s, pin.cast(), pp, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_stride_mask(
    rel: *mut c_void,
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_point(
    rel: *mut c_void,
    s: *const c_void,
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

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_walk_units_frontier(
    rel: *mut c_void,
    s: *mut c_void,
    plan: *const c_void,
    snap: *mut c_void,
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

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_scan_pinned_frontier(
    rel: *mut c_void,
    s: *mut c_void,
    schema: *const CSiftColSchema,
    pin: *mut CSiftF2PartPin,
    pp: *const c_void,
    spans: *const c_void,
    nspans: c_int,
    px: *const c_void,
    snap: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_scan_pinned_frontier(
                rel,
                s,
                schema.cast(),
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_prefetch_window(p: *mut c_void, cur_g: u32) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_store_prefetch_window(p, cur_g, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_prefetch_morsel(p: *mut c_void, g_lo: u32, g_hi: u32) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_store_prefetch_morsel(p, g_lo, g_hi, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_prefetch_advance(p: *mut c_void, cur_g: u32) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_store_prefetch_advance(p, cur_g, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_prefetch_close(p: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| sift_r3_rs_store_prefetch_close(p, eb));
    }
}

/* ---- sink_ext / agg_read / store_schema_ops ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pull_begin(
    rel: *mut c_void,
    snap: *mut c_void,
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
pub unsafe extern "C" fn sift_f2_pull_begin_units(
    index: *mut c_void,
    snap: *mut c_void,
    spec: *const c_void,
    staged: *const c_void,
) -> *mut c_void {
    let mut r = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_pull_begin_units(index, snap, spec.cast(), staged, &mut r, eb)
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
pub unsafe extern "C" fn sift_f2_pull_unit(
    p: *mut c_void,
    ref_p: *const c_void,
    first: u32,
    n: u32,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_pull_unit(p, ref_p, first, n, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pull_payload(
    p: *mut c_void,
    i: c_int,
    row: u16,
    len: *mut u32,
) -> *const c_char {
    let mut r = ptr::null();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_pull_payload(p, i, row, len, &mut r, eb)
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pull_next(p: *mut c_void) -> *const c_void {
    let mut r: *const super::agg_small::CSiftF2ExtBatch = ptr::null();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| sift_r3_rs_pull_next(p, &mut r, eb));
    }
    r.cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2agg_begin(
    cx: *mut HostMemCtx,
    sn: *mut c_void,
    oid: u32,
) -> *mut c_void {
    let mut c = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_f2agg_begin(cx, sn, oid, &mut c, eb)
        });
    }
    c
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2agg_end(c: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| sift_r3_rs_f2agg_end(c, eb));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2agg_pending(c: *mut c_void, pid: u64, pd: u32) -> *const c_void {
    let mut p = ptr::null();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_f2agg_pending(c, pid, pd, &mut p, eb)
        });
    }
    p
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2agg_time_window(
    c: *mut c_void,
    e: *const CSiftPartitionEntry,
    w: *const CF2TimeWin,
) -> CF2TimeWin {
    let mut out = MaybeUninit::<CF2TimeWin>::zeroed();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_f2agg_time_window(c, e, w, out.as_mut_ptr(), eb)
        });
        out.assume_init()
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2agg_entry_meets_time(
    c: *mut c_void,
    e: *const CSiftPartitionEntry,
    w: *const CF2TimeWin,
) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_f2agg_entry_meets_time(c, e, w, &mut r, eb)
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2agg_part_meets_time(
    c: *mut c_void,
    e: *const CSiftPartitionEntry,
    d: *const CSiftPartDesc,
    w: *const CF2TimeWin,
) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_f2agg_part_meets_time(c, e, d, w, &mut r, eb)
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2agg_part_open(
    c: *mut c_void,
    e: *const CSiftPartitionEntry,
    d: *const CSiftPartDesc,
    px: *const c_void,
) -> *mut c_void {
    let mut p = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_f2agg_part_open(c, e, d, px, &mut p, eb)
        });
    }
    p
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2agg_part_close(p: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| sift_r3_rs_f2agg_part_close(p, eb));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2agg_granule_begin(
    c: *mut c_void,
    p: *const c_void,
    g: u32,
    st: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_f2agg_granule_begin(c, p, g, st.cast(), eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2agg_granule_tids_rows(
    c: *mut c_void,
    st: *mut c_void,
    r: *const u16,
    nr: c_int,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_f2agg_granule_tids_rows(c, st.cast(), r, nr, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2agg_granule_views_rows(
    c: *mut c_void,
    st: *mut c_void,
    l: *const c_int,
    nl: c_int,
    r: *const u16,
    nr: c_int,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_f2agg_granule_views_rows(c, st.cast(), l, nl, r, nr, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2agg_granule_views(
    c: *mut c_void,
    st: *mut c_void,
    l: *const c_int,
    nl: c_int,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_f2agg_granule_views_rows(c, st.cast(), l, nl, ptr::null(), 0, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2agg_granule(
    c: *mut c_void,
    p: *const c_void,
    g: u32,
    l: *const c_int,
    nl: c_int,
    out: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_f2agg_granule(c, p, g, l, nl, out.cast(), eb)
        });
    }
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn f2agg_slab(
    c: *mut c_void,
    e: *const CSiftPartitionEntry,
    l0: u32,
    px: *const c_void,
    sorted: bool,
    l: *const c_int,
    nl: c_int,
    out: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_f2agg_slab(c, e, l0, px, sorted, l, nl, out.cast(), eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2agg_zones(c: *mut c_void, p: *const c_void, lf: c_int) -> *mut SiftZone {
    let mut z: *mut crate::f2d_storage_ffi::granule_abi::CZone = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_f2agg_zones(c, p, lf, &mut z, eb)
        });
    }
    z.cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2agg_vet(
    c: *mut c_void,
    t: *const u64,
    n: c_int,
    w: c_int,
    m: *mut u64,
) -> u16 {
    let mut r = 0u16;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_f2agg_vet(c, t, n, w, m, &mut r, eb)
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2agg_fetch(
    c: *mut c_void,
    a: u64,
    at: *const i16,
    n: c_int,
    v: *mut usize,
    nl: *mut bool,
) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_f2agg_fetch(c, a, at, n, v.cast(), nl, &mut r, eb)
        });
    }
    r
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
