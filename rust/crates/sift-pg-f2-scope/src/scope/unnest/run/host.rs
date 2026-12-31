pub(crate) use crate::f2::scope::leaf::unnest_expr::{
    u_pg_doc_payload, u_pg_estate_open, u_pg_free_exec, u_pg_json_arr_len, u_pg_json_exc, u_pg_kexpr_open,
    u_pg_kexpr_var, u_pg_member_meta, u_pg_pgexpr_derive, u_pg_prep_in_estate, u_pg_row_tests_eval,
    u_pg_row_tests_open, u_pg_scope_row_wanted,
};
pub(crate) use crate::f2::scope::leaf::unnest_pairs::t_pg_node_pred;
pub(crate) use crate::f2::scope::leaf::unnest_plan::{
    u_pg_bq_filter, u_pg_bq_open, u_pg_clause_bind, u_pg_const_extract, u_pg_datum_copy, u_pg_elem_col_vec,
    u_pg_elem_eval, u_pg_elem_eval_open, u_pg_float_overflow, u_pg_globals, u_pg_heap_attno, u_pg_host_leaves,
    u_pg_map_begin, u_pg_map_end, u_pg_mcxt_ctx, u_pg_node_unpack, u_pg_pair_buf_op, u_pg_pdel_lookup,
    u_pg_phase_visit, u_pg_pipe_sink, u_pg_spec_vatt_col, u_pg_star_attach, u_pg_star_scan_keys, u_pg_type_meta,
    u_pg_un_emit_op, u_pg_un_month_col, u_pg_un_pairs_new, u_pg_un_setup, u_pg_vet_begin, u_pg_zone_tests,
};
pub(crate) use crate::f2::scope::leaf::unnest_scan::{
    sift_f2agg_unnest_qual, u_pg_array_len, u_pg_array_values, u_pg_att_map, u_pg_commutator, u_pg_elem_leaf_pred,
    u_pg_elem_pushes, u_pg_emit_late, u_pg_err_rethrow, u_pg_eval_rhs, u_pg_get_opcode, u_pg_gsink_finish,
    u_pg_heap_late_keep, u_pg_heap_next, u_pg_heap_open, u_pg_heap_val, u_pg_key_value_text, u_pg_make_array,
    u_pg_op_strategy, u_pg_par_plan_scan, u_pg_par_setup, u_pg_pipe_gated, u_pg_recfn_values, u_pg_rel_desc,
    u_pg_rel_meta, u_pg_row_test_one, u_pg_text_strategy, u_pg_try_col_read, u_pg_where_estate,
};
use crate::f2::scope::unnest::run::abi::CSiftAggCol;
pub(crate) use crate::host::sift_agg_pgexpr_item;
pub use crate::host::{sift_r3_pg_list_len, sift_r3_pg_list_nth};
use crate::shared::{CSiftAggBudget, CSiftAggSpec};
use core::ffi::{c_int, c_void};
use sift_abi::HostMemCtx;
unsafe extern "C" {
    pub fn MemoryContextResetOnly(cx: *mut HostMemCtx);
    pub fn sift_agg_vet_end(v: *mut sift_abi::handles::SiftAggVet);
}
pub use crate::abi::externs::MemoryContextDelete;
pub use crate::host::sift_agg_unnest_path_bounds;
pub use crate::host::sift_r3_pg_list_append_in;
pub use crate::host::sift_text_bytes_equal;
pub use crate::host::{sift_agg_elem_eval_cols, sift_agg_elem_eval_pg, sift_f2_agg_dict_resolve_cached};
pub use crate::host::{sift_agg_elem_null_cast_raises, sift_agg_key_generic, sift_agg_key_takes_nan};
pub use crate::host::{
    sift_agg_genkeys_bytes, sift_agg_gsink_emit, sift_agg_pgexpr_vec_type, sift_agg_pin_fold_words,
    sift_agg_scope_router, sift_agg_star_add_key_filters, sift_agg_star_joins_none, sift_agg_star_scan_end,
    sift_agg_vec_of_gen, sift_f2_def_top_key, sift_par_unnest_batch, sift_shred_held_int, sift_un_late_row_gate,
    sift_un_pair_buf_free,
};
pub use crate::pg::externs::{FreeErrorData, MemoryContextReset, sift_f2agg_mcxt_create};
pub(crate) use sift_pg_agg_exec::abi::entry::sift_agg_group_fold_rec;
#[inline]
fn budget_apply(b: Option<&mut CSiftAggBudget>, comp: c_int, bytes: u64, check_cap: bool) -> bool {
    let Some(b) = b else {
        return true;
    };
    if bytes == 0 {
        return true;
    }
    let br = &mut *b;
    if check_cap && br.total != u64::MAX && (bytes > br.total || br.reserved > br.total - bytes) {
        return false;
    }
    let idx = comp as usize;
    br.comp_cur[idx] += bytes;
    br.reserved += bytes;
    br.comp_peak[idx] = br.comp_peak[idx].max(br.comp_cur[idx]);
    br.peak_total = br.peak_total.max(br.reserved);
    true
}
#[inline]
pub fn sift_agg_budget_try_reserve(b: Option<&mut CSiftAggBudget>, kind: c_int, bytes: u64) -> bool {
    budget_apply(b, kind, bytes, true)
}
#[inline]
pub fn sift_agg_budget_reserve_force(b: Option<&mut CSiftAggBudget>, kind: c_int, bytes: u64) {
    let _ = budget_apply(b, kind, bytes, false);
}
#[inline]
pub unsafe fn sift_agg_budget_release(b: *mut c_void, kind: c_int, bytes: u64) {
    if !b.is_null() && bytes > 0 {
        let br = unsafe { &mut *b.cast::<CSiftAggBudget>() };
        let idx = kind as usize;
        let dec = bytes.min(br.comp_cur[idx]);
        br.comp_cur[idx] -= dec;
        br.reserved = br.reserved.saturating_sub(dec);
    }
}
#[inline]
pub unsafe fn sift_agg_member_col(spec: *const CSiftAggSpec, attno: c_int) -> CSiftAggCol {
    unsafe { u_pg_spec_vatt_col(spec, attno, 0, 0) }
}
#[inline]
pub unsafe fn sift_agg_spec_vatt_col(spec: *const CSiftAggSpec, attno: c_int, typid: u32, scale: c_int) -> CSiftAggCol {
    unsafe { u_pg_spec_vatt_col(spec, attno, typid, scale) }
}
