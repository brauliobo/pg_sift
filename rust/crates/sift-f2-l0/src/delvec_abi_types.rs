//! Pure-Rust C-ABI value structs for Format 2 deletion-vector storage (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `SiftDvHeaderData` (72 bytes).
pub use crate::delvec::DvHeader as CDvHeaderData;

/// C-ABI mirror of `SiftDvCoverage` (16 bytes).
pub use crate::delvec::DvCoverage as CDvCoverage;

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
