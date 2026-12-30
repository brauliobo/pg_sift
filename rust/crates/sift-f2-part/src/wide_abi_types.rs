//! Pure-Rust Format 2 wide-partition metadata, stream, and index ABI types (`#![forbid(unsafe_code)]`).

pub const SIFT_SEC_DECOMP_MAX: u64 = 135_266_304;
pub const SIFT_WIDE_STREAM_HDR: u32 = u32::MAX;
pub const SIFT_WIDE_META_MAGIC: u32 = 0x5346_5750;
pub const SIFT_WIDE_STREAM_MAGIC: u32 = 0x5346_5753;
pub const SIFT_WIDE_IDX_MAGIC: u32 = 0x5346_5749;
pub const SIFT_WIDE_FORMAT_VER_1: u16 = 1;
pub const SIFT_WIDE_FORMAT_VER: u16 = 3;

/// C-ABI mirror of `SiftWideMeta` (80 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CWideMeta {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub nstreams: u32,
    pub ngranules: u32,
    pub block_size: u32,
    pub granule_bytes_target: u32,
    pub n_adaptive_marks: u32,
    pub crc32c: u32,
    pub idx_phys_off: u64,
    pub idx_phys_len: u64,
    pub phys_bytes: u64,
    pub granules_sec_off: u64,
    pub granules_sec_len: u64,
    pub stream_bytes: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CWideIdxHdr {
    pub magic: u32,
    pub version: u16,
    pub pad: u16,
    pub ngranules: u32,
    pub nstreams: u32,
    pub n_nongran: u32,
    pub n_chunks: u32,
    pub n_marks: u32,
    pub crc32c: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CWideStreamLoc {
    pub phys_off: u64,
    pub phys_len: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CWideStreamHdr {
    pub magic: u32,
    pub version: u16,
    pub pad: u16,
    pub stream_id: u32,
    pub block_size: u32,
    pub nblocks: u32,
    pub crc32c: u32,
    pub raw_bytes: u64,
    pub disk_bytes: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CWideBlockDesc {
    pub file_off: u64,
    pub comp_len: u32,
    pub raw_len: u32,
    pub crc32c: u32,
    pub alg: u16,
    pub flags: u16,
}

/// C-ABI mirror of `SiftWideNonGranSeg` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CWideNonGranSeg {
    pub virt_off: u64,
    pub len: u64,
    pub hdr_raw_off: u64,
}

/// C-ABI mirror of `SiftWideGranIdx` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CWideGranIdx {
    pub virt_off: u64,
    pub hdr_raw_off: u64,
    pub data_len: u32,
    pub hdr_len: u32,
    pub chunk_base: u32,
    pub nchunks_stored: u32,
}

/// C-ABI mirror of `SiftWideChunkLoc` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CWideChunkLoc {
    pub virt_off: u32,
    pub len: u32,
    pub raw_off: u64,
    pub stream_id: u16,
    pub pad: u16,
    pub pad2: u32,
}

const _: () = assert!(core::mem::size_of::<CWideMeta>() == 80);
const _: () = assert!(core::mem::size_of::<CWideIdxHdr>() == 32);
const _: () = assert!(core::mem::size_of::<CWideStreamLoc>() == 16);
const _: () = assert!(core::mem::size_of::<CWideStreamHdr>() == 40);
const _: () = assert!(core::mem::size_of::<CWideBlockDesc>() == 24);
const _: () = assert!(core::mem::size_of::<CWideNonGranSeg>() == 24);
const _: () = assert!(core::mem::size_of::<CWideGranIdx>() == 32);
const _: () = assert!(core::mem::size_of::<CWideChunkLoc>() == 24);
