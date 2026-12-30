//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-agg-plan` (`#![forbid(unsafe_code)]`).

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct SiftRsPartLeafPrice {
    pub fixed: f64,
    pub open: f64,
    pub run: f64,
    pub emit: f64,
    pub alone: f64,
    pub rows: f64,
    pub tuples: f64,
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct SiftRsStarDimPassIn {
    pub reads: f64,
    pub parts: f64,
    pub bytes: f64,
    pub reread_cost: f64,
}

#[derive(Debug)]
pub struct SiftRsRefusalArmWhyArgs {
    pub used: bool,
    pub scan: f64,
    pub normal: f64,
    pub spill: f64,
    pub placed: bool,
    pub why_rows: f64,
    pub scan_rows: f64,
    pub raw_why: u32,
}
