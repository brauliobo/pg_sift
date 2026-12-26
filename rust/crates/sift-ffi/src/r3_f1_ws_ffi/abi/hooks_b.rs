use super::*;
use sift_abi::ffi::CItemPointerData;

#[allow(dead_code)]
unsafe extern "C" {
    pub fn sift_shred_held_int(pay: *const c_char, len: u32, num: *mut i64) -> bool;
}

pub(crate) use crate::r3_f1_ws_ffi::b3_hooks_a2::{
    r3_a_agg_in_vec_fill, r3_a_agg_json_exc_raise_try, r3_a_agg_json_exc_read_try,
    r3_a_agg_json_float_int, r3_a_att_opfamily_try, r3_a_col_rel_first_att,
    r3_a_collation_is_det_try, r3_a_const_val, r3_a_cstring_to_text_datum_try, r3_a_cube_offer_try,
    r3_a_deconstruct_text_array_try, r3_a_delta_changes_try, r3_a_delta_close_try,
    r3_a_delta_next_try, r3_a_delta_open_try, r3_a_expr_type_try, r3_a_expr_var_attno,
    r3_a_f1_close_pg_try, r3_a_f1_found_leaf_try, r3_a_f1_idx_reader_ptr, r3_a_f1_init_source_base,
    r3_a_f1_open_estate, r3_a_f1_owns_rel_try, r3_a_f1_rel_close_try, r3_a_f1_rel_open_try,
    r3_a_f1_tbl_reader_ptr, r3_a_f4_datum, r3_a_f8_datum, r3_a_f8_exact_int, r3_a_get_attname_try,
    r3_a_get_base_type_try, r3_a_get_typlenbyval_try, r3_a_get_typtype_try,
    r3_a_jsonb_key_leaf_try, r3_a_list_last_str, r3_a_list_length, r3_a_list_nth,
    r3_a_list_path_prefix_eq_try, r3_a_member_payload_try, r3_a_numeric_datum_try,
    r3_a_open_reader_key_range_try, r3_a_par_end_try, r3_a_par_morsel_begin_try,
    r3_a_par_morsel_try, r3_a_par_unmatched_try, r3_a_rd_begin_try, r3_a_rd_close_try,
    r3_a_rd_elems, r3_a_rd_filter_types_try, r3_a_rd_has_zone, r3_a_rd_layout_try,
    r3_a_rd_next_try, r3_a_rd_open_try, r3_a_rd_pruned_try, r3_a_rd_read_try, r3_a_rd_select,
    r3_a_rd_split_try, r3_a_rd_stats_try, r3_a_rd_super, r3_a_rd_tids_try, r3_a_rd_vet_needed_try,
    r3_a_rd_view_export_try, r3_a_rd_view_size, r3_a_rd_zone_try, r3_a_shape_qual_try,
    r3_a_src_bridge_unit_try, r3_a_src_fetch_row_try, r3_a_src_fill_docs_try,
    r3_a_src_filter_key_try, r3_a_src_filter_types_try, r3_a_src_open_mid_try,
    r3_a_src_open_post_try, r3_a_src_open_pre_try, r3_a_src_put_f8_int_try,
    r3_a_src_put_num_match_try, r3_a_src_read_presence_try, r3_a_src_read_types_try,
    r3_a_src_text_pass_try, r3_a_src_tid_narrow_try, r3_a_star_attr_pushes_try,
    r3_a_store_ops_register, r3_a_table_relation_size_try, r3_a_text_datum_cstring_try,
    r3_a_text_datum_slice_try, r3_a_vexpr_filter_try, r3_a_zone_bind_quals,
    r3_a_zone_compile_quals_try, r3_a_zone_fold_run_try, r3_a_zone_scan_arms_try,
    r3_a_zone_scankey_quals_try, r3_a_zone_table_quals,
};

/// Direct Rust calls replacing former `store_ops_pg.c` pure C bounces.
///
/// # Safety
/// Caller upholds `sift_unnest_float_int` pointer contracts.
#[inline]
pub unsafe fn r3_a_unnest_float_int(bits: c_int, f: f64, out: *mut i64) -> bool {
    // SAFETY: caller upholds `sift_unnest_float_int` contract.
    unsafe { crate::agg2_planner_ffi::unnest_core::sift_unnest_float_int(bits, f, out) }
}
/// # Safety
/// Caller upholds `sift_arr_img_open` pointer contracts.
#[inline]
pub unsafe fn r3_a_arr_img_open(a: *mut SiftArrImg, kind: u32, p: *const u8, len: u32) -> bool {
    // SAFETY: caller upholds `sift_arr_img_open` contract.
    unsafe { crate::am_table_ffi::col_api::sift_arr_img_open(a.cast(), kind, p, len) }
}
/// # Safety
/// Caller upholds `sift_arr_img_next` pointer contracts.
#[inline]
pub unsafe fn r3_a_arr_img_next(
    a: *mut SiftArrImg,
    ep: *mut *const u8,
    elen: *mut u32,
    v: *mut i64,
) -> c_int {
    // SAFETY: caller upholds `sift_arr_img_next` contract.
    unsafe { crate::am_table_ffi::col_api::sift_arr_img_next(a.cast(), ep, elen, v) as c_int }
}
/// # Safety
/// `sift_col_type_of_oid` is a pure OID classifier.
#[inline]
pub unsafe fn r3_a_col_type_of_oid(typid: u32) -> u8 {
    crate::flip7_core_root::col_types::sift_col_type_of_oid(typid)
}
