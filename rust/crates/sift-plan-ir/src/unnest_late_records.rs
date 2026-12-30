//! Pure-Rust data records and constants extracted from `sift-pg-agg-plan` (`#![forbid(unsafe_code)]`).

pub const GATE_OTHER: u64 = 0;

pub const GATE_LATERAL_CASE: u64 = 1;

pub const GATE_CASE: u64 = 2;

pub const GATE_FIRST_ALWAYS: u64 = 3;

pub const GATE_OPAQUE: u64 = 4;

pub const GATE_ROW_COMPARE: u64 = 5;

pub const GATE_JSON: u64 = 6;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum LateGateOp {
    Node = 0,
    ReadsLate = 1,
    ReadsForeign = 2,
}

#[derive(Debug)]
#[repr(C)]
pub struct ToExec {
    pub fact: u32,
    pub elem: u32,
    pub foreign: bool,
    pub elem_read: bool,
}
