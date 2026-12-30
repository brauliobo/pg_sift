//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-agg-exec` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

#[derive(Debug)]
pub struct SiftRsUnPairsCostArgs {
    pub has_elem_rel: bool,
    pub elem_tuples: f64,
    pub input_rows: f64,
    pub has_dims: bool,
    pub rel_rows: f64,
    pub rel_tuples: f64,
    pub guess: f64,
    pub unnest_rows: f64,
    pub read_share: f64,
    pub res_qual: f64,
    pub heavy: c_int,
    pub cpu_operator_cost: f64,
    pub reread_cost_val: f64,
}

#[derive(Debug)]
pub struct SiftRsUnRereadCostArgs {
    pub group_leaf: c_int,
    pub unheld_rows: f64,
    pub heap_rows: bool,
    pub rel_tuples: f64,
    pub rel_rows: f64,
    pub fetch_cost: f64,
    pub fn_total_cost: f64,
    pub elem_rows: f64,
    pub cpu_tuple_cost: f64,
}
