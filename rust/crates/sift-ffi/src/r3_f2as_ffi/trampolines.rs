//! Direct C-ABI `#[unsafe(no_mangle)]` entrypoints backed by `pg_rs_call`,
//! replacing the `SIFT_RS_CALL` trampolines previously in `src/host_pg/f2_agg_pg_f2as*.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

pub use super::trampolines_ext::*;

use sift_abi::HostMemCtx;

use super::agg_datum_sink::{sift_r3_rs_f2_agg_fill_datum, sift_r3_rs_f2_agg_sink};
use super::agg_plan_injective::{
    sift_r3_rs_agg_preagg_map_injective, sift_r3_rs_agg_scan_morsel_begin,
    sift_r3_rs_agg_scan_morsel_set_cdview, sift_r3_rs_agg_scan_morsel_stream,
    sift_r3_rs_agg_scan_plan, sift_r3_rs_agg_scan_plan_stream,
};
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
use super::agg_small::{
    sift_r3_rs_agg_price_preagg, sift_r3_rs_derived_list_close_mvcc_cache,
    sift_r3_rs_derived_list_mvcc_cached, sift_r3_rs_two_fanout_slab_batch,
};
use super::agg_table_arms::{
    sift_r3_rs_agg_fold_batch_scored, sift_r3_rs_agg_fold_begin, sift_r3_rs_agg_fold_end,
    sift_r3_rs_agg_scan_table, sift_r3_rs_agg_scan_table_morsels, sift_r3_rs_agg_scan_table_run,
};
use super::pg_leaf::CF2Batch;
use super::pg_req::rd_off;
use super::preagg_live_elem::{
    sift_r3_rs_preagg_elem_live_replay_row, sift_r3_rs_preagg_elem_patch_matches_group,
};
use super::proj_ctx_key::{
    CSiftAggBaseParts, sift_r3_rs_proj_ctx_open, sift_r3_rs_proj_part_of,
    sift_r3_rs_proj_plan_rest_rows, sift_r3_rs_proj_pred_of_key, sift_r3_rs_proj_preds_of_keys,
    sift_r3_rs_proj_rest_size,
};
use super::proj_host_store::{
    sift_r3_rs_agg_host_base, sift_r3_rs_agg_host_dv_dead, sift_r3_rs_agg_host_scan_rest,
    sift_r3_rs_f2_store_bind_quals, sift_r3_rs_f2_store_compile_quals,
    sift_r3_rs_f2_store_key_preds, sift_r3_rs_f2_store_par_plan, sift_r3_rs_f2_store_par_stream,
};
use super::proj_sort_exec::{
    sift_r3_rs_proj_sort_begin, sift_r3_rs_proj_sort_end, sift_r3_rs_sort_part_next,
};
use super::proj_sort_ios::{
    sift_r3_rs_sort_bound_fixed, sift_r3_rs_sort_exec_limit, sift_r3_rs_sort_ios_answers,
    sift_r3_rs_sort_ios_fill, sift_r3_rs_sort_plan_limit, sift_r3_rs_vet_cache_end,
    sift_r3_rs_vet_cache_put, sift_r3_rs_vet_cache_take,
};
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
use crate::agg_exec_f2_ffi::f2_proj::CSiftCell;
use crate::agg_exec_f2_ffi::f2_proj::CSiftProjPred;
use crate::f2_part_l0_ffi::zone_verdict::SiftZone;
use crate::f2d_storage_ffi::abi::CGranuleDesc;
use crate::f2d_storage_ffi::abi_structs::{
    CSiftColSchema, CSiftF2PartPin, CSiftPart, CSiftPartDesc, CSiftPartitionEntry,
};
use crate::f2e_f2agg_ffi::preagg_core_ffi::abi::CSiftAggProjHost;
use crate::f2e_f2agg_ffi::preagg_elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::f2e_f2agg_ffi::pred::CColView;
use crate::flip5_agg_exec::CSiftGranuleDict;
use crate::r3_f2_pc_ffi::pg_rs_call;

const SIZEOF_SCAN_KEY_DATA: usize = 72;

/* ---- agg_small / agg_datum_sink / agg_plan_injective / preagg_live_elem ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_price_preagg(
    root: *mut c_void,
    rel: *mut c_void,
    base: u32,
    spec: *mut c_void,
    scan: *const c_void,
    groups: f64,
    input_rows: f64,
    path: *mut c_void,
    scale_out: *mut f64,
) -> f64 {
    let mut r = 0.0f64;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_agg_price_preagg(
                root, rel, base, spec, scan, groups, input_rows, path, scale_out, &mut r, eb,
            )
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn two_preagg_fanout_slab_batch(
    ctxs: *mut c_void,
    narms: c_int,
    lead_idx: c_int,
    arms: *mut c_void,
    smap: *const c_void,
    slab_shared: *const bool,
    b: *const c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_two_fanout_slab_batch(
                ctxs,
                narms,
                lead_idx,
                arms,
                smap.cast(),
                slab_shared,
                b.cast(),
                eb,
            )
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_list_mvcc_cached(
    cache: *mut *mut c_void,
    cache_cx: *mut HostMemCtx,
    dlp: *mut c_void,
    snap: *mut c_void,
) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_derived_list_mvcc_cached(cache, cache_cx, dlp, snap, &mut r, eb)
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_list_close_mvcc_cache(mvcc_cache: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_derived_list_close_mvcc_cache(mvcc_cache, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_agg_fill_datum(
    c: *mut c_void,
    views: *const CColView,
    off: c_int,
    n: c_int,
    cx: *mut HostMemCtx,
    mask: *const u64,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_f2_agg_fill_datum(c.cast(), views, off, n, cx, mask, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_agg_sink(arg: *mut c_void, b: *const CF2Batch) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| sift_r3_rs_f2_agg_sink(arg, b, eb));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scan_plan_stream(
    s: *mut c_void,
    r: *const c_void,
    b: usize,
    e: *const c_void,
    a: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_agg_scan_plan_stream(s, r, b, e, a, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scan_morsel_stream(
    s: *mut c_void,
    l: *const c_void,
    a: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_agg_scan_morsel_stream(s, l, a, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scan_morsel_set_cdview(
    s: *mut c_void,
    rf: *const c_void,
    a: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_agg_scan_morsel_set_cdview(s, rf, a, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scan_plan(s: *mut c_void, r: *const c_void, o: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| sift_r3_rs_agg_scan_plan(s, r, o, eb));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scan_morsel_begin(s: *mut c_void, d: *const u64, n: u32) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_agg_scan_morsel_begin(s, d, n, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_map_injective(
    spec: *const c_void,
    em: *mut c_void,
    eev: *mut c_void,
    pipe: *const c_void,
    dict: *const CSiftGranuleDict,
    pcx: *mut HostMemCtx,
    keep: *mut u64,
) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_agg_preagg_map_injective(spec, em, eev, pipe, dict, pcx, keep, &mut r, eb)
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_elem_patch_matches_group(
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    p: *const c_void,
) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_preagg_elem_patch_matches_group(o, cd, p, &mut r, eb)
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_elem_live_replay_row(
    o: *const CSiftF2GranOffer,
    v: *const c_void,
    cd: *const CSiftPreaggCubeDesc,
    dicts: *const c_void,
    gran: *mut c_void,
    cell_cap: *mut u32,
    row: u16,
) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_preagg_elem_live_replay_row(
                o,
                v,
                cd,
                dicts.cast(),
                gran.cast(),
                cell_cap,
                row,
                &mut r,
                eb,
            )
        });
    }
    r
}

/* ---- proj_host_store / proj_ctx_key / proj_sort_ios / proj_sort_exec ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_host_base(
    h: *const c_void,
    pp: *mut *const c_void,
    sk: bool,
) -> CSiftAggBaseParts {
    let mut b = MaybeUninit::<CSiftAggBaseParts>::zeroed();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_agg_host_base(h, pp, sk, b.as_mut_ptr().cast(), eb)
        });
        b.assume_init()
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_host_dv_dead(
    h: *const c_void,
    b: *const c_void,
    i: c_int,
) -> *mut c_void {
    let mut p = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_agg_host_dv_dead(h, b, i, &mut p, eb)
        });
    }
    p
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_host_scan_rest(
    h: *const c_void,
    plan: *const c_void,
    skip: *const u64,
    nskip: c_int,
    leaves: *const c_int,
    nleaves: c_int,
    fn_cb: *const c_void,
    arg: *mut c_void,
) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_agg_host_scan_rest(
                h, plan, skip, nskip, leaves, nleaves, fn_cb, arg, &mut r, eb,
            )
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_store_par_plan(s: *mut c_void, out: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_f2_store_par_plan(s, out, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_store_par_stream(
    s: *mut c_void,
    bytes: usize,
    emit: *const c_void,
    arg: *mut c_void,
) -> usize {
    let mut r = 0usize;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_f2_store_par_stream(s, bytes, emit, arg, &mut r, eb)
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_store_key_preds(
    r: *mut c_void,
    st: *const c_void,
    k: *const c_void,
    nk: c_int,
    cx: *mut HostMemCtx,
    out: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_f2_store_key_preds(r, st, k, nk, cx.cast(), out.cast(), eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_store_compile_quals(
    r: *mut c_void,
    st: *const c_void,
    q: *const c_void,
    jq: *mut c_void,
    cx: *mut HostMemCtx,
    out: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_f2_store_compile_quals(r, st, q, jq, cx.cast(), out.cast(), eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_store_bind_quals(
    r: *mut c_void,
    st: *const c_void,
    q: *mut c_void,
    ec: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_f2_store_bind_quals(r, st, q.cast(), ec, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_proj_ctx_open(c: *mut c_void, h: *const c_void) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_proj_ctx_open(c.cast(), h, true, &mut r, eb)
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_proj_ctx_open_ro(c: *mut c_void, h: *const c_void) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_proj_ctx_open(c.cast(), h, false, &mut r, eb)
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_proj_rest_size(
    c: *const c_void,
    s: *const c_void,
    rows: *mut f64,
    bytes: *mut f64,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_proj_rest_size(c.cast(), s.cast(), rows, bytes, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_proj_plan_rest_rows(
    h: CSiftAggProjHost,
    name: *const c_char,
    all: f64,
) -> f64 {
    let mut r = 0.0f64;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_proj_plan_rest_rows((&raw const h).cast(), name, all, &mut r, eb)
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_proj_part_of(
    s: *const c_void,
    gen_val: u64,
) -> *const CSiftPartDesc {
    let mut r: *const crate::agg_exec_f2_ffi::f2_proj::CSiftPartDesc = ptr::null();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_proj_part_of(s.cast(), gen_val, &mut r, eb)
        });
    }
    r.cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_proj_pred_of_key(
    store: *const c_void,
    td: *mut c_void,
    sk: *const c_void,
    out: *mut CSiftProjPred,
    cx: *mut HostMemCtx,
) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_proj_pred_of_key(store, td, sk, out, cx, &mut r, eb)
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_proj_preds_of_keys(
    store: *const c_void,
    td: *mut c_void,
    keys: *const c_void,
    nkeys: c_int,
    out: *mut *mut CSiftProjPred,
    cx: *mut HostMemCtx,
) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_proj_preds_of_keys(
                store,
                td,
                keys,
                nkeys,
                SIZEOF_SCAN_KEY_DATA,
                out,
                cx,
                &mut r,
                eb,
            )
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_pg_sort_part_next_cb(
    arg: *mut c_void,
    tid: *mut u64,
    row: *mut *const CSiftCell,
) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_sort_part_next(arg, tid, row, &mut r, eb)
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_sort_ios_fill(
    slot: *mut c_void,
    cols: *const c_void,
    store: *const c_void,
    row: *const CSiftCell,
    cx: *mut HostMemCtx,
) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_sort_ios_fill(slot, cols.cast(), store, row, cx, &mut r, eb)
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_sort_ios_answers(
    guard: *mut c_void,
    snap: *mut c_void,
    rel: *mut c_void,
    addr: u64,
    vmbuf: *mut c_int,
) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_sort_ios_answers(guard, snap, rel, addr, vmbuf, &mut r, eb)
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_proj_vet_cache_put(
    c: *mut c_void,
    cx: *mut HostMemCtx,
    tid: u64,
    src: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_vet_cache_put(c.cast(), cx, tid, src, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_proj_vet_cache_take(
    c: *mut c_void,
    tid: u64,
    dst: *mut c_void,
) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_vet_cache_take(c.cast(), tid, dst, &mut r, eb)
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_proj_vet_cache_end(c: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| sift_r3_rs_vet_cache_end(c.cast(), eb));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_sort_bound_fixed(e: *const c_void) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_sort_bound_fixed(e, &mut r, eb)
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_sort_plan_limit(
    root: *mut c_void,
    q: *const c_void,
    guess: i64,
) -> c_int {
    let mut r = 0 as c_int;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_sort_plan_limit(root, q, guess, &mut r, eb)
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_sort_exec_limit(
    limit_expr: *mut c_void,
    offset_expr: *mut c_void,
    econtext: *mut c_void,
) -> c_int {
    let mut r = 0 as c_int;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_sort_exec_limit(limit_expr, offset_expr, econtext, &mut r, eb)
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_proj_sort_begin(
    h: *const c_void,
    q: *const c_void,
    vet: *const c_void,
    vet_arg: *mut c_void,
    vet_all: bool,
    cx: *mut HostMemCtx,
) -> *mut c_void {
    let mut r = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut sp = ptr::null_mut();
            let st = sift_r3_rs_proj_sort_begin(
                h,
                q.cast(),
                *(&raw const vet).cast(),
                vet_arg,
                vet_all,
                cx,
                &mut sp,
                eb,
            );
            r = sp.cast();
            st
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2_card_view(relid: u32, is_table: bool) -> *const c_void {
    let mut ctx = [0u64; 32];
    unsafe {
        crate::r3_core_ffi::errctx_extlock::sift_errctx_push(ctx.as_mut_ptr().cast(), relid);
        let r = crate::f2e_f2agg_ffi::card_mstats::card::sift_f2_agg_card_view(relid, is_table);
        crate::r3_core_ffi::errctx_extlock::sift_errctx_pop(ctx.as_mut_ptr().cast());
        r.cast()
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_proj_sort_end(s: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| sift_r3_rs_proj_sort_end(s.cast(), eb));
    }
}
