use crate::f2::manifest::col_delta::chain::{
    sift_rs_col_delta_batch_add, sift_rs_col_delta_batch_split, sift_rs_col_delta_chain_append,
    sift_rs_col_delta_chain_read_pruned, sift_rs_col_delta_judge,
};
use crate::f2::manifest::col_delta::stage::{
    sift_rs_col_delta_stage_book, sift_rs_col_delta_stage_compact, sift_rs_col_delta_stage_drop_sub,
    stage_release_inner,
};
use crate::f2::manifest::col_delta::{CSiftColDeltaChain, CSiftColDeltaLast, CSiftColDeltaVerdict};
use crate::f2::manifest::col_delta_idx::patch::exports::{sift_rs_cdi_patch_granule_att, sift_rs_cdi_schema_parent};
use crate::f2::manifest::col_delta_idx::patch::{sift_rs_cdi_remap_tids, sift_rs_cdi_resize_elem_arr};
use crate::f2::manifest::col_delta_idx::{CColView, CSiftColSchema, SiftCdGroupCellFn, sift_rs_cdi_walk_group};
use crate::f2::manifest::col_delta_overlay::iter::{sift_rs_col_delta_apply_cells, sift_rs_col_delta_part_map_hold_in};
use crate::f2::manifest::col_delta_overlay::map::build_map;
use crate::f2::manifest::col_delta_overlay::{
    COverlayCells, CSiftColDeltaCollector, CSiftColDeltaGranMap, CSiftColDeltaPartMap, collect_record_inner,
};
use crate::f2::manifest::col_delta_types::{
    CSiftColDeltaBatch, CSiftColDeltaPatch, CSiftColDeltaStage, CSiftStageColDelta,
};
use crate::f2::manifest::core_ext_vis::{
    CSiftVisF2Guard, sift_rs_vis_f2_current, sift_rs_vis_f2_desc, sift_rs_vis_f2_granule_filter,
    sift_rs_vis_f2_manifest_now, sift_rs_vis_f2_part,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel};
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
use sift_f2_manifest::wire::{SiftColDeltaAnchor, SiftPartDesc, SiftPartitionEntry};
use sift_pg_base::abi::engine::CSiftVis;
use sift_pg_base::pg::frame::{global as pg_global, pg_result};
use sift_pg_base::pg::{McxtOps as _, McxtRef};
pub unsafe extern "C" fn sift_col_delta_batch_add(b: *mut CSiftColDeltaBatch, next: u64, rec: *const u8) {
    unsafe {
        pg_global::result(|| {
            let bytes = rec.cast::<SiftColDeltaEntryHdr>().read_unaligned().rec_bytes;
            sift_rs_col_delta_batch_add(&mut *b, next, sift_pg_base::guard::opt_slice(rec, bytes as usize))
        })
    };
}
pub unsafe fn sift_col_delta_batch_split(
    b: &mut CSiftColDeltaBatch,
    room: u32,
    next: u64,
    head: &mut CSiftColDeltaBatch,
) {
    unsafe { pg_global::result(|| sift_rs_col_delta_batch_split(b, room, next, head)) };
}
pub unsafe extern "C" fn sift_col_delta_chain_append(
    w: *const sift_abi::handles::SiftColDeltaWriter,
    a: *mut SiftColDeltaAnchor,
    b: *mut CSiftColDeltaBatch,
    next: u64,
    max_pages: u32,
) -> u32 {
    unsafe {
        pg_global::result_out(0, |remaining| {
            sift_rs_col_delta_chain_append(
                &*w.cast::<sift_pg_table::leaf::cd_disk::CSiftColDeltaWriter>(),
                &mut *a,
                &mut *b,
                next,
                max_pages,
                remaining,
            )
        })
    }
}
pub unsafe fn sift_col_delta_chain_read_pruned(
    anchor: *const SiftColDeltaAnchor,
    reader: *const c_void,
    prune: *const c_void,
    out: *mut CSiftColDeltaChain,
) -> *const c_char {
    let mut why = ptr::null();
    unsafe { pg_global::result(|| sift_rs_col_delta_chain_read_pruned(anchor, reader, prune, out, &mut why)) };
    why
}
pub unsafe extern "C" fn sift_col_delta_chain_read(
    anchor: *const SiftColDeltaAnchor,
    reader: *const sift_abi::handles::SiftColDeltaPageReader,
    out: *mut CSiftColDeltaChain,
) -> *const c_char {
    unsafe { sift_col_delta_chain_read_pruned(anchor, reader.cast(), ptr::null(), out) }
}
pub unsafe fn sift_col_delta_judge(
    loc: &sift_shm::RelFileLocator,
    tid: u64,
    cid: u32,
    last: &CSiftColDeltaLast,
    ops: &sift_pg_table::leaf::cd_exec::CSiftColDeltaOps,
) -> CSiftColDeltaVerdict {
    unsafe {
        pg_global::result_out(CSiftColDeltaVerdict::default(), |v| {
            *v = sift_rs_col_delta_judge(loc, tid, cid, last, ops)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_col_delta_stage_book(
    st: &mut CSiftColDeltaStage,
    it: &CSiftStageColDelta,
    bytes: i64,
    items: c_int,
) {
    unsafe { pg_global::result(|| sift_rs_col_delta_stage_book(st, it, bytes, items)) };
}
pub unsafe fn sift_col_delta_stage_release(st: &mut CSiftColDeltaStage, i: c_int) {
    unsafe { pg_global::result(|| stage_release_inner(st, i)) };
}
pub unsafe fn sift_col_delta_stage_drop_sub(st: *mut CSiftColDeltaStage, sub: u32) {
    unsafe { pg_global::result(|| sift_rs_col_delta_stage_drop_sub(&mut *st, sub)) };
}
pub unsafe fn sift_col_delta_stage_compact(st: &mut CSiftColDeltaStage) {
    unsafe { pg_global::result(|| sift_rs_col_delta_stage_compact(st)) };
}
pub unsafe fn sift_col_delta_collect_record(c: &mut CSiftColDeltaCollector, rec: &[u8], h: &SiftColDeltaEntryHdr) {
    unsafe { pg_global::result(|| collect_record_inner(c, rec, h)) };
}
pub unsafe extern "C" fn sift_col_delta_build_gran_map_at_cut(
    chain: *mut CSiftColDeltaChain,
    part_gen: u64,
    ngranules: u32,
    granule: u32,
    max_cut: u64,
    ops: *const sift_abi::handles::SiftColDeltaOps,
    why: *mut *const c_char,
) -> *mut CSiftColDeltaPartMap {
    let mut m = ptr::null_mut();
    unsafe {
        pg_global::result(|| {
            let (map, reason) = build_map(
                McxtRef::from_raw(sift_pg_base::pg::xact::current_context()),
                &mut *chain,
                part_gen,
                ngranules,
                granule,
                max_cut,
                |xmin, cid| super::fm::sift_r3_cd_ops_visible_try(&*ops.cast(), xmin, cid),
                |_| Ok(()),
            )?;
            m = map.map_or(ptr::null_mut(), |m| m.into_raw());
            *why = reason.map_or(ptr::null(), |s| s.as_ptr());
            Ok(())
        })
    };
    m
}
pub unsafe fn sift_col_delta_part_map_hold_in(cx: &HostMemCtx, map: Option<&mut CSiftColDeltaPartMap>) {
    unsafe { pg_global::result(|| sift_rs_col_delta_part_map_hold_in(cx, map)) };
}
pub unsafe fn sift_col_delta_apply_cells(cells: &mut COverlayCells, gm: Option<&CSiftColDeltaGranMap>, attnum: i16) {
    unsafe { pg_global::result(|| sift_rs_col_delta_apply_cells(cells, gm, attnum)) };
}
pub unsafe extern "C" fn sift_cdi_walk_group(
    p: *const CSiftColDeltaPatch,
    fn_ptr: SiftCdGroupCellFn,
    ctx: *mut c_void,
) {
    unsafe { pg_global::result(|| sift_rs_cdi_walk_group(&*p, fn_ptr, ctx)) };
}
pub unsafe fn sift_cdi_remap_tids(gm: *const CSiftColDeltaGranMap, tids: *mut u64, n: c_int) {
    unsafe { pg_global::result(|| sift_rs_cdi_remap_tids(gm, tids, n)) };
}
pub unsafe fn sift_cdi_resize_elem_arr(
    src: *const u8,
    esz: usize,
    off: u32,
    old_cnt: u32,
    new_cnt: u32,
    total: u32,
    cx: *mut HostMemCtx,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    unsafe {
        pg_global::result(|| {
            sift_rs_cdi_resize_elem_arr(src, esz, off, old_cnt, new_cnt, total, McxtRef::from_raw(cx), &mut out)
        })
    };
    out
}
pub unsafe fn sift_cdi_schema_parent<'a>(schema: &CSiftColSchema, cx: McxtRef<'a>) -> &'a [i16] {
    unsafe {
        pg_global::result_out(&[][..], |out| {
            *out = sift_rs_cdi_schema_parent(schema, cx)?;
            Ok(())
        })
    }
}
pub type LoadLeavesFn = unsafe fn(*mut c_void, *const c_int, c_int);
pub(crate) unsafe fn sift_cdi_patch_granule_att(
    gm: *const CSiftColDeltaGranMap,
    ncols: c_int,
    parent: Option<&[i16]>,
    leaf_attno: Option<&[i16]>,
    views: *mut CColView,
    tids: *mut u64,
    n: c_int,
    cx: &HostMemCtx,
    load_leaves: Option<LoadLeavesFn>,
    load_ctx: *mut c_void,
) {
    unsafe {
        pg_global::result(|| {
            sift_rs_cdi_patch_granule_att(gm, ncols, parent, leaf_attno, views, tids, n, cx, load_leaves, load_ctx)
        })
    };
}
pub unsafe fn sift_cdi_patch_granule(
    gm: *const CSiftColDeltaGranMap,
    ncols: c_int,
    parent: Option<&[i16]>,
    views: *mut CColView,
    tids: *mut u64,
    n: c_int,
    cx: &HostMemCtx,
    load_leaves: Option<LoadLeavesFn>,
    load_ctx: *mut c_void,
) {
    unsafe {
        sift_cdi_patch_granule_att(gm, ncols, parent, None, views, tids, n, cx, load_leaves, load_ctx);
    }
}
pub unsafe extern "C" fn sift_vis_f2_part(
    g: *mut CSiftVisF2Guard,
    e: *const SiftPartitionEntry,
    d: *const SiftPartDesc,
) {
    unsafe {
        let index = (*g).index;
        pg_result(index, || sift_rs_vis_f2_part(&mut *g, &*e, &*d));
    }
}
pub unsafe extern "C" fn sift_vis_f2_manifest_now(index: *mut HostRel) -> u64 {
    let mut v = 0u64;
    unsafe { sift_pg_base::pg::frame::pg_result(index, || sift_rs_vis_f2_manifest_now(&*index, &mut v)) };
    v
}
pub unsafe extern "C" fn sift_vis_f2_desc(g: *mut CSiftVisF2Guard, d: *const SiftPartDesc) {
    unsafe {
        let index = (*g).index;
        sift_pg_base::pg::frame::pg_result(index, || sift_rs_vis_f2_desc(&mut *g, d.as_ref()));
    }
}
pub unsafe extern "C" fn sift_vis_f2_current(g: *mut CSiftVisF2Guard) -> bool {
    unsafe {
        let (mut cur, index) = (false, (*g).index);
        pg_result(index, || sift_rs_vis_f2_current(&mut *g, &mut cur));
        cur
    }
}
pub(crate) unsafe fn sift_vis_f2_granule_filter(
    v: &mut CSiftVis,
    g: &mut CSiftVisF2Guard,
    tid_min: u64,
    tid_max: u64,
    tids: &[u64],
    sel: &mut [u64],
) -> u16 {
    unsafe {
        let (mut left, index) = (0u16, (*v).index);
        pg_result(index, || sift_rs_vis_f2_granule_filter(v, g, tid_min, tid_max, tids, sel, &mut left));
        left
    }
}
