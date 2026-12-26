//! C-ABI FFI bridge for PG-version-independent planner IR, cost engine,
//! scope planning, CTE trial driver, cohort fusion, JSONB safety, qual/grain
//! algebra, and refusal tracing (`sift-plan-ir`, `sift-cost`,
//! `sift-scope-plan`, `sift-planner`).

pub mod cost_scope_ffi;
#[cfg(feature = "host-pg")]
pub mod cte_barrier_ffi;
#[cfg(feature = "host-pg")]
pub mod cte_body_ffi;
pub mod cte_ffi;
#[cfg(feature = "host-pg")]
pub mod cte_fold_ffi;
#[cfg(feature = "host-pg")]
pub mod cte_hoist_ffi;
#[cfg(feature = "host-pg")]
pub mod cte_join_order_ffi;
#[cfg(feature = "host-pg")]
pub mod cte_join_pin_ffi;
#[cfg(feature = "host-pg")]
pub mod cte_policy_ffi;
#[cfg(feature = "host-pg")]
pub mod cte_projection_ffi;
#[cfg(feature = "host-pg")]
pub mod cte_props_ffi;
#[cfg(feature = "host-pg")]
pub mod cte_read_eval_ffi;
#[cfg(feature = "host-pg")]
pub mod cte_scan_ffi;
#[cfg(feature = "host-pg")]
pub mod cte_scope_ffi;
#[cfg(feature = "host-pg")]
pub mod cte_window_ffi;
pub mod decision;
pub mod fuse_ffi;
#[cfg(feature = "host-pg")]
pub mod gsets_ffi;
pub mod ir_builder;
#[cfg(feature = "host-pg")]
pub mod pg_host;
#[cfg(feature = "host-pg")]
pub mod pl_cte_adaptive;
#[cfg(feature = "host-pg")]
pub mod pl_cte_cols;
#[cfg(feature = "host-pg")]
pub mod pl_cte_cols_api;
#[cfg(feature = "host-pg")]
pub mod pl_cte_dispatch;
#[cfg(feature = "host-pg")]
pub mod pl_cte_engines;
#[cfg(feature = "host-pg")]
pub mod pl_cte_exports;
#[cfg(feature = "host-pg")]
pub mod pl_cte_lateral;
#[cfg(feature = "host-pg")]
pub mod pl_cte_leaf;
#[cfg(feature = "host-pg")]
pub mod pl_cte_leaf_ap;
#[cfg(feature = "host-pg")]
pub mod pl_cte_left;
#[cfg(feature = "host-pg")]
pub mod pl_cte_read;
#[cfg(feature = "host-pg")]
pub mod pl_cte_tree;
pub mod qual_jsonb_ffi;

use core::ffi::c_char;
use core::slice;

use sift_plan_ir::{
    HookStage, PathCost, PgCostParams, PgRuntimeCaps, PlanDecision, QueryIr, RefusalTrace,
    StoreCatalogSnapshot, UpperKind,
};
use sift_planner::{CteTrialDriver, PlannerConfig};

/// Opaque handle owning a Rust [`QueryIr`].
#[derive(Debug)]
pub struct SiftRsQueryIr {
    pub inner: QueryIr,
}

/// Opaque handle owning a Rust [`StoreCatalogSnapshot`].
#[derive(Debug)]
pub struct SiftRsCatalog {
    pub inner: StoreCatalogSnapshot,
}

/// Opaque handle owning a Rust [`PlanDecision`].
#[derive(Debug)]
pub struct SiftRsPlanDecision {
    pub inner: PlanDecision,
}

/// Opaque handle owning a sans-IO [`CteTrialDriver`].
#[derive(Debug)]
pub struct SiftRsCteDriver {
    pub inner: CteTrialDriver,
}

/// Opaque handle owning a [`RefusalTrace`].
#[derive(Debug)]
pub struct SiftRsRefusalTrace {
    pub inner: RefusalTrace,
}

/// C-ABI snapshot of PG 17 / 18 / 19 / 20-dev runtime capabilities.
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

/// C-ABI snapshot of PostgreSQL planner GUC cost parameters.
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

/// C-ABI snapshot of Sift planner GUC toggles.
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

/// C-ABI normalized path cost.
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

pub(crate) fn decode_hook_stage(stage: u8, upper_kind: u8) -> HookStage {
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

/// Runs an infallible export body, answering `fallback` if it panics.
#[cfg(feature = "host-pg")]
pub(crate) fn guard_or<T>(fallback: T, f: impl FnOnce() -> T) -> T {
    crate::ffi_catch_or!(fallback, f())
}

/// Reads an optional `(ptr, len)` UTF-8 byte slice safely into a `String`.
///
/// # Safety
/// If `ptr` is non-null and `len > 0`, `ptr` must point to `len` readable bytes.
pub(crate) unsafe fn c_bytes_to_string(ptr: *const c_char, len: usize) -> String {
    if ptr.is_null() || len == 0 {
        return String::new();
    }
    // SAFETY: caller upholds that `ptr` is valid for `len` bytes.
    let bytes = unsafe { slice::from_raw_parts(ptr.cast::<u8>(), len) };
    String::from_utf8_lossy(bytes).into_owned()
}

/// Drops a boxed handle allocated by `planner_ir_ffi`.
///
/// # Safety
/// `ptr` must be null or a pointer returned by the matching `*_new` constructor.
pub(crate) unsafe fn drop_boxed<T>(ptr: *mut T) {
    if !ptr.is_null() {
        // SAFETY: caller upholds ownership of a `Box::into_raw` pointer of type `T`.
        drop(unsafe { Box::from_raw(ptr) });
    }
}
