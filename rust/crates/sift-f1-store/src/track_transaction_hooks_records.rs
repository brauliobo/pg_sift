//! Pure-Rust data records and constants extracted from `sift-pg-f1` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const ORPHAN_SHM_SLOTS: usize = 64;

pub const ORPHAN_PENDING_XIDS: usize = 8;

pub const ORPHAN_CLAIM_LEASE_US: i64 = 30 * 1_000_000;

#[derive(Debug)]
#[repr(C)]
pub struct OrphanDbSlotC {
    pub db: u32,
    pub state: u32,
    pub worker_pid: i32,
    pub procno: i32,
    pub claim_ts: i64,
    pub seq: u64,
    pub fired_at: i64,
    pub xids: [u32; ORPHAN_PENDING_XIDS],
    pub nxids: c_int,
    pub _pad: u32,
}

#[derive(Debug)]
#[repr(C)]
pub struct OrphanShmC {
    pub lock: u8,
    pub _pad: [u8; 7],
    pub slots: [OrphanDbSlotC; ORPHAN_SHM_SLOTS],
}
