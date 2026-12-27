use sift_pg_agg_exec::host::F1Hooks;
pub const F1: F1Hooks = F1Hooks {
    sift_col_decimal_to_w128: crate::f1::core::wide::sift_col_decimal_to_w128,
    #[cfg(feature = "host-pg")]
    sift_dir_free: |a0| unsafe { crate::f1::store::store_abi2::sift_dir_free(a0.cast()) },
};
