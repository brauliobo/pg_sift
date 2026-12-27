use crate::col::compress::decode_zstd;
use core::ffi::c_void;
pub unsafe fn decode_zstd_block(dctx: *mut c_void, src: &[u8], dst: *mut u8, len: usize) -> bool {
    unsafe { decode_zstd(dctx, src, dst, len) }
}
