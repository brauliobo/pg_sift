//! Hooks into `sift-ffi`: f2.

crate::agg_plan_hooks! {
    f2: F2Hooks;
    [unsafe ] unsafe fn sift_host_pg_mcxt_delete(cx: *mut sift_abi::HostMemCtx, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [unsafe ] unsafe fn sift_host_pg_mcxt_reset(cx: *mut sift_abi::HostMemCtx, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [unsafe extern "C" ] unsafe fn sift_agg_price_preagg(root: *mut core::ffi::c_void, rel: *mut core::ffi::c_void, base: u32, spec: *mut core::ffi::c_void, scan: *const core::ffi::c_void, groups: f64, input_rows: f64, path: *mut core::ffi::c_void, scale_out: *mut f64) -> f64;
    [unsafe ] unsafe fn sift_agg_pgexpr_item(s: *const sift_pg_agg_abi::agg::CSiftAggSpec, d: *const sift_pg_agg_abi::core_expr_str::CSiftAggDerive, out: *mut sift_pg_agg_abi::f2_agg_preagg_core::CSiftAggPgItem);
    [unsafe extern "C" ] unsafe fn sift_arr_query_add(q: *mut core::ffi::c_void, p: *const u8, len: u32, v: i64, remaining: *mut usize) -> bool;
    [unsafe ] unsafe fn sift_agg_proj_sort_offered(rel: *const core::ffi::c_void) -> bool;
    [unsafe extern "C" ] unsafe fn sift_agg_preagg_granule_cells(view: *const core::ffi::c_void, ix: *const core::ffi::c_void, spec: *const core::ffi::c_void, g_rows: f64) -> f64;
    [unsafe extern "C" ] unsafe fn sift_agg_preagg_has_elem_distinct(rel: *mut core::ffi::c_void) -> bool;
    [unsafe extern "C" ] unsafe fn sift_derived_plan_base_oid(heap: *mut core::ffi::c_void, indexoid: u32) -> u32;
    [unsafe extern "C" ] unsafe fn sift_derived_predicate_ok(predicate: *mut core::ffi::c_void, require_leakproof: bool) -> bool;
    [unsafe extern "C" ] unsafe fn sift_rs_scope_spec_pack_extra(s: *const core::ffi::c_void, dst: *mut i32, cap: core::ffi::c_int) -> core::ffi::c_int;
    [unsafe extern "C" ] unsafe fn sift_rs_scope_spec_pack_prim(s: *const core::ffi::c_void, dst: *mut i32, cap: core::ffi::c_int) -> core::ffi::c_int;
    [unsafe extern "C" ] unsafe fn sift_rs_scope_spec_unpack_extra_body(ints: *const i32, n_ints: core::ffi::c_int, quals_len: core::ffi::c_int, s: *mut core::ffi::c_void, kr_buf: *mut core::ffi::c_void, td_buf: *mut core::ffi::c_void, ps_buf: *mut core::ffi::c_void, lk_buf: *mut core::ffi::c_void, lg_buf: *mut core::ffi::c_void);
    [unsafe extern "C" ] unsafe fn sift_rs_scope_spec_unpack_extra_counts(ints: *const i32, n_ints: core::ffi::c_int, quals_len: core::ffi::c_int, nperiods: core::ffi::c_int, counts_out: *mut core::ffi::c_int) -> *const core::ffi::c_char;
    [unsafe extern "C" ] unsafe fn sift_rs_scope_spec_unpack_prim_body(ints: *const i32, n_ints: core::ffi::c_int, col_buf: *mut core::ffi::c_int, bound_buf: *mut core::ffi::c_int, agg_buf: *mut sift_pg_agg_abi::agg::CSiftAggCall);
    [unsafe extern "C" ] unsafe fn sift_rs_scope_spec_unpack_prim_hdr(ints: *const i32, n_ints: core::ffi::c_int, s: *mut core::ffi::c_void, counts_out: *mut core::ffi::c_int) -> *const core::ffi::c_char;
    [unsafe ] unsafe fn caches_sift_cache_adopt_in(cx: *mut sift_abi::HostMemCtx, parent: *mut sift_abi::HostMemCtx);
    [unsafe ] unsafe fn caches_sift_cache_commit() -> bool;
    [unsafe ] unsafe fn sift_cache_cx_bytes(cx: *mut sift_abi::HostMemCtx) -> usize;
    [unsafe ] unsafe fn caches_sift_cache_delete_context(cx: *mut sift_abi::HostMemCtx);
    [unsafe ] unsafe fn caches_sift_cache_limit_bytes() -> usize;
    [unsafe ] unsafe fn caches_sift_cache_room(bytes: usize) -> bool;
    [unsafe ] unsafe fn caches_sift_cache_tick() -> u64;
    [unsafe ] unsafe fn sift_agg_budget_release(b: *mut core::ffi::c_void, kind: core::ffi::c_int, bytes: u64);
    [unsafe ] unsafe fn sift_agg_budget_reserve_force(b: *mut core::ffi::c_void, kind: core::ffi::c_int, bytes: u64);
    [unsafe ] unsafe fn sift_f2d_granule_rows() -> u64;
    [] safe fn pg_alloc_cur(bytes: usize, zero: bool) -> Result<*mut u8, sift_host::SiftError>;
    [] safe fn pg_alloc_in(cx: *mut core::ffi::c_void, bytes: usize, zero: bool) -> Result<*mut u8, sift_host::SiftError>;
    [unsafe ] unsafe fn pg_mcxt_delete(cx: *mut core::ffi::c_void);
    [unsafe ] unsafe fn pg_mcxt_reset(cx: *mut core::ffi::c_void);
    [unsafe extern "C" ] unsafe fn sift_mstats_hash_bytes(p: *const core::ffi::c_void, len: u32) -> u64;
    [unsafe extern "C" ] unsafe fn sift_table_scope_option(rel: *mut core::ffi::c_void) -> *const core::ffi::c_char;
}
