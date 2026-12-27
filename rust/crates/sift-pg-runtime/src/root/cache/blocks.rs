use crate::col::compress::decode_zstd;
use core::ffi::c_void;

/// # Safety
/// Called on the backend thread with a live decoder and writable raw destination.
pub unsafe fn decode_zstd_block(dctx: *mut c_void, src: &[u8], dst: *mut u8, len: usize) -> bool {
    // SAFETY: delegates directly to `ZSTD_decompressDCtx` without retaining per-backend blocks.
    unsafe { decode_zstd(dctx, src, dst, len) }
}
