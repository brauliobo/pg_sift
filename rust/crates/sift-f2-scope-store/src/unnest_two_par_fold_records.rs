//! Pure-Rust data records and constants extracted from `sift-pg-f2-scope` (`#![forbid(unsafe_code)]`).

pub const STREAM_PAR_TARGET_ROWS: u16 = 1024;

pub const STREAM_PAR_FLUSH_MIN_ROWS: u16 = 128;

pub const STREAM_PAR_MAX_SLOTS: i32 = 8;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ContKind {
    None,
    First,
    Mid,
    Last,
}

#[derive(Debug)]
pub struct ParWorker<A> {
    pub arms: Vec<A>,
}

#[derive(Debug)]
pub struct ContInner<A> {
    pub done_seq: u64,
    pub arms: Vec<A>,
    pub failed: bool,
}
