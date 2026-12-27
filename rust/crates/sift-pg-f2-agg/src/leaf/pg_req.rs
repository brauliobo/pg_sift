//! Shared `SiftF2AsPgReq` request struct, C leaf dispatch imports (`sift_f2as_pg_op`
//! and the PostgreSQL leaves), pointer-offset helpers, and C->Rust callback router
//! for `r3_f2as_ffi`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

pub use sift_pg_f2_storage::host::SiftF2AsPgReq;

unsafe extern "C" {
    pub(crate) fn sift_f2as_pg_op(
        op: u32,
        r: *mut SiftF2AsPgReq,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_f2as_tuple_desc(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_tuple_entry(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_tuple_finalize(
        r: *mut SiftF2AsPgReq,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_f2as_slot_create(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_slot_drop(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_slot_action(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_slot_copy(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_slot_attr(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_tuple_form(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_tuple_free(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_slot_info(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_attr_info(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_sort_begin(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_sort_put(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_sort_get(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_sort_action(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_index_scan(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_ioss_take(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_snapshot(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_interrupts(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_visibility(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_stat_add(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_scan_stat(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_scan_gate(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_costs(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_index_cost(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_scan_count(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_scan_collect(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(crate) fn sift_f2as_emit_tid(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_scan_append(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_scan_plan(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_scan_bound(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_select_entry(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(crate) fn sift_f2as_entry_time(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_part_time(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_part_overlap(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(crate) fn sift_f2as_part_wanted(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_slab_wanted(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_bounds_wanted(
        r: *mut SiftF2AsPgReq,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_f2as_key_set(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_key_union(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_time_window(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_key_plan(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_rel_key_spec(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(crate) fn sift_f2as_row_bound(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_build_keys(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_order_matches(
        r: *mut SiftF2AsPgReq,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_f2as_drain(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_compile_preds(
        r: *mut SiftF2AsPgReq,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_f2as_scan_slab(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_scan_span(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_open_slot(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_note_parts(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_invalidate(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_scan_preds(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_values_datum(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(crate) fn sift_f2as_numeric_exception(
        r: *mut SiftF2AsPgReq,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_f2as_key_numeric(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_numeric_leaf(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(crate) fn sift_f2as_numeric_bounds(
        r: *mut SiftF2AsPgReq,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_f2as_bare_datum(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_jsonb_datum(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_text_datum(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_detoast(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_copy_datum(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_fetch_attr(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_scalar_datum(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(crate) fn sift_f2as_array_info(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_array_make(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_key_value(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_numeric_datum(
        r: *mut SiftF2AsPgReq,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_f2as_type_oid(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_strategy(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_op_properties(
        r: *mut SiftF2AsPgReq,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_f2as_family_member(
        r: *mut SiftF2AsPgReq,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_f2as_type_cache(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_type_layout(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_private_strategy(
        r: *mut SiftF2AsPgReq,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_f2as_comparable(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_attr_type(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_attr_number(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_catalog_name(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(crate) fn sift_f2as_col_type(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_node_info(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_rel_info(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_index_info(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_planner_keys(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(crate) fn sift_f2as_path_key(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_restriction(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_string_value(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(crate) fn sift_f2as_limits(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_make_var(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_null_test(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_relabel(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_make_const(
        typ: u32,
        coll: u32,
        len: c_int,
        value: u64,
        byval: bool,
        err: *mut SiftErrBuf,
    ) -> *mut c_void;
    pub(crate) fn sift_f2as_op_clause(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_bool_not(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_scalar_array(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(crate) fn sift_f2as_implied(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_immutable(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_estimate(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_varattnos(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_mutate(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_init_expr(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_eval_expr(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_create_context(
        r: *mut SiftF2AsPgReq,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_f2as_reset_context(
        r: *mut SiftF2AsPgReq,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_f2as_set_param(pli: *mut c_void, value: u64);
    pub(crate) fn sift_f2as_shape_test(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_zone_empty(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_card_view(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_init_input(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_time_bound(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_eval_const(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_json_member(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_member_col(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_json_keys(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_col_preds(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_or_consts(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_parse_scope(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_schema_create(
        r: *mut SiftF2AsPgReq,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_f2as_policy(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_kll(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_skip_decl(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_proj_columns(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(crate) fn sift_f2as_part_spec(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_row_dead(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_read_open(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_cursor_open(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_cursor_next(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_cursor_seek(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_cursor_close(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(crate) fn sift_f2as_seek_prepare(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(crate) fn sift_f2as_proj_choose(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_served_gens(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_derived_spec(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(crate) fn sift_f2as_derived_ready(
        r: *mut SiftF2AsPgReq,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_f2as_note_unusable(
        r: *mut SiftF2AsPgReq,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_f2as_quarantine_guard(
        r: *mut SiftF2AsPgReq,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_f2as_derived_base(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(crate) fn sift_f2as_horizon_guard(
        r: *mut SiftF2AsPgReq,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_f2as_refuse_candidate(
        r: *mut SiftF2AsPgReq,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_f2as_quarantine_planned(
        r: *mut SiftF2AsPgReq,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_f2as_quarantined(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_explain(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_advice(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_prune(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_answered(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_raise_error(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_corrupt(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_invariant(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_filter_action(
        r: *mut SiftF2AsPgReq,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_f2as_invoke(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_recheck(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_vet(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_consume(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_sink(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_compare(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_lookup(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_unit(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_row(r: *mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f2as_pg_phase(which: c_int);
}

#[inline]
pub(crate) unsafe fn f2_op_err(op: u32, r: &mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_f2as_pg_op(op, r, err) }
}

pub(crate) use crate::leaf::pg_leaf::rd_off;

#[inline]
pub(crate) unsafe fn wr_off<T>(base: *mut c_void, off: usize, val: T) {
    unsafe { ptr::write(base.cast::<u8>().add(off).cast::<T>(), val) };
}

#[inline]
pub(crate) unsafe fn ptr_off(base: *const c_void, off: usize) -> *const c_void {
    unsafe { base.cast::<u8>().add(off).cast::<c_void>() }
}

#[inline]
pub(crate) unsafe fn ptr_off_mut(base: *mut c_void, off: usize) -> *mut c_void {
    unsafe { base.cast::<u8>().add(off).cast::<c_void>() }
}

pub(crate) unsafe fn cbs_main() -> [*mut c_void; 12] {
    let mut r = SiftF2AsPgReq::default();
    let mut eb = SiftErrBuf::zeroed();
    r.i32s[0] = 4;
    let _ = unsafe { f2_op_err(2, &mut r, &mut eb) };
    r.p
}

pub(crate) unsafe fn cbs_main2() -> [*mut c_void; 12] {
    let mut r = SiftF2AsPgReq::default();
    let mut eb = SiftErrBuf::zeroed();
    r.i32s[0] = 5;
    let _ = unsafe { f2_op_err(2, &mut r, &mut eb) };
    r.p
}

pub(crate) unsafe fn cbs_ext() -> SiftF2AsPgReq {
    let mut r = SiftF2AsPgReq::default();
    let mut eb = SiftErrBuf::zeroed();

    let _ = unsafe { sift_f2as_costs(&mut r, &mut eb) };
    r
}

pub(crate) unsafe fn f2_palloc_in(
    cx: *mut c_void,
    bytes: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut r = SiftF2AsPgReq::default();
    r.i32s[0] = 2;
    r.p[0] = cx;
    r.u64s[0] = bytes.max(1) as u64;
    r.b[0] = zero;
    let _ = unsafe { f2_op_err(0, &mut r, err) };
    r.p[1]
}

pub(crate) unsafe fn f2_palloc_aligned(
    cx: *mut c_void,
    bytes: usize,
    align: usize,
    flags: u32,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut r = SiftF2AsPgReq::default();
    r.i32s[0] = 3;
    r.p[0] = cx;
    r.u64s[0] = bytes.max(1) as u64;
    r.u64s[1] = align as u64;
    r.u32s[0] = flags;
    let _ = unsafe { f2_op_err(0, &mut r, err) };
    r.p[1]
}

pub(crate) unsafe fn f2_mcxt_switch(cx: *mut c_void) -> *mut c_void {
    let mut r = SiftF2AsPgReq::default();
    let mut eb = SiftErrBuf::zeroed();
    r.i32s[0] = 0;
    r.p[0] = cx;
    let _ = unsafe { f2_op_err(0, &mut r, &mut eb) };
    r.p[1]
}

pub(crate) unsafe fn f2_cur_mcxt() -> *mut c_void {
    let mut r = SiftF2AsPgReq::default();
    let mut eb = SiftErrBuf::zeroed();
    r.i32s[0] = 9;
    let _ = unsafe { f2_op_err(0, &mut r, &mut eb) };
    r.p[0]
}

pub(crate) unsafe fn f2_mcxt_create(
    kind: i32,
    parent: *mut c_void,
    name: &'static core::ffi::CStr,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut r = SiftF2AsPgReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = kind;
    r.p[0] = parent;
    r.p[1] = name.as_ptr().cast_mut().cast();
    let _ = unsafe { f2_op_err(0, &mut r, err) };
    r.p[2]
}

/* ---- Compact typed request helpers (avoid repetitive SiftF2AsPgReq boilerplate) ---- */

#[inline]
pub(crate) unsafe fn f2_op1(
    op: u32,
    sub: i32,
    p0: *mut c_void,
    err: *mut SiftErrBuf,
) -> (SiftStatus, SiftF2AsPgReq) {
    let mut r = SiftF2AsPgReq::default();
    r.i32s[0] = sub;
    r.p[0] = p0;
    let st = unsafe { f2_op_err(op, &mut r, err) };
    (st, r)
}

#[inline]
pub(crate) unsafe fn f2_ext1(
    leaf: unsafe extern "C" fn(*mut SiftF2AsPgReq, *mut SiftErrBuf) -> SiftStatus,
    p0: *mut c_void,
    err: *mut SiftErrBuf,
) -> (SiftStatus, SiftF2AsPgReq) {
    let mut r = SiftF2AsPgReq::default();
    r.p[0] = p0;
    let st = unsafe { leaf(&mut r, err) };
    (st, r)
}

#[inline]
pub(crate) unsafe fn f2_rel_open(
    kind: i32,
    oid: u32,
    lock: i32,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut r = SiftF2AsPgReq::default();
    r.i32s[0] = 0;
    r.i32s[1] = lock;
    r.i32s[2] = kind;
    r.u32s[0] = oid;
    if unsafe { f2_op_err(2, &mut r, err) } == SiftStatus::Ok {
        r.p[0]
    } else {
        ptr::null_mut()
    }
}

#[inline]
pub(crate) unsafe fn f2_rel_close(
    kind: i32,
    rel: *mut c_void,
    lock: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2AsPgReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = lock;
    r.i32s[2] = kind;
    r.p[0] = rel;
    unsafe { f2_op_err(2, &mut r, err) }
}

#[inline]
pub unsafe fn f2_rel_fields(
    rel: *mut c_void,
    with_blks: bool,
    err: *mut SiftErrBuf,
) -> (SiftStatus, SiftF2AsPgReq) {
    let mut r = SiftF2AsPgReq::default();
    r.i32s[0] = 3;
    r.b[0] = with_blks;
    r.p[0] = rel;
    let st = unsafe { f2_op_err(2, &mut r, err) };
    (st, r)
}

#[inline]
pub(crate) unsafe fn f2_attr_info(
    td: *mut c_void,
    idx: c_int,
    err: *mut SiftErrBuf,
) -> (SiftStatus, SiftF2AsPgReq) {
    let mut r = SiftF2AsPgReq::default();

    r.i32s[1] = idx;
    r.p[0] = td;
    let st = unsafe { sift_f2as_attr_info(&mut r, err) };
    (st, r)
}

#[inline]
pub(crate) unsafe fn f2_slot_op(slot: *mut c_void, sub: i32, err: *mut SiftErrBuf) -> SiftStatus {
    let mut r = SiftF2AsPgReq::default();

    r.i32s[1] = sub;
    r.p[0] = slot;
    unsafe { sift_f2as_slot_action(&mut r, err) }
}

#[inline]
pub(crate) unsafe fn f2_type_oid(sub: i32, u0: u32, p0: *mut c_void, err: *mut SiftErrBuf) -> u32 {
    let mut r = SiftF2AsPgReq::default();

    r.i32s[1] = sub;
    r.u32s[0] = u0;
    r.p[0] = p0;
    let _ = unsafe { sift_f2as_type_oid(&mut r, err) };
    r.u32s[1]
}

#[inline]
pub(crate) unsafe fn f2_op_strat(opno: u32, opf: u32, err: *mut SiftErrBuf) -> c_int {
    let mut r = SiftF2AsPgReq::default();

    r.u32s[0] = opno;
    r.u32s[1] = opf;
    let _ = unsafe { sift_f2as_strategy(&mut r, err) };
    r.i32s[1]
}

#[inline]
pub(crate) unsafe fn f2_cat_name(
    sub: i32,
    u0: u32,
    i2: c_int,
    p0: *mut c_void,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut r = SiftF2AsPgReq::default();

    r.i32s[1] = sub;
    r.u32s[0] = u0;
    r.i32s[2] = i2;
    r.p[0] = p0;
    let _ = unsafe { sift_f2as_catalog_name(&mut r, err) };
    r.p[1]
}

#[inline]
pub(crate) unsafe fn f2_open_and_op3(
    oid: u32,
    sub: i32,
    err: *mut SiftErrBuf,
) -> Option<(*mut c_void, *mut c_void)> {
    let rel = unsafe { f2_rel_open(0, oid, 1, err) };
    if rel.is_null() {
        return None;
    }
    let (st, r) = unsafe { f2_op1(3, sub, rel, err) };
    if st != SiftStatus::Ok {
        return None;
    }
    Some((rel, r.p[1]))
}

#[inline]
pub(crate) unsafe fn f2_err_msg(
    code: i32,
    msg: &std::ffi::CStr,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut er = SiftF2AsPgReq::default()
        .i(1, code)
        .p(0, msg.as_ptr().cast_mut().cast());
    unsafe { sift_f2as_raise_error(&mut er, err) }
}

pub(crate) unsafe fn f2_pstrdup(
    cx: *mut c_void,
    s: *const c_void,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut r = SiftF2AsPgReq::default();
    r.i32s[0] = 8;
    r.p[0] = cx;
    r.p[2] = s.cast_mut();
    let _ = unsafe { f2_op_err(0, &mut r, err) };
    r.p[1]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_cb_dispatch(
    id: u32,
    a: *mut c_void,
    b: *mut c_void,
    c: *mut c_void,
    d: *mut c_void,
    u: u64,
) {
    unsafe {
        match id {
            0 => crate::proj::host::f2as_excl_rest_sink_rs(a, b),
            1 => crate::preagg::ord::f2as_hybrid_sink_rs(a, b),
            2 => {
                crate::proj::host::f2as_excl_store_unit_rs(a, b, c, d, u as usize as *const c_void)
            }
            3 => crate::preagg::ord::f2as_ord_release_rs(a),
            4 => crate::preagg::ord::f2as_pin_slot_release_rs(a),
            5 => crate::preagg::ord::f2as_table_par_done_rs(a),
            6 => crate::preagg::ord::f2as_sort_put_key_rs(a, u),
            7 => crate::proj::qual_store::f2as_proj_pick_cb_rs(a),
            8 => crate::proj::qual_store::f2as_proj_src_cb_rs(a),
            _ => {}
        }
    }
}
