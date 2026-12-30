//! Pure-Rust data records and constants extracted from `sift-pg-agg-plan` (`#![forbid(unsafe_code)]`).

#[derive(Copy, Clone, Debug)]
pub struct ApImmutableTags {
    pub distinct_expr: u64,
    pub custom_scan: u64,
    pub null_if: u64,
    pub seq_scan: u64,
    pub values_scan: u64,
    pub index_only: u64,
    pub pg_version: u64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApExpressionLimits {
    pub case_conds: u64,
    pub arith_tokens: u64,
    pub arith_stack: u64,
    pub topk_items: u64,
    pub topk_k: u64,
    pub lock_k: u64,
    pub union_arms: u64,
    pub union_distinct: u64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct ApPlanLimits {
    pub cte_steps: u64,
    pub derived: u64,
    pub in_elems: u64,
    pub memo_entries: u64,
    pub scope_members: u64,
    pub first_oid: u64,
    pub join_vars: u64,
    pub index_vars: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct ApPlannerConstants {
    pub group_agg: u64,
    pub distinct: u64,
    pub ordered: u64,
    pub final_stage: u64,
    pub encoding: u64,
    pub plan_sizes: u64,
    pub store_sizes: u64,
}
