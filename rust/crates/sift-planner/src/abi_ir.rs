//! Pure-Rust C-ABI planner configuration, cost parameter, and hook stage structs
//! (`#![forbid(unsafe_code)]`).

use crate::PlannerConfig;
use sift_plan_ir::{HookStage, PathCost, PgCostParams, PgRuntimeCaps, UpperKind};

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftRsPgCaps {
    pub pg_major: u16,
    pub json_null_cast_raises: bool,
    pub supports_semi_unique_path: bool,
    pub rowcompare_index_quals: bool,
    pub tracks_disabled_nodes: bool,
    pub supports_not_enforced: bool,
    pub supports_explain_sift: bool,
}

impl From<SiftRsPgCaps> for PgRuntimeCaps {
    fn from(c: SiftRsPgCaps) -> Self {
        Self {
            pg_major: c.pg_major,
            json_null_cast_raises: c.json_null_cast_raises,
            supports_semi_unique_path: c.supports_semi_unique_path,
            rowcompare_index_quals: c.rowcompare_index_quals,
            tracks_disabled_nodes: c.tracks_disabled_nodes,
            supports_not_enforced: c.supports_not_enforced,
            supports_explain_sift: c.supports_explain_sift,
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftRsPgCostParams {
    pub seq_page_cost: f64,
    pub random_page_cost: f64,
    pub cpu_tuple_cost: f64,
    pub cpu_index_tuple_cost: f64,
    pub cpu_operator_cost: f64,
    pub parallel_setup_cost: f64,
    pub parallel_tuple_cost: f64,
    pub work_mem_bytes: u64,
    pub hash_mem_multiplier: f64,
    pub effective_cache_pages: f64,
    pub shared_buffers_pages: f64,
    pub max_parallel_workers_per_gather: i32,
    pub granule_rows: u32,
    pub enable_hashagg: bool,
    pub enable_hashjoin: bool,
    pub enable_nestloop: bool,
    pub enable_indexscan: bool,
    pub enable_seqscan: bool,
}

impl From<SiftRsPgCostParams> for PgCostParams {
    fn from(p: SiftRsPgCostParams) -> Self {
        Self {
            seq_page_cost: p.seq_page_cost,
            random_page_cost: p.random_page_cost,
            cpu_tuple_cost: p.cpu_tuple_cost,
            cpu_index_tuple_cost: p.cpu_index_tuple_cost,
            cpu_operator_cost: p.cpu_operator_cost,
            parallel_setup_cost: p.parallel_setup_cost,
            parallel_tuple_cost: p.parallel_tuple_cost,
            work_mem_bytes: p.work_mem_bytes,
            hash_mem_multiplier: p.hash_mem_multiplier,
            effective_cache_pages: p.effective_cache_pages,
            shared_buffers_pages: p.shared_buffers_pages,
            max_parallel_workers_per_gather: p.max_parallel_workers_per_gather,
            granule_rows: p.granule_rows,
            enable_hashagg: p.enable_hashagg,
            enable_hashjoin: p.enable_hashjoin,
            enable_nestloop: p.enable_nestloop,
            enable_indexscan: p.enable_indexscan,
            enable_seqscan: p.enable_seqscan,
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftRsPlannerConfig {
    pub enable_agg: bool,
    pub enable_scope: bool,
    pub enable_star: bool,
    pub enable_unnest: bool,
    pub enable_hybrid: bool,
    pub enable_fuse: bool,
    pub enable_cte_rewrite: bool,
    pub enable_adaptive_keys: bool,
    pub force_agg: bool,
}

impl From<SiftRsPlannerConfig> for PlannerConfig {
    fn from(c: SiftRsPlannerConfig) -> Self {
        Self {
            enable_agg: c.enable_agg,
            enable_scope: c.enable_scope,
            enable_star: c.enable_star,
            enable_unnest: c.enable_unnest,
            enable_hybrid: c.enable_hybrid,
            enable_fuse: c.enable_fuse,
            enable_cte_rewrite: c.enable_cte_rewrite,
            enable_adaptive_keys: c.enable_adaptive_keys,
            force_agg: c.force_agg,
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct SiftRsPathCost {
    pub disabled_nodes: i32,
    pub startup: f64,
    pub total: f64,
}

impl From<PathCost> for SiftRsPathCost {
    fn from(c: PathCost) -> Self {
        Self {
            disabled_nodes: c.disabled_nodes,
            startup: c.startup,
            total: c.total,
        }
    }
}

impl From<SiftRsPathCost> for PathCost {
    fn from(c: SiftRsPathCost) -> Self {
        Self {
            disabled_nodes: c.disabled_nodes,
            startup: c.startup,
            total: c.total,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftRsPbCostParams {
    pub seq_page_cost: f64,
    pub random_page_cost: f64,
    pub cpu_tuple_cost: f64,
    pub cpu_index_tuple_cost: f64,
    pub cpu_operator_cost: f64,
    pub parallel_setup_cost: f64,
    pub parallel_tuple_cost: f64,
    pub effective_cache_pages: f64,
    pub shared_buffers_pages: f64,
    pub work_mem_bytes: u64,
    pub hash_mem_bytes: u64,
    pub max_parallel_workers: i32,
    pub granule_rows: u32,
}

impl From<SiftRsPbCostParams> for PgCostParams {
    fn from(p: SiftRsPbCostParams) -> Self {
        let hash_mult = if p.work_mem_bytes > 0 {
            (p.hash_mem_bytes as f64) / (p.work_mem_bytes as f64)
        } else {
            2.0
        };
        Self {
            seq_page_cost: p.seq_page_cost,
            random_page_cost: p.random_page_cost,
            cpu_tuple_cost: p.cpu_tuple_cost,
            cpu_index_tuple_cost: p.cpu_index_tuple_cost,
            cpu_operator_cost: p.cpu_operator_cost,
            parallel_setup_cost: p.parallel_setup_cost,
            parallel_tuple_cost: p.parallel_tuple_cost,
            effective_cache_pages: p.effective_cache_pages,
            shared_buffers_pages: p.shared_buffers_pages,
            work_mem_bytes: p.work_mem_bytes,
            hash_mem_multiplier: hash_mult,
            max_parallel_workers_per_gather: p.max_parallel_workers,
            granule_rows: p.granule_rows,
            ..PgCostParams::default()
        }
    }
}

pub fn decode_hook_stage(stage: u8, upper_kind: u8) -> HookStage {
    match stage {
        0 => HookStage::PlannerTop,
        1 => HookStage::RelPaths,
        2 => HookStage::JoinPaths,
        _ => {
            let uk = match upper_kind {
                0 => UpperKind::GroupAgg,
                1 => UpperKind::Window,
                2 => UpperKind::Distinct,
                3 => UpperKind::Order,
                4 => UpperKind::Limit,
                _ => UpperKind::Final,
            };
            HookStage::UpperPaths(uk)
        }
    }
}
