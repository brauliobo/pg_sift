//! Pure-Rust C-ABI value structs for table manifest and column-delta policy (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub use crate::col_delta::EpqAckLast as CSiftColDeltaLast;
pub use sift_f2_manifest::col_delta::SiftColDeltaPageData as CSiftColDeltaPageData;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaPolicyIn {
    pub live_attrs: c_int,
    pub row_in_part: bool,
    pub after_update_triggers: bool,
    pub nchanged: c_int,
    pub hits_index: bool,
    pub hits_protected: bool,
    pub payload_bytes: u32,
    pub chain_pages: u32,
    pub staged_pages: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftColDeltaVerdict {
    pub result: c_int,
    pub xmax: u32,
    pub cmax: u32,
    pub acked: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftColDeltaMove {
    pub part_gen: u64,
    pub new_tid: u64,
    pub granule_id: u32,
    pub row_ordinal: u16,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftColDeltaTarget {
    pub part_gen: u64,
    pub granule_id: u32,
    pub row_ordinal: u16,
    pub tid: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTailShrinkResult {
    pub pages_freed: u64,
    pub lock_skipped: bool,
    pub standby_skipped: bool,
    pub _pad: [u8; 6],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftF2Counts {
    pub parts: i64,
    pub slabs: i64,
    pub partitions: c_int,
}
