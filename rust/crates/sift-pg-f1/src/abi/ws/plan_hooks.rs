pub use super::column_hooks::*;
use super::*;
pub use crate::execution_kernels::{sift_r3_mcxt_delete, sift_r3_mcxt_reset, sift_r3_mcxt_switch};
pub use sift_pg_agg_exec::sift_host_current_mcxt;

pub use crate::col::fold_driver::{sift_srcfold_nranges, sift_srcfold_nsets};

#[inline]
pub unsafe fn sift_col_plan_memo(plan_out: *mut u64) -> *mut HostMemCtx {
    // SAFETY: forwarded to `col::am::tramps_c::sift_col_plan_memo`.
    unsafe { crate::col::am::tramps_c::sift_col_plan_memo(plan_out).cast() }
}

#[inline]
pub unsafe fn sift_scope_time_leaf(cols: *const SiftColDef, ncols: c_int) -> c_int {
    // SAFETY: forwarded to `col::scope::tramps::sift_scope_time_leaf`.
    unsafe { crate::col::scope::tramps::sift_scope_time_leaf(cols.cast(), ncols) }
}

pub(crate) use crate::leaf::reader_hooks::{
    allocset_create, col_att_expr_try, col_index_meta_try, col_maint_tick_try, col_scan_note_try,
    col_unit_bridge_may_try, col_unit_split_try, col_view_export_try, colw_alts_try,
    crun_head_info, cseg_meta, ctest_make_try, datum_values_try, def_arrlen_head, def_arrlen_lane,
    def_is_image, def_is_wide, def_lane_tested, def_shape, def_typid_try, def_value_lanes,
    dict_full_cb, index_meta_copy_try, interval_lanes_try, inval_counter, lanes_interval_try,
    list_append_ptr_try, list_append_str_try, num_class_try, numeric_image_try,
    numeric_wide_key_try, rd_nsb_try, rel_tuples, shape_apply_try, shape_test_try, srcdict_get_try,
    srcfold_bounds_try, srcfold_range_try, srczone_preds_try, text_numeric_try, tupdesc_attname,
    unit_net_rows_try, w128_to_decimal,
};
