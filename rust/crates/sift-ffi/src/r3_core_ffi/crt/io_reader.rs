//! StreamReader host adapters and public entrypoints.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::{
    OP_MCXT_ALLOC_OWNER, OP_PALLOC0, OP_SR_COPY_STREAM, OP_SR_INIT_ENV, OP_SR_LOCK_CHECK,
    OP_SR_MULTI_WAVE, OP_SR_READ_BUF, OP_SR_READ_RANGE, OP_SR_READ_RANGES, OP_SR_STREAM_BEGIN,
    OP_SR_STREAM_NEXT, OP_SW_ALLOC_LOCAL, OP_SW_CALL_EMIT, OP_SW_EXTLIST_ADD, OP_SW_SPOOL_WRITE,
    OP_WT_BEGIN, OP_WT_FINISH_BULK, OP_WT_FINISH_LAYOUT, OP_WT_GET_PAGE, OP_WT_INIT_META_EX,
    OP_WT_LOG_BATCH, OP_WT_PUBLISH, OP_WT_PUT_BULK, OP_WT_PUT_PAGE, OP_WT_RESERVE_BELOW,
    OP_WT_SHARED_TAKE, OP_WT_SPARE_PUSH, OP_WT_STORE_UPDATE_REL, Q_PAGE_DATA_PTR, Q_PAGE_INIT_DATA,
    Q_PAGE_SET_USED, Q_SR_EFF_IO_CONC, Q_SR_IO_COMBINE, Q_SR_PREFETCH_LIM, Q_SR_RELEASE_BUF,
    Q_SR_SH_BLKS_READ, Q_SR_STREAM_END, Q_SR_TEST_AHEAD_COLD, Q_SR_UNLOCK_BUF, Q_TEST_MAX_EXTENTS,
    Q_WT_BM25_F21, Q_WT_BULK_TAKE, Q_WT_CHARGE, Q_WT_EXPECT, Q_WT_INDEX, Q_WT_IS_BULK,
    Q_WT_META_STATE, Q_WT_PACE_WORKER, Q_WT_SET_BULK_PAGES, Q_WT_SET_EXPECT, Q_WT_SPARE_TAKE,
    crt_call, crt_q, crt_q_bool, crt_q_ptr, crt_ret_ptr, crt_ret_u32, crt_ret_u64, crt_void,
};
use crate::r3_core_ffi::reader::{
    CMultiRange, CSrRange, CStreamReader, sift_rs_r3_sr_get, sift_rs_r3_sr_init,
    sift_rs_r3_sr_page_block, sift_rs_r3_sr_prefetch, sift_rs_r3_sr_prefetch_multi,
    sift_rs_r3_sr_read_ranges,
};
use crate::r3_core_ffi::verify::CExtent;
use crate::r3_core_ffi::writer::{
    CExtentList, CStreamWriter, CWriteBytesFn, sift_rs_r3_bulk_trim_spare,
    sift_rs_r3_extents_subtract, sift_rs_r3_sw_finish, sift_rs_r3_sw_write, sift_rs_r3_wt_reserve,
};
use crate::r3_core_ffi::{INVALID_BLOCK_NUMBER, pg_rs_call, st_try};
use crate::r3_f2_pc_ffi::pg_rs_call_out;

use super::io_stream::call_p_u2;

// ---- StreamReader host adapters & direct C-ABI exports ----

pub(crate) unsafe extern "C" fn sift_crt_sr_page_block(
    sr: *const CStreamReader,
    lpage: u32,
    hint: *mut c_int,
) -> u32 {
    // SAFETY: invoked by C ReadStream callbacks (`r3_stream_cb`, `r3_range_cb`, `r3_plan_cb`).
    unsafe { sift_rs_r3_sr_page_block(sr, lpage, hint) }
}

pub(crate) unsafe fn sift_r3_host_sr_init_env(
    nextents: i32,
    out_mcxt: *mut *mut c_void,
    out_bas: *mut *mut c_void,
    out_pagestart: *mut *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { crt_call(OP_SR_INIT_ENV, &[], &[], &[i64::from(nextents)], err) } {
        Ok(a) => {
            unsafe {
                *out_mcxt = a.p[0];
                *out_bas = a.p[1];
                *out_pagestart = a.p[2].cast();
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_sr_shared_blks_read() -> u64 {
    unsafe { crt_q(Q_SR_SH_BLKS_READ, ptr::null(), ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_sr_io_combine_limit() -> u32 {
    unsafe { crt_q(Q_SR_IO_COMBINE, ptr::null(), ptr::null(), 0) as u32 }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_sr_eff_io_concurrency() -> i32 {
    unsafe { crt_q(Q_SR_EFF_IO_CONC, ptr::null(), ptr::null(), 0) as i32 }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_sr_test_ahead_cold() -> bool {
    unsafe { crt_q_bool(Q_SR_TEST_AHEAD_COLD, ptr::null(), ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_sr_prefetch_limit() -> usize {
    unsafe { crt_q(Q_SR_PREFETCH_LIM, ptr::null(), ptr::null(), 0) as usize }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_sr_unlock_buf(buf: i32) {
    unsafe {
        crt_q(Q_SR_UNLOCK_BUF, ptr::null(), ptr::null(), i64::from(buf));
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_sr_release_buf(buf: i32) {
    unsafe {
        crt_q(Q_SR_RELEASE_BUF, ptr::null(), ptr::null(), i64::from(buf));
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_sr_stream_end(sr: *mut CStreamReader) {
    unsafe {
        crt_q(Q_SR_STREAM_END, sr.cast(), ptr::null(), 0);
    }
}

pub(crate) unsafe fn sift_r3_host_sr_stream_begin(
    sr: *mut CStreamReader,
    first: u32,
    end: u32,
    full: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_void(
            OP_SR_STREAM_BEGIN,
            &[sr.cast()],
            &[u64::from(first), u64::from(end), u64::from(full)],
            &[],
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_host_sr_stream_next(
    sr: *mut CStreamReader,
    out_buf: *mut i32,
    out_page: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { crt_call(OP_SR_STREAM_NEXT, &[sr.cast()], &[], &[], err) } {
        Ok(a) => {
            unsafe {
                *out_buf = a.i[0] as i32;
                *out_page = a.u[0] as u32;
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn sift_r3_host_sr_read_range(
    sr: *const CStreamReader,
    first: u32,
    end: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_void(
            OP_SR_READ_RANGE,
            &[sr.cast_mut().cast()],
            &[u64::from(first), u64::from(end)],
            &[],
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_host_sr_copy_stream(
    sr: *mut CStreamReader,
    first: u32,
    end: u32,
    in_off: usize,
    dst: *mut u8,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_void(
            OP_SR_COPY_STREAM,
            &[sr.cast(), dst.cast()],
            &[u64::from(first), u64::from(end), in_off as u64, len as u64],
            &[],
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_host_sr_read_buf(
    index: *mut c_void,
    blk: u32,
    timed: bool,
    out_buf: *mut i32,
    out_us: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { call_p_u2(OP_SR_READ_BUF, index, u64::from(blk), u64::from(timed), err) } {
        Ok(a) => {
            unsafe {
                *out_buf = a.i[0] as i32;
                *out_us = a.u[2];
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn sift_r3_host_sr_lock_check_bytes(
    sr: *mut CStreamReader,
    in_off: usize,
    len: usize,
    out_ptr: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_ret_ptr(
            OP_SR_LOCK_CHECK,
            &[sr.cast()],
            &[in_off as u64, len as u64],
            &[],
            out_ptr.cast(),
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_host_sr_read_ranges(
    sr: *const CStreamReader,
    r: *const CSrRange,
    n: i32,
    out_reads: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_ret_u64(
            OP_SR_READ_RANGES,
            &[sr.cast_mut().cast(), r.cast_mut().cast()],
            &[],
            &[i64::from(n)],
            out_reads,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_host_sr_multi_wave(
    sr: *const CStreamReader,
    blks: *const u32,
    n: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_void(
            OP_SR_MULTI_WAVE,
            &[sr.cast_mut().cast(), blks.cast_mut().cast()],
            &[],
            &[i64::from(n)],
            err,
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sr_init(
    sr: *mut CStreamReader,
    index: *mut c_void,
    extents: *const CExtent,
    nextents: c_int,
    gen_id: u64,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_r3_sr_init(sr, index, extents, nextents, gen_id, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sr_get(
    sr: *mut CStreamReader,
    off: u64,
    len: usize,
    scratch: *mut c_void,
) -> *const c_void {
    unsafe {
        pg_rs_call_out((*sr).index, ptr::null(), |out, eb| {
            sift_rs_r3_sr_get(sr, off, len, scratch, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sr_prefetch(sr: *mut CStreamReader, off: u64, len: u64) {
    unsafe { pg_rs_call((*sr).index, |eb| sift_rs_r3_sr_prefetch(sr, off, len, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sr_read_ranges(
    sr: *const CStreamReader,
    r: *const CSrRange,
    n: c_int,
) -> u64 {
    unsafe {
        pg_rs_call_out((*sr).index, 0u64, |out, eb| {
            sift_rs_r3_sr_read_ranges(sr, r, n, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sr_prefetch_multi(ranges: *const CMultiRange, n: c_int) -> u64 {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0u64, |out, eb| {
            sift_rs_r3_sr_prefetch_multi(ranges, n, out, eb)
        })
    }
}
