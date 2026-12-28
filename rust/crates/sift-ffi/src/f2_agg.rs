use sift_pg_f2_agg::host::{F2AggHost, register_host};
static TABLE: F2AggHost = F2AggHost {
    sift_cache_adopt_in: sift_pg_runtime::crt::host::cache_prog::sift_cache_adopt_in,
    sift_cache_delete_context: sift_pg_runtime::crt::cachebudget_ops::sift_cache_delete_context,
    sift_cache_room: sift_pg_runtime::crt::host::cache_prog::sift_cache_room,
    sift_cache_tick: sift_pg_runtime::crt::cachebudget_evict::sift_cache_tick,
    sift_catalog: sift_pg_runtime::crt::catalog_callbacks::sift_catalog,
    sift_col_shape_test: sift_pg_runtime::root::col::shape::sift_col_shape_test,
    sift_colw_alts: sift_pg_runtime::root::col::shape::sift_colw_alts,
    sift_dsm_try: sift_pg_runtime::csys::dsmreg_entry::sift_dsm_try,
    sift_errctx_pop: sift_pg_runtime::crt::errctx_extlock::sift_errctx_pop,
    sift_errctx_push: sift_pg_runtime::crt::errctx_extlock::sift_errctx_push,
    sift_horizon_read_unguard: sift_pg_runtime::crt::horizon::sift_horizon_read_unguard,
    sift_mem_end: sift_pg_runtime::crt::memtrack::sift_mem_end,
    sift_mem_would_exceed: sift_pg_runtime::crt::memtrack::sift_mem_would_exceed,
    sift_par_pool_busy: sift_pg_runtime::csys::par_pool::sift_par_pool_busy,
    sift_par_pool_drain: sift_pg_runtime::csys::par_pool::sift_par_pool_drain,
    sift_par_pool_start: sift_pg_runtime::csys::par_pool::sift_par_pool_start,
    sift_par_pool_threads: sift_pg_runtime::csys::par_pool::sift_par_pool_threads,
    sift_progress_inputs: sift_pg_runtime::crt::progress_ops::sift_progress_inputs,
    sift_rs_r3_horizon_read_guard: sift_pg_runtime::crt::horizon::sift_rs_r3_horizon_read_guard,
    sift_rs_r3_mem_init: |t, name, parent_cx, create_child, cls, nparticipants, noperators, err| unsafe {
        sift_pg_runtime::crt::memtrack::sift_rs_r3_mem_init(
            sift_pg_runtime::crt::memtrack::SiftRsR3MemInitArgs {
                t,
                name,
                parent_cx,
                create_child,
                cls,
                nparticipants,
                noperators,
                err,
            },
        )
    },
    sift_xid_cache_init: sift_pg_runtime::crt::xid_cache::sift_xid_cache_init,
    zone_cover: sift_pg_runtime::root::zoneoff::zone_cover,
};
pub fn register() {
    register_host(&TABLE);
}
