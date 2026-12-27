//! Live Rust FFI implementations replacing:
//! - `src/col/f2/scope/cfg.c`
//! - `src/col/f2/scope/map_meas.c`

use core::ffi::c_void;

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_scope_no_dsets: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

use crate::scope::store::cfg::rt::sift_f2b_hook_cfg_kept;
use crate::scope::store::cfg::rt::sift_f2b_hook_cfg_key_order_leaf;
use crate::scope::store::cfg::rt::sift_f2b_hook_cfg_measure_leaf;
use crate::scope::store::cfg::rt::sift_f2b_hook_cfg_measure_option;
use crate::scope::store::cfg::rt::sift_f2b_hook_cfg_plain_leaf;
use crate::scope::store::cfg::rt::sift_f2b_hook_cfg_ring_kind;
use crate::scope::store::mm_rt::sift_f2b_hook_mm_bind_from;
use crate::scope::store::mm_rt::sift_f2b_hook_mm_cuts_match;
use crate::scope::store::mm_rt::sift_f2b_hook_mm_of;

/* ---- 1. cfg.c ---- */

/// Replaces `sift_f2s_plain_leaf` (`src/col/f2/scope/cfg.c`).
///
/// # Safety
/// `d` must be valid.
pub(crate) unsafe fn sift_f2s_plain_leaf(d: *const c_void) -> bool {
    // SAFETY: inspects column definition flags (infallible).
    unsafe { sift_f2b_hook_cfg_plain_leaf(d.cast()) }
}

/// Replaces `sift_f2s_ring_kind` (`src/col/f2/scope/cfg.c`).
///
/// # Safety
/// `d` must be valid.
pub(crate) unsafe fn sift_f2s_ring_kind(d: *const c_void) -> i32 {
    // SAFETY: inspects column type/store (infallible).
    unsafe { sift_f2b_hook_cfg_ring_kind(d.cast()) }
}

/// Replaces `sift_f2s_measure_leaf` (`src/col/f2/scope/cfg.c`).
///
/// # Safety
/// `d` must be valid.
pub(crate) unsafe fn sift_f2s_measure_leaf(d: *const c_void) -> bool {
    // SAFETY: inspects column definition (infallible).
    unsafe { sift_f2b_hook_cfg_measure_leaf(d.cast()) }
}

/// Replaces `sift_f2s_key_order_leaf` (`src/col/f2/scope/cfg.c`).
///
/// # Safety
/// `store` must be valid.
pub(crate) unsafe fn sift_f2s_key_order_leaf(store: *const c_void, leaf: i32) -> bool {
    // SAFETY: scans store key columns (infallible).
    unsafe { sift_f2b_hook_cfg_key_order_leaf(store.cast(), leaf) }
}

pub(crate) use crate::scope::store::cfg::rt::sift_f2b_hook_cfg_nscopes as sift_f2s_nscopes;

pub(crate) use crate::scope::store::cfg::rt::sift_f2b_hook_cfg_supported as sift_f2s_supported;

/// Replaces `sift_f2s_kept` (`src/col/f2/scope/cfg.c`).
///
/// # Safety
/// `store` must be valid (`sp` may be null).
pub unsafe extern "C" fn sift_f2s_kept(
    store: *const sift_pg_table::types::CSiftF2Store,
    sp: *const c_void,
    leaf: i32,
) -> bool {
    // SAFETY: checks whether column is kept by scope spec (infallible).
    unsafe { sift_f2b_hook_cfg_kept(store, sp.cast(), leaf) }
}

/// Replaces `sift_f2s_measure_option` (`src/col/f2/scope/cfg.c`).
///
/// # Safety
/// `cfg` must be valid.
pub(crate) unsafe fn sift_f2s_measure_option(cfg: *const c_void, leaf: i32) -> *const c_void {
    // SAFETY: scans `cfg->measure_options` (infallible).
    unsafe { sift_f2b_hook_cfg_measure_option(cfg.cast(), leaf) }
}

pub(crate) use crate::scope::store::cfg::rt::sift_f2b_hook_cfg_measure_cuts as sift_f2s_measure_cuts;

pub(crate) use crate::scope::store::cfg::rt::sift_f2b_hook_cfg_build as sift_rs_f2b_cfg;

pub(crate) use crate::scope::store::cfg::rt::sift_f2b_hook_cfg_validate_opt as sift_rs_f2b_cfg_validate_opt;

pub(crate) use crate::scope::store::cfg::rt::sift_f2b_hook_cfg_options_run as sift_rs_f2b_cfg_options;

pub(crate) use crate::scope::store::cfg::rt::sift_f2b_hook_cfg_attrs_run as sift_rs_f2b_cfg_attrs;

pub(crate) use crate::scope::store::cfg::rt::sift_f2b_hook_cfg_predicate_col as sift_rs_f2b_predicate_col;

pub(crate) use crate::scope::store::cfg::rt::sift_f2b_hook_cfg_predicate_init as sift_rs_f2b_predicate_init;

pub(crate) use crate::scope::store::cfg::rt::sift_f2b_hook_cfg_predicate_want as sift_rs_f2b_predicate_want;

pub(crate) use crate::scope::store::cfg::rt::sift_f2b_hook_cfg_predicate_slab as sift_rs_f2b_predicate_slab;

pub(crate) use crate::scope::store::cfg::rt::sift_f2b_hook_cfg_predicate_filter as sift_rs_f2b_predicate_filter;

/* ---- 2. map_meas.c ---- */

pub(crate) use crate::scope::store::mm_rt::sift_f2b_hook_mm_possible as sift_f2s_maps_possible;

pub(crate) use crate::scope::store::mm_rt::sift_f2b_hook_mm_reads as sift_f2s_map_reads;

/// Replaces `sift_f2s_maps_bind_from` (`src/col/f2/scope/map_meas.c`).
///
/// # Safety
/// `cfg` and `store` must be valid.
pub(crate) unsafe fn sift_f2s_maps_bind_from(cfg: *mut c_void, store: *const c_void, from: i32) {
    // SAFETY: binds map measure entries onto `cfg` (infallible).
    unsafe { sift_f2b_hook_mm_bind_from(cfg.cast(), store.cast(), from) };
}

pub(crate) use crate::scope::store::mm_rt::sift_f2b_hook_mm_bind as sift_f2s_bind_maps;

/// Replaces `sift_f2s_map_cuts_match` (`src/col/f2/scope/map_meas.c`).
///
/// # Safety
/// `cfg` and `maps` must be valid.
pub(crate) unsafe fn sift_f2s_map_cuts_match(cfg: *const c_void, maps: *const c_void) -> bool {
    // SAFETY: compares measure bin cuts (infallible).
    unsafe { sift_f2b_hook_mm_cuts_match(cfg, maps.cast()) }
}

/// Replaces `sift_f2s_maps_of` (`src/col/f2/scope/map_meas.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_f2s_maps_of(
    cfg: *mut c_void,
    store: *const sift_pg_table::types::CSiftF2Store,
    meta: *const c_void,
) -> bool {
    // SAFETY: binds `meta->map_meas` onto `cfg` (infallible).
    unsafe { sift_f2b_hook_mm_of(cfg, store, meta.cast()) }
}

pub(crate) use crate::scope::store::mm_rt::sift_f2b_hook_mm_match as sift_f2s_maps_match;

pub(crate) use crate::scope::store::mm_rt::sift_f2b_hook_mm_sort_put as sift_rs_f2b_maps_sort_put;

pub(crate) use crate::scope::store::mm_count_rt::sift_f2b_hook_mm_count as sift_rs_f2b_maps_count;

pub(crate) use crate::scope::store::mm_rt::sift_f2b_hook_mm_sort as sift_rs_f2b_maps_sort;

pub(crate) use crate::scope::store::mm_count_rt::sift_f2b_hook_mm_pick as sift_rs_f2b_maps_pick;

pub(crate) use crate::scope::store::mm_count_rt::sift_f2b_hook_mm_from_p1 as sift_rs_f2b_maps_from_p1;

pub(crate) use crate::scope::store::mm_count_rt::sift_f2b_hook_mm_infer as sift_rs_f2b_maps_infer;

pub(crate) use crate::scope::store::mm_count_rt::sift_f2b_hook_mm_want as sift_rs_f2b_maps_want;

pub(crate) use crate::scope::store::mm_count_rt::sift_f2b_hook_mm_part_exact as sift_rs_f2b_map_part_exact;

pub(crate) use crate::scope::store::mm_count_rt::sift_f2b_hook_mm_granule_elems as sift_rs_f2b_granule_elems;

pub(crate) use crate::scope::store::mm_count_rt::sift_f2b_hook_mm_slot_complete as sift_rs_f2b_maps_slot_complete;

pub(crate) use crate::scope::store::mm_count_rt::sift_f2b_hook_mm_append as sift_rs_f2b_maps_append;
