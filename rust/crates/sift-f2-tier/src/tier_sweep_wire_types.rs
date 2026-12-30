//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-storage-maint` (`#![forbid(unsafe_code)]`).

use core::mem::size_of;

/// C-ABI mirror of `SiftTierSweepGate` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTierSweepGate {
    pub now_s: i64,
    pub grace_s: i64,
    pub lsn: u64,
    pub slots_lsn: u64,
    pub replay_lsn: u64,
    pub readers_active: bool,
    pub _pad: [u8; 7],
}

const _: () = assert!(size_of::<CTierSweepGate>() == 48);

/// C-ABI mirror of `SiftTierSweepTally` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTierSweepTally {
    pub deleted: u32,
    pub marked: u32,
    pub waiting: u32,
    pub busy: bool,
    pub _pad: [u8; 3],
}

const _: () = assert!(size_of::<CTierSweepTally>() == 16);
