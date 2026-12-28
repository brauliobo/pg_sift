use crate::col::compress::decode_zstd;
pub unsafe fn decode_zstd_block(
    dctx: *mut sift_abi::handles::ZstdDCtx,
    src: &[u8],
    dst: *mut u8,
    len: usize,
) -> bool {
    unsafe { decode_zstd(dctx, src, dst, len) }
}
