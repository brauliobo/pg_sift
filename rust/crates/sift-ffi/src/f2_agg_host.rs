use sift_pg_f2_agg::host::{F2AggHost, register_host};

static TABLE: F2AggHost = F2AggHost {
    sift_cache_adopt_in: crate::sys::crt::host::cache_prog::sift_cache_adopt_in,
    sift_cache_delete_context: crate::sys::crt::cachebudget_ops::sift_cache_delete_context,
    sift_cache_room: crate::sys::crt::host::cache_prog::sift_cache_room,
    sift_cache_tick: crate::sys::crt::cachebudget_evict::sift_cache_tick,
    sift_catalog: crate::sys::crt::entry_pg_ops_ext::sift_catalog,
    sift_col_shape_test: crate::sys::root::col::shape::sift_col_shape_test,
    sift_colw_alts: crate::sys::root::col::shape::sift_colw_alts,
    sift_dsm_try: crate::sys::csys::dsmreg_entry::sift_dsm_try,
    sift_errctx_pop: crate::sys::crt::errctx_extlock::sift_errctx_pop,
    sift_errctx_push: crate::sys::crt::errctx_extlock::sift_errctx_push,
    sift_horizon_read_unguard: crate::sys::crt::horizon::sift_horizon_read_unguard,
    sift_mem_end: crate::sys::crt::memtrack::sift_mem_end,
    sift_mem_would_exceed: crate::sys::crt::memtrack::sift_mem_would_exceed,
    sift_par_pool_busy: crate::sys::csys::par_pool::sift_par_pool_busy,
    sift_par_pool_drain: crate::sys::csys::par_pool::sift_par_pool_drain,
    sift_par_pool_start: crate::sys::csys::par_pool::sift_par_pool_start,
    sift_par_pool_threads: crate::sys::csys::par_pool::sift_par_pool_threads,
    sift_progress_inputs: crate::sys::crt::progress_ops::sift_progress_inputs,
    sift_rs_r3_horizon_read_guard: crate::sys::crt::horizon::sift_rs_r3_horizon_read_guard,
    sift_rs_r3_mem_init: crate::sys::crt::memtrack::sift_rs_r3_mem_init,
    sift_xid_cache_init: crate::sys::crt::xid_cache::sift_xid_cache_init,
    zone_cover: crate::sys::root::zoneoff::zone_cover,
};

pub fn register() {
    register_host(&TABLE);
}
