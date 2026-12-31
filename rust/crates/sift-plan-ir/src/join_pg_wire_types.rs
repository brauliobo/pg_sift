//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-agg-plan` (`#![forbid(unsafe_code)]`).

pub const TEXT_EQUAL_OP: u32 = 98;

pub const SAGG_RCAT_SHAPE: u32 = 0;
pub const SAGG_RCAT_EVAL_ORDER: u32 = 1;
pub const SAGG_RCAT_BUDGET: u32 = 2;
pub const SAGG_RCAT_CHILD_UNAVAIL: u32 = 3;

/// C-ABI mirror of `SiftLookupReads` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftLookupReads {
    pub read: f64,
    pub loaded: f64,
    pub index_scans: f64,
    pub probes: f64,
}

#[derive(Copy, Clone, Debug)]
pub struct PgCostGucs {
    pub seq_page_cost: f64,
    pub cpu_tuple_cost: f64,
    pub cpu_operator_cost: f64,
    pub cpu_index_tuple_cost: f64,
    pub disable_cost: f64,
    pub enable_sort: bool,
    pub enable_hashjoin: bool,
    pub enable_mergejoin: bool,
    pub enable_nestloop: bool,
    pub sift_enable_agg: bool,
    pub sift_planning_without_sift_agg: bool,
    pub max_parallel_workers_per_gather: i32,
    pub blcksz: u32,
    pub planner_epoch: u64,
}
