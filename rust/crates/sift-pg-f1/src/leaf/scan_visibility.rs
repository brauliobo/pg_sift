use crate::abi::bm::SiftMemTrackerC;
pub(crate) use crate::abi::bm::{SIFT_COL_FORMAT_KEYED, SIFT_SEG_KEYED};
pub(crate) use crate::abi::consts::SIFT_SEG_SCOPE;
use crate::abi::src::SiftColSourceC;
pub(crate) use crate::abi::ws::{SIFT_COLL_CODE, SIFT_COLL_F64, SIFT_COLL_I64};
use crate::bm25::SiftSegEntry;
use crate::core::chunk::sift_rs_cchunk_istr_codes;
use crate::core::ctest::SiftColPredC;
use crate::core::misc_state::SiftKeyRangeC;
use crate::core::unit::sift_rs_cunit_keyed_load;
use crate::core::{SiftCChunkC, SiftCUnitViewC, SiftColBatchC};
use crate::dml::tomb_dv::CSiftDvRec;
use crate::host::{sift_rs_vis_blocks_allvisible, sift_rs_vis_range_allvisible};
use crate::leaf::helpers::cpg_out;
use crate::leaf::pg;
use crate::leaf::rollup_callbacks::{sift_col_hf_asked, sift_col_hf_taken};
pub(crate) use crate::scan::{
    COL_DV_ROW_PRICE, COL_DV_UNIT_PRICE, SIFT_COL_META_FLAG, SIFT_COLO_NOCHECKS, SIFT_COLO_NOWBUF,
    SIFT_COLO_SNAP_HELD,
};
use crate::scan::{COLO_TABLE, ColCursorC, SiftColDvUnitC, SiftColRangeC, SiftColVisibilityC};
use crate::seg::SiftColSegmentC;
use crate::seg::core_exports::sift_rs_col_dir_read;
use crate::seg::gorder::scan::{
    SiftRsCsegGorderEachArgs, SiftRsCsegGorderStrkeysArgs, SiftRsCsegGorderTidsArgs,
    sift_rs_cseg_gorder_count, sift_rs_cseg_gorder_each, sift_rs_cseg_gorder_strkeys,
    sift_rs_cseg_gorder_tids,
};
pub(crate) use crate::store::eng::SIFT_SEG_XSTAMP;
use crate::store::ops::CSiftDirSnapshot;
use crate::table::col::dict::SiftCDictC;
pub(crate) use crate::table::common::SNAPSHOT_MVCC;
use crate::tomb::verdict::{
    SiftRsF1TombDeletedOffsetsArgs, sift_rs_f1_tomb_deleted_blocks, sift_rs_f1_tomb_deleted_in,
    sift_rs_f1_tomb_deleted_offsets,
};
pub(crate) use crate::track::SIFT_TOMB_DELETE;
use crate::track::sift_col_track_on;
use crate::track::track::{sift_rs_col_track_ask, sift_rs_col_track_ok};
pub(crate) use crate::wbuf::SIFT_COL_UNIT_MAX_ROWS;
use crate::wbuf::SiftSegEntryC;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CRelFileLocator;
pub(crate) use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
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
pub(crate) struct ExactCtxC {
    pub(crate) seg: *const SiftColSegmentC,
    pub(crate) exact: *const bool,
    pub(crate) n: u64,
}
pub(crate) use crate::dml::tomb_dv::sift_dv_or_bits;
pub(crate) use crate::host::sift_col_marks_note;
pub(crate) use crate::seg::core::sift_cseg_unit_of_sb;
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
pub(crate) fn hf_taken_add(delta: i64) {
    unsafe { sift_col_hf_taken += delta };
}
#[inline]
pub(crate) fn hf_ignore_tombs() -> bool {
    let q = unsafe { pg::isolation_flags() };
    q.2
}
#[inline]
pub(crate) fn jitter() {
    unsafe { pg::col_jitter() };
}
#[inline]
pub(crate) unsafe fn vis_reset_pages(src: *mut crate::abi::src::SiftColSourceC) {
    unsafe { (*src).vis.heap_pages = 0 };
}
#[inline]
pub(crate) fn cpu_active() -> c_int {
    unsafe { i32::from_ne_bytes([sift_cpu[0], sift_cpu[1], sift_cpu[2], sift_cpu[3]]) }
}
#[inline]
pub(crate) fn test_no_roots() -> bool {
    unsafe { sift_test_no_roots }
}
#[inline]
pub(crate) unsafe fn bits_count(bits: *const u64, nw: u32) -> u32 {
    unsafe { pg::bits_count(bits.cast_mut().cast(), u64::from(nw)) as u32 }
}
#[inline]
pub(crate) unsafe fn bits_to_idx(bits: *const u64, nw: u32, base: u32, idx: *mut u32) -> u32 {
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
pub(crate) unsafe fn bits_to_flags(nulls: *const u64, n: u32, dst: *mut u8) {
    unsafe { pg::bits_to_flags(nulls.cast_mut().cast(), u64::from(n), dst.cast()) };
}
#[inline]
pub(crate) unsafe fn chunk_mcxt(p: *const c_void) -> *mut HostMemCtx {
    unsafe { pg::get_memory_chunk_context(p.cast_mut()) as *mut HostMemCtx }
}
#[inline]
pub(crate) fn gkept_stat_bump(idx: usize) {
    #[cfg(feature = "testing")]
    if idx < 4 {
        unsafe { crate::leaf::rollup_callbacks::sift_col_gkept_stat[idx] += 1 };
    }
    #[cfg(not(feature = "testing"))]
    let _ = idx;
}
#[inline]
pub(crate) unsafe fn rel_locator_from_src(
    src: *const crate::abi::src::SiftColSourceC,
    loc: *mut CRelFileLocator,
) {
    unsafe { pg::reader_rd_locator(loc.cast(), src.cast_mut()) };
}
#[inline]
pub(crate) unsafe fn vis_has_heap(src: *const crate::abi::src::SiftColSourceC) -> bool {
    !unsafe { (*src).vis.heap }.is_null()
}
#[inline]
pub(crate) unsafe fn pred_is_bound(p: *const SiftColPredC) -> bool {
    let op = unsafe { (*p).op };
    op == 3 || op == 4 || op == 5 || op == 6
}
#[inline]
pub(crate) unsafe fn cbatch_dead(b: *const SiftColBatchC, r: u32) -> bool {
    unsafe {
        let br = &*b;
        br.ndead > 0 && r < br.deadrows && ((*br.dead.add((r >> 6) as usize) >> (r & 63)) & 1) != 0
    }
}
#[inline]
pub(crate) unsafe fn collate_is_c(collid: u32) -> bool {
    unsafe { pg::collate_is_c(u64::from(collid)) != 0 }
}
#[inline]
pub(crate) unsafe fn cgord_free_cap(is_str: bool) -> u64 {
    unsafe { pg::cgord_free_cap(is_str) }
}
#[inline]
pub(crate) unsafe fn cgord_mem_cap(non_c_str: bool, rows: u64) -> u64 {
    unsafe { pg::cgord_mem_cap(non_c_str, rows) }
}
#[inline]
pub(crate) unsafe fn mcxt_parent(cx: *mut HostMemCtx) -> *mut HostMemCtx {
    unsafe { pg::reader_parent(cx.cast()) as *mut HostMemCtx }
}
#[inline]
pub(crate) unsafe fn dir_bytes(dir: *const CSiftDirSnapshot) -> usize {
    let d = unsafe { &*dir };
    size_of::<CSiftDirSnapshot>() + (d.nsegs.max(0) as usize) * size_of::<SiftSegEntry>()
}
#[inline]
pub(crate) unsafe fn seg_xstamp(entry: *const SiftSegEntryC, stamp: &mut u32) -> bool {
    let e = unsafe { &*entry };
    if (e.flags & SIFT_SEG_XSTAMP) == 0 {
        return false;
    }
    *stamp = e.reserved;
    true
}
#[inline]
pub(crate) unsafe fn cseg_keyed(entry: *const SiftSegEntryC) -> bool {
    let e = unsafe { &*entry };
    (e.flags & SIFT_SEG_KEYED) != 0 || e.format == SIFT_COL_FORMAT_KEYED
}
#[inline]
pub(crate) unsafe fn cseg_unit_sb(
    seg: *const sift_pg_col::host::types::SiftColSegmentC,
    u: u32,
) -> u32 {
    unsafe {
        let s = &*seg;
        (*s.sbdir.add(u as usize)).id
    }
}
#[inline]
pub(crate) unsafe fn cseg_unit_of_block(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    blk: u32,
) -> u32 {
    unsafe { sift_cseg_unit_of_sb(seg, crate::wbuf::block_sb(blk)) }
}
#[inline]
pub(crate) unsafe fn sr_ahead_attach(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    c: *mut ColCursorC,
) {
    unsafe { pg::sr_ahead(seg, c.cast()) };
}
#[inline]
pub(crate) fn gkept_register() {
    unsafe { pg::register_kept() };
}
pub(crate) unsafe fn damage_corrupt_try(msg: *const c_char, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { pg::raw::corrupt(msg, err) }.0
}
pub(crate) unsafe fn damage_data_try(msg: *const c_char, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { pg::raw::damage_data(msg, core::ptr::null_mut(), err) }.0
}
pub(crate) unsafe fn invariant_fail_try(msg: *const c_char, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { pg::raw::invariant(msg, err) }.0
}
pub(crate) unsafe fn dir_copy_try(dir: *const c_void) -> Result<*mut c_void, sift_host::SiftError> {
    let c = unsafe { pg::dir_copy(dir.cast_mut().cast()) }?;
    Ok(c.cast())
}
pub(crate) unsafe fn dir_read_try(
    index: *mut HostRel,
    scope: bool,
    keys: *const SiftKeyRangeC,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if keys.is_null() {
            sift_rs_col_dir_read(index, 0, scope, ptr::null(), out, err)
        } else {
            sift_rs_col_dir_read(index, 2, scope, keys.cast(), out, err)
        }
    }
}
pub(crate) unsafe fn dir_read_segs_try(
    index: *mut HostRel,
    out: &mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let st = {
        {
            let mut snap = ptr::null_mut();
            let st = unsafe { crate::store::abi::dir_read_segs_rs(index, &mut snap, &mut *err) };
            if st == SiftStatus::Ok {
                *out = snap.cast();
            }
            st
        }
    };
    st
}
pub(crate) struct TombDeletedOffsetsTryArgs {
    pub(crate) index: *mut HostRel,
    pub(crate) log: *mut sift_abi::HostF1Log,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) blk: u32,
    pub(crate) max: c_int,
    pub(crate) gone: *mut u64,
    pub(crate) memo: *mut c_void,
    pub(crate) out: *mut bool,
}
pub(crate) unsafe fn tomb_deleted_offsets_try(
    TombDeletedOffsetsTryArgs {
        index,
        log,
        snap,
        blk,
        max,
        gone,
        memo,
        out,
    }: TombDeletedOffsetsTryArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_rs_f1_tomb_deleted_offsets(SiftRsF1TombDeletedOffsetsArgs {
            rel: index,
            t: log.cast(),
            snap,
            block: blk,
            budget: max as u32,
            mask: gone,
            memo: memo.cast(),
            out,
        })
    }
}
pub(crate) struct CsegGorderTidsTryArgs {
    pub(crate) seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    pub(crate) col: c_int,
    pub(crate) lo: i64,
    pub(crate) hi: i64,
    pub(crate) limit: u32,
    pub(crate) tids: *mut *mut u64,
    pub(crate) n: *mut u32,
    pub(crate) out: *mut bool,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn cseg_gorder_tids_try(
    CsegGorderTidsTryArgs {
        seg,
        col,
        lo,
        hi,
        limit,
        tids,
        n,
        out,
        err,
    }: CsegGorderTidsTryArgs,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            sift_rs_cseg_gorder_tids(SiftRsCsegGorderTidsArgs {
                seg,
                col,
                is_str: false,
                lo,
                hi,
                limit,
                tids,
                ntids: n,
                out,
            })
        })
    }
}
pub(crate) unsafe fn cseg_gorder_count_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    is_str: bool,
    lo: i64,
    hi: i64,
    out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            sift_rs_cseg_gorder_count(seg, col, is_str, false, lo, hi, out)
        })
    }
}
pub(crate) unsafe fn cchunk_istr_codes_try(
    c: *const SiftCChunkC,
    arena: *mut HostMemCtx,
    idx: *const u32,
    m: u32,
    dict: &mut *mut SiftCDictC,
    out_chunk: &mut SiftCChunkC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut hit = false;
    unsafe { sift_rs_cchunk_istr_codes(c, arena, idx, m, dict, out_chunk, &mut hit, err) }
}
pub(crate) unsafe fn hf_open_pg_try(
    src_p: *mut SiftColSourceC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let src = unsafe { &mut *src_p };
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
        let lc = crate::pg_value!(unsafe { pg::raw::col_log(src.index.cast(), err) });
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
pub(crate) unsafe fn hf_deleted_pg_try(
    src_p: *mut crate::abi::src::SiftColSourceC,
    first: u32,
    nblocks: u32,
    mask: *mut u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if hf_ignore_tombs() {
            *out = false;
            return SiftStatus::Ok;
        }
        sift_col_hf_asked += i64::from(nblocks);
        hf_tomb_call(src_p, first, nblocks, mask.cast_const(), true, out, err)
    }
}
unsafe fn hf_tomb_call(
    src_p: *mut crate::abi::src::SiftColSourceC,
    first: u32,
    nblocks: u32,
    bits: *const u64,
    write_mask: bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let src = &mut *src_p;
        if write_mask {
            crate::guard::run_ffi(err, || {
                sift_rs_f1_tomb_deleted_blocks(
                    src.hflog.cast(),
                    src.snap,
                    first,
                    nblocks,
                    bits.cast_mut(),
                    (&raw mut src.hfmemo).cast(),
                    out,
                )
            })
        } else {
            crate::guard::run_ffi(err, || {
                sift_rs_f1_tomb_deleted_in(
                    src.hflog.cast(),
                    src.snap,
                    first,
                    nblocks,
                    bits,
                    (&raw mut src.hfmemo).cast(),
                    out,
                )
            })
        }
    }
}
pub(crate) unsafe fn hf_on_pg_try(
    src_p: *mut crate::abi::src::SiftColSourceC,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let src = &mut *src_p;
        if src.hflog.is_null() {
            *out = false;
            return SiftStatus::Ok;
        }
        if src.hf == 0 {
            let mut ok = false;
            crate::try_status!(sift_rs_col_track_ok(
                src.index, src.heap, src.snap, &mut ok, &mut *err
            ));
            src.hf = if ok { 1 } else { -1 };
            if src.hf < 0 {
                crate::try_status!(sift_rs_col_track_ask(src.index, src.heap, &mut *err));
            }
        }
        let mut ch = [0u8; 64];
        let lq = pg::dvecs(src.hflog, ch.as_mut_ptr().cast());
        *out = src.hf > 0 && lq.2 == src.hfgen;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn hf_stamped_pg(
    src_p: *const crate::abi::src::SiftColSourceC,
    stamp: u32,
) -> bool {
    unsafe {
        let src = &*src_p;
        if src.hflog.is_null() {
            return false;
        }
        let tq = pg::isolation_flags();
        if tq.3 {
            return true;
        }
        let sq = pg::reader_xmin(src.snap);
        let xmin = sq.0 as u32;
        xid_is_normal(stamp) && xid_precedes_or_eq(stamp, xmin)
    }
}
pub(crate) unsafe fn vis_sb_mask_try(
    vis: *const SiftColVisibilityC,
    sb: u32,
    mask: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::raw::sb_mask(vis.cast_mut().cast(), u64::from(sb), mask.cast(), err) }.0
}
pub(crate) unsafe fn tomb_deleted_in_try(
    src_p: *mut crate::abi::src::SiftColSourceC,
    first: u32,
    nblocks: u32,
    lacking: *const u64,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { hf_tomb_call(src_p, first, nblocks, lacking, false, out, err) }
}
pub(crate) unsafe fn vis_range_av_try(
    src_p: *mut crate::abi::src::SiftColSourceC,
    lo: u32,
    hi: u32,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let vis = &raw mut (*src_p).vis;
        sift_rs_vis_range_allvisible(vis, lo, hi, out, err)
    }
}
pub(crate) unsafe fn vis_blocks_av_try(
    src_p: *mut crate::abi::src::SiftColSourceC,
    blocks: *const u32,
    n: u32,
    bits: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let vis = &raw mut (*src_p).vis;
        sift_rs_vis_blocks_allvisible(vis, blocks, n, bits, err)
    }
}
pub(crate) unsafe fn cunit_keyed_load_try(
    v: *const SiftCUnitViewC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_cunit_keyed_load(v.cast_mut(), err) }
}
pub(crate) unsafe fn cseg_gorder_strkeys_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    r: *const SiftColRangeC,
    lo: &mut i64,
    hi: &mut i64,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let rr = &*r;
        crate::guard::run_ffi(err, || {
            sift_rs_cseg_gorder_strkeys(SiftRsCsegGorderStrkeysArgs {
                seg,
                col,
                collid: rr.collid,
                lo: rr.slo,
                lolen: rr.slolen,
                lo_excl: rr.slo_excl,
                hi: rr.shi,
                hilen: rr.shilen,
                hi_excl: rr.shi_excl,
                klo: lo,
                khi: hi,
                out,
            })
        })
    }
}
unsafe extern "C" fn exact_tid_cb(arg: *mut c_void, tid: u64) {
    unsafe {
        let ctx = &mut *arg.cast::<ExactCtxC>();
        let blk = (tid >> 16) as u32;
        let sb = crate::wbuf::block_sb(blk);
        let u = sift_cseg_unit_of_sb(ctx.seg, sb);
        let nsb = (*ctx.seg).nsb;
        if u < nsb && *ctx.exact.add(u as usize) {
            ctx.n += 1;
        }
    }
}
pub(crate) struct CsegGorderEachExactTryArgs<'a0, 'a1> {
    pub(crate) seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    pub(crate) col: c_int,
    pub(crate) is_str: bool,
    pub(crate) lo: i64,
    pub(crate) hi: i64,
    pub(crate) exact: *const bool,
    pub(crate) n_out: &'a0 mut u64,
    pub(crate) ok_out: &'a1 mut bool,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn cseg_gorder_each_exact_try(
    CsegGorderEachExactTryArgs {
        seg,
        col,
        is_str,
        lo,
        hi,
        exact,
        n_out,
        ok_out,
        err,
    }: CsegGorderEachExactTryArgs<'_, '_>,
) -> SiftStatus {
    let mut ctx = ExactCtxC { seg, exact, n: 0 };
    let st = unsafe {
        crate::guard::run_ffi(err, || {
            sift_rs_cseg_gorder_each(SiftRsCsegGorderEachArgs {
                seg,
                col,
                is_str,
                group: false,
                lo,
                hi,
                limit: u32::MAX,
                fn_ptr: (exact_tid_cb as *const u8).cast(),
                arg: (&raw mut ctx).cast(),
                out: ok_out,
            })
        })
    };
    if st == SiftStatus::Ok {
        *n_out = ctx.n;
    }
    st
}
pub(crate) unsafe fn bms_add_member_try(
    cx: *mut HostMemCtx,
    bms: *mut *mut sift_abi::PgBitmapset,
    m: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let call = pg::raw::bitmap_insert(cx.cast(), (*bms).cast(), i64::from(m), err);
        cpg_out(call, bms, |c| c as usize as *mut sift_abi::PgBitmapset)
    }
}
pub(crate) unsafe fn read_fail_hook_try(col: c_int, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { pg::raw::test_read_fail(i64::from(col), err) }.0
}
pub(crate) use crate::leaf::scan_open::*;
