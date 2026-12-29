use crate::crt::pg_rs_call;
use crate::crt::reader::{
    CMultiRange, CSrRange, CStreamReader, sift_rs_r3_sr_get, sift_rs_r3_sr_init,
    sift_rs_r3_sr_page_block, sift_rs_r3_sr_prefetch, sift_rs_r3_sr_prefetch_multi,
    sift_rs_r3_sr_read_ranges,
};
use crate::crt::verify::CExtent;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_f2_storage::storage::common::pg_rs_call_out;

pub(crate) unsafe fn sift_crt_sr_page_block(
    sr: *const CStreamReader,
    lpage: u32,
    hint: *mut c_int,
) -> u32 {
    unsafe { sift_rs_r3_sr_page_block(&*sr, lpage, hint) }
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
            sift_rs_r3_sr_get(sr, off, len, scratch.cast(), out, eb)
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
        pg_global::call_out(0u64, |out, eb| {
            sift_rs_r3_sr_prefetch_multi(ranges, n, out, eb)
        })
    }
}
