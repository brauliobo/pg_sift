//! Pure-Rust data records and constants extracted from `sift-pg-f1` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const SIFT_TOMB_MAGIC: u32 = 0x544F_4D42;

pub const SIFT_TOMB_PAGE_INIT: usize = 8;

pub const SIFT_TOMB_HDR_OFF: usize = 104;

pub const SIFT_TOMB_HDR_SIZE: usize = 48;

pub const SIFT_TOMB_HDR_NOKEYS: usize = 32;

pub const SIFT_FORMAT_MINOR_PJDIR_CRC: u16 = 11;

pub const SIFT_TOMB_JOURNAL_FIRST: u16 = 3;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTombPage {
    pub next: u32,
    pub nent: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTombAppend {
    pub head: i32,
    pub tail: i32,
    pub count: c_int,
}

#[derive(Debug)]
#[repr(C)]
pub struct MinorArg {
    pub target: u16,
    pub changed: bool,
}
