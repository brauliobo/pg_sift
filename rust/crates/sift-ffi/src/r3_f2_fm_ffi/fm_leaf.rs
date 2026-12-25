//! Unified `pub(crate)` PG leaf wrappers for `r3_f2_fm_ffi`, backed by
//! `sift_core_f2_pg_op` / `sift_core_f2_pg_query` and direct Rust calls,
//! replacing `src/host_pg/core_f2_fm_pg.c`.

#![allow(dead_code, clippy::too_many_arguments, clippy::missing_safety_doc)]

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::format::SIFT_PART_FLAG_DV_SETTLED;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_manifest::bounds::SIFT_BOUND_BYTES;
use sift_f2_manifest::wire::{SiftColDeltaAnchor, SiftPartDesc, SiftPartitionEntry};
use sift_f2_wire::page::SiftPageType;

use crate::f2_fsm_manifest_ffi::CSiftExtent;
use crate::f2_fsm_manifest_ffi::CSiftPartTailView;
use crate::f2_fsm_manifest_ffi::core_f2_leaf::*;
use crate::f2_fsm_manifest_ffi::core_f2_wrap_mf::sift_mf_pg_mcxt_enter_try;
use crate::f2_fsm_manifest_ffi::core_f2_wrap_mf::sift_mf_pg_mcxt_leave;
use crate::f2_fsm_manifest_ffi::core_f2_wrap_pg::sift_f2_pg_col_meta_read_try;
use crate::f2_fsm_manifest_ffi::core_f2_wrap_pg::sift_f2_pg_rel_locator;
use crate::f2_fsm_manifest_ffi::f2_rt_bulk::{
    CSiftChainReadSpec, CSiftChainSpec, chain_read_inner, chain_write_inner,
};
use crate::f2_fsm_manifest_ffi::fsm_rt_release::sift_fsm_release_unpublished_quiet;
use crate::f2_fsm_manifest_ffi::fsm_rt_sweep::sift_fsm_note_orphans;
use crate::f2_fsm_manifest_ffi::mf_rt_aux::read_parts_vec;
use crate::f2_fsm_manifest_ffi::mf_rt_read::find_key_ver_inner;
use crate::f2_fsm_manifest_ffi::mf_rt_tail::part_tail_read_chain_inner;
use crate::guard::write_err_buf;

use super::col_delta_core::{CSiftColDeltaChain, CSiftColDeltaLast};
use super::col_delta_idx::SiftCdGroupCellFn;
use super::col_delta_overlay::{CSiftColDeltaCollector, CSiftColDeltaPartMap};
use super::core_ext_vis::{
    CSiftVisF2Guard, sift_rs_extlist_decode_page, sift_rs_extlist_fill_page,
};
use super::fsm_entry_ffi::sift_uncommitted_guard_alloc_meta;
use super::fsm_shrink::CSiftTailShrinkResult;
use crate::f2_fsm_manifest_ffi::col_delta_types::{CSiftCell, CSiftColDeltaBatch};

const ACCESS_EXCLUSIVE_LOCK: c_int = 8;
const SIFT_EXTLIST_MAGIC: u32 = 0x4558_5432;
const SIFT_PT_EXTLIST: u16 = SiftPageType::ExtList as u16;
const MAX_ALLOC_SIZE: usize = 0x3FFF_FFFF;

/* ---- Common MemoryContext PG hooks ---- */

#[inline]
pub(crate) unsafe fn sift_r3_palloc_try(
    cx: *mut HostMemCtx,
    bytes: usize,
    zero: bool,
    huge: bool,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = cx.cast();
    a.u[0] = bytes as u64;
    a.b[0] = zero;
    a.b[1] = huge;
    let st = unsafe { cf2_op(1, &mut a, err) };
    if st == SiftStatus::Ok {
        a.p[1]
    } else {
        ptr::null_mut()
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_repalloc_try(
    ptr_val: *mut c_void,
    bytes: usize,
    huge: bool,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = ptr_val;
    a.u[0] = bytes as u64;
    a.b[0] = huge;
    let st = unsafe { cf2_op(2, &mut a, err) };
    if st == SiftStatus::Ok {
        a.p[1]
    } else {
        ptr::null_mut()
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_pfree(ptr_val: *mut c_void) {
    unsafe { pfree(ptr_val) };
}

#[inline]
pub(crate) unsafe fn sift_r3_current_mcxt() -> *mut HostMemCtx {
    unsafe { CurrentMemoryContext }
}

#[inline]
pub(crate) unsafe fn sift_r3_top_xact_mcxt() -> *mut HostMemCtx {
    unsafe { TopTransactionContext }
}

#[inline]
pub(crate) unsafe fn sift_r3_gen_mcxt_create_try(
    parent: *mut HostMemCtx,
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> *mut HostMemCtx {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = parent.cast();
    a.p[1] = name.cast_mut().cast();
    let st = unsafe { cf2_op(3, &mut a, err) };
    if st == SiftStatus::Ok {
        a.p[2].cast()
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
pub(crate) unsafe fn sift_r3_alloc_size_valid(bytes: usize) -> bool {
    bytes <= MAX_ALLOC_SIZE
}

/* ---- ColDelta & Overlay PG hooks ---- */

#[inline]
pub(crate) unsafe fn sift_r3_col_delta_enabled() -> bool {
    (unsafe { cf2_env_flags().n[0] } & 16) != 0
}

#[inline]
pub(crate) unsafe fn sift_r3_cd_writer_dir_data_head_try(
    w: *const c_void,
    dir_head: u32,
    out_blk: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = w.cast_mut();
    a.n[0] = 0;
    a.n[2] = dir_head;
    let st = unsafe { cf2_op(5, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_blk = a.n[1] };
    }
    st
}

#[inline]
pub(crate) unsafe fn sift_r3_cd_writer_commit_anchor_try(
    w: *const c_void,
    anchor: *const SiftColDeltaAnchor,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = w.cast_mut();
    a.p[1] = anchor.cast_mut().cast();
    a.n[0] = 1;
    unsafe { cf2_op(5, &mut a, err) }
}

#[inline]
pub(crate) unsafe fn sift_r3_cd_writer_append_head_try(
    w: *const c_void,
    head: u32,
    dir_head: u32,
    b: *mut CSiftColDeltaBatch,
    next: u64,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = w.cast_mut();
    a.p[1] = b.cast();
    a.n[0] = 2;
    a.n[1] = head;
    a.n[2] = dir_head;
    a.u[0] = next;
    let st = unsafe { cf2_op(5, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_ok = a.b[0] };
    }
    st
}

#[inline]
pub(crate) unsafe fn sift_r3_cd_writer_reserve_gens_try(
    w: *const c_void,
    n: u32,
    out_gen: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = w.cast_mut();
    a.n[0] = 3;
    a.n[1] = n;
    let st = unsafe { cf2_op(5, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_gen = a.u[0] };
    }
    st
}

#[inline]
pub(crate) unsafe fn sift_r3_cd_writer_dir_promote_try(
    w: *const c_void,
    data_head: u32,
    npages: c_int,
    out_blk: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = w.cast_mut();
    a.n[0] = 4;
    a.n[2] = data_head;
    a.i[0] = i64::from(npages);
    let st = unsafe { cf2_op(5, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_blk = a.n[1] };
    }
    st
}

#[inline]
pub(crate) unsafe fn sift_r3_cd_writer_new_page_try(
    w: *const c_void,
    b: *const CSiftColDeltaBatch,
    prev: u32,
    depth: u16,
    pgen: u64,
    out_blk: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = w.cast_mut();
    a.p[1] = b.cast_mut().cast();
    a.n[0] = 5;
    a.n[2] = prev;
    a.n[3] = u32::from(depth);
    a.u[0] = pgen;
    let st = unsafe { cf2_op(5, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_blk = a.n[1] };
    }
    st
}

#[inline]
pub(crate) unsafe fn sift_r3_cd_writer_dir_add_try(
    w: *const c_void,
    dir_head: u32,
    blks: *const u32,
    parts: *const CSiftColDeltaBatch,
    n: c_int,
    out_blk: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = w.cast_mut();
    a.p[1] = blks.cast_mut().cast();
    a.p[2] = parts.cast_mut().cast();
    a.n[0] = 6;
    a.n[2] = dir_head;
    a.i[0] = i64::from(n);
    let st = unsafe { cf2_op(5, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_blk = a.n[1] };
    }
    st
}

#[inline]
pub(crate) unsafe fn sift_r3_cd_reader_read_try(
    reader: *const c_void,
    blk: u32,
    dst: *mut u8,
    out_why: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = reader.cast_mut();
    a.p[1] = dst.cast();
    a.n[0] = 0;
    a.n[1] = blk;
    let st = unsafe { cf2_op(6, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_why = a.p[4].cast() };
    }
    st
}

#[inline]
pub(crate) unsafe fn sift_r3_cddir_chain_read_try(
    anchor: *const SiftColDeltaAnchor,
    reader: *const c_void,
    prune: *const c_void,
    out: *mut CSiftColDeltaChain,
    out_why: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = anchor.cast_mut().cast();
    a.p[1] = reader.cast_mut();
    a.p[2] = prune.cast_mut();
    a.p[3] = out.cast();
    a.n[0] = 1;
    let st = unsafe { cf2_op(6, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_why = a.p[4].cast() };
    }
    st
}

#[inline]
pub(crate) unsafe fn sift_r3_cd_ops_judge_try(
    loc: *const c_void,
    tid: u64,
    cid: u32,
    last: *const CSiftColDeltaLast,
    ops: *const c_void,
    out_is_current: *mut bool,
    out_in_progress: *mut bool,
    out_visible: *mut bool,
    out_acked: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_is_current = false;
        *out_in_progress = false;
        *out_visible = false;
        *out_acked = false;
    }
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = ops.cast_mut();
    a.p[1] = last.cast_mut().cast();
    a.p[2] = loc.cast_mut();
    a.u[0] = tid;
    a.n[0] = cid;
    let st = unsafe { cf2_op(7, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *out_is_current = a.b[0];
            *out_in_progress = a.b[1];
            *out_visible = a.b[2];
            *out_acked = a.b[3];
        }
    }
    st
}

#[inline]
pub(crate) unsafe fn sift_r3_cd_ops_visible_try(
    ops: *const c_void,
    xmin: u32,
    cid: u32,
    out_vis: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = ops.cast_mut();
    a.n[0] = xmin;
    a.n[1] = cid;
    unsafe { cf2_op_bool(8, a, out_vis, err) }
}

#[inline]
pub(crate) unsafe fn sift_r3_cd_keep_try(
    keep: *const c_void,
    ctx: *mut c_void,
    xmin: u32,
    out_keep: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = keep.cast_mut();
    a.p[1] = ctx;
    a.n[0] = xmin;
    unsafe { cf2_op_bool(9, a, out_keep, err) }
}

#[inline]
pub(crate) unsafe fn sift_r3_cd_for_gen_try(
    for_gen: *const c_void,
    ctx: *mut c_void,
    part_gen: u64,
    granule_id: u32,
    out_c: *mut *mut CSiftColDeltaCollector,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = for_gen.cast_mut();
    a.p[1] = ctx;
    a.u[0] = part_gen;
    a.n[0] = granule_id;
    let st = unsafe { cf2_op(10, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_c = a.p[2].cast() };
    }
    st
}

#[inline]
pub(crate) unsafe fn sift_r3_cd_observer_notify_try(
    observer: *const c_void,
    npages: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = observer.cast_mut();
    a.i[0] = i64::from(npages);
    unsafe { cf2_op(11, &mut a, err) }
}

#[inline]
pub(crate) unsafe fn sift_r3_cache_create_context_in_try(
    parent: *mut HostMemCtx,
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> *mut HostMemCtx {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = parent.cast();
    a.p[1] = name.cast_mut().cast();
    let st = unsafe { cf2_op(4, &mut a, err) };
    if st == SiftStatus::Ok {
        a.p[2].cast()
    } else {
        ptr::null_mut()
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_cache_create_context_try(
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> *mut HostMemCtx {
    unsafe { sift_r3_cache_create_context_in_try(ptr::null_mut(), name, err) }
}

#[inline]
pub(crate) unsafe fn sift_r3_cache_delete_context(cx: *mut HostMemCtx) {
    unsafe { crate::r3_core_ffi::cachebudget_ops::sift_cache_delete_context(cx.cast()) };
}

#[inline]
pub(crate) unsafe fn sift_r3_mem_release_os(bytes: usize) {
    crate::r3_core_ffi::memtrack::sift_mem_release_os(bytes);
}

#[inline]
pub(crate) unsafe fn sift_r3_lru_hold(owner: *mut c_void) {
    unsafe { sift_lru_hold(owner) };
}

#[inline]
pub(crate) unsafe fn sift_r3_lru_release(owner: *mut c_void) {
    unsafe { sift_lru_release(owner) };
}

#[inline]
pub(crate) unsafe fn sift_r3_phase_visit_pm_unref() {
    let mut a = SiftCoreF2PgArgs::default();
    a.n[0] = 3;
    a.n[1] = 0;
    unsafe { cf2_q(0, &mut a) };
}

#[inline]
pub(crate) unsafe fn sift_r3_phase_visit_pm_ref() {
    let mut a = SiftCoreF2PgArgs::default();
    a.n[0] = 3;
    a.n[1] = 1;
    unsafe { cf2_q(0, &mut a) };
}

#[inline]
pub(crate) unsafe fn sift_r3_register_pm_hold_try(
    cx: *mut HostMemCtx,
    map: *mut CSiftColDeltaPartMap,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = cx.cast();
    a.p[1] = map.cast();
    unsafe { cf2_op(111, &mut a, err) }
}

#[inline]
pub(crate) unsafe fn sift_r3_cdi_load_leaves_try(
    load_leaves: *const c_void,
    load_ctx: *mut c_void,
    leaves: *const c_int,
    nleaves: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = load_leaves.cast_mut();
    a.p[1] = load_ctx;
    a.p[2] = leaves.cast_mut().cast();
    a.i[0] = i64::from(nleaves);
    unsafe { cf2_op(12, &mut a, err) }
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = (fn_ptr as usize) as *mut c_void;
    a.p[1] = cell.cast_mut().cast();
    a.p[2] = ctx;
    a.n[0] = u32::from(leaf_idx);
    a.n[1] = kind;
    a.n[2] = elem_idx;
    a.n[3] = elem_count;
    a.b[0] = is_elem;
    unsafe { cf2_op(13, &mut a, err) }
}

/* ---- Extent & Vis PG hooks ---- */

struct ExtWriteArg {
    part_gen: u64,
    part_id: u32,
    ext: *const CSiftExtent,
}

unsafe extern "C" fn r3_ext_alloc_meta(rel: *mut c_void, arg: *mut c_void) -> u32 {
    unsafe { sift_uncommitted_guard_alloc_meta(arg.cast(), rel) }
}

unsafe extern "C" fn r3_ext_fill_cb(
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

unsafe extern "C" fn r3_ext_read_cb(
    rel: *mut c_void,
    blk: u32,
    page: *mut u8,
    arg: *mut c_void,
) -> u32 {
    let mut next = INVALID_BLOCK_NUMBER;
    unsafe {
        let a = &mut *arg.cast::<ExtReadArg>();
        crate::r3_core_ffi::pg_rs_call(rel, |eb| {
            sift_rs_extlist_decode_page(
                blk, page, a.part_gen, a.n, a.out, a.pages, &mut a.got, &mut a.np, &mut next, eb,
            )
        });
    }
    next
}

pub(crate) unsafe fn sift_r3_extlist_chain_write_try(
    rel: *mut c_void,
    n: c_int,
    cap: c_int,
    guard: *mut c_void,
    part_gen: u64,
    part_id: u32,
    ext: *const CSiftExtent,
    out_head: *mut u32,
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
        alloc: r3_ext_alloc_meta,
        alloc_arg: (&raw mut wa).cast::<c_void>(), // replaced below with guard
        fill: r3_ext_fill_cb,
        arg: (&raw mut wa).cast(),
    };
    let spec = CSiftChainSpec {
        alloc_arg: guard,
        ..spec
    };
    match unsafe { chain_write_inner(rel, &spec) } {
        Ok(head) => {
            unsafe { *out_head = head };
            SiftStatus::Ok
        }
        Err(e) => write_err_buf(err, &e),
    }
}

pub(crate) unsafe fn sift_r3_extlist_chain_read_try(
    rel: *mut c_void,
    head: u32,
    part_gen: u64,
    part_id: u32,
    n: c_int,
    out_ext: *mut CSiftExtent,
    out_pages: *mut u32,
    out_got: *mut c_int,
    out_np: *mut c_int,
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
        on_page: r3_ext_read_cb,
        arg: (&raw mut ra).cast(),
        pages: ptr::null_mut(),
    };
    match unsafe { chain_read_inner(rel, head, &spec) } {
        Ok(()) => {
            unsafe {
                *out_got = ra.got;
                *out_np = ra.np;
            }
            SiftStatus::Ok
        }
        Err(e) => write_err_buf(err, &e),
    }
}

pub(crate) unsafe fn sift_r3_vis_f2_part_try(
    index: *mut c_void,
    e: *const c_void,
    d: *const c_void,
    out_part_id: *mut u64,
    out_key_lo: *mut u8,
    out_part_gen: *mut u64,
    out_dv_gen: *mut u64,
    out_dv_blk: *mut u32,
    out_dv_len: *mut u32,
    out_moved: *mut bool,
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
        let mut a = SiftCoreF2PgArgs::default();
        a.p[0] = index;
        a.n[0] = dr.dv_blk;
        let st = cf2_op(14, &mut a, err);
        if st == SiftStatus::Ok {
            *out_dv_len = a.n[1];
            *out_moved = !a.b[0];
        }
        st
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_vis_f2_manifest_now_try(
    index: *mut c_void,
    out_ver: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut meta = sift_f2_manifest::wire::SiftColMetaPageData::default();
    let st = unsafe { sift_f2_pg_col_meta_read_try(index, &mut meta, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_ver = meta.manifest_version };
    }
    st
}

pub(crate) unsafe fn sift_r3_vis_f2_desc_try(
    index: *mut c_void,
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
        if st != SiftStatus::Ok {
            return st;
        }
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
    index: *mut c_void,
    dv_blk: u32,
    out_len: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = index;
    a.n[0] = dv_blk;
    let st = unsafe { cf2_op(15, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_len = a.n[1] };
    }
    st
}

pub(crate) unsafe fn sift_r3_vis_part_unchanged_try(
    index: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    part_gen: u64,
    dv_gen: u64,
    out_same: *mut bool,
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

#[inline]
pub(crate) unsafe fn sift_r3_fsm_testing_assert_enabled() -> bool {
    cfg!(feature = "testing")
}

#[inline]
pub(crate) unsafe extern "C" fn sift_r3_hold_interrupts() {
    let mut a = SiftCoreF2PgArgs::default();
    a.n[0] = 0;
    unsafe { cf2_q(5, &mut a) };
}

#[inline]
pub(crate) unsafe extern "C" fn sift_r3_resume_interrupts() {
    let mut a = SiftCoreF2PgArgs::default();
    a.n[0] = 1;
    unsafe { cf2_q(5, &mut a) };
}

#[inline]
pub(crate) unsafe fn sift_r3_fsm_note_tail_deferred() {
    let db = unsafe { cf2_env_flags().n[1] };
    crate::maint_pg_ffi::runtime_loops::sift_maint_note_tail_deferred(db);
}

#[inline]
pub(crate) unsafe fn sift_r3_fsm_maint_step_note_cut() {
    crate::maint_pg_ffi::runtime_loops::sift_maint_step_note_cut();
}

#[inline]
pub(crate) unsafe fn sift_r3_fsm_unlock_access_excl(rel: *mut c_void) {
    unsafe { UnlockRelation(rel, ACCESS_EXCLUSIVE_LOCK) };
}

#[inline]
pub(crate) unsafe fn sift_r3_fsm_gate_tail_shrink_try(err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.n[0] = 0;
    unsafe { cf2_op(26, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_fsm_release_part_quiet(
    rel: *mut c_void,
    header_blk: u32,
    part_gen: u64,
    part_id: u32,
) {
    unsafe {
        sift_r3_hold_interrupts();
        let mut eb = SiftErrBuf::default();
        let mut old: *mut HostMemCtx = ptr::null_mut();
        let mut cx: *mut HostMemCtx = ptr::null_mut();
        let mut ok = false;
        if sift_mf_pg_mcxt_enter_try(
            c"sift release part quiet".as_ptr(),
            &mut old,
            &mut cx,
            &mut eb,
        ) == SiftStatus::Ok
        {
            let mut a = SiftCoreF2PgArgs::default();
            a.p[0] = rel;
            a.p[1] = cx.cast();
            a.n[0] = 0;
            a.n[1] = header_blk;
            a.n[2] = part_id;
            a.u[0] = part_gen;
            if cf2_op(58, &mut a, &mut eb) == SiftStatus::Ok {
                ok = true;
                let blocks = a.p[3].cast::<CSiftExtent>();
                let mut nb = a.i[0] as c_int;
                if nb > 0 && !blocks.is_null() {
                    sift_fsm_release_unpublished_quiet(rel, blocks, &mut nb);
                }
                if !blocks.is_null() {
                    pfree(blocks.cast());
                }
            }
            sift_mf_pg_mcxt_leave(old, cx);
        }
        if !ok {
            sift_fsm_note_orphans(sift_f2_pg_rel_locator(rel));
        }
        sift_r3_resume_interrupts();
    }
}

pub(crate) unsafe fn sift_r3_fsm_try_lock_truncate_try(
    rel: *mut c_void,
    foreground: bool,
    mut attempts: c_int,
    out: *mut CSiftTailShrinkResult,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = CSiftTailShrinkResult::default();
        if sift_fsm_scanned_here(rel)
            || crate::r3_core_ffi::horizon::sift_horizon_vacuum_reading(rel)
        {
            (*out).lock_skipped = true;
            return SiftStatus::Ok;
        }
        let db = cf2_env_flags().n[1];
        loop {
            if crate::maint_pg_ffi::pace_crash::sift_maint_standby_blocks_tail() {
                (*out).standby_skipped = true;
                break;
            }
            let mut la = SiftCoreF2PgArgs::default();
            la.p[0] = rel;
            la.b[1] = true;
            let st = cf2_op(32, &mut la, err);
            if st != SiftStatus::Ok {
                return st;
            }
            if la.b[0] {
                break;
            }
            attempts -= 1;
            if attempts == 0 || crate::r3_core_ffi::worker::sift_worker_should_yield(db) {
                (*out).lock_skipped = true;
                break;
            }
            let mut wa = SiftCoreF2PgArgs::default();
            wa.b[0] = foreground;
            let st2 = cf2_op(33, &mut wa, err);
            if st2 != SiftStatus::Ok {
                return st2;
            }
        }
        if !(*out).lock_skipped && !(*out).standby_skipped {
            (*out).standby_skipped =
                crate::maint_pg_ffi::pace_crash::sift_maint_standby_blocks_tail();
            (*out).lock_skipped = crate::r3_core_ffi::horizon::sift_horizon_vacuum_reading(rel);
            if (*out).standby_skipped || (*out).lock_skipped {
                UnlockRelation(rel, ACCESS_EXCLUSIVE_LOCK);
            }
        }
        SiftStatus::Ok
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_fsm_truncate_main_try(
    rel: *mut c_void,
    nblocks: u32,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.n[0] = nblocks;
    let st = unsafe { cf2_op(34, &mut a, err) };
    unsafe { *out_ok = st == SiftStatus::Ok && a.b[0] };
    st
}
