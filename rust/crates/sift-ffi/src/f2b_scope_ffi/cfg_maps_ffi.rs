//! Live Rust FFI implementations replacing:
//! - `src/col/f2/scope/cfg.c`
//! - `src/col/f2/scope/map_meas.c`

use core::ffi::{c_char, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};

use super::map_cells::{CSiftScopeMapMeasure, CSiftStrCell};
use super::over_core::CSiftMeasMask;
use crate::ffi_guard;

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_scope_no_dsets: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

use super::cfg_rt::{
    sift_f2b_hook_cfg_attrs_run, sift_f2b_hook_cfg_build, sift_f2b_hook_cfg_fact_leaf,
    sift_f2b_hook_cfg_kept, sift_f2b_hook_cfg_key_order_leaf, sift_f2b_hook_cfg_map_selected,
    sift_f2b_hook_cfg_measure_cuts, sift_f2b_hook_cfg_measure_leaf,
    sift_f2b_hook_cfg_measure_option, sift_f2b_hook_cfg_nscopes, sift_f2b_hook_cfg_options_run,
    sift_f2b_hook_cfg_plain_leaf, sift_f2b_hook_cfg_predicate_col,
    sift_f2b_hook_cfg_predicate_filter, sift_f2b_hook_cfg_predicate_init,
    sift_f2b_hook_cfg_predicate_slab, sift_f2b_hook_cfg_predicate_want,
    sift_f2b_hook_cfg_ring_kind, sift_f2b_hook_cfg_supported, sift_f2b_hook_cfg_validate_opt,
};
use super::mm_count_rt::{
    sift_f2b_hook_mm_append, sift_f2b_hook_mm_count, sift_f2b_hook_mm_from_p1,
    sift_f2b_hook_mm_granule_elems, sift_f2b_hook_mm_infer, sift_f2b_hook_mm_part_exact,
    sift_f2b_hook_mm_pick, sift_f2b_hook_mm_slot_complete, sift_f2b_hook_mm_want,
};
use super::mm_rt::{
    sift_f2b_hook_mm_bind, sift_f2b_hook_mm_bind_from, sift_f2b_hook_mm_cuts_match,
    sift_f2b_hook_mm_key_leaf, sift_f2b_hook_mm_match, sift_f2b_hook_mm_of,
    sift_f2b_hook_mm_possible, sift_f2b_hook_mm_reads, sift_f2b_hook_mm_sort,
    sift_f2b_hook_mm_sort_put,
};

/* ---- 1. cfg.c ---- */

/// Replaces `sift_f2s_plain_leaf` (`src/col/f2/scope/cfg.c`).
///
/// # Safety
/// `d` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_plain_leaf(d: *const c_void) -> bool {
    // SAFETY: inspects column definition flags (infallible).
    unsafe { sift_f2b_hook_cfg_plain_leaf(d) }
}

/// Replaces `sift_f2s_ring_kind` (`src/col/f2/scope/cfg.c`).
///
/// # Safety
/// `d` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_ring_kind(d: *const c_void) -> i32 {
    // SAFETY: inspects column type/store (infallible).
    unsafe { sift_f2b_hook_cfg_ring_kind(d) }
}

/// Replaces `sift_f2s_measure_leaf` (`src/col/f2/scope/cfg.c`).
///
/// # Safety
/// `d` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_measure_leaf(d: *const c_void) -> bool {
    // SAFETY: inspects column definition (infallible).
    unsafe { sift_f2b_hook_cfg_measure_leaf(d) }
}

/// Replaces `sift_f2s_key_order_leaf` (`src/col/f2/scope/cfg.c`).
///
/// # Safety
/// `store` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_key_order_leaf(store: *const c_void, leaf: i32) -> bool {
    // SAFETY: scans store key columns (infallible).
    unsafe { sift_f2b_hook_cfg_key_order_leaf(store, leaf) }
}

/// Replaces `sift_f2s_nscopes` (`src/col/f2/scope/cfg.c`).
///
/// # Safety
/// `store` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_nscopes(store: *const c_void) -> i32 {
    // SAFETY: reads declared scope count (infallible).
    unsafe { sift_f2b_hook_cfg_nscopes(store) }
}

/// Replaces `sift_f2s_supported` (`src/col/f2/scope/cfg.c`).
///
/// # Safety
/// `rel` and `store` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_supported(
    rel: *mut c_void,
    store: *const c_void,
    ord: i32,
) -> bool {
    // SAFETY: checks member leaf support (infallible).
    unsafe { sift_f2b_hook_cfg_supported(rel, store, ord) }
}

/// Replaces `sift_f2s_kept` (`src/col/f2/scope/cfg.c`).
///
/// # Safety
/// `store` must be valid (`sp` may be null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_kept(store: *const c_void, sp: *const c_void, leaf: i32) -> bool {
    // SAFETY: checks whether column is kept by scope spec (infallible).
    unsafe { sift_f2b_hook_cfg_kept(store, sp, leaf) }
}

/// Replaces `sift_f2s_fact_leaf` (`src/col/f2/scope/cfg.c`).
///
/// # Safety
/// `base` and `store` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_fact_leaf(
    base: *mut c_void,
    store: *const c_void,
    att: i16,
) -> i32 {
    // SAFETY: maps attribute number to leaf index (infallible).
    unsafe { sift_f2b_hook_cfg_fact_leaf(base, store, att) }
}

/// Replaces `sift_f2s_measure_option` (`src/col/f2/scope/cfg.c`).
///
/// # Safety
/// `cfg` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_measure_option(cfg: *const c_void, leaf: i32) -> *const c_void {
    // SAFETY: scans `cfg->measure_options` (infallible).
    unsafe { sift_f2b_hook_cfg_measure_option(cfg, leaf) }
}

/// Replaces `sift_f2s_map_selected` (`src/col/f2/scope/cfg.c`).
///
/// # Safety
/// `store` and `cfg` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_map_selected(
    store: *const c_void,
    cfg: *const c_void,
    leaf: i32,
) -> bool {
    // SAFETY: checks map selection (infallible).
    unsafe { sift_f2b_hook_cfg_map_selected(store, cfg, leaf) }
}

/// Replaces `sift_f2s_measure_cuts` (`src/col/f2/scope/cfg.c`).
///
/// # Safety
/// `cfg` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_measure_cuts(cfg: *const c_void, leaf: i32) -> *const f64 {
    // SAFETY: looks up measure cuts (infallible).
    unsafe { sift_f2b_hook_cfg_measure_cuts(cfg, leaf) }
}

/// Replaces `sift_f2s_cfg` (`src/col/f2/scope/cfg.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_cfg(
    rel: *mut c_void,
    store: *const c_void,
    ord: i32,
    sc: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: populates `SiftF2ScopeCfg` inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_cfg_build(rel, store, ord, sc, eb) }
        })
    })
}

/// Replaces `sift_scope_validate_{dims,ring_cols,measures}` (`src/col/f2/scope/cfg.c`).
///
/// # Safety
/// `err` must be valid (`value` may be null).
pub(crate) unsafe fn sift_rs_f2b_cfg_validate_opt(
    kind: i32,
    value: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: validates option string inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_cfg_validate_opt(kind, value, eb) }
        })
    })
}

/// Replaces `sift_f2s_cfg_options` (`src/col/f2/scope/cfg.c`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_cfg_options(
    base: *mut c_void,
    store: *const c_void,
    ord: i32,
    options: *const c_void,
    sc: *mut c_void,
    missing_ok: bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: parses explicit scope options inside `SIFT_HOST_TRY`.
            unsafe {
                sift_f2b_hook_cfg_options_run(base, store, ord, options, sc, missing_ok, ok_out, eb)
            }
        })
    })
}

/// Replaces `sift_f2s_route_attrs` and `sift_f2s_index_attrs` (`src/col/f2/scope/cfg.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_cfg_attrs(
    base: *mut c_void,
    store: *const c_void,
    cfg: *const c_void,
    is_route: bool,
    with_time: bool,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: builds attribute bitmapset inside `SIFT_HOST_TRY`.
            unsafe {
                sift_f2b_hook_cfg_attrs_run(base, store, cfg, is_route, with_time, out_ptr, eb)
            }
        })
    })
}

/// Replaces `sift_f2s_predicate_col` (`src/col/f2/scope/cfg.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_predicate_col(
    rel: *mut c_void,
    store: *const c_void,
    att: i16,
    leaf_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: validates predicate attribute leaf.
            unsafe { sift_f2b_hook_cfg_predicate_col(rel, store, att, leaf_out, eb) }
        })
    })
}

/// Replaces `sift_f2s_predicate_init` (`src/col/f2/scope/cfg.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_predicate_init(
    p: *const c_void,
    pred_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: prepares predicate executor state inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_cfg_predicate_init(p, pred_out, eb) }
        })
    })
}

/// Replaces `sift_f2s_predicate_want` (`src/col/f2/scope/cfg.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_predicate_want(
    p: *mut c_void,
    s: *mut c_void,
    want: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: marks predicate leaves wanted inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_cfg_predicate_want(p, s, want, eb) }
        })
    })
}

/// Replaces `sift_f2s_predicate_slab` (`src/col/f2/scope/cfg.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_predicate_slab(
    p: *mut c_void,
    rb: *const c_void,
    row: i32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: evaluates predicate on slab row inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_cfg_predicate_slab(p, rb, row, ok_out, eb) }
        })
    })
}

/// Replaces `sift_f2s_predicate_filter` (`src/col/f2/scope/cfg.c`).
///
/// # Safety
/// All pointers must be valid (`at` may be null).
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_predicate_filter(
    p: *mut c_void,
    s: *mut c_void,
    v: *const c_void,
    at: *const u16,
    r: *mut c_void,
    any_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: evaluates predicate filter on granule rows inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_cfg_predicate_filter(p, s, v, at, r, any_out, eb) }
        })
    })
}

/* ---- 2. map_meas.c ---- */

/// Replaces `sift_f2s_map_key_leaf` (`src/col/f2/scope/map_meas.c`).
///
/// # Safety
/// `store` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_map_key_leaf(store: *const c_void, val: i32) -> i32 {
    // SAFETY: inspects schema map key leaf (infallible).
    unsafe { sift_f2b_hook_mm_key_leaf(store, val) }
}

/// Replaces `sift_f2s_maps_possible` (`src/col/f2/scope/map_meas.c`).
///
/// # Safety
/// `store` and `cfg` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_maps_possible(store: *const c_void, cfg: *const c_void) -> bool {
    // SAFETY: scans schema leaves (infallible).
    unsafe { sift_f2b_hook_mm_possible(store, cfg) }
}

/// Replaces `sift_f2s_map_reads` (`src/col/f2/scope/map_meas.c`).
///
/// # Safety
/// `store` and `cfg` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_map_reads(
    store: *const c_void,
    cfg: *const c_void,
    leaf: i32,
) -> bool {
    // SAFETY: checks whether any map measure reads `leaf` (infallible).
    unsafe { sift_f2b_hook_mm_reads(store, cfg, leaf) }
}

/// Replaces `sift_f2s_maps_bind_from` (`src/col/f2/scope/map_meas.c`).
///
/// # Safety
/// `cfg` and `store` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_maps_bind_from(
    cfg: *mut c_void,
    store: *const c_void,
    from: i32,
) {
    // SAFETY: binds map measure entries onto `cfg` (infallible).
    unsafe { sift_f2b_hook_mm_bind_from(cfg, store, from) };
}

/// Replaces `sift_f2s_bind_maps` (`src/col/f2/scope/map_meas.c`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_bind_maps(
    cfg: *mut c_void,
    store: *const c_void,
    maps: *const c_void,
) -> bool {
    // SAFETY: validates and binds `maps` onto `cfg` (infallible).
    unsafe { sift_f2b_hook_mm_bind(cfg, store, maps) }
}

/// Replaces `sift_f2s_map_cuts_match` (`src/col/f2/scope/map_meas.c`).
///
/// # Safety
/// `cfg` and `maps` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_map_cuts_match(cfg: *const c_void, maps: *const c_void) -> bool {
    // SAFETY: compares measure bin cuts (infallible).
    unsafe { sift_f2b_hook_mm_cuts_match(cfg, maps) }
}

/// Replaces `sift_f2s_maps_of` (`src/col/f2/scope/map_meas.c`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_maps_of(
    cfg: *mut c_void,
    store: *const c_void,
    meta: *const c_void,
) -> bool {
    // SAFETY: binds `meta->map_meas` onto `cfg` (infallible).
    unsafe { sift_f2b_hook_mm_of(cfg, store, meta) }
}

/// Replaces `sift_f2s_maps_match` (`src/col/f2/scope/map_meas.c`).
///
/// # Safety
/// `cfg` must be valid (`maps` may be NIL/null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_maps_match(cfg: *const c_void, maps: *const c_void) -> bool {
    // SAFETY: compares bound map list (infallible).
    unsafe { sift_f2b_hook_mm_match(cfg, maps) }
}

/// Replaces `sift_f2s_maps_sort_put` (`src/col/f2/scope/map_meas.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_maps_sort_put(
    arg: *mut c_void,
    m: *const CSiftScopeMapMeasure,
    count: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: feeds bytea datum into tuplesort inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_mm_sort_put(arg, m, count, eb) }
        })
    })
}

/// Replaces `sift_f2s_maps_count` (`src/col/f2/scope/map_meas.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_maps_count(
    p: *mut c_void,
    s: *mut c_void,
    sink: Option<unsafe extern "C" fn(*mut c_void, *const CSiftScopeMapMeasure, u64)>,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: counts map keys across part inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_mm_count(p, s, sink, arg, eb) }
        })
    })
}

/// Replaces `sift_f2s_maps_sort` (`src/col/f2/scope/map_meas.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_maps_sort(
    cfg: *const c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: begins bytea tuplesort inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_mm_sort(cfg, out, eb) }
        })
    })
}

/// Replaces `sift_f2s_maps_pick` (`src/col/f2/scope/map_meas.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_maps_pick(
    sort: *mut c_void,
    store: *const c_void,
    cfg: *mut c_void,
    maps: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: ranks candidates and finalizes map measures inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_mm_pick(sort, store, cfg, maps, eb) }
        })
    })
}

/// Replaces `sift_f2s_maps_from_p1` (`src/col/f2/scope/map_meas.c`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_maps_from_p1(
    store: *const c_void,
    codecs: *const c_void,
    cfg: *mut c_void,
    maps: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: infers map measures from Phase-1 codecs inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_mm_from_p1(store, codecs, cfg, maps, ok_out, eb) }
        })
    })
}

/// Replaces `sift_f2s_maps_infer` (`src/col/f2/scope/map_meas.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_maps_infer(
    scan: *mut c_void,
    cfg: *mut c_void,
    maps: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: scans parts and picks map measures inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_mm_infer(scan, cfg, maps, eb) }
        })
    })
}

/// Replaces `sift_f2s_maps_want` (`src/col/f2/scope/map_meas.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_maps_want(
    p: *mut c_void,
    s: *mut c_void,
    map_mask: CSiftMeasMask,
    want: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: marks map columns wanted inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_mm_want(p, s, map_mask, want, eb) }
        })
    })
}

/// Replaces `sift_f2s_map_part_exact` (`src/col/f2/scope/map_meas.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_map_part_exact(
    p: *mut c_void,
    s: *mut c_void,
    m: *const CSiftScopeMapMeasure,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: checks part exactness for map measure inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_mm_part_exact(p, s, m, ok_out, eb) }
        })
    })
}

/// Replaces `sift_f2s_granule_elems` (`src/col/f2/scope/map_meas.c`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_granule_elems(
    rel: *mut c_void,
    part: *mut c_void,
    g: u32,
    want: *const bool,
    parent: i32,
    child: i32,
    n_out: *mut u32,
    cells_out: *mut *mut CSiftStrCell,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: decodes granule array elements inside `SIFT_HOST_TRY`.
            unsafe {
                sift_f2b_hook_mm_granule_elems(
                    rel, part, g, want, parent, child, n_out, cells_out, eb,
                )
            }
        })
    })
}

/// Replaces `sift_f2s_maps_slot_complete` (`src/col/f2/scope/map_meas.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_maps_slot_complete(
    p: *mut c_void,
    s: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: checks slot map completeness inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_mm_slot_complete(p, s, ok_out, eb) }
        })
    })
}

/// Replaces `sift_f2s_maps_append` (`src/col/f2/scope/map_meas.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_maps_append(
    p: *mut c_void,
    maps: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: appends new map keys from added parts inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_mm_append(p, maps, ok_out, eb) }
        })
    })
}
