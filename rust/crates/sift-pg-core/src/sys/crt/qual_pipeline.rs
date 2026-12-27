use super::host_cb::pg_node_list;
pub use sift_col_am::qual_pipeline::{
    QualPipeHost, run_bq_open, run_plan_optional, run_specialize_optional, run_split_quals,
};
use sift_host::SiftError;
pub fn pg_list(items: &[u64]) -> Result<u64, SiftError> {
    if items.is_empty() {
        Ok(0)
    } else {
        pg_node_list(items, false)
    }
}
