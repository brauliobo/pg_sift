//! Direct C-ABI entrypoints for `core/f2/{col_delta,extent,vis}.h` and `col/f2/col_delta/idx.h`
//! via `pg_rs_call`, eliminating 37 `SIFT_RS_CALL` trampolines from `src/host_pg/core_f2_fm_pg.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_manifest::wire::{SiftColDeltaAnchor, SiftPartDesc, SiftPartitionEntry};

use crate::f2_fsm_manifest_ffi::CSiftExtent;
use crate::f2_fsm_manifest_ffi::col_delta_types::{
    CSiftColDeltaBatch, CSiftColDeltaPatch, CSiftColDeltaStage, CSiftStageColDelta,
};
use crate::r3_core_ffi::pg_rs_call;
use crate::r3_csys_ffi::vis::CSiftVis;
use crate::r3_f2_fm_ffi::col_delta_core::chain::{
    sift_rs_col_delta_batch_add, sift_rs_col_delta_batch_split, sift_rs_col_delta_chain_append,
    sift_rs_col_delta_chain_read_pruned, sift_rs_col_delta_judge,
};
use crate::r3_f2_fm_ffi::col_delta_core::stage::{
    sift_rs_col_delta_stage_add, sift_rs_col_delta_stage_book, sift_rs_col_delta_stage_compact,
    sift_rs_col_delta_stage_drop_sub, sift_rs_col_delta_stage_release,
};
use crate::r3_f2_fm_ffi::col_delta_core::{
    CSiftColDeltaChain, CSiftColDeltaLast, CSiftColDeltaVerdict,
};
use crate::r3_f2_fm_ffi::col_delta_idx::patch::exports::{
    sift_rs_cdi_exceptions, sift_rs_cdi_patch_granule_att, sift_rs_cdi_schema_parent,
};
use crate::r3_f2_fm_ffi::col_delta_idx::patch::{
    sift_rs_cdi_remap_tids, sift_rs_cdi_resize_elem_arr,
};
use crate::r3_f2_fm_ffi::col_delta_idx::remap::sift_rs_cd_remap_build;
use crate::r3_f2_fm_ffi::col_delta_idx::{
    CColView, CSiftCdRemapMap, CSiftColSchema, CSiftVariantExcSummary, SiftCdGroupCellFn,
    sift_rs_cdi_walk_group,
};
use crate::r3_f2_fm_ffi::col_delta_overlay::iter::{
    sift_rs_col_delta_apply_cells, sift_rs_col_delta_part_map_context,
    sift_rs_col_delta_part_map_hold_in, sift_rs_col_delta_part_map_share,
};
use crate::r3_f2_fm_ffi::col_delta_overlay::map::{
    sift_rs_col_delta_build_gran_map_at_cut, sift_rs_col_delta_build_part_map,
    sift_rs_col_delta_part_map_merge, sift_rs_col_delta_part_map_take,
};
use crate::r3_f2_fm_ffi::col_delta_overlay::{
    CSiftColDeltaCells, CSiftColDeltaCollector, CSiftColDeltaGranMap, CSiftColDeltaPartMap,
    sift_rs_col_delta_collect_record, sift_rs_col_delta_collector_new,
};
use crate::r3_f2_fm_ffi::core_ext_vis::{
    CSiftVisF2Guard, sift_rs_extlist_read, sift_rs_extlist_write_guarded, sift_rs_vis_f2_current,
    sift_rs_vis_f2_desc, sift_rs_vis_f2_granule_filter, sift_rs_vis_f2_manifest_now,
    sift_rs_vis_f2_part,
};
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;

/// Direct C-ABI export replacing `sift_col_delta_batch_add`.
///
/// # Safety
/// `b` and `rec` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_batch_add(
    b: *mut CSiftColDeltaBatch,
    next: u64,
    rec: *const u8,
) {
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_delta_batch_add(b, next, rec, eb)
        })
    };
}

/// Direct C-ABI export replacing `sift_col_delta_batch_split`.
///
/// # Safety
/// `b` and `head` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_batch_split(
    b: *mut CSiftColDeltaBatch,
    room: u32,
    next: u64,
    head: *mut CSiftColDeltaBatch,
) {
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_delta_batch_split(b, room, next, head, eb)
        })
    };
}

/// Direct C-ABI export replacing `sift_col_delta_chain_append`.
///
/// # Safety
/// `w`, `a`, and `b` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_chain_append(
    w: *const c_void,
    a: *mut SiftColDeltaAnchor,
    b: *mut CSiftColDeltaBatch,
    next: u64,
    max_pages: u32,
) -> u32 {
    let mut rem = 0u32;
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_delta_chain_append(w, a, b, next, max_pages, &mut rem, eb)
        })
    };
    rem
}

/// Direct C-ABI export replacing `sift_col_delta_chain_read_pruned`.
///
/// # Safety
/// `anchor`, `reader`, `prune`, and `out` must be valid (prune optional).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_chain_read_pruned(
    anchor: *const SiftColDeltaAnchor,
    reader: *const c_void,
    prune: *const c_void,
    out: *mut CSiftColDeltaChain,
) -> *const c_char {
    let mut why: *const c_char = ptr::null();
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_delta_chain_read_pruned(anchor, reader, prune, out, &mut why, eb)
        })
    };
    why
}

/// Direct C-ABI export replacing `sift_col_delta_chain_read`.
///
/// # Safety
/// `anchor`, `reader`, and `out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_chain_read(
    anchor: *const SiftColDeltaAnchor,
    reader: *const c_void,
    out: *mut CSiftColDeltaChain,
) -> *const c_char {
    // SAFETY: forwards to `sift_col_delta_chain_read_pruned`.
    unsafe { sift_col_delta_chain_read_pruned(anchor, reader, ptr::null(), out) }
}

/// Direct C-ABI export replacing `sift_col_delta_judge`.
///
/// # Safety
/// `loc`, `last`, and `ops` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_judge(
    loc: *const c_void,
    tid: u64,
    cid: u32,
    last: *const CSiftColDeltaLast,
    ops: *const c_void,
) -> CSiftColDeltaVerdict {
    let mut v = CSiftColDeltaVerdict::default();
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_delta_judge(loc, tid, cid, last, ops, &mut v, eb)
        })
    };
    v
}

/// Direct C-ABI export replacing `sift_col_delta_stage_book`.
///
/// # Safety
/// `st` and `it` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_stage_book(
    st: *mut CSiftColDeltaStage,
    it: *const CSiftStageColDelta,
    bytes: i64,
    items: c_int,
) {
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_delta_stage_book(st, it, bytes, items, eb)
        })
    };
}

/// Direct C-ABI export replacing `sift_col_delta_stage_add`.
///
/// # Safety
/// `st`, `key_lo`, and `rec` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_stage_add(
    st: *mut CSiftColDeltaStage,
    part_id: u64,
    key_lo: *const u8,
    subxid: u32,
    rec: *const u8,
) -> *mut CSiftStageColDelta {
    let mut it: *mut CSiftStageColDelta = ptr::null_mut();
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_delta_stage_add(st, part_id, key_lo, subxid, rec, &mut it, eb)
        })
    };
    it
}

/// Direct C-ABI export replacing `sift_col_delta_stage_release`.
///
/// # Safety
/// `st` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_stage_release(st: *mut CSiftColDeltaStage, i: c_int) {
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_delta_stage_release(st, i, eb)
        })
    };
}

/// Direct C-ABI export replacing `sift_col_delta_stage_drop_sub`.
///
/// # Safety
/// `st` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_stage_drop_sub(st: *mut CSiftColDeltaStage, sub: u32) {
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_delta_stage_drop_sub(st, sub, eb)
        })
    };
}

/// Direct C-ABI export replacing `sift_col_delta_stage_compact`.
///
/// # Safety
/// `st` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_stage_compact(st: *mut CSiftColDeltaStage) {
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_delta_stage_compact(st, eb)
        })
    };
}

/// Direct C-ABI export replacing `sift_col_delta_collector_new`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_col_delta_collector_new() -> *mut CSiftColDeltaCollector {
    let mut c: *mut CSiftColDeltaCollector = ptr::null_mut();
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_delta_collector_new(&mut c, eb)
        })
    };
    c
}

/// Direct C-ABI export replacing `sift_col_delta_collect_record`.
///
/// # Safety
/// `c`, `rec`, and `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_collect_record(
    c: *mut CSiftColDeltaCollector,
    rec: *const u8,
    h: *const SiftColDeltaEntryHdr,
) {
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_delta_collect_record(c, rec, h, eb)
        })
    };
}

/// Direct C-ABI export replacing `sift_col_delta_part_map_merge`.
///
/// # Safety
/// `old` (optional) and `c` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_part_map_merge(
    old: *mut CSiftColDeltaPartMap,
    old_goes: bool,
    c: *mut CSiftColDeltaCollector,
    part_gen: u64,
    ngranules: u32,
) -> *mut CSiftColDeltaPartMap {
    let mut m: *mut CSiftColDeltaPartMap = ptr::null_mut();
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_delta_part_map_merge(old, old_goes, c, part_gen, ngranules, &mut m, eb)
        })
    };
    m
}

/// Direct C-ABI export replacing `sift_col_delta_part_map_take`.
///
/// # Safety
/// `c` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_part_map_take(
    c: *mut CSiftColDeltaCollector,
    part_gen: u64,
    ngranules: u32,
) -> *mut CSiftColDeltaPartMap {
    let mut m: *mut CSiftColDeltaPartMap = ptr::null_mut();
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_delta_part_map_take(c, part_gen, ngranules, &mut m, eb)
        })
    };
    m
}

/// Direct C-ABI export replacing `sift_col_delta_build_part_map`.
///
/// # Safety
/// `chain`, `ops`, `why`, and `observer` must be valid (optional where allowed).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_build_part_map(
    chain: *mut CSiftColDeltaChain,
    part_gen: u64,
    ngranules: u32,
    ops: *const c_void,
    why: *mut *const c_char,
    observer: *const c_void,
) -> *mut CSiftColDeltaPartMap {
    let mut m: *mut CSiftColDeltaPartMap = ptr::null_mut();
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_delta_build_part_map(
                chain, part_gen, ngranules, ops, why, observer, &mut m, eb,
            )
        })
    };
    m
}

/// Direct C-ABI export replacing `sift_col_delta_build_gran_map_at_cut`.
///
/// # Safety
/// `chain`, `ops`, and `why` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_build_gran_map_at_cut(
    chain: *mut CSiftColDeltaChain,
    part_gen: u64,
    ngranules: u32,
    granule: u32,
    max_cut: u64,
    ops: *const c_void,
    why: *mut *const c_char,
) -> *mut CSiftColDeltaPartMap {
    let mut m: *mut CSiftColDeltaPartMap = ptr::null_mut();
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_delta_build_gran_map_at_cut(
                chain, part_gen, ngranules, granule, max_cut, ops, why, &mut m, eb,
            )
        })
    };
    m
}

/// Direct C-ABI export replacing `sift_col_delta_part_map_context`.
///
/// # Safety
/// `cx` must be a valid PG `MemoryContext`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_part_map_context(cx: *mut HostMemCtx) -> *mut HostMemCtx {
    let mut out: *mut HostMemCtx = ptr::null_mut();
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_delta_part_map_context(cx, &mut out, eb)
        })
    };
    out
}

/// Direct C-ABI export replacing `sift_col_delta_part_map_share`.
///
/// # Safety
/// `map_cx` and `map` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_part_map_share(
    map_cx: *mut HostMemCtx,
    map: *mut CSiftColDeltaPartMap,
) -> *mut CSiftColDeltaPartMap {
    let mut out: *mut CSiftColDeltaPartMap = ptr::null_mut();
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_delta_part_map_share(map_cx, map, &mut out, eb)
        })
    };
    out
}

/// Direct C-ABI export replacing `sift_col_delta_part_map_hold_in`.
///
/// # Safety
/// `cx` and `map` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_part_map_hold_in(
    cx: *mut HostMemCtx,
    map: *mut CSiftColDeltaPartMap,
) {
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_delta_part_map_hold_in(cx, map, eb)
        })
    };
}

/// Direct C-ABI export replacing `sift_col_delta_apply_cells`.
///
/// # Safety
/// `cells` and `gm` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_apply_cells(
    cells: *mut CSiftColDeltaCells,
    gm: *const CSiftColDeltaGranMap,
    attnum: i16,
) {
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_delta_apply_cells(cells, gm, attnum, eb)
        })
    };
}

/// Direct C-ABI export replacing `sift_cdi_walk_group`.
///
/// # Safety
/// `p`, `fn_ptr`, and `ctx` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_walk_group(
    p: *const CSiftColDeltaPatch,
    fn_ptr: SiftCdGroupCellFn,
    ctx: *mut c_void,
) {
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_cdi_walk_group(p, fn_ptr, ctx, eb)
        })
    };
}

/// Direct C-ABI export replacing `sift_cd_remap_build`.
///
/// # Safety
/// `chain` and `ops` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cd_remap_build(
    chain: *const CSiftColDeltaChain,
    ops: *const c_void,
) -> *mut CSiftCdRemapMap {
    let mut m: *mut CSiftCdRemapMap = ptr::null_mut();
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_cd_remap_build(chain, ops, &mut m, eb)
        })
    };
    m
}

/// Direct C-ABI export replacing `sift_cdi_remap_tids`.
///
/// # Safety
/// `gm` and `tids` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_remap_tids(
    gm: *const CSiftColDeltaGranMap,
    tids: *mut u64,
    n: c_int,
) {
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_cdi_remap_tids(gm, tids, n, eb)
        })
    };
}

/// Direct C-ABI export replacing `sift_cdi_resize_elem_arr`.
///
/// # Safety
/// `src` and `cx` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_resize_elem_arr(
    src: *const c_void,
    esz: usize,
    off: u32,
    old_cnt: u32,
    new_cnt: u32,
    total: u32,
    cx: *mut HostMemCtx,
) -> *mut c_void {
    let mut out: *mut c_void = ptr::null_mut();
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_cdi_resize_elem_arr(src, esz, off, old_cnt, new_cnt, total, cx, &mut out, eb)
        })
    };
    out
}

/// Direct C-ABI export replacing `sift_cdi_schema_parent`.
///
/// # Safety
/// `schema` and `cx` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_schema_parent(
    schema: *const CSiftColSchema,
    cx: *mut HostMemCtx,
) -> *mut i16 {
    let mut out: *mut i16 = ptr::null_mut();
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_cdi_schema_parent(schema, cx, &mut out, eb)
        })
    };
    out
}

/// Direct C-ABI export replacing `sift_cdi_patch_granule_att`.
///
/// # Safety
/// All array pointers and `cx` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_cdi_patch_granule_att(
    gm: *const CSiftColDeltaGranMap,
    ncols: c_int,
    parent: *const i16,
    leaf_attno: *const i16,
    views: *mut CColView,
    tids: *mut u64,
    n: c_int,
    cx: *mut HostMemCtx,
    load_leaves: *const c_void,
    load_ctx: *mut c_void,
) {
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_cdi_patch_granule_att(
                gm,
                ncols,
                parent,
                leaf_attno,
                views,
                tids,
                n,
                cx,
                load_leaves,
                load_ctx,
                eb,
            )
        })
    };
}

/// Direct C-ABI export replacing `sift_cdi_patch_granule`.
///
/// # Safety
/// All array pointers and `cx` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_cdi_patch_granule(
    gm: *const CSiftColDeltaGranMap,
    ncols: c_int,
    parent: *const i16,
    views: *mut CColView,
    tids: *mut u64,
    n: c_int,
    cx: *mut HostMemCtx,
    load_leaves: *const c_void,
    load_ctx: *mut c_void,
) {
    // SAFETY: forwards with null `leaf_attno`.
    unsafe {
        sift_cdi_patch_granule_att(
            gm,
            ncols,
            parent,
            ptr::null(),
            views,
            tids,
            n,
            cx,
            load_leaves,
            load_ctx,
        );
    }
}

/// Direct C-ABI export replacing `sift_cdi_exceptions`.
///
/// # Safety
/// `map`, `exc`, `pruned_leaf`, and `nout` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_exceptions(
    map: *const CSiftColDeltaPartMap,
    exc: *const CSiftVariantExcSummary,
    nexc: c_int,
    pruned_leaf: *const bool,
    ncols: c_int,
    nout: *mut c_int,
) -> *const CSiftVariantExcSummary {
    let mut out: *const CSiftVariantExcSummary = ptr::null();
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_cdi_exceptions(map, exc, nexc, pruned_leaf, ncols, nout, &mut out, eb)
        })
    };
    out
}

/// Direct C-ABI export replacing `sift_extlist_write_guarded`.
///
/// # Safety
/// `rel`, `ext`, and optional `guard` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_extlist_write_guarded(
    rel: *mut c_void,
    part_gen: u64,
    part_id: u32,
    ext: *const CSiftExtent,
    n: c_int,
    guard: *mut c_void,
) -> u32 {
    let mut head = INVALID_BLOCK_NUMBER;
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_extlist_write_guarded(rel, part_gen, part_id, ext, n, guard, &mut head, eb)
        })
    };
    head
}

/// Direct C-ABI export replacing `sift_extlist_write`.
///
/// # Safety
/// `rel` and `ext` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_extlist_write(
    rel: *mut c_void,
    part_gen: u64,
    part_id: u32,
    ext: *const CSiftExtent,
    n: c_int,
) -> u32 {
    // SAFETY: forwards with null guard.
    unsafe { sift_extlist_write_guarded(rel, part_gen, part_id, ext, n, ptr::null_mut()) }
}

/// Direct C-ABI export replacing `sift_extlist_read`.
///
/// # Safety
/// `rel`, `pages`, and `npages` must be valid (optional outputs where allowed).
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_extlist_read(
    rel: *mut c_void,
    head: u32,
    part_gen: u64,
    part_id: u32,
    n: c_int,
    pages: *mut *mut u32,
    npages: *mut c_int,
) -> *mut CSiftExtent {
    let mut out: *mut CSiftExtent = ptr::null_mut();
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_extlist_read(rel, head, part_gen, part_id, n, pages, npages, &mut out, eb)
        })
    };
    out
}

/// Direct C-ABI export replacing `sift_vis_f2_part`.
///
/// # Safety
/// `g`, `e`, and `d` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_f2_part(
    g: *mut CSiftVisF2Guard,
    e: *const SiftPartitionEntry,
    d: *const SiftPartDesc,
) {
    // SAFETY: `g` is a valid `CSiftVisF2Guard`.
    let index = unsafe { (*g).index };
    // SAFETY: delegates through `pg_rs_call`.
    unsafe { pg_rs_call(index, |eb| sift_rs_vis_f2_part(g, e.cast(), d.cast(), eb)) };
}

/// Direct C-ABI export replacing `sift_vis_f2_manifest_now`.
///
/// # Safety
/// `index` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_f2_manifest_now(index: *mut c_void) -> u64 {
    let mut v = 0u64;
    // SAFETY: delegates through `pg_rs_call`.
    unsafe { pg_rs_call(index, |eb| sift_rs_vis_f2_manifest_now(index, &mut v, eb)) };
    v
}

/// Direct C-ABI export replacing `sift_vis_f2_desc`.
///
/// # Safety
/// `g` and `d` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_f2_desc(g: *mut CSiftVisF2Guard, d: *const SiftPartDesc) {
    // SAFETY: `g` is a valid `CSiftVisF2Guard`.
    let index = unsafe { (*g).index };
    // SAFETY: delegates through `pg_rs_call`.
    unsafe { pg_rs_call(index, |eb| sift_rs_vis_f2_desc(g, d.cast(), eb)) };
}

/// Direct C-ABI export replacing `sift_vis_f2_current`.
///
/// # Safety
/// `g` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_f2_current(g: *mut CSiftVisF2Guard) -> bool {
    let mut cur = false;
    // SAFETY: `g` is a valid `CSiftVisF2Guard`.
    let index = unsafe { (*g).index };
    // SAFETY: delegates through `pg_rs_call`.
    unsafe { pg_rs_call(index, |eb| sift_rs_vis_f2_current(g, &mut cur, eb)) };
    cur
}

/// Direct C-ABI export replacing `sift_vis_f2_granule_filter`.
///
/// # Safety
/// `v`, `g`, `tids`, and `sel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_f2_granule_filter(
    v: *mut CSiftVis,
    g: *mut CSiftVisF2Guard,
    tid_min: u64,
    tid_max: u64,
    tids: *const u64,
    nrows: u16,
    sel: *mut u64,
) -> u16 {
    let mut left = 0u16;
    // SAFETY: `v` is a valid `CSiftVis`.
    let index = unsafe { (*v).index };
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_vis_f2_granule_filter(
                v.cast(),
                g,
                tid_min,
                tid_max,
                tids,
                nrows,
                sel,
                &mut left,
                eb,
            )
        })
    };
    left
}
