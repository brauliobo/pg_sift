//! StreamReader host adapters and public entrypoints.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::crt::pg_rs_call;
use crate::crt::reader::{
    CMultiRange, CSrRange, CStreamReader, sift_rs_r3_sr_get, sift_rs_r3_sr_init,
    sift_rs_r3_sr_page_block, sift_rs_r3_sr_prefetch, sift_rs_r3_sr_prefetch_multi,
    sift_rs_r3_sr_read_ranges,
};
use crate::crt::verify::CExtent;
use sift_pg_f2_storage::storage::common::pg_rs_call_out;

// ---- StreamReader host adapters & direct C-ABI exports ----

pub(crate) unsafe fn sift_crt_sr_page_block(
    sr: *const CStreamReader,
    lpage: u32,
    hint: *mut c_int,
) -> u32 {
    // SAFETY: invoked by C ReadStream callbacks (`stream_cb`, `range_cb`, `plan_cb`).
    unsafe { sift_rs_r3_sr_page_block(sr, lpage, hint) }
}

pub(crate) unsafe fn sift_r3_host_sr_init_env(
    nextents: i32,
    out_mcxt: *mut *mut sift_abi::HostMemCtx,
    out_bas: *mut *mut c_void,
    out_pagestart: *mut *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        match super::outputs(|(result_p0, result_p1, result_p2)| {
            crate::crt::host::leaf::op_io::sr_init_env(
                i64::from(nextents),
                result_p0,
                result_p1,
                result_p2,
                err,
            )
        }) {
            Ok((result_p0, result_p1, result_p2)) => {
                *out_mcxt = result_p0.cast();
                *out_bas = result_p1;
                *out_pagestart = result_p2.cast();

                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}

#[inline]
pub(crate) fn sift_r3_host_sr_shared_blks_read() -> u64 {
    unsafe { super::pg_syms::pgBufferUsage.shared_blks_read as u64 }
}

#[inline]
pub(crate) fn sift_r3_host_sr_io_combine_limit() -> u32 {
    unsafe { (super::pg_syms::io_combine_limit.max(1) as u64) as u32 }
}

#[inline]
pub(crate) fn sift_r3_host_sr_eff_io_concurrency() -> i32 {
    unsafe { super::pg_syms::effective_io_concurrency }
}

#[inline]
pub(crate) fn sift_r3_host_sr_test_ahead_cold() -> bool {
    crate::crt::host::leaf::q::sr_test_ahead_cold() != 0
}

#[inline]
pub(crate) fn sift_r3_host_sr_prefetch_limit() -> usize {
    crate::crt::host::leaf::q::sr_prefetch_lim() as usize
}

#[inline]
pub(crate) fn sift_r3_host_sr_unlock_buf(buf: i32) {
    unsafe {
        super::pg_syms::sift_pg_lock_buffer(
            (i64::from(buf)) as c_int,
            super::pg_syms::BUFFER_LOCK_UNLOCK,
        );
    }
}

#[inline]
pub(crate) fn sift_r3_host_sr_release_buf(buf: i32) {
    unsafe { super::pg_syms::ReleaseBuffer((i64::from(buf)) as c_int) };
}

#[inline]
pub(crate) unsafe fn sift_r3_host_sr_stream_end(sr: *mut CStreamReader) {
    unsafe { crate::crt::host::leaf::q::sr_stream_end(sr.cast()) };
}

pub(crate) unsafe fn sift_r3_host_sr_stream_begin(
    sr: *mut CStreamReader,
    first: u32,
    end: u32,
    full: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::crt::host::leaf::op_io::sr_stream_begin(
            sr.cast(),
            u64::from(first),
            u64::from(end),
            u64::from(full),
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_host_sr_stream_next(
    sr: *mut CStreamReader,
    out_buf: &mut i32,
    out_page: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe {
        super::outputs(|(result_i0, result_u0)| {
            crate::crt::host::leaf::op_io::sr_stream_next(sr.cast(), result_i0, result_u0, err)
        })
    } {
        Ok((result_i0, result_u0)) => {
            *out_buf = result_i0 as i32;
            *out_page = result_u0 as u32;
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
        crate::crt::host::leaf::op_io::sr_read_range(
            sr.cast_mut().cast(),
            u64::from(first),
            u64::from(end),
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
        crate::crt::host::leaf::op_io::sr_copy_stream(
            sr.cast(),
            dst.cast(),
            u64::from(first),
            u64::from(end),
            in_off as u64,
            len as u64,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_host_sr_read_buf(
    index: *mut HostRel,
    blk: u32,
    timed: bool,
    out_buf: &mut i32,
    out_us: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::pg::sift_crt_pg_read_buffer(index, blk, timed, out_us, out_buf, err) }
}

pub(crate) unsafe fn sift_r3_host_sr_lock_check_bytes(
    sr: *mut CStreamReader,
    in_off: usize,
    len: usize,
    out_ptr: &mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::return_value(out_ptr, |result| {
            crate::crt::host::leaf::op_io::sr_lock_check(
                sr.cast(),
                in_off as u64,
                len as u64,
                result,
                err,
            )
        })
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
        super::return_value(out_reads, |result| {
            crate::crt::host::leaf::op_io::sr_read_ranges(
                sr.cast_mut().cast(),
                r.cast_mut().cast(),
                i64::from(n),
                result,
                err,
            )
        })
    }
}

pub(crate) unsafe fn sift_r3_host_sr_multi_wave(
    sr: *const CStreamReader,
    blks: *const u32,
    n: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::crt::host::leaf::op_io::sr_multi_wave(
            sr.cast_mut().cast(),
            blks.cast_mut().cast(),
            i64::from(n),
            err,
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sr_init(
    sr: *mut CStreamReader,
    index: *mut HostRel,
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
