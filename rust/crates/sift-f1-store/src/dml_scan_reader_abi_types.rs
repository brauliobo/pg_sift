//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f1` (`#![forbid(unsafe_code)]`).

use core::mem::size_of;

pub const BUILD_SKIP: i32 = 0;

pub const BUILD_LIVE: i32 = 1;

pub const BUILD_RECENTLY_DEAD: i32 = 2;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTblScanSeg {
    pub generation: u64,
    pub vbase: u64,
    pub hdr: u32,
    pub vcap: u16,
    pub npages: u16,
}

const _: () = assert!(size_of::<CSiftTblScanSeg>() == 24);

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTblCursor {
    pub index: i32,
    pub first: u32,
    pub forward: bool,
    pub _pad: [u8; 7],
    pub requests: u64,
    pub comparisons: u64,
    pub transitions: u64,
    pub reversals: u64,
}

const _: () = assert!(size_of::<CSiftTblCursor>() == 48);

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWbufSpan {
    pub vbase: u64,
    pub count: u32,
    pub _pad: u32,
}
