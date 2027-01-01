use crate::abi::bm::SiftMemTrackerC;
pub(crate) use crate::abi::consts::SIFT_SEG_SCOPE;
use crate::abi::src::SiftColSourceC;
use crate::bm25::SiftSegEntry;
use crate::core::ctest::SiftColPredC;

use crate::core::SiftColBatchC;
use crate::dml::tomb_dv::CSiftDvRec;
use crate::leaf::pg;
use crate::leaf::rollup_callbacks::{sift_col_hf_asked, sift_col_hf_taken};
pub(crate) use crate::scan::{
    COL_DV_ROW_PRICE, COL_DV_UNIT_PRICE, SIFT_COL_META_FLAG, SIFT_COLO_NOCHECKS, SIFT_COLO_NOWBUF, SIFT_COLO_SNAP_HELD,
};
use crate::scan::{COLO_TABLE, ColCursorC, SiftColDvUnitC, SiftColRangeC, SiftColVisibilityC, sb_pages};
use crate::seg::gorder::scan::{gorder_each, gorder_strkeys};
use crate::seg::segment::Segment;
use crate::store::ops::CSiftDirSnapshot;
pub(crate) use crate::table::common::SNAPSHOT_MVCC;
use crate::tomb::abi::{CSiftTombLog, CSiftTombMemo};
pub(crate) use crate::track::SIFT_TOMB_DELETE;
use crate::track::sift_col_track_on;
use crate::track::track::{sift_rs_col_track_ask, sift_rs_col_track_ok};
pub(crate) use crate::wbuf::SIFT_COL_UNIT_MAX_ROWS;
use core::ffi::{CStr, c_int, c_void};
use core::mem::size_of;
use core::ptr;
pub(crate) use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
pub(crate) const B3_TOMB_DELETES: i32 = 1;
pub(crate) const SIFT_TOMB_UNKNOWN: i32 = 2;
pub(crate) const SIFT_XID_UNKNOWN: c_int = 0;
pub(crate) const SIFT_COL_NWORDS_MAX: usize = (SIFT_COL_UNIT_MAX_ROWS as usize).div_ceil(512) * 8;
#[repr(C)]
pub(crate) struct ColDvOvC {
    pub(crate) unit_fn: *const c_void,
    pub(crate) log: *mut sift_abi::HostF1Log,
    pub(crate) generation: u64,
    pub(crate) index: *mut sift_abi::HostRel,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) stale: bool,
    pub(crate) mt: SiftMemTrackerC,
    pub(crate) cx: *mut HostMemCtx,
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
pub(crate) use crate::dml::tomb_dv::sift_dv_or_bits;
pub(crate) use crate::host::sift_col_marks_note;
unsafe extern "C" {
    static sift_test_no_roots: bool;
}
pub(crate) use crate::common::{xid_is_normal, xid_precedes_or_equals as xid_precedes_or_eq};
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
pub(crate) fn vis_reset_pages(src: &mut SiftColSourceC) {
    src.vis.heap_pages = 0;
}
#[inline]
pub(crate) fn test_no_roots() -> bool {
    unsafe { sift_test_no_roots }
}
pub(crate) unsafe fn bits_count(sel: &crate::abi::ws::SiftColSelC) -> u32 {
    sift_simd::bits::bits_count(unsafe { opt_slice(sel.bits, sel.nwords as usize) }) as u32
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
pub(crate) fn vis_has_heap(src: &SiftColSourceC) -> bool {
    !src.vis.heap.is_null()
}
#[inline]
pub(crate) fn pred_is_bound(p: &SiftColPredC) -> bool {
    matches!(p.op, 3..=6)
}
#[inline]
pub(crate) unsafe fn cbatch_dead(br: &SiftColBatchC, r: u32) -> bool {
    unsafe { br.ndead > 0 && r < br.deadrows && ((*br.dead.add((r >> 6) as usize) >> (r & 63)) & 1) != 0 }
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
pub(crate) fn dir_bytes(d: &crate::abi::src::SiftDirSnapshotC) -> usize {
    size_of::<CSiftDirSnapshot>() + (d.nsegs.max(0) as usize) * size_of::<SiftSegEntry>()
}
pub(crate) use crate::seg::pagg_super::seg_keyed as cseg_keyed;
#[inline]
pub(crate) fn cseg_unit_sb(seg: Segment<'_>, u: u32) -> u32 {
    seg.units()[u as usize].id
}
#[inline]
pub(crate) fn cseg_unit_of_block(seg: Segment<'_>, blk: u32) -> u32 {
    crate::seg::core::unit_of_sb(seg, crate::wbuf::block_sb(blk))
}
#[inline]
pub(crate) unsafe fn sr_ahead_attach(seg: Segment<'_>, c: &mut ColCursorC) {
    unsafe { pg::sr_ahead(core::ptr::from_ref(seg.record()).cast_mut(), core::ptr::from_mut(c).cast()) };
}
#[inline]
pub(crate) fn gkept_register() {
    unsafe { pg::register_kept() };
}
pub(crate) unsafe fn damage_corrupt_try(msg: &CStr, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { pg::raw::corrupt(msg.as_ptr(), err) }.0
}
pub(crate) unsafe fn damage_data_try(msg: &CStr, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { pg::raw::damage_data(msg.as_ptr(), core::ptr::null_mut(), err) }.0
}
pub(crate) unsafe fn invariant_fail_try(msg: &CStr, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { pg::raw::invariant(msg.as_ptr(), err) }.0
}
pub(crate) unsafe fn hf_open_pg_try(src: &mut SiftColSourceC) -> Result<(), SiftError> {
    src.hflog = ptr::null_mut();
    src.hf = 0;
    unsafe { sift_pg_base::zero::zero_slice(&raw mut src.hfmemo, 1) };
    let tq = unsafe { pg::isolation_flags() };
    let is_ser = tq.0 != 0;
    let skip = tq.1;
    if skip || (src.flags & COLO_TABLE) != 0 || is_ser {
        return Ok(());
    }
    let sq = unsafe { pg::reader_xmin(&*src.snap) };
    let xmin = sq.0;
    let snap_type = sq.1;
    if snap_type == i64::from(SNAPSHOT_MVCC)
        && xid_is_normal(xmin)
        && unsafe { sift_col_track_on(src.storage().as_ptr()) }
    {
        let log = crate::root::tomblog::col_log_impl(src.storage(), true)?.cast();
        src.hflog = log;
        if !log.is_null() {
            let mut ch = [0u8; 64];
            let lq = unsafe { pg::dvecs(log, ch.as_mut_ptr().cast()) };
            src.hfgen = lq.2;
        }
    }
    Ok(())
}
unsafe fn tomb_state(src: &mut SiftColSourceC) -> (&mut CSiftTombLog, &sift_abi::HostSnap, &mut CSiftTombMemo) {
    unsafe { (&mut *src.hflog.cast(), &*src.snap, &mut *(&raw mut src.hfmemo).cast()) }
}
pub(crate) unsafe fn hf_deleted_pg_try(
    src: &mut SiftColSourceC,
    first: u32,
    nblocks: u32,
    mask: Option<&mut [u64]>,
) -> Result<bool, SiftError> {
    unsafe {
        if hf_ignore_tombs() {
            return Ok(false);
        }
        sift_col_hf_asked += i64::from(nblocks);
        let (log, snap, memo) = tomb_state(src);
        log.deleted_blocks(snap, (first, nblocks), mask, Some(memo))
    }
}
pub(crate) unsafe fn hf_on_pg_try(src: &mut SiftColSourceC) -> Result<bool, SiftError> {
    unsafe {
        if src.hflog.is_null() || (!src.dvov.is_null() && (*src.dvov.cast::<ColDvOvC>()).stale) {
            return Ok(false);
        }
        if src.hf == 0 {
            let mut ok = false;
            sift_pg_base::host_result!(sift_rs_col_track_ok(
                Some(src.storage()),
                Some(src.heap()),
                src.snap.as_ref(),
                &mut ok
            ))?;
            src.hf = if ok { 1 } else { -1 };
            if !ok {
                sift_pg_base::host_result!(sift_rs_col_track_ask(Some(src.storage()), Some(src.heap())))?;
            }
        }
        let mut ch = [0u8; 64];
        let lq = pg::dvecs(src.hflog, ch.as_mut_ptr().cast());
        Ok(src.hf > 0 && lq.2 == src.hfgen)
    }
}
pub(crate) unsafe fn hf_stamped_pg(src: &SiftColSourceC, stamp: u32) -> bool {
    unsafe {
        if src.hflog.is_null() {
            return false;
        }
        let tq = pg::isolation_flags();
        if tq.3 {
            return true;
        }
        let sq = pg::reader_xmin(&*src.snap);
        let xmin = sq.0;
        xid_is_normal(stamp) && xid_precedes_or_eq(stamp, xmin)
    }
}
pub(crate) unsafe fn vis_sb_mask_try(
    vis: &SiftColVisibilityC,
    sb: u32,
    mask: &mut crate::seg::pagg_super::PageMask,
) -> Result<(), SiftError> {
    unsafe { pg::sb_mask(ptr::from_ref(vis).cast(), u64::from(sb), mask.as_mut_ptr()) }
}
pub(crate) unsafe fn tomb_deleted_in_try(
    src: &mut SiftColSourceC,
    sb: u32,
    lacking: &crate::seg::pagg_super::PageMask,
) -> Result<bool, SiftError> {
    let (log, snap, memo) = unsafe { tomb_state(src) };
    log.deleted_in(snap, (sb * sb_pages(), sb_pages()), lacking, Some(memo))
}
pub(crate) unsafe fn cseg_gorder_strkeys_try(
    seg: Segment<'_>,
    col: c_int,
    rr: &SiftColRangeC,
) -> Result<Option<(i64, i64)>, SiftError> {
    unsafe {
        let slo = (!rr.slo.is_null()).then(|| (opt_slice(rr.slo.cast::<u8>(), rr.slolen as usize), rr.slo_excl));
        let shi = (!rr.shi.is_null()).then(|| (opt_slice(rr.shi.cast::<u8>(), rr.shilen as usize), rr.shi_excl));
        gorder_strkeys(seg, col, rr.collid, slo, shi)
    }
}
pub(crate) fn cseg_gorder_each_exact_try(
    seg: Segment<'_>,
    col: c_int,
    is_str: bool,
    bounds: (i64, i64),
    exact: &[bool],
) -> Result<Option<u64>, SiftError> {
    let mut n = 0;
    let ok = gorder_each(seg, col, is_str, bounds, u32::MAX, |tid| {
        let sb = crate::wbuf::block_sb((tid >> 16) as u32);
        let u = crate::seg::core::unit_of_sb(seg, sb);
        if exact.get(u as usize) == Some(&true) {
            n += 1;
        }
    })?;
    Ok(ok.then_some(n))
}
pub(crate) use crate::leaf::scan_open::*;
