//! Direct C-ABI entrypoints for `scope_cfg_api`.

use core::ffi::{c_char, c_void};
use core::ptr;

use crate::scope::store::cfg::maps::sift_rs_f2b_cfg;
use crate::scope::store::cfg::maps::sift_rs_f2b_cfg_attrs;
use crate::scope::store::cfg::maps::sift_rs_f2b_cfg_options;
use crate::scope::store::cfg::maps::sift_rs_f2b_cfg_validate_opt;
use crate::scope::store::cfg::maps::sift_rs_f2b_granule_elems;
use crate::scope::store::cfg::maps::sift_rs_f2b_map_part_exact;
use crate::scope::store::cfg::maps::sift_rs_f2b_maps_append;
use crate::scope::store::cfg::maps::sift_rs_f2b_maps_count;
use crate::scope::store::cfg::maps::sift_rs_f2b_maps_from_p1;
use crate::scope::store::cfg::maps::sift_rs_f2b_maps_infer;
use crate::scope::store::cfg::maps::sift_rs_f2b_maps_pick;
use crate::scope::store::cfg::maps::sift_rs_f2b_maps_slot_complete;
use crate::scope::store::cfg::maps::sift_rs_f2b_maps_sort;
use crate::scope::store::cfg::maps::sift_rs_f2b_maps_sort_put;
use crate::scope::store::cfg::maps::sift_rs_f2b_maps_want;
use crate::scope::store::cfg::maps::sift_rs_f2b_predicate_col;
use crate::scope::store::cfg::maps::sift_rs_f2b_predicate_filter;
use crate::scope::store::cfg::maps::sift_rs_f2b_predicate_init;
use crate::scope::store::cfg::maps::sift_rs_f2b_predicate_slab;
use crate::scope::store::cfg::maps::sift_rs_f2b_predicate_want;
use crate::scope::store::map_cells::CSiftScopeMapMeasure;
use crate::scope::store::map_cells::CSiftStrCell;
use crate::scope::store::over::core::CSiftMeasMask;

/// Direct C-ABI entrypoint `sift_f2s_cfg`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_cfg(
    rel: *mut sift_abi::HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    ord: i32,
    sc: *mut c_void,
) {
    // SAFETY: invokes `sift_rs_f2b_cfg` under `pg_rs_call`.
    unsafe { crate::pg_status(rel, |eb| sift_rs_f2b_cfg(rel, store, ord, sc.cast(), eb)) };
}

/// Direct C-ABI entrypoint `sift_scope_validate_dims`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_validate_dims(value: *const c_char) {
    // SAFETY: invokes `sift_rs_f2b_cfg_validate_opt` under `pg_rs_call`.
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_cfg_validate_opt(0, value, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_scope_validate_ring_cols`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_validate_ring_cols(value: *const c_char) {
    // SAFETY: invokes `sift_rs_f2b_cfg_validate_opt` under `pg_rs_call`.
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_cfg_validate_opt(1, value, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_scope_validate_measures`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_validate_measures(value: *const c_char) {
    // SAFETY: invokes `sift_rs_f2b_cfg_validate_opt` under `pg_rs_call`.
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_cfg_validate_opt(2, value, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_cfg_options`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_cfg_options(
    base: *mut c_void,
    store: *const sift_pg_table::types::CSiftF2Store,
    ord: i32,
    options: *const c_void,
    sc: *mut c_void,
    missing_ok: bool,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_cfg_options` under `pg_rs_call`.
    unsafe {
        crate::pg_status(base.cast(), |eb| {
            sift_rs_f2b_cfg_options(
                base,
                store,
                ord,
                options.cast(),
                sc.cast(),
                missing_ok,
                &mut ret_val,
                eb,
            )
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_route_attrs`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_route_attrs(
    base: *mut c_void,
    store: *const sift_pg_table::types::CSiftF2Store,
    cfg: *const c_void,
    with_time: bool,
) -> *mut c_void {
    let mut ret_val = ptr::null_mut();
    // SAFETY: invokes `sift_rs_f2b_cfg_attrs` under `pg_rs_call`.
    unsafe {
        crate::pg_status(base.cast(), |eb| {
            sift_rs_f2b_cfg_attrs(base, store, cfg, true, with_time, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_index_attrs`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_index_attrs(
    base: *mut c_void,
    store: *const sift_pg_table::types::CSiftF2Store,
    cfg: *const c_void,
) -> *mut c_void {
    let mut ret_val = ptr::null_mut();
    // SAFETY: invokes `sift_rs_f2b_cfg_attrs` under `pg_rs_call`.
    unsafe {
        crate::pg_status(base.cast(), |eb| {
            sift_rs_f2b_cfg_attrs(base, store, cfg, false, false, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_predicate_col`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_predicate_col(
    rel: *mut sift_abi::HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    att: i16,
) -> i32 {
    let mut ret_val = 0i32;
    // SAFETY: invokes `sift_rs_f2b_predicate_col` under `pg_rs_call`.
    unsafe {
        crate::pg_status(rel, |eb| {
            sift_rs_f2b_predicate_col(rel, store, att, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_predicate_init`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_predicate_init(p: *const c_void) -> *mut c_void {
    let mut ret_val = ptr::null_mut();
    // SAFETY: invokes `sift_rs_f2b_predicate_init` under `pg_rs_call`.
    unsafe {
        let rel = crate::scope::store::parts_rel(p.cast());
        crate::pg_status(rel.cast(), |eb| {
            sift_rs_f2b_predicate_init(p, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_predicate_want`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_predicate_want(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    want: *mut bool,
) {
    // SAFETY: invokes `sift_rs_f2b_predicate_want` under `pg_rs_call`.
    unsafe {
        let rel = crate::scope::store::parts_rel(p.cast());
        crate::pg_status(rel.cast(), |eb| sift_rs_f2b_predicate_want(p, s, want, eb));
    }
}

/// Direct C-ABI entrypoint `sift_f2s_predicate_slab`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_predicate_slab(p: *mut c_void, rb: *const c_void, row: i32) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_predicate_slab` under `pg_rs_call`.
    unsafe {
        let rel = crate::scope::store::parts_rel(p.cast());
        crate::pg_status(rel.cast(), |eb| {
            sift_rs_f2b_predicate_slab(p, rb, row, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_predicate_filter`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_predicate_filter(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    v: *const c_void,
    at: *const u16,
    r: *mut c_void,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_predicate_filter` under `pg_rs_call`.
    unsafe {
        let rel = crate::scope::store::parts_rel(p.cast());
        crate::pg_status(rel.cast(), |eb| {
            sift_rs_f2b_predicate_filter(p, s, v, at, r, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_maps_sort_put`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe extern "C" fn sift_f2s_maps_sort_put(
    arg: *mut c_void,
    m: *const CSiftScopeMapMeasure,
    count: u64,
) {
    // SAFETY: invokes `sift_rs_f2b_maps_sort_put` under `pg_rs_call`.
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_maps_sort_put(arg, m, count, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_maps_count`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_maps_count(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    sink: Option<unsafe extern "C" fn(*mut c_void, *const CSiftScopeMapMeasure, u64)>,
    arg: *mut c_void,
) {
    // SAFETY: invokes `sift_rs_f2b_maps_count` under `pg_rs_call`.
    unsafe {
        let rel = crate::scope::store::parts_rel(p.cast());
        crate::pg_status(rel.cast(), |eb| sift_rs_f2b_maps_count(p, s, sink, arg, eb));
    }
}

/// Direct C-ABI entrypoint `sift_f2s_maps_sort`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_maps_sort(cfg: *const c_void) -> *mut c_void {
    let mut ret_val = ptr::null_mut();
    // SAFETY: invokes `sift_rs_f2b_maps_sort` under `pg_rs_call`.
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_maps_sort(cfg, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_maps_pick`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_maps_pick(
    sort: *mut c_void,
    store: *const sift_pg_table::types::CSiftF2Store,
    cfg: *mut c_void,
    maps: *mut c_void,
) {
    // SAFETY: invokes `sift_rs_f2b_maps_pick` under `pg_rs_call`.
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_maps_pick(sort, store, cfg, maps, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_maps_from_p1`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_maps_from_p1(
    store: *const sift_pg_table::types::CSiftF2Store,
    codecs: *const c_void,
    cfg: *mut c_void,
    maps: *mut c_void,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_maps_from_p1` under `pg_rs_call`.
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_maps_from_p1(store, codecs, cfg, maps, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_maps_infer`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_maps_infer(scan: *mut c_void, cfg: *mut c_void, maps: *mut c_void) {
    // SAFETY: invokes `sift_rs_f2b_maps_infer` under `pg_rs_call`.
    unsafe {
        let rel = crate::scope::store::cursor_rel(scan.cast());
        crate::pg_status(rel.cast(), |eb| sift_rs_f2b_maps_infer(scan, cfg, maps, eb));
    }
}

/// Direct C-ABI entrypoint `sift_f2s_maps_want`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_maps_want(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    map_mask: CSiftMeasMask,
    want: *mut bool,
) {
    // SAFETY: invokes `sift_rs_f2b_maps_want` under `pg_rs_call`.
    unsafe {
        let rel = crate::scope::store::parts_rel(p.cast());
        crate::pg_status(rel.cast(), |eb| {
            sift_rs_f2b_maps_want(p, s, map_mask, want, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_map_part_exact`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_map_part_exact(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    m: *const CSiftScopeMapMeasure,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_map_part_exact` under `pg_rs_call`.
    unsafe {
        let rel = crate::scope::store::parts_rel(p.cast());
        crate::pg_status(rel.cast(), |eb| {
            sift_rs_f2b_map_part_exact(p, s, m, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_granule_elems`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_granule_elems(
    rel: *mut sift_abi::HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    g: u32,
    want: *const bool,
    parent: i32,
    child: i32,
    n_out: *mut u32,
) -> *mut CSiftStrCell {
    let mut ret_val = ptr::null_mut();
    // SAFETY: invokes `sift_rs_f2b_granule_elems` under `pg_rs_call`.
    unsafe {
        crate::pg_status(rel, |eb| {
            sift_rs_f2b_granule_elems(rel, part, g, want, parent, child, n_out, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_maps_slot_complete`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_maps_slot_complete(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_maps_slot_complete` under `pg_rs_call`.
    unsafe {
        let rel = crate::scope::store::parts_rel(p.cast());
        crate::pg_status(rel.cast(), |eb| {
            sift_rs_f2b_maps_slot_complete(p, s, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_maps_append`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_maps_append(
    p: *mut crate::scope::store::structs::CScopeParts,
    maps: *mut c_void,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_maps_append` under `pg_rs_call`.
    unsafe {
        let rel = crate::scope::store::parts_rel(p.cast());
        crate::pg_status(rel.cast(), |eb| {
            sift_rs_f2b_maps_append(p, maps.cast(), &mut ret_val, eb)
        });
    }
    ret_val
}
