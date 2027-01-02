//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-agg-plan` (`#![forbid(unsafe_code)]`).

#[derive(Clone, Copy, Debug)]
pub struct WindowFunction {
    pub function: u64,
    pub reference: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct AggCallInfo {
    pub kind: u64,
    pub arg_type: u64,
    pub json_leaf: i64,
}
