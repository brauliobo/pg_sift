//! Pure-Rust C-ABI value structs for Format 2 deletion-vector storage (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `SiftDvHeaderData` (72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDvHeaderData {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub crc32c: u32,
    pub ngranules: u32,
    pub part_gen: u64,
    pub dv_gen: u64,
    pub xid_min: u64,
    pub xid_max: u64,
    pub ndead_total: u64,
    pub ndirty_granules: u32,
    pub stream_len: u32,
    pub nextents: u32,
    pub pad: u32,
}

/// C-ABI mirror of `SiftDvCoverage` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDvCoverage {
    pub nwords: u32,
    pub bitmap_crc: u32,
    pub entries_off: u32,
    pub coverage_flags: u32,
}

/// C-ABI mirror of `SiftDvGranuleEntry` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDvGranuleEntry {
    pub granule_id: u32,
    pub kind: u16,
    pub ndead: u16,
    pub payload_off: u32,
    pub xmax_off: u32,
    pub xid_max: u64,
}

/// C-ABI mirror of `SiftDvMark` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDvMark {
    pub granule: u32,
    pub row: u16,
    pub _pad: u16,
    pub xmax: u32,
    pub cmax: u32,
}

/// C-ABI mirror of `SiftDvDeltaChunkHdr` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDvDeltaChunkHdr {
    pub magic: u16,
    pub granule_id: u16,
    pub nmarks: u16,
    pub chunk_flags: u16,
    pub xmax: u32,
    pub cmax: u32,
}

/// C-ABI mirror of `SiftDvDeltaChunkHdr32` (20 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDvDeltaChunkHdr32 {
    pub magic: u16,
    pub nmarks: u16,
    pub granule_id: u32,
    pub chunk_flags: u16,
    pub pad: u16,
    pub xmax: u32,
    pub cmax: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDvAppend {
    pub header: CDvHeaderData,
    pub cov: CDvCoverage,
    pub oldlen: u32,
    pub has_cov: bool,
    pub _pad: [u8; 3],
    pub cov_bytes: u32,
}

#[repr(C, align(8))]
#[derive(Copy, Clone, Debug)]
pub struct CXidCacheBuf(pub [u8; 536]);
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug)]
pub struct CXidHorizonCacheBuf(pub [u8; 528]);
