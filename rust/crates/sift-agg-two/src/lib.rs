#![forbid(unsafe_code)]
//! Two-Level Aggregate planning and cohort helpers (`sift-agg-two`).
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`) with zero `f32::mul_add` / `f64::mul_add`.

pub mod cohort;
pub mod cohort_exec;
pub mod exec_plan;
pub mod plan_cost;
pub mod plan_helpers;

pub use cohort::{ArmExecMode, CohortArmMeta, partition_cohorts};
