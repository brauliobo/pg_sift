//! `sift-ffi` targets of the aggregate planner's host table: sys crt.

use sift_pg_agg_plan::hooks::SysCrtHooks;

pub const SYS_CRT: SysCrtHooks = SysCrtHooks {
    cachebudget_evict_sift_cache_limit_bytes:
        crate::sys::crt::cachebudget_evict::sift_cache_limit_bytes,
    sift_cache_register: crate::sys::crt::cachebudget_evict::sift_cache_register,
    cachebudget_evict_sift_cache_tick: crate::sys::crt::cachebudget_evict::sift_cache_tick,
    sift_cache_used_in_xact: crate::sys::crt::cachebudget_evict::sift_cache_used_in_xact,
    cachebudget_ops_sift_cache_delete_context:
        crate::sys::crt::cachebudget_ops::sift_cache_delete_context,
    sift_syscache_register: crate::sys::crt::dispatch::sift_syscache_register,
    sift_xact_touch: crate::sys::crt::dispatch::sift_xact_touch,
    core_clear_saved_err: crate::sys::crt::entry_pg_ops::core_clear_saved_err,
    core_ereport: crate::sys::crt::entry_pg_ops::core_ereport,
    core_ereport_err: crate::sys::crt::entry_pg_ops::core_ereport_err,
    core_limits: crate::sys::crt::entry_pg_ops::core_limits,
    core_op: crate::sys::crt::entry_pg_ops::core_op,
    core_op_err: crate::sys::crt::entry_pg_ops::core_op_err,
    guc_enum: crate::sys::crt::entry_pg_ops::guc_enum,
    flip7_cache_create_context: crate::sys::crt::entry_pg_ops_ext::flip7_cache_create_context,
    sift_catalog: crate::sys::crt::entry_pg_ops_ext::sift_catalog,
    sift_errctx_scope: crate::sys::crt::errctx_extlock::sift_errctx_scope,
    sift_explain_begin: crate::sys::crt::explain_json::sift_explain_begin,
    sift_explain_end: crate::sys::crt::explain_json::sift_explain_end,
    sift_explain_int: crate::sys::crt::explain_json::sift_explain_int,
    eval_one_row_pub: crate::sys::crt::expr_eval::eval_one_row_pub,
    expr_eval_dispatch: crate::sys::crt::expr_eval::expr_eval_dispatch,
    expr_num_derive: crate::sys::crt::expr_num::expr_num_derive,
    expr_num_rewrite: crate::sys::crt::expr_num::expr_num_rewrite,
    expr_plan_run: crate::sys::crt::expr_plan::expr_plan_run,
    sift_mem_end: crate::sys::crt::memtrack::sift_mem_end,
    sift_mem_init_sub: crate::sys::crt::memtrack::sift_mem_init_sub,
    sift_mem_raw_bytes: crate::sys::crt::memtrack::sift_mem_raw_bytes,
    sift_mem_release_os: crate::sys::crt::memtrack::sift_mem_release_os,
    sift_mem_trim_os: crate::sys::crt::memtrack::sift_mem_trim_os,
    sift_mem_used: crate::sys::crt::memtrack::sift_mem_used,
    pg_list: crate::sys::crt::qual_pipeline::pg_list,
    #[cfg(feature = "testing")]
    sift_mem_assert_within: crate::sys::crt::test_pg::mem_leak::sift_mem_assert_within,
    sift_rs_vx_ext_str_concat: crate::sys::crt::vexpr_ext::sift_rs_vx_ext_str_concat,
    sift_rs_vx_ext_str_unary: crate::sys::crt::vexpr_ext::sift_rs_vx_ext_str_unary,
    sift_rs_vx_ext_substr_masks: crate::sys::crt::vexpr_ext::sift_rs_vx_ext_substr_masks,
    core_tranche_new: crate::sys::crt::vis_dsm_ops::core_tranche_new,
    core_tranche_register: crate::sys::crt::vis_dsm_ops::core_tranche_register,
    sift_tranche_shared: crate::sys::crt::vis_dsm_ops::sift_tranche_shared,
};
