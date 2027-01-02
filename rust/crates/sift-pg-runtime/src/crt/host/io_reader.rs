use crate::crt::pg_rs_call;
use crate::crt::reader::{
    CMultiRange, CStreamReader, sift_rs_r3_sr_get, sift_rs_r3_sr_init, sift_rs_r3_sr_page_block,
    sift_rs_r3_sr_prefetch, sift_rs_r3_sr_prefetch_multi,
};
use crate::crt::verify::CExtent;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_f2_storage::storage::common::pg_rs_call_out;

pub(crate) fn sift_crt_sr_page_block(sr: &CStreamReader, lpage: u32, hint: &mut c_int) -> u32 {
    sift_rs_r3_sr_page_block(sr, lpage, hint)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sr_init(
    sr: *mut CStreamReader,
    index: *mut HostRel,
    extents: *const CExtent,
    nextents: c_int,
    gen_id: u64,
) {
    unsafe { pg_rs_call(index, |eb| sift_rs_r3_sr_init(sr, index, extents, nextents, gen_id, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sr_get(
    sr: *mut CStreamReader,
    off: u64,
    len: usize,
    scratch: *mut c_void,
) -> *const c_void {
    unsafe {
        pg_rs_call_out((*sr).index, ptr::null(), |out, eb| sift_rs_r3_sr_get(sr, off, len, scratch.cast(), out, eb))
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_sr_prefetch(sr: Option<&mut CStreamReader>, off: u64, len: u64) {
    let Some(sr) = sr else { return };
    unsafe { pg_rs_call(sr.index, |eb| sift_rs_r3_sr_prefetch(sr, off, len, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sr_prefetch_multi(ranges: *const CMultiRange, n: c_int) -> u64 {
    unsafe {
        let slice = sift_pg_base::guard::opt_slice(ranges, n.max(0) as usize);
        pg_global::call_out(0u64, |out, eb| sift_rs_r3_sr_prefetch_multi(slice, &mut *out, eb))
    }
}
