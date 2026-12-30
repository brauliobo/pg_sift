//! Pure-Rust C-ABI planner capability and cost parameter structs
//! (`#![forbid(unsafe_code)]`).

use sift_plan_ir::PgCostParams;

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
        let hash_mult = if p.work_mem_bytes > 0 { (p.hash_mem_bytes as f64) / (p.work_mem_bytes as f64) } else { 2.0 };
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
