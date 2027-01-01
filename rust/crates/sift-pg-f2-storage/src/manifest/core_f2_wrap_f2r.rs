#![allow(clippy::too_many_arguments, clippy::missing_safety_doc)]
use super::pg_io::CSiftXlog;
use super::{CSiftExtent, core_f2_dsm_rt};
use crate::f2::consts::SIFT_BULK_PAGES;
use crate::manifest::core_f2::*;
use crate::manifest::core_f2_wrap::*;
use crate::manifest::rt::io_meta::CSiftIoBufMeta;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::pg::INVALID_BUFFER;
use sift_abi::{HostMemCtx, HostRel, SIFT_RS_BLCKSZ};
use sift_f2_manifest::wire::{SiftColDeltaAnchor, SiftColMetaPageData, SiftPartDesc};
use sift_pg_base::pg::{PgBox, PgSlice, RelFields as _};
use sift_pg_base::pg_leaf;
use sift_pg_sys::pg::{InterruptHoldoffCount, ReleaseBuffer, UnlockReleaseBuffer};
const XLR_NORMAL_MAX_BLOCK_ID: c_int = 4;
/* ---- `f2_rt_walk`, `f2_rt_bulk`, `f2_rt_io_meta` wrappers (`sift_f2r_pg_*`) ---- */
#[inline]
pub(crate) unsafe fn sift_f2r_pg_walk_open_part_try<'a>(
    rel: &HostRel,
    open_cx: &'a HostMemCtx,
    kind: u32,
    d: Option<&SiftPartDesc>,
    header_blk: u32,
    part_gen: u64,
    part_id: u32,
) -> Result<(bool, u32, Option<PgSlice<'a, CSiftExtent>>), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2StoreContext; p2: d.map_or(ptr::null_mut(),|d|ptr::from_ref(d).cast_mut()), p1: open_cx.as_ptr(), p0: rel.as_ptr(), n2: part_id, n1: header_blk, n0: kind, u0: part_gen);
    unsafe { a.try_call()? };
    Ok((a.b0, a.n3, unsafe { PgBox::from_raw(ptr::slice_from_raw_parts_mut(a.p3.cast(), a.i0.max(0) as usize)) }))
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_walk_part_wide_try<'a>(
    rel: &HostRel,
    open_cx: &'a HostMemCtx,
    d: &SiftPartDesc,
    part_id: u32,
) -> Result<Option<PgSlice<'a, CSiftExtent>>, sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2StoreOpen; p2:ptr::from_ref(d).cast_mut(),p1:open_cx.as_ptr(),p0:rel.as_ptr(),n0:part_id);
    unsafe {
        a.try_call()?;
        Ok(PgBox::from_raw(ptr::slice_from_raw_parts_mut(a.p3.cast(), a.i0.max(0) as usize)))
    }
}
pub(crate) unsafe fn sift_f2r_pg_walk_delta_try<'a>(
    rel: &'a HostRel,
    anchor: &SiftColDeltaAnchor,
    part_id: u32,
) -> Result<(Option<PgSlice<'a, CSiftExtent>>, bool), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2DeltaExtents; p1:ptr::from_ref(anchor).cast_mut(),p0:rel.as_ptr(),n0:part_id);
    unsafe {
        a.try_call()?;
        Ok((PgBox::from_raw(ptr::slice_from_raw_parts_mut(a.p2.cast(), a.i0.max(0) as usize)), a.b0))
    }
}
pub(crate) unsafe fn sift_f2r_pg_walk_dv_try<'a>(
    rel: &'a HostRel,
    d: &SiftPartDesc,
) -> Result<Option<PgSlice<'a, CSiftExtent>>, sift_host::SiftError> {
    unsafe {
        let mut ext = ptr::null_mut();
        let n = sift_pg_base::pg::pg_try_call(|| {
            crate::f2::storage::l0::delvec::api::sift_dv_extents(rel, ptr::from_ref(d).cast(), &mut ext)
        })?;
        Ok(PgBox::from_raw(ptr::slice_from_raw_parts_mut(ext.cast(), n.max(0) as usize)))
    }
}
#[inline]
pub(crate) fn sift_f2r_pg_am_is_derived(am_kind: u16) -> bool {
    (5..=7).contains(&am_kind)
}
#[inline]
pub(crate) fn sift_f2r_pg_vacuum_delay_try() -> Result<(), sift_host::SiftError> {
    let mut a = Cf2VacuumDelay::default();
    unsafe { a.try_call() }
}
#[inline]
pub(crate) fn sift_f2r_pg_extend_zeroed_release_try(rel: &HostRel, end: u32) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut a = pg_leaf!(Cf2Extend; p0: rel.as_ptr(), n0: end);
        a.try_call()?;
        UnlockReleaseBuffer(a.i0 as i32);
        Ok(())
    }
}
#[inline]
pub(crate) fn sift_f2r_pg_bulk_limit() -> c_int {
    if (crate::host::bindings().maint.sift_maint_step_active)()
        || (crate::host::bindings().maint.sift_f2_pace_active)()
        || (crate::host::bindings().crt.sift_mem_maint_kb)() <= 8192
    {
        XLR_NORMAL_MAX_BLOCK_ID + 1
    } else {
        SIFT_BULK_PAGES
    }
}
#[inline]
pub(crate) fn sift_f2r_pg_bulk_note_written(n: c_int) {
    (crate::host::bindings().maint.sift_maint_written)((n as u64) * (SIFT_RS_BLCKSZ as u64));
    (crate::host::bindings().maint.sift_f2_pace_pages)(n.max(0) as u64);
}
#[inline]
pub(crate) fn sift_f2r_pg_bulk_abort_holdoff(rel: &HostRel, n: c_int, holdoff: u32) {
    unsafe {
        let local = rel.is_temporary();
        let want = holdoff + if local { 0 } else { n as u32 };
        if InterruptHoldoffCount < want {
            InterruptHoldoffCount = want;
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_test_disk_full_try(end: u32) -> Result<(), sift_host::SiftError> {
    let mut a = Cf2DiskFull { n0: end };
    unsafe { a.try_call() }
}
pub(crate) fn sift_f2r_pg_smgr_extend_gap_and_run_try(
    rel: &HostRel,
    start: u32,
    end: u32,
) -> Result<(u32, u32), sift_host::SiftError> {
    unsafe {
        let mut a = pg_leaf!(Cf2Smgr; p0: rel.as_ptr());
        a.n3 = 0;
        a.try_call()?;
        let mut eof = a.n2;
        let res = (|| -> Result<(u32, u32), sift_host::SiftError> {
            if eof < start {
                let mut ea = pg_leaf!(Cf2Smgr; p0: rel.as_ptr(), n1: start - eof, n0: eof);
                ea.n3 = 1;
                ea.try_call()?;
                eof = start;
            }
            if eof < end {
                let mut ea = pg_leaf!(Cf2Smgr; p0: rel.as_ptr(), n1: end - eof, n0: eof);
                ea.n3 = 1;
                ea.try_call()?;
                return Ok((eof, end - eof));
            }
            Ok((0, 0))
        })();
        (crate::host::bindings().crt.sift_extension_release)(rel.as_ptr());
        res
    }
}
#[inline]
pub(crate) fn sift_f2r_pg_ext_prepare_try(rel: &HostRel) -> Result<(), sift_host::SiftError> {
    let mut a = Cf2Prepare { p0: rel.as_ptr().cast() };
    unsafe { a.try_call() }
}
pub(crate) fn sift_f2r_pg_ext_lock_zero_try(rel: &HostRel, hw: u32, want: u32) -> Result<u32, sift_host::SiftError> {
    unsafe {
        let mut a = pg_leaf!(Cf2Smgr; p0: rel.as_ptr());
        a.n3 = 0;
        a.try_call()?;
        let mut la = pg_leaf!(Cf2Smgr; p0: rel.as_ptr(), n0: hw);
        la.n3 = 2;
        la.try_call()?;
        let eof = la.n2;
        sift_f2r_pg_test_disk_full_try(eof + want)?;
        let mut ea = pg_leaf!(Cf2Smgr; p0: rel.as_ptr(), n1: want, n0: eof);
        ea.n3 = 1;
        ea.try_call()?;
        Ok(eof)
    }
}
#[inline]
pub(crate) fn sift_f2r_pg_ext_release(rel: &HostRel) {
    unsafe { (crate::host::bindings().crt.sift_extension_release)(rel.as_ptr()) };
}
#[inline]
pub(crate) fn sift_f2r_pg_test_bulk_extent_fail_try() -> Result<(), sift_host::SiftError> {
    let mut a = Cf2TestPoint { n0: 2 };
    unsafe { a.try_call() }
}
#[inline]
pub(crate) fn sift_f2r_pg_test_chain_write_fail_try() -> Result<(), sift_host::SiftError> {
    let mut a = Cf2TestPoint { n0: 3 };
    unsafe { a.try_call() }
}
#[inline]
pub(crate) fn sift_f2r_pg_nbuffers() -> i32 {
    unsafe { NBuffers }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_ios_open_stream_try(
    rel: &HostRel,
    flag_kind: u8,
    strat_kind: u8,
    ios: *mut c_void,
    out_bas: &mut *mut sift_pg_sys::pg::BufferAccessStrategyData,
    out_stream: &mut *mut sift_abi::HostReadStream,
) -> Result<(), sift_host::SiftError> {
    let mut a =
        pg_leaf!(Cf2StreamBegin; p1: ios, p0: rel.as_ptr(), n1: u32::from(strat_kind), n0: u32::from(flag_kind));
    unsafe {
        let status = a.try_call();
        *out_bas = if status.is_ok() { a.p2.cast() } else { ptr::null_mut() };
        *out_stream = if status.is_ok() { a.p3.cast() } else { ptr::null_mut() };
        status
    }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_ios_next_buf_try(
    stream: *mut c_void,
    rel: &HostRel,
    bas: *mut c_void,
    blk: u32,
    out_buf: &mut i32,
    out_meta: *mut CSiftIoBufMeta,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2StreamNext; p3: out_meta, p2: bas, p1: rel.as_ptr(), p0: stream, n0: blk);
    let st = unsafe { a.try_call() };
    *out_buf = if st.is_ok() { a.i0 as i32 } else { INVALID_BUFFER };
    st
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_ios_close_stream(stream: *mut c_void, bas: *mut c_void) {
    unsafe {
        if !stream.is_null() {
            read_stream_end(stream.cast());
        }
        if !bas.is_null() && bas != (crate::host::bindings().crt.sift_r3_host_maint_ring)() {
            FreeAccessStrategy(bas.cast());
        }
    }
}
#[inline]
pub(crate) fn sift_f2r_pg_ios_pace_and_progress(op: c_int, n: u32) {
    if op == 0 {
        (crate::host::bindings().crt.sift_progress_requests)(u64::from(n));
    } else if op == 1 {
        (crate::host::bindings().maint.sift_f2_pace_pages)(u64::from(n));
    } else {
        (crate::host::bindings().crt.sift_progress_page)();
    }
}
#[inline]
pub(crate) fn sift_f2r_pg_blk_pin_try(rel: &HostRel, blk: u32, out_buf: &mut i32) -> Result<(), sift_host::SiftError> {
    (crate::host::bindings().crt.sift_progress_requests)(1);
    let mut a = Cf2StreamNext { p1: rel.as_ptr().cast(), n0: blk, b1: true, ..Default::default() };
    let st = unsafe { a.try_call() };
    if st.is_ok() {
        (crate::host::bindings().crt.sift_progress_page)();
        *out_buf = a.i0 as i32;
    } else {
        *out_buf = INVALID_BUFFER;
    }
    st
}
#[inline]
pub(crate) fn sift_f2r_pg_blk_lock(buf: i32, mode: c_int) -> Result<(), sift_host::SiftError> {
    unsafe { lock_buffer(buf, mode) }
}
#[inline]
pub(crate) fn sift_f2r_pg_blk_new_raw_try(rel: &HostRel, blk: u32) -> Result<i32, sift_host::SiftError> {
    unsafe {
        let mut na = pg_leaf!(Cf2Blocks; p0: rel.as_ptr(), b0: true);
        na.try_call()?;
        if blk < na.n0 {
            let mut a = Cf2StreamNext { p1: rel.as_ptr().cast(), n0: blk, b0: true, b1: true, ..Default::default() };
            a.try_call()?;
            Ok(a.i0 as i32)
        } else {
            let mut a = pg_leaf!(Cf2Extend; p0: rel.as_ptr(), n0: blk + 1);
            a.try_call()?;
            Ok(a.i0 as i32)
        }
    }
}
#[inline]
pub(crate) fn sift_f2r_pg_blk_extend_logged_try(rel: &HostRel, nblocks: u32) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut a = pg_leaf!(Cf2Extend; p0: rel.as_ptr(), n0: nblocks);
        let st = a.try_call();
        if st.is_ok() {
            let last = a.i0 as i32;
            if rel.needs_wal() {
                sift_cf2_rt_xlog_crit(0, rel.as_ptr(), last, ptr::null(), 0, ptr::null(), 0, 0, 0, 8);
            }
            UnlockReleaseBuffer(last);
        }
        st
    }
}
pub(crate) unsafe fn sift_f2r_pg_meta_version_now_try(
    rel: &HostRel,
    held: i32,
) -> Result<Option<u64>, sift_host::SiftError> {
    unsafe {
        if held != INVALID_BUFFER {
            let pg = sift_f2_pg_buf_page(held);
            return Ok(Some(
                (*pg.add(sift_f2_wire::page::SIFT_PAGE_DATA_OFFSET).cast::<SiftColMetaPageData>()).manifest_version,
            ));
        }
        let mut a = Cf2StreamNext { p1: rel.as_ptr().cast(), n0: 0, ..Default::default() };
        a.try_call()?;
        let buf = a.i0 as i32;
        let ver = if sift_blk_share_now(buf) {
            let pg = sift_f2_pg_buf_page(buf);
            let v = (*pg.add(sift_f2_wire::page::SIFT_PAGE_DATA_OFFSET).cast::<SiftColMetaPageData>()).manifest_version;
            unlock_buffer(buf);
            Some(v)
        } else {
            None
        };
        ReleaseBuffer(buf);
        Ok(ver)
    }
}
pub(crate) use core_f2_dsm_rt::recycled_failed_before as sift_f2r_pg_recycled_failed_before;
#[inline]
pub(crate) unsafe fn sift_f2r_pg_xlog_catch_rel(x: &mut CSiftXlog, holdoff: u32, extra: i32) {
    unsafe {
        let mut held = 0u32;
        for i in 0..x.n.max(0) as usize {
            held += sift_cf2_rt_blk_holdoff(x.buf[i]);
        }
        let want = holdoff + held + sift_cf2_rt_blk_holdoff(extra);
        if InterruptHoldoffCount < want {
            InterruptHoldoffCount = want;
        }
        sift_xlog_abort_release(x);
        if extra != INVALID_BUFFER {
            UnlockReleaseBuffer(extra);
        }
    }
}
