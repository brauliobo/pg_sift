use crate::f2::manifest::CSiftExtent;
use crate::f2::manifest::col_delta::chain::{
    sift_rs_col_delta_batch_add, sift_rs_col_delta_batch_split, sift_rs_col_delta_chain_append,
    sift_rs_col_delta_chain_read_pruned, sift_rs_col_delta_judge,
};
use crate::f2::manifest::col_delta::stage::{
    sift_rs_col_delta_stage_add, sift_rs_col_delta_stage_book, sift_rs_col_delta_stage_compact,
    sift_rs_col_delta_stage_drop_sub, sift_rs_col_delta_stage_release,
};
use crate::f2::manifest::col_delta::{CSiftColDeltaChain, CSiftColDeltaLast, CSiftColDeltaVerdict};
use crate::f2::manifest::col_delta_idx::patch::exports::{
    sift_rs_cdi_patch_granule_att, sift_rs_cdi_schema_parent,
};
use crate::f2::manifest::col_delta_idx::patch::{
    sift_rs_cdi_remap_tids, sift_rs_cdi_resize_elem_arr,
};
use crate::f2::manifest::col_delta_idx::{
    CColView, CSiftColSchema, SiftCdGroupCellFn, sift_rs_cdi_walk_group,
};
use crate::f2::manifest::col_delta_overlay::iter::{
    sift_rs_col_delta_apply_cells, sift_rs_col_delta_part_map_context,
    sift_rs_col_delta_part_map_hold_in, sift_rs_col_delta_part_map_share,
};
use crate::f2::manifest::col_delta_overlay::map::{
    sift_rs_col_delta_build_gran_map_at_cut, sift_rs_col_delta_build_part_map,
    sift_rs_col_delta_part_map_merge,
};
use crate::f2::manifest::col_delta_overlay::{
    COverlayCells, CSiftColDeltaCollector, CSiftColDeltaGranMap, CSiftColDeltaPartMap,
    sift_rs_col_delta_collect_record, sift_rs_col_delta_collector_new,
};
use crate::f2::manifest::col_delta_types::{
    CSiftColDeltaBatch, CSiftColDeltaPatch, CSiftColDeltaStage, CSiftStageColDelta,
};
use crate::f2::manifest::core_ext_vis::{
    CSiftVisF2Guard, sift_rs_extlist_read, sift_rs_extlist_write_guarded, sift_rs_vis_f2_current,
    sift_rs_vis_f2_desc, sift_rs_vis_f2_granule_filter, sift_rs_vis_f2_manifest_now,
    sift_rs_vis_f2_part,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, HostRel};
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
use sift_f2_manifest::wire::{SiftColDeltaAnchor, SiftPartDesc, SiftPartitionEntry};
use sift_pg_base::abi::engine::CSiftVis;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg::frame::pg_rs_call;
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_batch_add(
    b: *mut CSiftColDeltaBatch,
    next: u64,
    rec: *const u8,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            sift_rs_col_delta_batch_add(b, next, rec)
        })
    };
}
pub unsafe extern "C" fn sift_col_delta_batch_split(
    b: *mut CSiftColDeltaBatch,
    room: u32,
    next: u64,
    head: *mut CSiftColDeltaBatch,
) {
    unsafe {
        pg_result(ptr::null_mut(), || {
            sift_rs_col_delta_batch_split(b, room, next, head)
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_chain_append(
    w: *const c_void,
    a: *mut SiftColDeltaAnchor,
    b: *mut CSiftColDeltaBatch,
    next: u64,
    max_pages: u32,
) -> u32 {
    let mut rem = 0u32;
    unsafe {
        pg_result(ptr::null_mut(), || {
            sift_rs_col_delta_chain_append(w, a, b, next, max_pages, &mut rem)
        })
    };
    rem
}
pub unsafe fn sift_col_delta_chain_read_pruned(
    anchor: *const SiftColDeltaAnchor,
    reader: *const c_void,
    prune: *const c_void,
    out: *mut CSiftColDeltaChain,
) -> *const c_char {
    let mut why = ptr::null();
    unsafe {
        pg_result(ptr::null_mut(), || {
            sift_rs_col_delta_chain_read_pruned(anchor, reader, prune, out, &mut why)
        })
    };
    why
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_chain_read(
    anchor: *const SiftColDeltaAnchor,
    reader: *const c_void,
    out: *mut CSiftColDeltaChain,
) -> *const c_char {
    unsafe { sift_col_delta_chain_read_pruned(anchor, reader, ptr::null(), out) }
}
pub unsafe extern "C" fn sift_col_delta_judge(
    loc: *const c_void,
    tid: u64,
    cid: u32,
    last: *const CSiftColDeltaLast,
    ops: *const c_void,
) -> CSiftColDeltaVerdict {
    let mut v = CSiftColDeltaVerdict::default();
    unsafe {
        pg_result(ptr::null_mut(), || {
            sift_rs_col_delta_judge(loc, tid, cid, last, ops, &mut v)
        })
    };
    v
}
pub unsafe extern "C" fn sift_col_delta_stage_book(
    st: *mut CSiftColDeltaStage,
    it: *const CSiftStageColDelta,
    bytes: i64,
    items: c_int,
) {
    unsafe {
        pg_result(ptr::null_mut(), || {
            sift_rs_col_delta_stage_book(st, it, bytes, items)
        })
    };
}
pub unsafe fn sift_col_delta_stage_add(
    st: *mut CSiftColDeltaStage,
    part_id: u64,
    key_lo: *const u8,
    subxid: u32,
    rec: *const u8,
) -> *mut CSiftStageColDelta {
    let mut it = ptr::null_mut();
    unsafe {
        pg_result(ptr::null_mut(), || {
            sift_rs_col_delta_stage_add(st, part_id, key_lo, subxid, rec, &mut it)
        })
    };
    it
}
pub unsafe fn sift_col_delta_stage_release(st: *mut CSiftColDeltaStage, i: c_int) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            sift_rs_col_delta_stage_release(st, i)
        })
    };
}
pub unsafe fn sift_col_delta_stage_drop_sub(st: *mut CSiftColDeltaStage, sub: u32) {
    unsafe {
        pg_result(ptr::null_mut(), || {
            sift_rs_col_delta_stage_drop_sub(st, sub)
        })
    };
}
pub unsafe extern "C" fn sift_col_delta_stage_compact(st: *mut CSiftColDeltaStage) {
    unsafe { pg_result(ptr::null_mut(), || sift_rs_col_delta_stage_compact(st)) };
}
pub extern "C" fn sift_col_delta_collector_new() -> *mut CSiftColDeltaCollector {
    let mut c = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::guard::run_ffi(eb, || sift_rs_col_delta_collector_new(&mut c))
        })
    };
    c
}
pub unsafe extern "C" fn sift_col_delta_collect_record(
    c: *mut CSiftColDeltaCollector,
    rec: *const u8,
    h: *const SiftColDeltaEntryHdr,
) {
    unsafe {
        pg_result(ptr::null_mut(), || {
            sift_rs_col_delta_collect_record(c, rec, h)
        })
    };
}
pub unsafe extern "C" fn sift_col_delta_part_map_merge(
    old: *mut CSiftColDeltaPartMap,
    old_goes: bool,
    c: *mut CSiftColDeltaCollector,
    part_gen: u64,
    ngranules: u32,
) -> *mut CSiftColDeltaPartMap {
    let mut m = ptr::null_mut();
    unsafe {
        pg_result(ptr::null_mut(), || {
            sift_rs_col_delta_part_map_merge(old, old_goes, c, part_gen, ngranules, &mut m)
        })
    };
    m
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_build_part_map(
    chain: *mut CSiftColDeltaChain,
    part_gen: u64,
    ngranules: u32,
    ops: *const c_void,
    why: *mut *const c_char,
    observer: *const c_void,
) -> *mut CSiftColDeltaPartMap {
    let mut m = ptr::null_mut();
    unsafe {
        pg_result(ptr::null_mut(), || {
            sift_rs_col_delta_build_part_map(chain, part_gen, ngranules, ops, why, observer, &mut m)
        })
    };
    m
}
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
    let mut m = ptr::null_mut();
    unsafe {
        pg_result(ptr::null_mut(), || {
            sift_rs_col_delta_build_gran_map_at_cut(
                chain, part_gen, ngranules, granule, max_cut, ops, why, &mut m,
            )
        })
    };
    m
}
pub unsafe fn sift_col_delta_part_map_context(cx: *mut HostMemCtx) -> *mut HostMemCtx {
    let mut out = ptr::null_mut();
    unsafe {
        pg_result(ptr::null_mut(), || {
            sift_rs_col_delta_part_map_context(cx, &mut out)
        })
    };
    out
}
pub unsafe extern "C" fn sift_col_delta_part_map_share(
    map_cx: *mut HostMemCtx,
    map: *mut CSiftColDeltaPartMap,
) -> *mut CSiftColDeltaPartMap {
    let mut out = ptr::null_mut();
    unsafe {
        pg_result(ptr::null_mut(), || {
            sift_rs_col_delta_part_map_share(map_cx, map, &mut out)
        })
    };
    out
}
pub unsafe extern "C" fn sift_col_delta_part_map_hold_in(
    cx: *mut HostMemCtx,
    map: *mut CSiftColDeltaPartMap,
) {
    unsafe {
        pg_result(ptr::null_mut(), || {
            sift_rs_col_delta_part_map_hold_in(cx, map)
        })
    };
}
pub unsafe extern "C" fn sift_col_delta_apply_cells(
    cells: *mut COverlayCells,
    gm: *const CSiftColDeltaGranMap,
    attnum: i16,
) {
    unsafe {
        pg_result(ptr::null_mut(), || {
            sift_rs_col_delta_apply_cells(cells, gm, attnum)
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_walk_group(
    p: *const CSiftColDeltaPatch,
    fn_ptr: SiftCdGroupCellFn,
    ctx: *mut c_void,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            sift_rs_cdi_walk_group(p, fn_ptr, ctx)
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_remap_tids(
    gm: *const CSiftColDeltaGranMap,
    tids: *mut u64,
    n: c_int,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || sift_rs_cdi_remap_tids(gm, tids, n))
    };
}
pub unsafe fn sift_cdi_resize_elem_arr(
    src: *const c_void,
    esz: usize,
    off: u32,
    old_cnt: u32,
    new_cnt: u32,
    total: u32,
    cx: *mut HostMemCtx,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    unsafe {
        pg_result(ptr::null_mut(), || {
            sift_rs_cdi_resize_elem_arr(src, esz, off, old_cnt, new_cnt, total, cx, &mut out)
        })
    };
    out
}
pub unsafe fn sift_cdi_schema_parent(
    schema: *const CSiftColSchema,
    cx: *mut HostMemCtx,
) -> *mut i16 {
    let mut out = ptr::null_mut();
    unsafe {
        pg_result(ptr::null_mut(), || {
            sift_rs_cdi_schema_parent(schema, cx, &mut out)
        })
    };
    out
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_cdi_patch_granule_att(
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
    unsafe {
        pg_result(ptr::null_mut(), || {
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
            )
        })
    };
}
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
pub(crate) unsafe fn sift_extlist_write_guarded(
    rel: *mut HostRel,
    part_gen: u64,
    part_id: u32,
    ext: *const CSiftExtent,
    n: c_int,
    guard: *mut sift_abi::HostBuildGuard,
) -> u32 {
    let mut head = INVALID_BLOCK_NUMBER;
    unsafe {
        sift_pg_base::pg::frame::pg_result(rel, || {
            sift_rs_extlist_write_guarded(rel, part_gen, part_id, ext, n, guard, &mut head)
        })
    };
    head
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_extlist_write(
    rel: *mut HostRel,
    part_gen: u64,
    part_id: u32,
    ext: *const CSiftExtent,
    n: c_int,
) -> u32 {
    unsafe { sift_extlist_write_guarded(rel, part_gen, part_id, ext, n, ptr::null_mut()) }
}
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_extlist_read(
    rel: *mut HostRel,
    head: u32,
    part_gen: u64,
    part_id: u32,
    n: c_int,
    pages: *mut *mut u32,
    npages: *mut c_int,
) -> *mut CSiftExtent {
    let mut out = ptr::null_mut();
    unsafe {
        sift_pg_base::pg::frame::pg_result(rel, || {
            sift_rs_extlist_read(rel, head, part_gen, part_id, n, pages, npages, &mut out)
        })
    };
    out
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_f2_part(
    g: *mut CSiftVisF2Guard,
    e: *const SiftPartitionEntry,
    d: *const SiftPartDesc,
) {
    unsafe {
        let index = (*g).index;
        pg_result(index, || sift_rs_vis_f2_part(g, e.cast(), d.cast()));
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_f2_manifest_now(index: *mut HostRel) -> u64 {
    let mut v = 0u64;
    unsafe {
        sift_pg_base::pg::frame::pg_result(index, || sift_rs_vis_f2_manifest_now(index, &mut v))
    };
    v
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_f2_desc(g: *mut CSiftVisF2Guard, d: *const SiftPartDesc) {
    unsafe {
        let index = (*g).index;
        sift_pg_base::pg::frame::pg_result(index, || sift_rs_vis_f2_desc(g, d.cast()));
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_f2_current(g: *mut CSiftVisF2Guard) -> bool {
    unsafe {
        let (mut cur, index) = (false, (*g).index);
        pg_result(index, || sift_rs_vis_f2_current(g, &mut cur));
        cur
    }
}
pub(crate) unsafe fn sift_vis_f2_granule_filter(
    v: *mut CSiftVis,
    g: *mut CSiftVisF2Guard,
    tid_min: u64,
    tid_max: u64,
    tids: *const u64,
    nrows: u16,
    sel: *mut u64,
) -> u16 {
    unsafe {
        let (mut left, index) = (0u16, (*v).index);
        pg_result(index, || {
            sift_rs_vis_f2_granule_filter(
                v.cast(),
                g,
                tid_min,
                tid_max,
                tids,
                nrows,
                sel,
                &mut left,
            )
        });
        left
    }
}
