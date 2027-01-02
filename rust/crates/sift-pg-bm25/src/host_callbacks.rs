#[unsafe(no_mangle)]
pub static sift_vtbl_bm25_kernels: sift_pg_base::FnTable<13> = sift_pg_base::FnTable([
    crate::kernels::sift_kern_bm25_init as *const (),
    crate::kernels::sift_kern_bound_u8 as *const (),
    crate::kernels::sift_kern_idf as *const (),
    crate::kernels::sift_kern_term_weight as *const (),
    crate::kernels::sift_kern_tf_encode as *const (),
    crate::kernels::sift_kern_topk_init as *const (),
    crate::kernels::sift_kern_topk_push as *const (),
    crate::kernels::sift_kern_topk_sort as *const (),
    crate::kernels::sift_kern_topk_theta as *const (),
    crate::kernels::sift_kern_ub_accum as *const (),
    crate::kernels::sift_kern_ub_weight as *const (),
    crate::kernels::sift_kernels_for as *const (),
    crate::kernels::sift_kernels_init as *const (),
]);
#[unsafe(no_mangle)]
pub static sift_vtbl_bm25_host: sift_pg_base::FnTable<33> = sift_pg_base::FnTable([
    crate::analyze_api::sift_analyze_doc as *const (),
    crate::analyze_api::sift_analyzer_config_from_options as *const (),
    crate::analyze_api::sift_analyzer_create as *const (),
    crate::analyze_api::sift_analyzer_reset as *const (),
    crate::bmw128::sift_live2_bounds_checksum as *const (),
    crate::merge::sift_merge_pick as *const (),
    crate::merge::sift_merge_pick_dead as *const (),
    crate::parallel::sift_par_estimate as *const (),
    crate::parallel::sift_par_free as *const (),
    crate::parallel::sift_par_init as *const (),
    crate::parallel::sift_par_reinit as *const (),
    crate::parallel::sift_par_set_bind as *const (),
    crate::eval_api::sift_plan_bind_shared as *const (),
    crate::eval_api::sift_plan_export as *const (),
    crate::posting_tf_api::sift_post_bounds as *const (),
    crate::posting_tf_api::sift_post_check as *const (),
    crate::posting_api::sift_post_cursor as *const (),
    crate::posting_tf_api::sift_post_group_tf as *const (),
    crate::pos_api::sift_post_has_positions as *const (),
    crate::posting_api::sift_post_open as *const (),
    crate::posting_api::sift_post_open_verified as *const (),
    crate::pos_api::sift_post_pos_next as *const (),
    crate::pos_api::sift_post_pos_reader as *const (),
    crate::pos_api::sift_post_positions as *const (),
    crate::posting_tf_api::sift_post_rewind as *const (),
    crate::query_api::sift_query_analyze as *const (),
    crate::query_api::sift_query_deparse as *const (),
    crate::query_api::sift_query_match_doc as *const (),
    crate::query_api::sift_query_parse as *const (),
    crate::query_api::sift_query_recheck_doc as *const (),
    crate::rank_api::sift_rank_dead_tid as *const (),
    crate::rank_api::sift_rank_parallel as *const (),
    crate::wbind::scoring::sift_shared_dir as *const (),
]);
#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub static sift_vtbl_bm25_host_pg: sift_pg_base::FnTable<9> = sift_pg_base::FnTable([
    crate::planner_maintenance::exports::bm25_wbuf_dsm_init_cb as *const (),
    crate::index_access::funcs::sift_bm25_call_quiet as *const (),
    crate::planner_maintenance::hook_callbacks::sift_maint_worker_failed as *const (),
    crate::planner_maintenance::merge_ranges::sift_rs_bm25_merge_worker as *const (),
    crate::planner_maintenance::hook_callbacks::sift_rs_bm25_score_planner_prep as *const (),
    crate::planner_maintenance::sift_rs_bm25_sql_entry as *const (),
    crate::planner_maintenance::hook_callbacks::sift_rs_bm25_stage_event as *const (),
    crate::planner_maintenance::hook_callbacks::sift_rs_bm25_upper_paths as *const (),
    crate::index_access::build::sift_rs_bm25a_build_worker as *const (),
]);
#[cfg(feature = "host-pg")]
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_vtbl_bm25_host_pg_testing: sift_pg_base::FnTable<2> = sift_pg_base::FnTable([
    crate::planner_maintenance::exports_plan::mem_watch as *const (),
    crate::planner_maintenance::exports_plan::mem_watch_tracker as *const (),
]);
