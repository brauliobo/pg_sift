//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f1` (`#![forbid(unsafe_code)]`).

use core::mem::{size_of, offset_of};

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftMemTrackerC {
    pub _head: [u64; 3],
    pub budget: usize,
    pub _tail: [u64; 10],
}

/// C-ABI mirror of `VersHeader` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct VersHeaderC {
    pub magic: u32,
    pub version: u32,
    pub nsb: u32,
    pub flags: u32,
    pub min_xid: u32,
    pub max_xid: u32,
    pub blob_bytes: u64,
}

/// C-ABI mirror of `LstHeader` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct LstHeaderC {
    pub magic: u32,
    pub ncols: u32,
    pub nsb: u32,
    pub nsample: u32,
    pub len: u64,
}

/// C-ABI mirror of `LstLeaf` (80 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct LstLeafC {
    pub nvals: f64,
    pub nnull: f64,
    pub sum: f64,
    pub span: f64,
    pub nzone: f64,
    pub novf: f64,
    pub min: i64,
    pub max: i64,
    pub sample_off: u64,
    pub flags: u32,
    pub pad: u32,
}

/// C-ABI mirror of `SetsHeader` / `RunsHeader` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SetsHeaderC {
    pub magic: u32,
    pub version: u32,
    pub nleaves: u32,
    pub nsb: u32,
}

const _: () = assert!(size_of::<SiftMemTrackerC>() == 112);

const _: () = assert!(offset_of!(SiftMemTrackerC, budget) == 24);

const _: () = assert!(size_of::<VersHeaderC>() == 32);

const _: () = assert!(size_of::<LstHeaderC>() == 24);

const _: () = assert!(size_of::<LstLeafC>() == 80);

const _: () = assert!(size_of::<SetsHeaderC>() == 16);
