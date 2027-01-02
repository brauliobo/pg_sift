//! Hooks into `sift-ffi`'s plan side.

#[cfg(feature = "host-pg")]
use sift_pg_base::pg::borrow::PgRef;
#[cfg(feature = "host-pg")]
use sift_pg_sys::pg::Node;

crate::agg_exec_hooks! {
    plan_rewrites: PlanRewritesHooks;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_add_path(output_rel: *mut sift_abi::HostRelOptInfo, methods: *const core::ffi::c_void, startup: f64, total: f64, rows: f64, pathkeys: *mut sift_abi::PgList, custom_private: *mut sift_abi::PgList, custom_paths: *mut sift_abi::PgList);
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_collect_params(
        n: Option<PgRef<'_, Node>>,
        out: &mut dyn FnMut(PgRef<'_, Node>) -> Result<(), sift_host::SiftError>
    ) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_explain_count(es: *mut sift_abi::PgExplainState, label: *const core::ffi::c_char, value: i64);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_explain_index(es: *mut sift_abi::PgExplainState, relid: u32, is_table: bool);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_make_parallel_path(output_rel: *mut sift_abi::HostRelOptInfo, methods: *const core::ffi::c_void, startup: f64, total: f64, rows: f64, nworkers: i32, pathkeys: *mut sift_abi::PgList, custom_private: *mut sift_abi::PgList, custom_paths: *mut sift_abi::PgList) -> *mut core::ffi::c_void;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_make_path(output_rel: *mut sift_abi::HostRelOptInfo, methods: *const core::ffi::c_void, startup: f64, total: f64, rows: f64, pathkeys: *mut sift_abi::PgList, custom_private: *mut sift_abi::PgList, custom_paths: *mut sift_abi::PgList) -> *mut core::ffi::c_void;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_plan_scan(root: *mut sift_abi::HostPlannerInfo, best: *mut core::ffi::c_void, tlist: *mut sift_abi::PgList, methods: *const core::ffi::c_void, indexoid: u32, exprs: *const sift_abi::PgList) -> *mut core::ffi::c_void;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_postgres_serial_path(root: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::PlannerInfo>>, input_rel: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::RelOptInfo>>, out: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::RelOptInfo>>, target: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::PathTarget>>, having: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::Node>>, groups: f64) -> *mut core::ffi::c_void;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_price_distinct_sorts(root: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::PlannerInfo>>, out: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::RelOptInfo>>);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_scan_tlist(exprs: *const sift_abi::PgList, relid: u32, extra: core::ffi::c_int) -> *mut core::ffi::c_void;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_stage_target(root: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::PlannerInfo>, stage: u32, output_rel: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::RelOptInfo>);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] safe_raw fn sift_agg_group_methods() -> *const core::ffi::c_void;
}
