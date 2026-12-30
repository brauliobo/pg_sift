//! Pure-Rust data records and constants extracted from `sift-pg-agg-plan` (`#![forbid(unsafe_code)]`).

#[derive(Debug)]
#[repr(C)]
pub struct ToExec {
    pub fact: u32,
    pub elem: u32,
    pub foreign: bool,
    pub elem_read: bool,
}
