#[unsafe(no_mangle)]
pub static sift_vtbl_f2_storage_kern: sift_pg_base::FnTable<2> = sift_pg_base::FnTable([
    crate::storage::codec::kern::sift_cc_kernels_for as *const (),
    crate::storage::codec::kern::sift_cc_kernels_init as *const (),
]);
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_storage_host: sift_pg_base::FnTable<15> = sift_pg_base::FnTable([
    crate::storage::codec::cfilt::simd::sift_cf_simd_for as *const (),
    crate::storage::meta::stats::sift_col_stats_size as *const (),
    crate::storage::meta::daymask::sift_daymask_begin as *const (),
    crate::storage::meta::key_plan::sift_key_plan_build as *const (),
    crate::storage::meta::key_plan_probe::sift_key_plan_row_bound as *const (),
    crate::storage::meta::mstats_build::sift_mstats_add_int as *const (),
    crate::storage::meta::mstats::sift_mstats_col_get as *const (),
    crate::storage::meta::mstats::sift_mstats_col_hist as *const (),
    crate::storage::meta::mstats::sift_mstats_col_mcvs as *const (),
    crate::storage::meta::mstats_build::sift_mstats_merge as *const (),
    crate::storage::meta::planner_math::sift_scan_cost_of as *const (),
    crate::storage::meta::planner_math::sift_scattered_in_hit as *const (),
    crate::storage::codec::shred_spec::sift_shred_spec_deparse as *const (),
    crate::storage::tier::obj::sift_tier_ref_key as *const (),
    crate::storage::cube::fit::sift_tstride_read as *const (),
]);
