//! Rust PG leaf wrappers & scan/DV/HF/open orchestration replacing `r3_c_*`
//! from `f1_pg_scan.c` and `f1_pg_reader.c`.

use crate::leaf::helpers::cpg_out;
use crate::leaf::pg;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::ffi::CRelFileLocator;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::abi::bm::SiftMemTrackerC;
use crate::abi::src::SiftColSourceC;
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::CpgCall;
use crate::core::chunk::sift_rs_cchunk_istr_codes;
use crate::core::ctest::SiftColPredC;
use crate::core::misc_state::SiftKeyRangeC;
use crate::core::unit::sift_rs_cunit_keyed_load;
use crate::core::unit_read::sift_rs_cunit_chunk;
use crate::core::{SiftCChunkC, SiftCUnitViewC, SiftColBatchC};
use crate::dml::tomb_dv::CSiftDvRec;
use crate::host::{sift_rs_vis_blocks_allvisible, sift_rs_vis_range_allvisible};

use crate::leaf::rollup_callbacks::{sift_col_hf_asked, sift_col_hf_taken};

use crate::scan::{COLO_TABLE, ColCursorC, SiftColDvUnitC};
use crate::scan::{SiftColRangeC, SiftColVisibilityC};
use crate::seg::SiftColSegmentC;
use crate::seg::gorder_scan::{
    sift_rs_cseg_gorder_count, sift_rs_cseg_gorder_each, sift_rs_cseg_gorder_strkeys,
    sift_rs_cseg_gorder_tids,
};
use crate::seg::seg_core_exports::{sift_rs_col_dir_read, sift_rs_unit_dirty};
use crate::store::store_ops::CSiftDirSnapshot;
use crate::table::col::dict::SiftCDictC;
use crate::tomb::verdict::{
    sift_rs_f1_tomb_deleted_blocks, sift_rs_f1_tomb_deleted_in, sift_rs_f1_tomb_deleted_offsets,
};
use crate::track::sift_col_track_on;
use crate::track::track::{sift_rs_col_track_ask, sift_rs_col_track_ok};
use crate::wbuf::SiftSegEntryC;

pub(crate) use crate::abi::bm::{SIFT_COL_FORMAT_KEYED, SIFT_SEG_KEYED};
pub(crate) use crate::abi::consts::SIFT_SEG_SCOPE;
pub(crate) use crate::abi::ws::{SIFT_COLL_CODE, SIFT_COLL_F64, SIFT_COLL_I64};
pub(crate) use crate::scan::{
    COL_DV_ROW_PRICE, COL_DV_UNIT_PRICE, SIFT_COL_META_FLAG, SIFT_COLO_NOCHECKS, SIFT_COLO_NOWBUF,
    SIFT_COLO_SNAP_HELD,
};
pub(crate) use crate::store::eng::SIFT_SEG_XSTAMP;
pub(crate) use crate::table::common::SNAPSHOT_MVCC;
pub(crate) use crate::track::SIFT_TOMB_DELETE;
pub(crate) use crate::wbuf::SIFT_COL_UNIT_MAX_ROWS;
pub(crate) use sift_abi::format::SIFT_SEG_IMMUTABLE;
pub(crate) const B3_TOMB_DELETES: i32 = 1;
pub(crate) const SIFT_TOMB_UNKNOWN: i32 = 2;
pub(crate) const SIFT_XID_UNKNOWN: c_int = 0;
pub(crate) const SIFT_COL_NWORDS_MAX: usize = (SIFT_COL_UNIT_MAX_ROWS as usize).div_ceil(512) * 8;

#[repr(C)]
pub(crate) struct ColDvOvC {
    pub(crate) unit_fn: *const c_void,
    pub(crate) src: *mut SiftColSourceC,
    pub(crate) mt: SiftMemTrackerC,
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) walk_cx: *mut HostMemCtx,
    pub(crate) rec: *mut CSiftDvRec,
    pub(crate) scratch: *mut u64,
    pub(crate) cur_gen: u64,
    pub(crate) cur_unit: u32,
    pub(crate) _pad0: u32,
    pub(crate) cur_val: SiftColDvUnitC,
    pub(crate) memo_xid: u32,
    pub(crate) memo_deletes: bool,
    pub(crate) _pad1: [u8; 3],
}

#[repr(C)]
pub(crate) struct R3ExactCtxC {
    pub(crate) seg: *const SiftColSegmentC,
    pub(crate) exact: *const bool,
    pub(crate) n: u64,
}

pub(crate) use crate::dml::tomb_dv::sift_dv_or_bits;
pub(crate) use crate::host::sift_col_marks_note;
pub(crate) use crate::seg::seg_core::sift_cseg_unit_of_sb;
pub(crate) use crate::store::directory_exports::sift_dir_version_peek;
pub(crate) use crate::tomb::iter::sift_tomb_key_end;

unsafe extern "C" {
    static sift_cpu: [u8; 8];
    static sift_test_no_roots: bool;
}

#[inline]
pub(crate) fn xid_is_normal(x: u32) -> bool {
    x >= 3
}

#[inline]
pub(crate) fn xid_precedes_or_eq(a: u32, b: u32) -> bool {
    if !xid_is_normal(a) || !xid_is_normal(b) {
        return a <= b;
    }
    (a.wrapping_sub(b) as i32) <= 0
}

#[inline]
pub(crate) fn dv_key(seg_gen: u64, u: u32) -> u64 {
    sift_f1_store::tomb::sift_dv_key(seg_gen, u)
}

#[inline]
pub(crate) unsafe fn r3_c_hf_taken_add(delta: i64) {
    unsafe { sift_col_hf_taken += delta };
}

#[inline]
pub(crate) unsafe fn r3_c_hf_ignore_tombs() -> bool {
    let q = unsafe { pg::isolation_flags() };
    q.2
}

#[inline]
pub(crate) unsafe fn r3_c_jitter() {
    unsafe { pg::col_jitter() };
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
    unsafe { pg::bits_count(bits.cast_mut().cast(), u64::from(nw)) as u32 }
}

#[inline]
pub(crate) unsafe fn r3_c_bits_to_idx(bits: *const u64, nw: u32, base: u32, idx: *mut u32) -> u32 {
    unsafe {
        pg::bits_to_idx(
            bits.cast_mut().cast(),
            u64::from(nw),
            u64::from(base),
            idx.cast(),
        ) as u32
    }
}

#[inline]
pub(crate) unsafe fn r3_c_bits_to_flags(nulls: *const u64, n: u32, dst: *mut u8) {
    unsafe { pg::bits_to_flags(nulls.cast_mut().cast(), u64::from(n), dst.cast()) };
}

#[inline]
pub(crate) unsafe fn r3_c_chunk_mcxt(p: *const c_void) -> *mut HostMemCtx {
    unsafe { pg::get_memory_chunk_context(p.cast_mut()) as *mut HostMemCtx }
}

#[inline]
pub(crate) unsafe fn r3_c_gkept_stat_bump(idx: usize) {
    #[cfg(feature = "testing")]
    if idx < 4 {
        unsafe { crate::leaf::rollup_callbacks::sift_col_gkept_stat[idx] += 1 };
    }
    #[cfg(not(feature = "testing"))]
    let _ = idx;
}

#[inline]
pub(crate) unsafe fn r3_c_rel_locator_from_src(src: *const c_void, loc: *mut CRelFileLocator) {
    unsafe { pg::reader_rd_locator(loc.cast(), src.cast_mut()) };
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
    unsafe { pg::collate_is_c(u64::from(collid)) != 0 }
}

#[inline]
pub(crate) unsafe fn r3_c_cgord_free_cap(is_str: bool) -> u64 {
    unsafe { pg::cgord_free_cap(is_str) }
}

#[inline]
pub(crate) unsafe fn r3_c_cgord_mem_cap(non_c_str: bool, rows: u64) -> u64 {
    unsafe { pg::cgord_mem_cap(non_c_str, rows) }
}

#[inline]
pub(crate) unsafe fn r3_c_mcxt_parent(cx: *mut HostMemCtx) -> *mut HostMemCtx {
    unsafe { pg::reader_parent(cx.cast()) as *mut HostMemCtx }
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
    unsafe { pg::sr_ahead(seg, c.cast()) };
}

#[inline]
pub(crate) unsafe fn r3_c_gkept_register() {
    unsafe { pg::register_kept() };
}

pub(crate) unsafe fn r3_c_damage_corrupt_try(
    msg: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::raw::corrupt(msg, err) }.0
}

pub(crate) unsafe fn r3_c_damage_data_try(msg: *const c_char, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { pg::raw::damage_data(msg, core::ptr::null_mut(), err) }.0
}

pub(crate) unsafe fn r3_c_invariant_fail_try(
    msg: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::raw::invariant(msg, err) }.0
}

pub(crate) unsafe fn r3_c_dir_copy_try(
    dir: *const c_void,
) -> Result<*mut c_void, sift_host::SiftError> {
    let c = unsafe { pg::dir_copy(dir.cast_mut()) }?;
    Ok(c)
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
    let c = CpgCall::default().p(0, index);
    let st = unsafe {
        {
            let mut snap = ptr::null_mut();
            let st = crate::store::store_abi::dir_read_segs_rs(index, &mut snap, err);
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
    unsafe { crate::store::directory_exports::dir_pin_rs(index, out, err) }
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
    crate::try_status!(unsafe { crate::leaf::segment_callbacks::ensure_keyed_body(v, err) });
    unsafe {
        *out = crate::core::unit_read::sift_cunit_find_rows(v, sb, tids, n, rows);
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
    let tq = unsafe { pg::isolation_flags() };
    let is_ser = tq.0 != 0;
    let skip = tq.1;
    if skip || (src.flags & COLO_TABLE) != 0 || is_ser {
        return SiftStatus::Ok;
    }
    let sq = unsafe { pg::reader_xmin(src.snap) };
    let xmin = sq.0 as u32;
    let snap_type = sq.1;
    if snap_type == i64::from(SNAPSHOT_MVCC)
        && xid_is_normal(xmin)
        && unsafe { sift_col_track_on(src.index) }
    {
        let lc = crate::pg_value!(unsafe { pg::raw::col_log(src.index, err) });
        let log = lc;
        src.hflog = log;
        if !log.is_null() {
            let mut ch = [0u8; 64];
            let lq = unsafe { pg::dvecs(log, ch.as_mut_ptr().cast()) };
            src.hfgen = lq.2;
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
    unsafe { hf_tomb_call(src_p, first, nblocks, mask.cast_const(), true, out, err) }
}

unsafe fn hf_tomb_call(
    src_p: *mut c_void,
    first: u32,
    nblocks: u32,
    bits: *const u64,
    write_mask: bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let src = unsafe { &mut *src_p.cast::<SiftColSourceC>() };
    if write_mask {
        unsafe {
            sift_rs_f1_tomb_deleted_blocks(
                src.hflog.cast(),
                src.snap,
                first,
                nblocks,
                bits.cast_mut(),
                (&raw mut src.hfmemo).cast(),
                out,
                err,
            )
        }
    } else {
        unsafe {
            sift_rs_f1_tomb_deleted_in(
                src.hflog.cast(),
                src.snap,
                first,
                nblocks,
                bits,
                (&raw mut src.hfmemo).cast(),
                out,
                err,
            )
        }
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
        crate::try_status!(unsafe {
            sift_rs_col_track_ok(src.index, src.heap, src.snap, &mut ok, err)
        });
        src.hf = if ok { 1 } else { -1 };
        if src.hf < 0 {
            crate::try_status!(unsafe { sift_rs_col_track_ask(src.index, src.heap, err) });
        }
    }
    let mut ch = [0u8; 64];
    let lq = unsafe { pg::dvecs(src.hflog, ch.as_mut_ptr().cast()) };
    unsafe { *out = src.hf > 0 && lq.2 == src.hfgen };
    SiftStatus::Ok
}

pub(crate) unsafe fn r3_c_hf_stamped_pg(src_p: *const c_void, stamp: u32) -> bool {
    let src = unsafe { &*src_p.cast::<SiftColSourceC>() };
    if src.hflog.is_null() {
        return false;
    }
    let tq = unsafe { pg::isolation_flags() };
    if tq.3 {
        return true;
    }
    let sq = unsafe { pg::reader_xmin(src.snap) };
    let xmin = sq.0 as u32;
    xid_is_normal(stamp) && xid_precedes_or_eq(stamp, xmin)
}

pub(crate) unsafe fn r3_c_vis_sb_mask_try(
    vis: *const SiftColVisibilityC,
    sb: u32,
    mask: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::raw::sb_mask(vis.cast_mut().cast(), u64::from(sb), mask.cast(), err) }.0
}

pub(crate) unsafe fn r3_c_tomb_deleted_in_try(
    src_p: *mut c_void,
    first: u32,
    nblocks: u32,
    lacking: *const u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { hf_tomb_call(src_p, first, nblocks, lacking, false, out, err) }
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
    crate::try_status!(unsafe { crate::leaf::segment_callbacks::ensure_keyed_body(v, err) });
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
    let call = unsafe { pg::raw::bitmap_insert(cx.cast(), *bms, i64::from(m), err) };
    // SAFETY: valid out pointer.
    unsafe { cpg_out(call, bms, |c| c as usize as *mut c_void) }
}

pub(crate) unsafe fn r3_c_read_fail_hook_try(col: c_int, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { pg::raw::test_read_fail(i64::from(col), err) }.0
}

pub(crate) use crate::leaf::scan_open::*;
