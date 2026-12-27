//! Direct C-ABI entrypoints for `scope_ops_api`.

use core::ffi::{c_char, c_void};
use core::ptr;

use sift_pg_base::pg::frame::pg_rs_call;

use super::absorb::{
    CSiftScopeRowHits, sift_rs_f2b_absorb, sift_rs_f2b_absorbed_verify, sift_rs_f2b_diff_deltas,
    sift_rs_f2b_exclude_absorbed, sift_rs_f2b_gran_counted, sift_rs_f2b_parts_meta,
    sift_rs_f2b_plan_deltas_unread,
};
use super::ent_batch::{sift_rs_f2b_member_mask, sift_rs_f2b_span_rows};
use super::map_rows::sift_rs_f2b_maps_decode;
use super::mem_replace::{
    CSiftF2Mem, sift_rs_f2b_mem_bytes, sift_rs_f2b_mem_hold, sift_rs_f2b_mem_ints,
    sift_rs_f2b_mem_open, sift_rs_f2b_mem_release, sift_rs_f2b_mem_slab, sift_rs_f2b_mem_translate,
    sift_rs_f2b_mem_translate_stored, sift_rs_f2b_mem_translate_transient,
};
use crate::scope::store::list::cube::sift_rs_f2b_list_cube_attach;
use crate::scope::store::list::cube::sift_rs_f2b_list_cube_layout;
use crate::scope::store::over::core::CSiftMeasMask;
use crate::scope::store::refresh::budget::CSiftF2PartDiff;
use crate::scope::store::refresh::budget::CSiftScopeRefreshBudget;
use crate::scope::store::refresh::budget::sift_rs_f2b_diff_parts_with_mode;
use crate::scope::store::refresh::budget::sift_rs_f2b_input_slice_budget;
use crate::scope::store::refresh::budget::sift_rs_f2b_part_shape;
use crate::scope::store::refresh::budget::sift_rs_f2b_refresh_budget_attach;
use crate::scope::store::refresh::budget::sift_rs_f2b_request_refresh;

/// Direct C-ABI entrypoint `sift_f2s_part_shape`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_part_shape(
    rel: *mut sift_abi::HostRel,
    d: *const c_void,
    part_id: u32,
    ngranules: *mut u32,
    nrows: *mut u64,
) {
    // SAFETY: invokes `sift_rs_f2b_part_shape` under `pg_rs_call`.
    unsafe {
        crate::pg_status(rel, |eb| {
            sift_rs_f2b_part_shape(rel, d, part_id, ngranules, nrows, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_diff_parts_with_mode`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe extern "C" fn sift_f2s_diff_parts_with_mode(
    rel: *mut sift_abi::HostRel,
    old: *const crate::cube::abi::SiftScopeMetaC,
    mr: *const c_void,
    allow_v3_skip: bool,
    d: *mut CSiftF2PartDiff,
) {
    // SAFETY: invokes `sift_rs_f2b_diff_parts_with_mode` under `pg_rs_call`.
    unsafe {
        crate::pg_status(rel, |eb| {
            sift_rs_f2b_diff_parts_with_mode(rel, old, mr, allow_v3_skip, d, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_refresh_budget_attach`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_refresh_budget_attach(
    rb: *mut CSiftScopeRefreshBudget,
    obj: *mut c_void,
) {
    // SAFETY: invokes `sift_rs_f2b_refresh_budget_attach` under `pg_rs_call`.
    unsafe {
        crate::pg_result(ptr::null_mut(), || {
            sift_rs_f2b_refresh_budget_attach(rb, obj)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_input_slice_budget`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_input_slice_budget(
    rel: *mut sift_abi::HostRel,
    full: *const c_void,
    mr: *const c_void,
    cap: u64,
    partial_out: &mut bool,
    total_out: &mut u32,
) -> *mut c_void {
    let mut ret_val = ptr::null_mut();
    // SAFETY: invokes `sift_rs_f2b_input_slice_budget` under `pg_rs_call`.
    unsafe {
        crate::pg_result(rel, || {
            sift_rs_f2b_input_slice_budget(rel, full, mr, cap, partial_out, total_out, &mut ret_val)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2_scope_request_refresh`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_request_refresh(rel: *mut sift_abi::HostRel) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_request_refresh` under `pg_rs_call`.
    unsafe { crate::pg_status(rel, |eb| sift_rs_f2b_request_refresh(rel, &mut ret_val, eb)) };
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_mem_open`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_mem_open(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    sc: *const c_void,
    write: bool,
) -> *mut CSiftF2Mem {
    let mut ret_val = ptr::null_mut();
    // SAFETY: invokes `sift_rs_f2b_mem_open` under `pg_rs_call`.
    unsafe {
        sift_pg_base::pg::frame::pg_result(index, || {
            sift_rs_f2b_mem_open(heap, index, store, sc, write, &mut ret_val)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_mem_hold`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_mem_hold(mem: *mut CSiftF2Mem) {
    // SAFETY: invokes `sift_rs_f2b_mem_hold` under `pg_rs_call`.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_f2b_mem_hold(mem, eb)) };
}

/// Direct C-ABI entrypoint `sift_f2s_mem_release`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_mem_release(mem: *mut CSiftF2Mem) {
    // SAFETY: invokes `sift_rs_f2b_mem_release` under `pg_rs_call`.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_f2b_mem_release(mem, eb)) };
}

/// Direct C-ABI entrypoint `sift_f2s_mem_bytes`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_mem_bytes(
    mem: *mut CSiftF2Mem,
    code: i64,
    len: &mut u32,
) -> *const c_char {
    let mut ret_val = ptr::null();
    // SAFETY: invokes `sift_rs_f2b_mem_bytes` under `pg_rs_call`.
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_mem_bytes(mem, code, len, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_mem_ints`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_mem_ints(
    mem: *mut CSiftF2Mem,
    v: *const c_void,
    leaf: i32,
    at: *const u16,
    n: u32,
    nulls_out: *mut *const u8,
) -> *const i64 {
    let mut ret_val = ptr::null();
    // SAFETY: invokes `sift_rs_f2b_mem_ints` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_mem_ints(mem, v, leaf, at, n, nulls_out, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_mem_translate_stored`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_mem_translate_stored(
    sc: *const c_void,
    words: *const i64,
    nwords: u32,
    changed: &mut *mut i64,
    nchanged: &mut u32,
    limit: u32,
    all_stored: *mut bool,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_mem_translate_stored` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_mem_translate_stored(
                sc,
                words,
                nwords,
                changed,
                nchanged,
                limit,
                all_stored,
                &mut ret_val,
                eb,
            )
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_mem_translate_transient`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_mem_translate_transient(
    sc: *const c_void,
    words: *const i64,
    nwords: u32,
    changed: &mut *mut i64,
    nchanged: &mut u32,
    limit: u32,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_mem_translate_transient` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_mem_translate_transient(
                sc,
                words,
                nwords,
                changed,
                nchanged,
                limit,
                &mut ret_val,
                eb,
            )
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_mem_translate`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_mem_translate(
    sc: *const c_void,
    changed: *mut *mut i64,
    nchanged: *mut u32,
    limit: u32,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_mem_translate` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_mem_translate(sc, changed, nchanged, limit, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_mem_slab`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_mem_slab(
    sc: *const c_void,
    rb: *const c_void,
    r: i32,
    member_out: &mut i64,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_mem_slab` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_mem_slab(sc, rb, r, member_out, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_absorb`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe extern "C" fn sift_f2s_absorb(
    p: *mut crate::scope::store::structs::CScopeParts,
    rel: *mut sift_abi::HostRel,
    diff: *const CSiftF2PartDiff,
    hits: *mut CSiftScopeRowHits,
) -> *mut c_void {
    let mut ret_val = ptr::null_mut();
    // SAFETY: invokes `sift_rs_f2b_absorb` under `pg_rs_call`.
    unsafe {
        crate::pg_status(rel, |eb| {
            sift_rs_f2b_absorb(p, rel, diff, hits, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_parts_meta`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe extern "C" fn sift_f2s_parts_meta(
    p: *mut crate::scope::store::structs::CScopeParts,
    meta: *const c_void,
) {
    // SAFETY: invokes `sift_rs_f2b_parts_meta` under `pg_rs_call`.
    unsafe {
        let rel = super::parts_rel(p.cast());
        crate::pg_status(rel.cast(), |eb| sift_rs_f2b_parts_meta(p, meta.cast(), eb));
    }
}

/// Direct C-ABI entrypoint `sift_f2s_exclude_absorbed`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_exclude_absorbed(
    p: *const crate::scope::store::structs::CScopeParts,
    s: *const c_void,
    g: u32,
    at: *const u16,
    n: u32,
    r: *mut c_void,
) {
    // SAFETY: invokes `sift_rs_f2b_exclude_absorbed` under `pg_rs_call`.
    unsafe {
        let rel = super::parts_rel(p.cast());
        crate::pg_result(rel.cast(), || {
            sift_rs_f2b_exclude_absorbed(p, s, g, at, n, r)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_absorbed_verify`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_absorbed_verify(
    index: *mut sift_abi::HostRel,
    base: *mut c_void,
    m: *const c_void,
) {
    // SAFETY: invokes `sift_rs_f2b_absorbed_verify` under `pg_rs_call`.
    unsafe {
        crate::pg_status(index, |eb| {
            sift_rs_f2b_absorbed_verify(index, base, m.cast(), eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_gran_counted`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_gran_counted(
    p: *mut c_void,
    s: *mut c_void,
    gm: *const c_void,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_gran_counted` under `pg_rs_call`.
    unsafe {
        let rel = super::parts_rel(p.cast());
        crate::pg_status(rel.cast(), |eb| {
            sift_rs_f2b_gran_counted(p.cast(), s.cast(), gm, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_diff_deltas`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe extern "C" fn sift_f2s_diff_deltas(
    rel: *mut sift_abi::HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    sc: *const c_void,
    old: *const c_void,
    mr: *const c_void,
    d: *mut CSiftF2PartDiff,
) {
    // SAFETY: invokes `sift_rs_f2b_diff_deltas` under `pg_rs_call`.
    unsafe {
        crate::pg_status(rel, |eb| {
            sift_rs_f2b_diff_deltas(rel, store, sc.cast(), old.cast(), mr.cast(), d, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_plan_deltas_unread`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_plan_deltas_unread(
    base: *mut c_void,
    index: *mut sift_abi::HostRel,
    meta: *const crate::cube::abi::SiftScopeMetaC,
    plan: *const c_void,
    min_absorb: u64,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_plan_deltas_unread` under `pg_rs_call`.
    unsafe {
        crate::pg_status(base.cast(), |eb| {
            sift_rs_f2b_plan_deltas_unread(
                base,
                index,
                meta,
                plan.cast(),
                min_absorb,
                &mut ret_val,
                eb,
            )
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_maps_decode`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_maps_decode(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    v: *const c_void,
    at: *const u16,
    map_mask: CSiftMeasMask,
    r: *mut c_void,
) {
    // SAFETY: invokes `sift_rs_f2b_maps_decode` under `pg_rs_call`.
    unsafe {
        let rel = super::parts_rel(p.cast());
        crate::pg_result(rel.cast(), || {
            sift_rs_f2b_maps_decode(p, s, v, at, map_mask, r)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_list_cube_attach`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2s_list_cube_attach(
    scan: *mut c_void,
    b: *mut crate::cube::abi::RustScopeBuild,
    legacy_f2: bool,
    excl_leaf: i32,
    first: u32,
    end: u32,
    key_shard_id: u32,
    key_shard_n: u32,
    buf: *mut c_void,
) {
    // SAFETY: invokes `sift_rs_f2b_list_cube_attach` under `pg_rs_call`.
    unsafe {
        let rel = super::cursor_rel(scan.cast());
        crate::pg_result(rel.cast(), || {
            sift_rs_f2b_list_cube_attach(
                scan,
                b,
                legacy_f2,
                excl_leaf,
                first,
                end,
                key_shard_id,
                key_shard_n,
                buf,
            )
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_list_cube_layout`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_list_cube_layout(meta: *const c_void, out: *mut c_void) {
    // SAFETY: invokes `sift_rs_f2b_list_cube_layout` under `pg_rs_call`.
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_list_cube_layout(meta.cast(), out.cast(), eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_member_mask`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe extern "C" fn sift_f2s_member_mask(
    arg: *mut crate::scope::store::structs::CScopeParts,
    members: *const i64,
    n: u32,
    first: u32,
    ng: u32,
    keep: *mut bool,
) {
    // SAFETY: invokes `sift_rs_f2b_member_mask` under `pg_rs_call`.
    unsafe {
        let rel = super::parts_rel(arg.cast());
        crate::pg_status(rel.cast(), |eb| {
            sift_rs_f2b_member_mask(arg, members, n, first, ng, keep, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_span_rows`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_span_rows(
    p: *mut c_void,
    s: *mut c_void,
    g: u32,
    r: *mut c_void,
    gone: *const u16,
    ngone: u32,
    dead: *mut *const u8,
) {
    // SAFETY: invokes `sift_rs_f2b_span_rows` under `pg_rs_call`.
    unsafe {
        let rel = super::parts_rel(p.cast());
        crate::pg_result(rel.cast(), || {
            sift_rs_f2b_span_rows(p, s, g, r, gone, ngone, dead)
        });
    }
}
