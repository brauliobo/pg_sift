//! Rust PG leaf wrappers & scan/DV/HF/open orchestration replacing `r3_c_*`
//! from `f1_pg_scan.c` and `f1_pg_reader.c`.
#![allow(unused_imports, dead_code)]

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use std::ffi::CString;

use sift_abi::ffi::CRelFileLocator;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::am_table_ffi::f1_dict::SiftCDictC;
use crate::am_table_ffi::f1_dict::SiftColValueC;
use crate::f1_tbl_dml_ffi::f1_tomb_dv::CSiftDvRec;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::SiftCChunkC;
use crate::flip2_f1::SiftCUnitViewC;
use crate::flip2_f1::SiftColBatchC;
use crate::flip2_f1::chunk::{sift_rs_cchunk_istr_codes, sift_rs_cchunk_strs};
use crate::flip2_f1::chunk_dec::{
    sift_rs_cchunk_decode, sift_rs_cchunk_decode_codes, sift_rs_cchunk_decode_f8,
    sift_rs_cchunk_decode_sel, sift_rs_cchunk_decode_u32,
};
use crate::flip2_f1::ctest::{SiftCTestC, SiftColPredC};
use crate::flip2_f1::ctest_run::sift_rs_ctest_run;
use crate::flip2_f1::misc_state::SiftKeyRangeC;
use crate::flip2_f1::unit::sift_rs_cunit_keyed_load;
use crate::flip2_f1::unit_read::{sift_rs_cunit_chunk, sift_rs_cunit_keys, sift_rs_cunit_row_keys};
use crate::r3_col_ffi::pg_prim::{
    CpgCall, sift_cpg_mcxt_create, sift_cpg_mcxt_switch, sift_cpg_mem_budget, sift_cpg_palloc,
    sift_cpg_pfree, sift_cpg_xid_state,
};
use crate::r3_core_ffi::pg_rs_call;
use crate::r3_csys_ffi::vis::{
    sift_rs_vis_begin, sift_rs_vis_blocks_allvisible, sift_rs_vis_range_allvisible,
};
use crate::r3_f1_bm_ffi::abi::SiftMemTrackerC;
use crate::r3_f1_bm_ffi::leaf_b1::{
    b1_op, sift_r3_dir_segs, sift_r3_mem_assert_within, sift_r3_mem_init_sub,
};
use crate::r3_f1_bm_ffi::leaf_b2::{b2_op, b2_q};
use crate::r3_f1_bm_ffi::seg::SiftColSegmentC;
use crate::r3_f1_bm_ffi::seg::gorder_scan::{
    sift_rs_cseg_gorder_count, sift_rs_cseg_gorder_each, sift_rs_cseg_gorder_strkeys,
    sift_rs_cseg_gorder_tids,
};
use crate::r3_f1_bm_ffi::seg::seg_core_ffi::{
    sift_rs_col_dir_read, sift_rs_cseg_close, sift_rs_cseg_open, sift_rs_unit_dirty,
};
use crate::r3_f1_bm_ffi::track::b2_trk::sift_r3_trk_xid_is_current;
use crate::r3_f1_bm_ffi::track::sift_col_track_on;
use crate::r3_f1_bm_ffi::track::track::{sift_rs_col_track_ask, sift_rs_col_track_ok};
use crate::r3_f1_ct_ffi::core_f1_store_ops::CSiftDirSnapshot;
use crate::r3_f1_ct_ffi::core_tomb_iter::{sift_rs_f1_dv_next, sift_rs_f1_tomb_key_begin};
use crate::r3_f1_ct_ffi::core_tomb_verdict::{
    sift_rs_f1_tomb_deleted_blocks, sift_rs_f1_tomb_deleted_in, sift_rs_f1_tomb_deleted_offsets,
    sift_rs_f1_tomb_verdict,
};
use crate::r3_f1_ws_ffi::abi_src::SiftColSourceC;
use crate::r3_f1_ws_ffi::leaf_b3::{
    b3_op, b3_q, sift_col_hf_asked, sift_col_hf_taken, sift_col_segments_opened,
};
use crate::r3_f1_ws_ffi::scan::source::ops::sift_rs_col_check_access;
use crate::r3_f1_ws_ffi::scan::unit::seg::{sift_rs_col_hf_open, sift_rs_segments_pin};
use crate::r3_f1_ws_ffi::scan::view_mem::{sift_rs_col_dv_open, sift_rs_scan_view_load};
use crate::r3_f1_ws_ffi::scan::{COLO_TABLE, ColCursorC, ColUnitC, SiftColDvUnitC};
use crate::r3_f1_ws_ffi::scan::{SiftColRangeC, SiftColVisibilityC};
use crate::r3_f1_ws_ffi::wbuf::SiftSegEntryC;

pub(super) use crate::abi::consts::SIFT_SEG_SCOPE;
pub(super) use crate::r3_f1_bm_ffi::abi::{SIFT_COL_FORMAT_KEYED, SIFT_SEG_KEYED};
pub(super) use crate::r3_f1_bm_ffi::track::SIFT_TOMB_DELETE;
pub(super) use crate::r3_f1_ct_ffi::core_f1_eng::SIFT_SEG_XSTAMP;
pub(super) use crate::r3_f1_ws_ffi::abi::{SIFT_COLL_CODE, SIFT_COLL_F64, SIFT_COLL_I64};
pub(super) use crate::r3_f1_ws_ffi::scan::{
    COL_DV_ROW_PRICE, COL_DV_UNIT_PRICE, SIFT_COL_META_FLAG, SIFT_COLO_NOCHECKS, SIFT_COLO_NOWBUF,
    SIFT_COLO_SNAP_HELD,
};
pub(super) use crate::r3_f1_ws_ffi::wbuf::SIFT_COL_UNIT_MAX_ROWS;
pub(super) use crate::table::common::SNAPSHOT_MVCC;
pub(super) use sift_abi::format::SIFT_SEG_IMMUTABLE;
pub(super) const B3_TOMB_DELETES: i32 = 1;
pub(super) const SIFT_TOMB_UNKNOWN: i32 = 2;
pub(super) const SIFT_XID_UNKNOWN: c_int = 0;
pub(super) const SIFT_COL_NWORDS_MAX: usize = (SIFT_COL_UNIT_MAX_ROWS as usize).div_ceil(64);

#[repr(C)]
pub(super) struct ColDvOvC {
    pub(super) unit_fn: *const c_void,
    pub(super) src: *mut SiftColSourceC,
    pub(super) mt: SiftMemTrackerC,
    pub(super) cx: *mut HostMemCtx,
    pub(super) walk_cx: *mut HostMemCtx,
    pub(super) rec: *mut CSiftDvRec,
    pub(super) scratch: *mut u64,
    pub(super) cur_gen: u64,
    pub(super) cur_unit: u32,
    pub(super) _pad0: u32,
    pub(super) cur_val: SiftColDvUnitC,
    pub(super) memo_xid: u32,
    pub(super) memo_deletes: bool,
    pub(super) _pad1: [u8; 3],
}

#[repr(C)]
pub(super) struct R3ExactCtxC {
    pub(super) seg: *const SiftColSegmentC,
    pub(super) exact: *const bool,
    pub(super) n: u64,
}

pub(super) use crate::f1_tbl_dml_ffi::f1_tomb_dv::sift_dv_or_bits;
pub(super) use crate::r3_core_ffi::reads::sift_col_marks_note;
pub(super) use crate::r3_f1_bm_ffi::seg::seg_core::sift_cseg_unit_of_sb;
pub(super) use crate::r3_f1_ct_ffi::core_f1_store_abi2::sift_dir_version_peek;
pub(super) use crate::r3_f1_ct_ffi::core_tomb_iter::sift_tomb_key_end;

unsafe extern "C" {
    static sift_cpu: [u8; 8];
    static sift_test_no_roots: bool;
}

#[inline]
pub(super) fn xid_is_normal(x: u32) -> bool {
    x >= 3
}

#[inline]
pub(super) fn xid_precedes_or_eq(a: u32, b: u32) -> bool {
    if !xid_is_normal(a) || !xid_is_normal(b) {
        return a <= b;
    }
    (a.wrapping_sub(b) as i32) <= 0
}

#[inline]
pub(super) fn dv_key(seg_gen: u64, u: u32) -> u64 {
    sift_f1_store::tomb::sift_dv_key(seg_gen, u)
}

#[inline]
pub(crate) unsafe fn r3_c_hf_taken_add(delta: i64) {
    unsafe { sift_col_hf_taken += delta };
}

#[inline]
pub(crate) unsafe fn r3_c_hf_ignore_tombs() -> bool {
    let mut q = CpgCall::default();
    q.i[0] = 18;
    unsafe { b3_q(17, &mut q) };
    q.b[1]
}

#[inline]
pub(crate) unsafe fn r3_c_jitter() {
    let mut q = CpgCall::default();
    q.i[0] = 3;
    unsafe { b3_q(17, &mut q) };
}

#[inline]
pub(crate) unsafe fn r3_c_vis_reset_pages(src: *mut c_void) {
    unsafe { (*src.cast::<SiftColSourceC>()).vis.heap_pages = 0 };
}

#[inline]
pub(crate) unsafe fn r3_c_cpu_active() -> c_int {
    unsafe { i32::from_ne_bytes([sift_cpu[0], sift_cpu[1], sift_cpu[2], sift_cpu[3]]) }
}

#[inline]
pub(crate) unsafe fn r3_c_test_no_roots() -> bool {
    unsafe { sift_test_no_roots }
}

#[inline]
pub(crate) unsafe fn r3_c_bits_count(bits: *const u64, nw: u32) -> u32 {
    let mut q = CpgCall::default();
    q.i[0] = 7;
    q.p[0] = bits.cast_mut().cast();
    q.u[0] = u64::from(nw);
    unsafe { b3_q(17, &mut q) as u32 }
}

#[inline]
pub(crate) unsafe fn r3_c_bits_to_idx(bits: *const u64, nw: u32, base: u32, idx: *mut u32) -> u32 {
    let mut q = CpgCall::default();
    q.i[0] = 8;
    q.p[0] = bits.cast_mut().cast();
    q.p[1] = idx.cast();
    q.u[0] = u64::from(nw);
    q.u[1] = u64::from(base);
    unsafe { b3_q(17, &mut q) as u32 }
}

#[inline]
pub(crate) unsafe fn r3_c_bits_to_flags(nulls: *const u64, n: u32, dst: *mut u8) {
    let mut q = CpgCall::default();
    q.i[0] = 9;
    q.p[0] = nulls.cast_mut().cast();
    q.p[1] = dst.cast();
    q.u[0] = u64::from(n);
    unsafe { b3_q(17, &mut q) };
}

#[inline]
pub(crate) unsafe fn r3_c_chunk_mcxt(p: *const c_void) -> *mut HostMemCtx {
    let mut q = CpgCall::default();
    q.i[0] = 10;
    q.p[0] = p.cast_mut();
    unsafe { b3_q(17, &mut q) as usize as *mut HostMemCtx }
}

#[inline]
pub(crate) unsafe fn r3_c_gkept_stat_bump(idx: usize) {
    #[cfg(feature = "testing")]
    if idx < 4 {
        unsafe { crate::r3_f1_ws_ffi::leaf_b3::sift_col_gkept_stat[idx] += 1 };
    }
    #[cfg(not(feature = "testing"))]
    let _ = idx;
}

#[inline]
pub(crate) unsafe fn r3_c_rel_locator_from_src(src: *const c_void, loc: *mut CRelFileLocator) {
    let mut q = CpgCall::default();
    q.i[0] = 12;
    q.p[0] = src.cast_mut();
    q.p[1] = loc.cast();
    unsafe { b3_q(17, &mut q) };
}

#[inline]
pub(crate) unsafe fn r3_c_vis_has_heap(src: *const c_void) -> bool {
    !unsafe { (*src.cast::<SiftColSourceC>()).vis.heap }.is_null()
}

#[inline]
pub(crate) unsafe fn r3_c_pred_is_bound(p: *const SiftColPredC) -> bool {
    let op = unsafe { (*p).op };
    op == 3 || op == 4 || op == 5 || op == 6
}

#[inline]
pub(crate) unsafe fn r3_c_cbatch_dead(b: *const SiftColBatchC, r: u32) -> bool {
    let br = unsafe { &*b };
    br.ndead > 0
        && r < br.deadrows
        && unsafe { ((*br.dead.add((r >> 6) as usize) >> (r & 63)) & 1) != 0 }
}

#[inline]
pub(crate) unsafe fn r3_c_collate_is_c(collid: u32) -> bool {
    let mut q = CpgCall::default();
    q.i[0] = 28;
    q.u[0] = u64::from(collid);
    unsafe { b3_q(18, &mut q) != 0 }
}

#[inline]
pub(crate) unsafe fn r3_c_cgord_free_cap(is_str: bool) -> u64 {
    let mut q = CpgCall::default();
    q.i[0] = 24;
    q.b[0] = is_str;
    unsafe { b3_q(17, &mut q) }
}

#[inline]
pub(crate) unsafe fn r3_c_cgord_mem_cap(non_c_str: bool, rows: u64) -> u64 {
    let mut q = CpgCall::default();
    q.i[0] = 25;
    q.b[0] = non_c_str;
    q.u[0] = rows;
    unsafe { b3_q(17, &mut q) }
}

#[inline]
pub(crate) unsafe fn r3_c_mcxt_parent(cx: *mut HostMemCtx) -> *mut HostMemCtx {
    let mut q = CpgCall::default();
    q.i[0] = 14;
    q.p[0] = cx.cast();
    unsafe { b3_q(17, &mut q) as usize as *mut HostMemCtx }
}

#[inline]
pub(crate) unsafe fn r3_c_dir_bytes(dir: *const c_void) -> usize {
    let d = unsafe { &*dir.cast::<CSiftDirSnapshot>() };
    size_of::<CSiftDirSnapshot>() + (d.nsegs.max(0) as usize) * size_of::<SiftSegEntry>()
}

#[inline]
pub(crate) unsafe fn r3_c_dir_version_peek(dirbuf: c_int) -> u32 {
    unsafe { sift_dir_version_peek(dirbuf) }
}

#[inline]
pub(crate) unsafe fn r3_c_seg_xstamp(entry: *const SiftSegEntryC, stamp: *mut u32) -> bool {
    let e = unsafe { &*entry };
    if (e.flags & SIFT_SEG_XSTAMP) == 0 {
        return false;
    }
    unsafe { *stamp = e.reserved };
    true
}

#[inline]
pub(crate) unsafe fn r3_c_cseg_keyed(entry: *const SiftSegEntryC) -> bool {
    let e = unsafe { &*entry };
    (e.flags & SIFT_SEG_KEYED) != 0 || e.format == SIFT_COL_FORMAT_KEYED
}

#[inline]
pub(crate) unsafe fn r3_c_cseg_unit_sb(seg: *const c_void, u: u32) -> u32 {
    let s = unsafe { &*seg.cast::<SiftColSegmentC>() };
    unsafe { (*s.sbdir.add(u as usize)).id }
}

#[inline]
pub(crate) unsafe fn r3_c_cseg_unit_of_block(seg: *mut c_void, blk: u32) -> u32 {
    unsafe { sift_cseg_unit_of_sb(seg.cast(), blk >> 8) }
}

#[inline]
pub(crate) unsafe fn r3_c_sr_ahead_attach(seg: *mut c_void, c: *mut ColCursorC) {
    let mut q = CpgCall::default();
    q.i[0] = 15;
    q.p[0] = seg;
    q.p[1] = c.cast();
    unsafe { b3_q(17, &mut q) };
}

#[inline]
pub(crate) unsafe fn r3_c_gkept_register() {
    let mut q = CpgCall::default();
    q.i[0] = 16;
    q.i[1] = 0;
    unsafe { b3_q(17, &mut q) };
}

pub(crate) unsafe fn r3_c_damage_corrupt_try(
    msg: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 14;
    c.i[1] = 1;
    c.p[0] = msg.cast_mut().cast();
    unsafe { b3_op(95, &mut c, err) }
}

pub(crate) unsafe fn r3_c_damage_data_try(msg: *const c_char, err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 14;
    c.i[1] = 2;
    c.p[0] = msg.cast_mut().cast();
    unsafe { b3_op(95, &mut c, err) }
}

pub(crate) unsafe fn r3_c_invariant_fail_try(
    msg: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 14;
    c.i[1] = 0;
    c.p[0] = msg.cast_mut().cast();
    unsafe { b3_op(95, &mut c, err) }
}

pub(crate) unsafe fn r3_c_dir_copy_try(
    dir: *const c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = dir.cast_mut();
    let st = unsafe { b1_op(97, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as usize as *mut c_void };
    }
    st
}

pub(crate) unsafe fn r3_c_dir_read_try(
    index: *mut c_void,
    scope: bool,
    keys: *const SiftKeyRangeC,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if keys.is_null() {
        unsafe { sift_rs_col_dir_read(index, 0, scope, ptr::null(), out, err) }
    } else {
        unsafe { sift_rs_col_dir_read(index, 2, scope, keys.cast(), out, err) }
    }
}

pub(crate) unsafe fn r3_c_dir_read_segs_try(
    index: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = index;
    let st = unsafe {
        {
            let mut snap = ptr::null_mut();
            let st =
                crate::r3_f1_ct_ffi::core_f1_store_abi::dir_read_segs_rs(index, &mut snap, err);
            if st == SiftStatus::Ok {
                *out = snap.cast();
            }
            st
        }
    };
    let _ = c;
    st
}

pub(crate) unsafe fn r3_c_dir_pin_try(
    index: *mut c_void,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::r3_f1_ct_ffi::core_f1_store_abi2::dir_pin_rs(index, out, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_c_tomb_deleted_offsets_try(
    index: *mut c_void,
    log: *mut c_void,
    snap: *mut c_void,
    blk: u32,
    max: c_int,
    gone: *mut u64,
    memo: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_rs_f1_tomb_deleted_offsets(
            index,
            log.cast(),
            snap,
            blk,
            max as u32,
            gone,
            memo.cast(),
            out,
            err,
        )
    }
}

pub(crate) unsafe fn r3_c_cunit_find_rows_try(
    v: *const SiftCUnitViewC,
    sb: u32,
    tids: *const u64,
    n: u32,
    rows: *mut u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let st = unsafe { crate::r3_f1_bm_ffi::leaf_b1::ensure_keyed_body(v, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe {
        *out = crate::flip2_f1::unit_read::sift_cunit_find_rows(v, sb, tids, n, rows);
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn r3_c_cseg_dirty_try(
    seg: *mut c_void,
    u: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_unit_dirty(seg.cast(), u, out, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_c_cseg_gorder_tids_try(
    seg: *mut c_void,
    col: c_int,
    lo: i64,
    hi: i64,
    limit: u32,
    tids: *mut *mut u64,
    n: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_cseg_gorder_tids(seg.cast(), col, false, lo, hi, limit, tids, n, out, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_c_cseg_gorder_count_try(
    seg: *mut c_void,
    col: c_int,
    is_str: bool,
    lo: i64,
    hi: i64,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_cseg_gorder_count(seg.cast(), col, is_str, false, lo, hi, out, err) }
}

pub(crate) unsafe fn r3_c_cunit_chunk_try(
    v: *const SiftCUnitViewC,
    col: c_int,
    c: *mut SiftCChunkC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_cunit_chunk(v, col, c, out, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_c_cchunk_istr_codes_try(
    c: *const SiftCChunkC,
    arena: *mut HostMemCtx,
    idx: *const u32,
    m: u32,
    dict: *mut *mut SiftCDictC,
    out_chunk: *mut SiftCChunkC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut hit = false;
    unsafe { sift_rs_cchunk_istr_codes(c, arena, idx, m, dict, out_chunk, &mut hit, err) }
}

pub(crate) unsafe fn r3_c_hf_open_pg_try(src_p: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let src = unsafe { &mut *src_p.cast::<SiftColSourceC>() };
    src.hflog = ptr::null_mut();
    src.hf = 0;
    unsafe { ptr::write_bytes(&raw mut src.hfmemo, 0, 1) };
    let mut tq = CpgCall::default();
    tq.i[0] = 18;
    let is_ser = unsafe { b3_q(17, &mut tq) != 0 };
    let skip = tq.b[0];
    if skip || (src.flags & COLO_TABLE) != 0 || is_ser {
        return SiftStatus::Ok;
    }
    let mut sq = CpgCall::default();
    sq.i[0] = 23;
    sq.p[0] = src.snap;
    let xmin = unsafe { b3_q(17, &mut sq) as u32 };
    let snap_type = sq.i[1];
    if snap_type == i64::from(SNAPSHOT_MVCC)
        && xid_is_normal(xmin)
        && unsafe { sift_col_track_on(src.index) }
    {
        let mut lc = CpgCall::default();
        lc.p[0] = src.index;
        let st = unsafe { b3_op(84, &mut lc, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let log = lc.u[0] as usize as *mut c_void;
        src.hflog = log;
        if !log.is_null() {
            let mut lq = CpgCall::default();
            lq.i[0] = 0;
            lq.p[0] = log;
            let mut ch = [0u8; 64];
            lq.p[1] = ch.as_mut_ptr().cast();
            unsafe { b2_q(23, &mut lq) };
            src.hfgen = lq.u[1];
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn r3_c_hf_deleted_pg_try(
    src_p: *mut c_void,
    first: u32,
    nblocks: u32,
    mask: *mut u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if unsafe { r3_c_hf_ignore_tombs() } {
        unsafe { *out = false };
        return SiftStatus::Ok;
    }
    unsafe { sift_col_hf_asked += i64::from(nblocks) };
    let src = unsafe { &mut *src_p.cast::<SiftColSourceC>() };
    unsafe {
        sift_rs_f1_tomb_deleted_blocks(
            src.hflog.cast(),
            src.snap,
            first,
            nblocks,
            mask,
            (&raw mut src.hfmemo).cast(),
            out,
            err,
        )
    }
}

pub(crate) unsafe fn r3_c_hf_on_pg_try(
    src_p: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let src = unsafe { &mut *src_p.cast::<SiftColSourceC>() };
    if src.hflog.is_null() {
        unsafe { *out = false };
        return SiftStatus::Ok;
    }
    if src.hf == 0 {
        let mut ok = false;
        let st = unsafe { sift_rs_col_track_ok(src.index, src.heap, src.snap, &mut ok, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        src.hf = if ok { 1 } else { -1 };
        if src.hf < 0 {
            let st = unsafe { sift_rs_col_track_ask(src.index, src.heap, err) };
            if st != SiftStatus::Ok {
                return st;
            }
        }
    }
    let mut lq = CpgCall::default();
    lq.i[0] = 0;
    lq.p[0] = src.hflog;
    let mut ch = [0u8; 64];
    lq.p[1] = ch.as_mut_ptr().cast();
    unsafe { b2_q(23, &mut lq) };
    unsafe { *out = src.hf > 0 && lq.u[1] == src.hfgen };
    SiftStatus::Ok
}

pub(crate) unsafe fn r3_c_hf_stamped_pg(src_p: *const c_void, stamp: u32) -> bool {
    let src = unsafe { &*src_p.cast::<SiftColSourceC>() };
    if src.hflog.is_null() {
        return false;
    }
    let mut tq = CpgCall::default();
    tq.i[0] = 18;
    unsafe { b3_q(17, &mut tq) };
    if tq.b[2] {
        return true;
    }
    let mut sq = CpgCall::default();
    sq.i[0] = 23;
    sq.p[0] = src.snap;
    let xmin = unsafe { b3_q(17, &mut sq) as u32 };
    xid_is_normal(stamp) && xid_precedes_or_eq(stamp, xmin)
}

pub(crate) unsafe fn r3_c_vis_sb_mask_try(
    vis: *const SiftColVisibilityC,
    sb: u32,
    mask: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    c.p[0] = vis.cast_mut().cast();
    c.u[0] = u64::from(sb);
    c.p[1] = mask.cast();
    unsafe { b3_op(85, &mut c, err) }
}

pub(crate) unsafe fn r3_c_tomb_deleted_in_try(
    src_p: *mut c_void,
    first: u32,
    nblocks: u32,
    lacking: *const u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let src = unsafe { &mut *src_p.cast::<SiftColSourceC>() };
    unsafe {
        sift_rs_f1_tomb_deleted_in(
            src.hflog.cast(),
            src.snap,
            first,
            nblocks,
            lacking,
            (&raw mut src.hfmemo).cast(),
            out,
            err,
        )
    }
}

pub(crate) unsafe fn r3_c_vis_range_av_try(
    src_p: *mut c_void,
    lo: u32,
    hi: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let vis = unsafe { &raw mut (*src_p.cast::<SiftColSourceC>()).vis };
    unsafe { sift_rs_vis_range_allvisible(vis, lo, hi, out, err) }
}

pub(crate) unsafe fn r3_c_vis_blocks_av_try(
    src_p: *mut c_void,
    blocks: *const u32,
    n: u32,
    bits: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let vis = unsafe { &raw mut (*src_p.cast::<SiftColSourceC>()).vis };
    unsafe { sift_rs_vis_blocks_allvisible(vis, blocks, n, bits, err) }
}

pub(crate) unsafe fn r3_c_cunit_keyed_load_try(
    v: *const SiftCUnitViewC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let st = unsafe { crate::r3_f1_bm_ffi::leaf_b1::ensure_keyed_body(v, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe { sift_rs_cunit_keyed_load(v.cast_mut(), err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_c_cseg_gorder_strkeys_try(
    seg: *mut c_void,
    col: c_int,
    r: *const SiftColRangeC,
    lo: *mut i64,
    hi: *mut i64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let rr = unsafe { &*r };
    unsafe {
        sift_rs_cseg_gorder_strkeys(
            seg.cast(),
            col,
            rr.collid,
            rr.slo,
            rr.slolen,
            rr.slo_excl,
            rr.shi,
            rr.shilen,
            rr.shi_excl,
            lo,
            hi,
            out,
            err,
        )
    }
}

unsafe extern "C" fn exact_tid_cb(arg: *mut c_void, tid: u64) {
    let ctx = unsafe { &mut *arg.cast::<R3ExactCtxC>() };
    let blk = (tid >> 16) as u32;
    let sb = blk >> 8;
    let u = unsafe { sift_cseg_unit_of_sb(ctx.seg.cast(), sb) };
    let nsb = unsafe { (*ctx.seg).nsb };
    if u < nsb && unsafe { *ctx.exact.add(u as usize) } {
        ctx.n += 1;
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_c_cseg_gorder_each_exact_try(
    seg: *mut c_void,
    col: c_int,
    is_str: bool,
    lo: i64,
    hi: i64,
    exact: *const bool,
    n_out: *mut u64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ctx = R3ExactCtxC {
        seg: seg.cast(),
        exact,
        n: 0,
    };
    let st = unsafe {
        sift_rs_cseg_gorder_each(
            seg.cast(),
            col,
            is_str,
            false,
            lo,
            hi,
            u32::MAX,
            exact_tid_cb as *const c_void,
            (&raw mut ctx).cast(),
            ok_out,
            err,
        )
    };
    if st == SiftStatus::Ok {
        unsafe { *n_out = ctx.n };
    }
    st
}

pub(crate) unsafe fn r3_c_bms_add_member_try(
    cx: *mut HostMemCtx,
    bms: *mut *mut c_void,
    m: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = cx.cast();
    c.p[1] = unsafe { *bms };
    c.i[0] = i64::from(m);
    let st = unsafe { b3_op(89, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *bms = c.u[0] as usize as *mut c_void };
    }
    st
}

pub(crate) unsafe fn r3_c_read_fail_hook_try(col: c_int, err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    c.i[1] = i64::from(col);
    unsafe { b3_op(93, &mut c, err) }
}

pub(crate) use super::b3_scan_open::*;
