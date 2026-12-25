//! Rust qual-pipeline driver for `r3_apc_ffi::s1_qual`, backed by `#![forbid(unsafe_code)]`
//! `sift_col_am::qual_pipeline` and shared `sift_agg_pg_host_op`.

pub(crate) use sift_col_am::qual_pipeline::{
    QualPipeHost, run_bq_open, run_plan_optional, run_specialize_optional, run_split_quals,
};

use sift_host::SiftError;

use super::host_cb::pg_slice;

/// PG `List` of `items`; an empty slice is `NIL` without a host call.
pub(crate) fn pg_list(items: &[u64]) -> Result<u64, SiftError> {
    if items.is_empty() {
        Ok(0)
    } else {
        pg_slice(1, 0, 0, 0, items, &[])
    }
}
