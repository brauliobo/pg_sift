use sift_pg_f2_storage::host::F2Host;
pub(super) const F2_HOST: F2Host = F2Host {
    sift_rs_gpu_f2_drop_priv: crate::col::f2::gpu_plan_ops::sift_rs_gpu_f2_drop_priv,
    sift_f2_kll_add_col: crate::col::f2::kll::sift_f2_kll_add_col,
    sift_f2_kll_add_granule: crate::col::f2::kll::sift_f2_kll_add_granule,
    sift_f2_kll_add_section: crate::col::f2::kll::sift_f2_kll_add_section,
    sift_f2_kll_begin: crate::col::f2::kll::sift_f2_kll_begin,
    sift_f2_kll_free: crate::col::f2::kll::sift_f2_kll_free,
    sift_f2_kll_load: crate::col::f2::kll::sift_f2_kll_load,
    sift_f2_kll_merge_col: crate::col::f2::kll::sift_f2_kll_merge_col,
    sift_f2_kll_type_ok: crate::col::f2::kll::sift_f2_kll_type_ok,
    sift_rs_f2_kll_add_section: crate::col::f2::kll::sift_rs_f2_kll_add_section,
    sift_rs_f2_kll_begin: crate::col::f2::kll::sift_rs_f2_kll_begin,
    sift_rs_f2_kll_load: crate::col::f2::kll::sift_rs_f2_kll_load,
    sift_rs_f2_kll_merge_part: crate::col::f2::kll::sift_rs_f2_kll_merge_part,
    sift_rs_approx_quantile: crate::col::f2::kll_sql::sift_rs_approx_quantile,
    sift_f2_prefetch_spans: crate::col::f2::prefetch::sift_f2_prefetch_spans,
};
