//! Pure-Rust data records and constants extracted from `sift-pg-bm25` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const PAR_LATE: c_int = -1;

pub const SIFT_PAR_FILTER_READY: u32 = 2;

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct ParPlanHead {
    pub nplanned: c_int,
    pub nslots: c_int,
    pub nsb: u32,
    pub morsel: u32,
}

#[derive(Debug, Copy, Clone)]
pub struct ParMutexTail {
    pub nattached: c_int,
    pub nfinished: c_int,
    pub emitter_taken: bool,
    pub wbuf_taken: bool,
    pub stream_done: bool,
}

#[derive(Debug, Copy, Clone)]
pub struct ParUnitsPair {
    pub units: u64,
    pub units_n: i64,
}

#[derive(Debug, Copy, Clone)]
pub struct ParBindPair {
    pub bind: u64,
    pub bind_len: usize,
}

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct ParSlot {
    pub hits: u64,
    pub nhits: i64,
    pub streaming: bool,
    pub ready: bool,
    pub eof: bool,
}
