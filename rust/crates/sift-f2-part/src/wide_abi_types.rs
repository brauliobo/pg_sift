//! Pure-Rust Format 2 wide-partition metadata, stream, and index ABI types (`#![forbid(unsafe_code)]`).

pub use crate::sec_comp::SIFT_SEC_DECOMP_MAX;
pub use crate::wide::{
    SIFT_WIDE_FORMAT_VER, SIFT_WIDE_FORMAT_VER_1, SIFT_WIDE_IDX_MAGIC, SIFT_WIDE_META_MAGIC, SIFT_WIDE_STREAM_HDR,
    SIFT_WIDE_STREAM_MAGIC, SiftWideBlockDesc as CWideBlockDesc, SiftWideChunkLoc as CWideChunkLoc,
    SiftWideGranIdx as CWideGranIdx, SiftWideMeta as CWideMeta, SiftWideNonGranSeg as CWideNonGranSeg,
    SiftWideStreamHdr as CWideStreamHdr, SiftWideStreamLoc as CWideStreamLoc, WideIdxHdr as CWideIdxHdr,
};
