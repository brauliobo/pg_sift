//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-col` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const HEAR_EVENT_0: c_int = 1;

pub const HEAR_EVENT_1: c_int = 2;

pub const SHARE_ROW_EXCLUSIVE_LOCK: c_int = 6;

/// C-ABI mirror of `Hear` in `src/col/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CHear {
    pub n: c_int,
    pub whole: bool,
    pub ok: bool,
    pub origin: bool,
    pub witness: u32,
    pub frozen: bool,
}

/// C-ABI mirror of `HearWant` in `src/col/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CHearWant {
    pub relid: u32,
    pub events: c_int,
}

const _: () = assert!(core::mem::size_of::<CHear>() == 16);

const _: () = assert!(core::mem::size_of::<CHearWant>() == 8);

#[derive(Copy, Clone, Debug)]
pub struct ReindexPair {
    pub copy: u32,
    pub origin: u32,
}
