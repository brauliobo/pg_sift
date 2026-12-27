#![allow(clippy::too_many_arguments, clippy::missing_safety_doc)]

use crate::manifest::core_f2::Cf2Alloc;
use crate::manifest::core_f2::Cf2CacheContext;
use crate::manifest::core_f2::Cf2Collector;
use crate::manifest::core_f2::Cf2DeltaApply;
use crate::manifest::core_f2::Cf2DeltaRead;
use crate::manifest::core_f2::Cf2DeltaWrite;
use crate::manifest::core_f2::Cf2Gate;
use crate::manifest::core_f2::Cf2Generation;
use crate::manifest::core_f2::Cf2GroupCell;
use crate::manifest::core_f2::Cf2InvalidateBlocks;
use crate::manifest::core_f2::Cf2LoadLeaves;
use crate::manifest::core_f2::Cf2Observe;
use crate::manifest::core_f2::Cf2RegisterUnref;
use crate::manifest::core_f2::Cf2Resize;
use crate::manifest::core_f2::Cf2StoreContext;
use crate::manifest::core_f2::Cf2StreamLength;
use crate::manifest::core_f2::Cf2StreamUntailed;
use crate::manifest::core_f2::Cf2TryRelation;
use crate::manifest::core_f2::Cf2Visible;
use crate::manifest::core_f2::Cf2WaitTail;
use crate::manifest::core_f2::Cf2XidTest;
use crate::manifest::core_f2::PeekPhase;
use crate::manifest::core_f2::PeekRuntime;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg_leaf;

use sift_abi::format::SIFT_PART_FLAG_DV_SETTLED;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_f2_manifest::bounds::SIFT_BOUND_BYTES;
use sift_f2_manifest::wire::{SiftColDeltaAnchor, SiftPartDesc, SiftPartitionEntry};
use sift_f2_wire::page::SiftPageType;

use crate::f2::manifest::core_f2::*;
use crate::f2::manifest::core_f2_wrap::{sift_f2_pg_col_meta_read_try, sift_f2_pg_rel_locator};
use crate::f2::manifest::fsm::rt_release::sift_fsm_release_unpublished_quiet;
use crate::f2::manifest::fsm::rt_sweep::sift_fsm_note_orphans;
use crate::f2::manifest::mf::rt_parts::read_parts_vec;
use crate::f2::manifest::mf::rt_read::find_key_ver_inner;
use crate::f2::manifest::mf::rt_tail::part_tail_read_chain_inner;
use crate::f2::manifest::mf::state::ScratchMcxtGuard;
use crate::f2::manifest::rt::bulk::{
    CSiftChainReadSpec, CSiftChainSpec, chain_read_inner, chain_write_inner,
};
use crate::f2::manifest::{CSiftExtent, CSiftPartTailView};
use crate::guard::write_err_buf;

use crate::f2::manifest::col_delta_types::{CSiftCell, CSiftColDeltaBatch};
use crate::manifest::col_delta::CSiftColDeltaChain;
use crate::manifest::col_delta::CSiftColDeltaLast;
use crate::manifest::col_delta_idx::SiftCdGroupCellFn;
use crate::manifest::col_delta_overlay::CSiftColDeltaCollector;
use crate::manifest::col_delta_overlay::CSiftColDeltaPartMap;
use crate::manifest::core_ext_vis::CSiftVisF2Guard;
use crate::manifest::core_ext_vis::sift_rs_extlist_decode_page;
use crate::manifest::core_ext_vis::sift_rs_extlist_fill_page;
use crate::manifest::fsm::entry::sift_uncommitted_guard_alloc_meta;
use crate::manifest::fsm::shrink::CSiftTailShrinkResult;

use crate::f2::manifest::common::ACCESS_EXCLUSIVE_LOCK;
const SIFT_EXTLIST_MAGIC: u32 = 0x4558_5432;
const SIFT_PT_EXTLIST: u16 = SiftPageType::ExtList as u16;
use crate::f2::manifest::common::MAX_ALLOC_SIZE;

/* ---- Common MemoryContext PG hooks ---- */

#[inline]
pub(crate) unsafe fn sift_r3_palloc_try(
    cx: *mut HostMemCtx,
    bytes: usize,
    zero: bool,
    huge: bool,
    err: &mut SiftErrBuf,
) -> *mut c_void {
    let mut a = pg_leaf!(Cf2Alloc; p0: cx, u0: bytes as u64, b1: huge, b0: zero);
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        a.p1
    } else {
        ptr::null_mut()
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_repalloc_try(
    ptr_val: *mut c_void,
    bytes: usize,
    huge: bool,
    err: &mut SiftErrBuf,
) -> *mut c_void {
    let mut a = pg_leaf!(Cf2Resize; p0: ptr_val, u0: bytes as u64, b0: huge);
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        a.p1
    } else {
        ptr::null_mut()
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_pfree<T>(ptr_val: *mut T) {
    unsafe { pfree(ptr_val.cast()) };
}

#[inline]
pub unsafe fn sift_r3_current_mcxt() -> *mut HostMemCtx {
    unsafe { CurrentMemoryContext }
}

#[inline]
pub(crate) fn sift_r3_top_xact_mcxt() -> *mut HostMemCtx {
    unsafe { TopTransactionContext }
}

#[inline]
pub(crate) unsafe fn sift_r3_gen_mcxt_create_try(
    parent: *mut HostMemCtx,
    name: *const c_char,
    err: &mut SiftErrBuf,
) -> *mut HostMemCtx {
    let mut a = pg_leaf!(Cf2Generation; p1: name.cast_mut(), p0: parent);
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        a.p2.cast()
    } else {
        ptr::null_mut()
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_mcxt_set_parent(cx: *mut HostMemCtx, parent: *mut HostMemCtx) {
    unsafe { sift_cache_adopt_in(cx, parent) };
}

#[inline]
pub(crate) unsafe fn sift_r3_mcxt_mem_allocated(cx: *mut HostMemCtx, recurse: bool) -> usize {
    unsafe { MemoryContextMemAllocated(cx, recurse) }
}

#[inline]
pub(crate) fn sift_r3_alloc_size_valid(bytes: usize) -> bool {
    bytes <= MAX_ALLOC_SIZE
}

/* ---- ColDelta & Overlay PG hooks ---- */

#[inline]
pub(crate) fn sift_r3_col_delta_enabled() -> bool {
    (cf2_env_flags().n0 & 16) != 0
}

#[inline]
pub(crate) unsafe fn sift_r3_cd_writer_dir_data_head_try(
    w: *const c_void,
    dir_head: u32,
    out_blk: &mut u32,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2DeltaWrite; p0: w.cast_mut(), n0: 0);
    a.n2 = dir_head;
    unsafe { a.try_call() }?;

    *out_blk = a.n1;

    Ok(())
}

#[inline]
pub(crate) unsafe fn sift_r3_cd_writer_commit_anchor_try(
    w: *const c_void,
    anchor: *const SiftColDeltaAnchor,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2DeltaWrite; p1: anchor.cast_mut(), p0: w.cast_mut(), n0: 1);
    unsafe { a.try_call() }
}

#[inline]
pub(crate) unsafe fn sift_r3_cd_writer_append_head_try(
    w: *const c_void,
    head: u32,
    dir_head: u32,
    b: *mut CSiftColDeltaBatch,
    next: u64,
    out_ok: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut a =
        pg_leaf!(Cf2DeltaWrite; p1: b, p0: w.cast_mut(), n2: dir_head, n1: head, n0: 2, u0: next);
    unsafe { a.try_call() }?;

    *out_ok = a.b0;

    Ok(())
}

#[inline]
pub(crate) unsafe fn sift_r3_cd_writer_reserve_gens_try(
    w: *const c_void,
    n: u32,
    out_gen: &mut u64,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2DeltaWrite; p0: w.cast_mut(), n1: n, n0: 3);
    unsafe { a.try_call() }?;

    *out_gen = a.u0;

    Ok(())
}

#[inline]
pub(crate) unsafe fn sift_r3_cd_writer_dir_promote_try(
    w: *const c_void,
    data_head: u32,
    npages: c_int,
    out_blk: &mut u32,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2DeltaWrite; p0: w.cast_mut(), n0: 4);
    a.n2 = data_head;
    a.i0 = i64::from(npages);
    unsafe { a.try_call() }?;

    *out_blk = a.n1;

    Ok(())
}

#[inline]
pub(crate) unsafe fn sift_r3_cd_writer_new_page_try(
    w: *const c_void,
    b: *const CSiftColDeltaBatch,
    prev: u32,
    depth: u16,
    pgen: u64,
    out_blk: &mut u32,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2DeltaWrite; p1: b.cast_mut(), p0: w.cast_mut(), n0: 5);
    a.n2 = prev;
    a.n3 = u32::from(depth);
    a.u0 = pgen;
    unsafe { a.try_call() }?;

    *out_blk = a.n1;

    Ok(())
}

#[inline]
pub(crate) unsafe fn sift_r3_cd_writer_dir_add_try(
    w: *const c_void,
    dir_head: u32,
    blks: *const u32,
    parts: *const CSiftColDeltaBatch,
    n: c_int,
    out_blk: &mut u32,
) -> Result<(), sift_host::SiftError> {
    let mut a =
        pg_leaf!(Cf2DeltaWrite; p2: parts.cast_mut(), p1: blks.cast_mut(), p0: w.cast_mut(), n0: 6);
    a.n2 = dir_head;
    a.i0 = i64::from(n);
    unsafe { a.try_call() }?;

    *out_blk = a.n1;

    Ok(())
}

#[inline]
pub(crate) unsafe fn sift_r3_cd_reader_read_try(
    reader: *const c_void,
    blk: u32,
    dst: *mut u8,
    out_why: &mut *const c_char,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = pg_leaf!(Cf2DeltaRead; p1: dst, p0: reader.cast_mut(), n1: blk, n0: 0);
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        *out_why = a.p4.cast();
    }
    st
}

#[inline]
pub(crate) unsafe fn sift_r3_cddir_chain_read_try(
    anchor: *const SiftColDeltaAnchor,
    reader: *const c_void,
    prune: *const c_void,
    out: *mut CSiftColDeltaChain,
    out_why: &mut *const c_char,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2DeltaRead; p3: out, p2: prune.cast_mut(), p1: reader.cast_mut(), p0: anchor.cast_mut(), n0: 1);
    unsafe { a.try_call() }?;

    *out_why = a.p4.cast();

    Ok(())
}

#[inline]
pub(crate) unsafe fn sift_r3_cd_ops_judge_try(
    loc: *const c_void,
    tid: u64,
    cid: u32,
    last: *const CSiftColDeltaLast,
    ops: *const c_void,
    out_is_current: &mut bool,
    out_in_progress: &mut bool,
    out_visible: &mut bool,
    out_acked: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut a = Cf2DeltaApply::default();
    a.p0 = ops.cast_mut();
    a.p1 = last.cast_mut().cast();
    a.p2 = loc.cast_mut();
    a.u0 = tid;
    a.n0 = cid;
    // SAFETY: checks visibility flags via `SIFT_HOST_TRY` op 7.
    let st = unsafe { a.try_call() };
    let outs = [out_is_current, out_in_progress, out_visible, out_acked];
    for (dst, val) in outs.into_iter().zip([a.b0, a.b1, a.b2, a.b3]) {
        *dst = st.is_ok() && val;
    }
    st
}

#[inline]
pub(crate) unsafe fn sift_r3_cd_ops_visible_try(
    ops: *const c_void,
    xmin: u32,
    cid: u32,
    out_vis: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = pg_leaf!(Cf2Visible; p0: ops.cast_mut(), n1: cid, n0: xmin);
    unsafe {
        let status = a.call(err);
        if status.is_ok() {
            *out_vis = a.b0;
        }
        status
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_cd_keep_try(
    keep: *const c_void,
    ctx: *mut c_void,
    xmin: u32,
    out_keep: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2XidTest; p1: ctx, p0: keep.cast_mut(), n0: xmin);
    unsafe {
        let status = a.try_call();
        if status.is_ok() {
            *out_keep = a.b0;
        }
        status
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_cd_for_gen_try(
    for_gen: *const c_void,
    ctx: *mut c_void,
    part_gen: u64,
    granule_id: u32,
    out_c: *mut *mut CSiftColDeltaCollector,
) -> Result<(), sift_host::SiftError> {
    let mut a =
        pg_leaf!(Cf2Collector; p1: ctx, p0: for_gen.cast_mut(), u0: part_gen, n0: granule_id);
    unsafe { a.try_call() }?;

    unsafe { *out_c = a.p2.cast() };

    Ok(())
}

#[inline]
pub(crate) unsafe fn sift_r3_cd_observer_notify_try(
    observer: *const c_void,
    npages: c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Cf2Observe {
        p0: observer.cast_mut(),
        i0: i64::from(npages),
    };
    unsafe { a.call(err) }
}

#[inline]
pub unsafe fn sift_r3_cache_create_context_in_try(
    parent: *mut HostMemCtx,
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> *mut HostMemCtx {
    let mut a = pg_leaf!(Cf2CacheContext; p1: name.cast_mut(), p0: parent);
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        a.p2.cast()
    } else {
        ptr::null_mut()
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_cache_create_context_try(
    name: *const c_char,
    err: &mut SiftErrBuf,
) -> *mut HostMemCtx {
    unsafe { sift_r3_cache_create_context_in_try(ptr::null_mut(), name, err) }
}

#[inline]
pub unsafe fn sift_r3_cache_delete_context(cx: *mut HostMemCtx) {
    unsafe { crate::host::sift_cache_delete_context(cx) };
}

pub use crate::f2::storage::codec::p1::sift_r3_p1_mem_release_os as sift_r3_mem_release_os;

#[inline]
pub unsafe fn sift_r3_lru_hold(owner: *mut c_void) {
    unsafe { sift_lru_hold(owner) };
}

#[inline]
pub(crate) unsafe fn sift_r3_lru_release(owner: *mut c_void) {
    unsafe { sift_lru_release(owner) };
}

#[inline]
pub(crate) fn sift_r3_phase_visit_pm_unref() {
    let mut a = PeekPhase { n1: 0, n0: 3 };
    unsafe { a.read() };
}

#[inline]
pub(crate) fn sift_r3_phase_visit_pm_ref() {
    let mut a = PeekPhase { n1: 1, n0: 3 };
    unsafe { a.read() };
}

#[inline]
pub(crate) unsafe fn sift_r3_register_pm_hold_try(
    cx: *mut HostMemCtx,
    map: *mut CSiftColDeltaPartMap,
) -> Result<(), sift_host::SiftError> {
    let mut a = Cf2RegisterUnref {
        p1: map.cast(),
        p0: cx.cast(),
    };
    unsafe { a.try_call() }
}

#[inline]
pub(crate) unsafe fn sift_r3_cdi_load_leaves_try(
    load_leaves: *const c_void,
    load_ctx: *mut c_void,
    leaves: *const c_int,
    nleaves: c_int,
) -> Result<(), sift_host::SiftError> {
    let mut a = Cf2LoadLeaves {
        p2: leaves.cast_mut().cast(),
        p1: load_ctx,
        p0: load_leaves.cast_mut(),
        i0: i64::from(nleaves),
    };
    unsafe { a.try_call() }
}

#[inline]
pub(crate) unsafe fn sift_r3_cdi_group_cb_try(
    fn_ptr: SiftCdGroupCellFn,
    leaf_idx: u16,
    kind: u32,
    is_elem: bool,
    elem_idx: u32,
    elem_count: u32,
    cell: *const CSiftCell,
    ctx: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut a = Cf2GroupCell {
        p2: ctx,
        p1: cell.cast_mut().cast(),
        p0: (fn_ptr as usize) as *mut c_void,
        n3: elem_count,
        n2: elem_idx,
        n1: kind,
        n0: u32::from(leaf_idx),
        b0: is_elem,
    };
    unsafe { a.try_call() }
}

/* ---- Extent & Vis PG hooks ---- */

struct ExtWriteArg {
    part_gen: u64,
    part_id: u32,
    ext: *const CSiftExtent,
}

unsafe extern "C" fn ext_alloc_meta(rel: *mut HostRel, arg: *mut c_void) -> u32 {
    unsafe { sift_uncommitted_guard_alloc_meta(arg.cast(), rel) }
}

unsafe extern "C" fn ext_fill_cb(
    img: *mut c_char,
    from: c_int,
    cnt: c_int,
    next: u32,
    arg: *mut c_void,
) {
    unsafe {
        let a = &*arg.cast::<ExtWriteArg>();
        sift_rs_extlist_fill_page(img.cast(), a.part_gen, a.part_id, a.ext, from, cnt, next);
    }
}

struct ExtReadArg {
    part_gen: u64,
    n: c_int,
    got: c_int,
    np: c_int,
    out: *mut CSiftExtent,
    pages: *mut u32,
}

unsafe extern "C" fn ext_read_cb(
    rel: *mut HostRel,
    blk: u32,
    page: *mut u8,
    arg: *mut c_void,
) -> u32 {
    let mut next = INVALID_BLOCK_NUMBER;
    unsafe {
        let a = &mut *arg.cast::<ExtReadArg>();
        pg_result(rel, || {
            sift_rs_extlist_decode_page(
                blk, page, a.part_gen, a.n, a.out, a.pages, &mut a.got, &mut a.np, &mut next,
            )
        });
    }
    next
}

pub(crate) unsafe fn sift_r3_extlist_chain_write_try(
    rel: *mut HostRel,
    n: c_int,
    cap: c_int,
    guard: *mut sift_abi::HostBuildGuard,
    part_gen: u64,
    part_id: u32,
    ext: *const CSiftExtent,
    out_head: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut wa = ExtWriteArg {
        part_gen,
        part_id,
        ext,
    };
    let spec = CSiftChainSpec {
        n,
        cap,
        alloc: ext_alloc_meta,
        alloc_arg: (&raw mut wa).cast(), // replaced below with guard
        fill: ext_fill_cb,
        arg: (&raw mut wa).cast(),
    };
    let spec = CSiftChainSpec {
        alloc_arg: guard,
        ..spec
    };
    match unsafe { chain_write_inner(rel, &spec) } {
        Ok(head) => {
            *out_head = head;
            SiftStatus::Ok
        }
        Err(e) => write_err_buf(err, &e),
    }
}

pub(crate) unsafe fn sift_r3_extlist_chain_read_try(
    rel: *mut HostRel,
    head: u32,
    part_gen: u64,
    part_id: u32,
    n: c_int,
    out_ext: *mut CSiftExtent,
    out_pages: *mut u32,
    out_got: &mut c_int,
    out_np: &mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ra = ExtReadArg {
        part_gen,
        n,
        got: 0,
        np: 0,
        out: out_ext,
        pages: out_pages,
    };
    let spec = CSiftChainReadSpec {
        what: c"the extent list of a part".as_ptr(),
        ptype: SIFT_PT_EXTLIST,
        magic: SIFT_EXTLIST_MAGIC,
        generation: part_gen,
        part_id,
        on_page: ext_read_cb,
        arg: (&raw mut ra).cast(),
        pages: ptr::null_mut(),
    };
    match unsafe { chain_read_inner(rel, head, &spec) } {
        Ok(()) => {
            *out_got = ra.got;
            *out_np = ra.np;
            SiftStatus::Ok
        }
        Err(e) => write_err_buf(err, &e),
    }
}

pub(crate) unsafe fn sift_r3_vis_f2_part_try(
    index: *mut HostRel,
    e: *const c_void,
    d: *const c_void,
    out_part_id: &mut u64,
    out_key_lo: *mut u8,
    out_part_gen: &mut u64,
    out_dv_gen: &mut u64,
    out_dv_blk: &mut u32,
    out_dv_len: &mut u32,
    out_moved: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let er = &*e.cast::<SiftPartitionEntry>();
        let dr = &*d.cast::<SiftPartDesc>();
        *out_part_id = er.part_id;
        ptr::copy_nonoverlapping(er.key_lo.as_ptr(), out_key_lo, SIFT_BOUND_BYTES);
        *out_part_gen = dr.part_gen;
        *out_dv_gen = dr.dv_gen;
        *out_dv_blk = dr.dv_blk;
        *out_dv_len = 0;
        let takes = dr.dv_blk != INVALID_BLOCK_NUMBER
            && (u32::from(dr.flags) & SIFT_PART_FLAG_DV_SETTLED) == 0
            && dr.ndead > 0;
        if !takes {
            *out_moved = false;
            return SiftStatus::Ok;
        }
        let mut a = pg_leaf!(Cf2StreamUntailed; p0: index, n0: dr.dv_blk);
        let st = a.call(err);
        if st == SiftStatus::Ok {
            *out_dv_len = a.n1;
            *out_moved = !a.b0;
        }
        st
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_vis_f2_manifest_now_try(
    index: *mut HostRel,
    out_ver: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut meta = sift_f2_manifest::wire::SiftColMetaPageData::default();
    let st = unsafe { sift_f2_pg_col_meta_read_try(index, &mut meta, err) };
    if st == SiftStatus::Ok {
        *out_ver = meta.manifest_version;
    }
    st
}

pub(crate) unsafe fn sift_r3_vis_f2_desc_try(
    index: *mut HostRel,
    scan_ver: u64,
    d: *const c_void,
    g: *mut CSiftVisF2Guard,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let dr = &*d.cast::<SiftPartDesc>();
        let (_ver, e) = match find_key_ver_inner(index, Some(&dr.key_lo), false) {
            Ok(v) => v,
            Err(er) => return write_err_buf(err, &er),
        };
        let gr = &mut *g;
        let st = sift_r3_vis_f2_part_try(
            index,
            (&raw const e).cast(),
            d,
            &mut gr.part_id,
            gr.key_lo.as_mut_ptr(),
            &mut gr.part_gen,
            &mut gr.dv_gen,
            &mut gr.dv_blk,
            &mut gr.dv_len,
            &mut gr.moved,
            err,
        );
        sift_pg_base::try_status!(st);
        let mut tv = CSiftPartTailView::none(false);
        match part_tail_read_chain_inner(index, &e, scan_ver, dr.part_gen, &mut tv) {
            Ok(found) => {
                if !found {
                    gr.moved = true;
                    gr.remapped = true;
                } else {
                    gr.remapped = tv.has_col_delta;
                }
                SiftStatus::Ok
            }
            Err(er) => write_err_buf(err, &er),
        }
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_vis_dv_stream_len_try(
    index: *mut HostRel,
    dv_blk: u32,
    out_len: &mut u32,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2StreamLength; p0: index, n0: dv_blk);
    unsafe { a.try_call() }?;

    *out_len = a.n1;

    Ok(())
}

pub(crate) unsafe fn sift_r3_vis_part_unchanged_try(
    index: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    part_gen: u64,
    dv_gen: u64,
    out_same: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_same = false;
        let mut kl = [0u8; SIFT_BOUND_BYTES];
        ptr::copy_nonoverlapping(key_lo, kl.as_mut_ptr(), SIFT_BOUND_BYTES);
        let (_ver, e) = match find_key_ver_inner(index, Some(&kl), false) {
            Ok(v) => v,
            Err(er) => return write_err_buf(err, &er),
        };
        if e.part_id != part_id {
            return SiftStatus::Ok;
        }
        match read_parts_vec(index, &e, None, None, None, None) {
            Ok(Some(parts)) => {
                *out_same = parts
                    .iter()
                    .any(|p| p.part_gen == part_gen && p.dv_gen == dv_gen);
                SiftStatus::Ok
            }
            Ok(None) => SiftStatus::Ok,
            Err(er) => write_err_buf(err, &er),
        }
    }
}

/* ---- FSM Shrink & Release Guard PG hooks ---- */

pub(crate) use crate::f2::storage::granule::part::write_abi::externs::sift_r3_gpw_is_testing as sift_r3_fsm_testing_assert_enabled;

#[inline]
pub(crate) unsafe extern "C" fn sift_r3_hold_interrupts() {
    let mut a = pg_leaf!(PeekRuntime; n0: 0);
    unsafe { a.read() };
}

#[inline]
pub(crate) unsafe extern "C" fn sift_r3_resume_interrupts() {
    let mut a = pg_leaf!(PeekRuntime; n0: 1);
    unsafe { a.read() };
}

#[inline]
pub(crate) fn sift_r3_fsm_note_tail_deferred() {
    let db = cf2_env_flags().n1;
    crate::host::sift_maint_note_tail_deferred(db);
}

#[inline]
pub(crate) fn sift_r3_fsm_maint_step_note_cut() {
    crate::host::sift_maint_step_note_cut();
}

#[inline]
pub(crate) unsafe fn sift_r3_fsm_unlock_access_excl(rel: *mut HostRel) {
    unsafe { UnlockRelation(rel, ACCESS_EXCLUSIVE_LOCK) };
}

#[inline]
pub(crate) fn sift_r3_fsm_gate_tail_shrink_try() -> Result<(), sift_host::SiftError> {
    let mut a = Cf2Gate { n0: 0 };
    unsafe { a.try_call() }
}

pub(crate) unsafe fn sift_r3_fsm_release_part_quiet(
    rel: *mut HostRel,
    header_blk: u32,
    part_gen: u64,
    part_id: u32,
) {
    unsafe {
        sift_r3_hold_interrupts();
        let mut eb = SiftErrBuf::default();
        let mut ok = false;
        if let Ok(scratch) = ScratchMcxtGuard::aside(c"sift release part quiet") {
            let mut a = pg_leaf!(Cf2StoreContext; p1: scratch.cx, p0: rel, n2: part_id, n1: header_blk, n0: 0, u0: part_gen);
            if a.call(&mut eb) == SiftStatus::Ok {
                ok = true;
                let blocks = a.p3.cast::<CSiftExtent>();
                let mut nb = a.i0 as c_int;
                if nb > 0 && !blocks.is_null() {
                    sift_fsm_release_unpublished_quiet(rel, blocks, &mut nb);
                }
                if !blocks.is_null() {
                    pfree(blocks.cast());
                }
            }
        }
        if !ok {
            sift_fsm_note_orphans(sift_f2_pg_rel_locator(rel));
        }
        sift_r3_resume_interrupts();
    }
}

pub(crate) unsafe fn sift_r3_fsm_try_lock_truncate_try(
    rel: *mut HostRel,
    foreground: bool,
    mut attempts: c_int,
    out: &mut CSiftTailShrinkResult,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = CSiftTailShrinkResult::default();
        if sift_fsm_scanned_here(rel) || crate::host::sift_horizon_vacuum_reading(rel) {
            out.lock_skipped = true;
            return SiftStatus::Ok;
        }
        let db = cf2_env_flags().n1;
        loop {
            if crate::host::sift_maint_standby_blocks_tail() {
                out.standby_skipped = true;
                break;
            }
            let mut la = pg_leaf!(Cf2TryRelation; p0: rel);
            la.b1 = true;
            sift_pg_base::try_status!(la.call(err));
            if la.b0 {
                break;
            }
            attempts -= 1;
            if attempts == 0 || crate::host::sift_worker_should_yield(db) {
                out.lock_skipped = true;
                break;
            }
            let mut wa = Cf2WaitTail { b0: foreground };
            sift_pg_base::try_status!(wa.call(err));
        }
        if !out.lock_skipped && !out.standby_skipped {
            out.standby_skipped = crate::host::sift_maint_standby_blocks_tail();
            out.lock_skipped = crate::host::sift_horizon_vacuum_reading(rel);
            if out.standby_skipped || out.lock_skipped {
                UnlockRelation(rel, ACCESS_EXCLUSIVE_LOCK);
            }
        }
        SiftStatus::Ok
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_fsm_truncate_main_try(
    rel: *mut HostRel,
    nblocks: u32,
    out_ok: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = pg_leaf!(Cf2InvalidateBlocks; p0: rel, n0: nblocks);
    let st = unsafe { a.call(err) };
    *out_ok = st == SiftStatus::Ok && a.b0;
    st
}
