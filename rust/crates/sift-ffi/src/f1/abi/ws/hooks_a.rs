pub use super::hooks_a_direct::*;
use super::*;
pub use crate::flip5_agg_exec::sift_host_current_mcxt;
pub use crate::r3_aex_ffi::{sift_r3_mcxt_delete, sift_r3_mcxt_reset, sift_r3_mcxt_switch};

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

pub(crate) use crate::f1::leaf::b3_hooks_a::{
    r3_a_allocset_create, r3_a_col_att_expr_try, r3_a_col_index_meta_try, r3_a_col_maint_tick_try,
    r3_a_col_scan_note_try, r3_a_col_unit_bridge_may_try, r3_a_col_unit_split_try,
    r3_a_col_view_export_try, r3_a_colw_alts_try, r3_a_crun_head_info, r3_a_cseg_meta,
    r3_a_ctest_make_try, r3_a_datum_values_try, r3_a_def_arrlen_head, r3_a_def_arrlen_lane,
    r3_a_def_is_image, r3_a_def_is_wide, r3_a_def_lane_tested, r3_a_def_shape, r3_a_def_typid_try,
    r3_a_def_value_lanes, r3_a_dict_full_cb, r3_a_index_meta_copy_try, r3_a_interval_lanes_try,
    r3_a_inval_counter, r3_a_lanes_interval_try, r3_a_list_append_ptr_try,
    r3_a_list_append_str_try, r3_a_num_class_try, r3_a_numeric_image_try,
    r3_a_numeric_wide_key_try, r3_a_rd_nsb_try, r3_a_rel_tuples, r3_a_shape_apply_try,
    r3_a_shape_test_try, r3_a_srcdict_get_try, r3_a_srcfold_bounds_try, r3_a_srcfold_range_try,
    r3_a_srczone_preds_try, r3_a_text_numeric_try, r3_a_tupdesc_attname, r3_a_unit_exact_try,
    r3_a_unit_net_rows_try, r3_a_w128_to_decimal,
};

#[inline]
pub unsafe fn r3_a_rel_oid(rel: *const c_void) -> u32 {
    unsafe { crate::r3_col_ffi::pg_prim::sift_cpg_rel_oid(rel.cast_mut()) }
}
