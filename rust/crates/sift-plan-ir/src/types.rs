//! Core newtypes, bitsets, runtime capability flags, and PG cost parameters.

/// SQL join semantics.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum JoinType {
    Inner,
    Left,
    Right,
    Full,
    Semi,
    Anti,
    RightAnti,
    Other,
}

/// PostgreSQL planner GUC cost parameters snapshot.
#[repr(C)]
#[derive(Copy, Clone, PartialEq, Debug)]
pub struct PgCostParams {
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

impl PgCostParams {
    #[inline]
    pub fn hash_memory_limit(&self) -> f64 {
        (self.work_mem_bytes as f64) * self.hash_mem_multiplier.max(1.0)
    }
}

impl Default for PgCostParams {
    fn default() -> Self {
        Self {
            seq_page_cost: 1.0,
            random_page_cost: 4.0,
            cpu_tuple_cost: 0.01,
            cpu_index_tuple_cost: 0.005,
            cpu_operator_cost: 0.0025,
            parallel_setup_cost: 1000.0,
            parallel_tuple_cost: 0.1,
            work_mem_bytes: 4 * 1024 * 1024,
            hash_mem_multiplier: 2.0,
            effective_cache_pages: 524_288.0,
            shared_buffers_pages: 16_384.0,
            max_parallel_workers_per_gather: 2,
            granule_rows: 8192,
            enable_hashagg: true,
            enable_hashjoin: true,
            enable_nestloop: true,
            enable_indexscan: true,
            enable_seqscan: true,
        }
    }
}

/// Normalized path cost (absorbs PG 17 `disable_cost` vs PG 18+ `disabled_nodes`).
#[derive(Copy, Clone, Default, PartialEq, Debug)]
pub struct PathCost {
    pub disabled_nodes: i32,
    pub startup: f64,
    pub total: f64,
}

impl PathCost {
    pub const fn new(startup: f64, total: f64) -> Self {
        Self { disabled_nodes: 0, startup, total }
    }
}

/// Common PostgreSQL built-in type OIDs referenced in planner rules.
pub mod pg_oid {
    pub const INVALID: u32 = 0;
    pub const INT8: u32 = 20;
    pub const INT2: u32 = 21;
    pub const INT4: u32 = 23;
    pub const TEXT: u32 = 25;
    pub const FLOAT4: u32 = 700;
    pub const DATE: u32 = 1082;
    pub const TIMESTAMP: u32 = 1114;
    pub const TIMESTAMPTZ: u32 = 1184;
    pub const JSONB: u32 = 3802;
}
