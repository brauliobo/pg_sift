use core::ffi::c_int;
pub use sift_scope_plan::predicate_map::{filter_num_map, filter_op_of, filter_pred_kind};

pub extern "C" fn sift_agg_numeric_typmod_scale(typmod: i32) -> c_int {
    sift_scope_plan::predicate_map::numeric_typmod_scale(typmod)
}
