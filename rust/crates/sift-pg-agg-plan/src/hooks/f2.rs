crate::agg_plan_hooks! {
    f2: F2Hooks;
    [unsafe extern "C" ] unsafe fn sift_agg_price_preagg(root: *mut sift_abi::HostPlannerInfo, rel: *mut sift_abi::HostRelOptInfo, base: u32, spec: *mut sift_abi::handles::SiftAggSpec, scan: *const sift_abi::handles::SiftAggScan, groups: f64, input_rows: f64, path: *mut core::ffi::c_void, scale_out: *mut f64) -> f64;
    [unsafe ] unsafe fn sift_agg_pgexpr_item(s: *const sift_pg_agg_abi::agg::CSiftAggSpec, d: *const sift_pg_agg_abi::core_expr_str::CSiftAggDerive, out: *mut sift_pg_agg_abi::f2_agg_preagg_core::CSiftAggPgItem);
    [unsafe ] unsafe fn sift_arr_query_add(q: *mut core::ffi::c_void, p: *const u8, len: u32, v: i64, remaining: *mut usize) -> bool;
    [] safe fn projection_scan_offered(rel: &sift_pg_sys::pg::RelOptInfo) -> bool;
    [] safe fn projection_of_scan(plan: &sift_pg_sys::pg::CustomScan) -> Result<sift_pg_sys::pg::Oid, sift_host::SiftError>;
    [unsafe ] unsafe fn sift_agg_preagg_granule_cells(view: Option<&sift_abi::handles::SiftCardStatsView>, ix: Option<&sift_abi::HostIndexOptInfo>, spec: &sift_abi::handles::SiftAggSpec, g_rows: f64) -> Result<f64, sift_host::SiftError>;
    [unsafe extern "C" ] unsafe fn sift_agg_preagg_has_elem_distinct(rel: *mut sift_abi::HostRel) -> bool;
    [extern "C" ] safe fn sift_derived_plan_base_oid(heap: &sift_abi::HostRel, indexoid: u32) -> u32;
    [extern "C" ] safe fn sift_derived_predicate_ok(predicate: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::PgList>>, require_leakproof: bool) -> bool;
    [] safe fn scope_spec_ints(s: &crate::plan::abi::scope::CScopeSpec) -> Vec<i32>;
    [] safe fn scope_spec_extra_ints(s: &crate::plan::abi::scope::CScopeSpec) -> Vec<i32>;
    [unsafe ] unsafe fn sift_rs_scope_spec_unpack_extra_body(ints: *const i32, n_ints: core::ffi::c_int, quals_len: core::ffi::c_int, s: *mut core::ffi::c_void, kr_buf: *mut core::ffi::c_void, td_buf: *mut core::ffi::c_void, ps_buf: *mut core::ffi::c_void, lk_buf: *mut core::ffi::c_void, lg_buf: *mut core::ffi::c_void);
    [unsafe ] unsafe fn sift_rs_scope_spec_unpack_extra_counts(ints: *const i32, n_ints: core::ffi::c_int, quals_len: core::ffi::c_int, nperiods: core::ffi::c_int, counts_out: *mut core::ffi::c_int) -> *const core::ffi::c_char;
    [unsafe ] unsafe fn sift_rs_scope_spec_unpack_prim_body(ints: *const i32, n_ints: core::ffi::c_int, col_buf: *mut core::ffi::c_int, bound_buf: *mut core::ffi::c_int, agg_buf: *mut sift_pg_agg_abi::agg::CSiftAggCall);
    [unsafe ] unsafe fn sift_rs_scope_spec_unpack_prim_hdr(ints: *const i32, n_ints: core::ffi::c_int, s: *mut core::ffi::c_void, counts_out: *mut core::ffi::c_int) -> *const core::ffi::c_char;
    [unsafe ] unsafe fn caches_sift_cache_adopt_in(cx: *mut sift_abi::HostMemCtx, parent: *mut sift_abi::HostMemCtx) -> Result<(), sift_host::SiftError>;
    [unsafe ] unsafe fn caches_sift_cache_commit() -> Result<bool, sift_host::SiftError>;
    [unsafe ] unsafe fn sift_cache_cx_bytes(cx: *mut sift_abi::HostMemCtx) -> usize;
    [unsafe ] unsafe fn caches_sift_cache_room(bytes: usize) -> Result<bool, sift_host::SiftError>;
    [unsafe ] unsafe fn caches_sift_cache_tick() -> u64;
    [unsafe ] unsafe fn sift_agg_budget_release(b: *mut sift_abi::PgNode, kind: core::ffi::c_int, bytes: u64);
    [unsafe ] unsafe fn sift_agg_budget_reserve_force(b: *mut sift_abi::PgNode, kind: core::ffi::c_int, bytes: u64);
    [unsafe ] unsafe fn sift_f2d_granule_rows() -> u64;
    [unsafe extern "C" ] unsafe fn sift_mstats_hash_bytes(p: *const core::ffi::c_void, len: u32) -> u64;
    [unsafe ] unsafe fn sift_table_scope_option(rel: &sift_abi::HostRel) -> Result<Option<&core::ffi::CStr>, sift_host::SiftError>;
}
pub use sift_pg_base::pg::mcxt::{pg_alloc_cur, pg_alloc_in, pg_mcxt_delete, pg_mcxt_reset};
