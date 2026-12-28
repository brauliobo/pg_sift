#[unsafe(no_mangle)]
pub static sift_vtbl_agg_plan_host: sift_pg_base::FnTable<11> = sift_pg_base::FnTable([
    crate::plan::order::tdigest::sift_tdigest_add as *const (),
    crate::plan::order::tdigest::sift_tdigest_add_batch_f64 as *const (),
    crate::plan::order::tdigest::sift_tdigest_count as *const (),
    crate::plan::order::tdigest::sift_tdigest_decode as *const (),
    crate::plan::order::tdigest::sift_tdigest_disc as *const (),
    crate::plan::order::tdigest::sift_tdigest_encode as *const (),
    crate::plan::order::tdigest::sift_tdigest_encoded_size as *const (),
    crate::plan::order::tdigest::sift_tdigest_free as *const (),
    crate::plan::order::tdigest::sift_tdigest_init as *const (),
    crate::plan::order::tdigest::sift_tdigest_merge as *const (),
    crate::plan::order::tdigest::sift_tdigest_quantile as *const (),
]);
