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
    sift_rs_r3_mem_init: |t, name, parent_cx, create_child, cls, nparticipants, noperators, err| {
        sift_pg_runtime::crt::memtrack::sift_rs_r3_mem_init(sift_pg_runtime::crt::memtrack::SiftRsR3MemInitArgs {
            t,
            name,
            parent_cx,
            create_child,
            cls,
            nparticipants,
            noperators,
            err,
        })
    },
    sift_xid_cache_init: sift_pg_runtime::crt::xid_cache::sift_xid_cache_init,
    zone_cover: sift_pg_runtime::root::zoneoff::zone_cover,
    sift_col_amcanreturn: sift_pg_f1::amscan::pg_scan_itup::sift_col_amcanreturn,
    sift_tier_pf_enqueue: |pf, raw, n| unsafe {
        sift_pg_f2_storage_maint::storage::tier::prefetch::sift_tier_pf_enqueue(
            pf.cast::<sift_pg_f2_storage_maint::storage::tier::prefetch::RustTierPrefetch>().as_mut(),
            sift_pg_base::pg::borrow::PgRef::from_raw(raw.cast()),
            n,
        )
    },
    sift_tier_pf_advance: |pf, off| unsafe {
        sift_pg_f2_storage_maint::storage::tier::prefetch::sift_tier_pf_advance(
            pf.cast::<sift_pg_f2_storage_maint::storage::tier::prefetch::RustTierPrefetch>().as_mut(),
            off,
        )
    },
    sift_tier_pf_close: |pf| unsafe {
        sift_pg_f2_storage_maint::storage::tier::prefetch::sift_tier_pf_close(pf.cast())
    },
    sift_f2_scope_member_router: |rel, snap, preds, n, cx| unsafe {
        crate::f2::scope::store::route_rt::sift_f2_scope_member_router(
            rel.as_ref(),
            snap.as_ref(),
            preds.cast::<sift_pg_f2_storage::storage::abi::base::CColPred>().as_ref(),
            n,
            cx.as_ref(),
        )
        .cast()
    },
    sift_derived_list_mvcc_ok: |dlp, snap| unsafe {
        crate::f2::preagg::lookup::orch::sift_derived_list_mvcc_ok(&*dlp.cast(), &*snap)
    },
    sift_derived_list_unlock: |dlp| unsafe { crate::f2::preagg::lookup::orch::sift_derived_list_unlock(&*dlp.cast()) },
};
pub fn register() {
    register_host(&TABLE);
}
