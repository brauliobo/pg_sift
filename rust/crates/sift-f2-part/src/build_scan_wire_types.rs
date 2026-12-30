//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;
use core::mem::size_of;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CConjunctInit {
    pub col: c_int,
    pub barrier_group: u8,
    pub _pad0: [u8; 3],
    pub pass_prior: f64,
    pub cpu_ns_row: f64,
    pub io_bytes_row: f64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftUniqHit {
    pub _head: u32,
    pub tid: [u8; 6],
    pub _pad: [u8; 2],
}

const _: () = assert!(size_of::<CConjunctInit>() == 32);

const _: () = assert!(size_of::<CSiftUniqHit>() == 12);
