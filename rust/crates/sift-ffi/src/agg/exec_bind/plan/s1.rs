#[cfg(feature = "host-pg")]
use crate::agg::plan::s1::ast;
#[cfg(feature = "host-pg")]
use crate::agg::plan::s1::exec;
#[cfg(feature = "host-pg")]
use crate::agg::plan::s1::exports;
use sift_pg_agg_exec::host::PlanS1Hooks;
pub const PLAN_S1: PlanS1Hooks = PlanS1Hooks {
    #[cfg(feature = "host-pg")]
    sift_agg_clause_bind: exports::sift_agg_clause_bind,
    #[cfg(feature = "host-pg")]
    sift_agg_has_float_sum_avg: exports::sift_agg_has_float_sum_avg,
    #[cfg(feature = "host-pg")]
    sift_agg_pgexpr_derive: exports::sift_agg_pgexpr_derive,
    #[cfg(feature = "host-pg")]
    sift_agg_pgexpr_derive_begin: |a0, a1| unsafe {
        exports::sift_agg_pgexpr_derive_begin(a0.cast(), a1.cast())
    },
    #[cfg(feature = "host-pg")]
    sift_agg_pgexpr_derive_end: |a0, a1, a2, a3| unsafe {
        exports::sift_agg_pgexpr_derive_end(a0.cast(), a1.cast(), a2, a3.cast())
    },
    #[cfg(feature = "host-pg")]
    sift_agg_pgexpr_derive_row: |a0, a1, a2, a3, a4| unsafe {
        exports::sift_agg_pgexpr_derive_row(a0.cast(), a1.cast(), a2, a3.cast(), a4)
    },
    #[cfg(feature = "host-pg")]
    sift_agg_pgexpr_exec: exports::sift_agg_pgexpr_exec,
    #[cfg(feature = "host-pg")]
    sift_agg_pgexpr_open: exports::sift_agg_pgexpr_open,
    #[cfg(feature = "host-pg")]
    sift_agg_pgexpr_renumber: exports::sift_agg_pgexpr_renumber,
    #[cfg(feature = "host-pg")]
    sift_agg_pgexpr_reset_cache: exports::sift_agg_pgexpr_reset_cache,
    #[cfg(feature = "host-pg")]
    sift_agg_pgexpr_sourceless: exports::sift_agg_pgexpr_sourceless,
    #[cfg(feature = "host-pg")]
    sift_agg_pgexpr_vars: exports::sift_agg_pgexpr_vars,
    #[cfg(feature = "host-pg")]
    sift_agg_spec_expr_serial_why: |a0, a1| unsafe {
        exports::sift_agg_spec_expr_serial_why(a0, a1.cast())
    },
    #[cfg(feature = "host-pg")]
    sift_agg_spec_serial_why: exports::sift_agg_spec_serial_why,
    #[cfg(feature = "host-pg")]
    sift_vn_derive: |a0, a1, a2, a3, a4, a5| unsafe {
        exports::sift_vn_derive(a0.cast(), a1.cast(), a2.cast(), a3, a4.cast(), a5.cast())
    },
    #[cfg(feature = "host-pg")]
    s1_aggregate_checks: ast::aggregate_checks,
    #[cfg(feature = "host-pg")]
    s1_aggregate_properties: |a0| exec::aggregate_properties(a0.cast()),
    #[cfg(feature = "host-pg")]
    s1_aggregate_transition_state: |a0| exec::aggregate_transition_state(a0.cast()),
    #[cfg(feature = "host-pg")]
    s1_allocated: |a0, a1| exec::executor::allocated(a0.cast(), a1),
    #[cfg(feature = "host-pg")]
    s1_approx_vec_ok: |a0| exec::approx_vec_ok(a0.cast()),
    #[cfg(feature = "host-pg")]
    s1_ast_type_layout: ast::ast_type_layout,
    #[cfg(feature = "host-pg")]
    s1_ast_volatile: ast::ast_volatile,
    #[cfg(feature = "host-pg")]
    s1_begin_final_call: |a0, a1, a2| exec::begin_final_call(a0.cast(), a1.cast(), a2),
    #[cfg(feature = "host-pg")]
    s1_call_combine: |a0, a1, a2, a3, a4, a5| {
        exec::call_combine(a0.cast(), a1.cast(), a2, a3, a4, a5)
    },
    #[cfg(feature = "host-pg")]
    s1_call_final: |a0, a1, a2, a3| exec::call_final(a0.cast(), a1.cast(), a2, a3),
    #[cfg(feature = "host-pg")]
    s1_call_transition: |a0, a1, a2, a3| exec::call_transition(a0.cast(), a1.cast(), a2, a3),
    #[cfg(feature = "host-pg")]
    s1_clear_tuple: |a0| exec::executor::clear_tuple(a0.cast()),
    #[cfg(feature = "host-pg")]
    s1_context_alloc: |a0, a1| exec::executor::context_alloc(a0.cast(), a1).map(|p| p.cast()),
    #[cfg(feature = "host-pg")]
    s1_context_zero: |a0, a1| exec::executor::context_zero(a0.cast(), a1).map(|p| p.cast()),
    #[cfg(feature = "host-pg")]
    s1_copy_datum: exec::executor::copy_datum,
    #[cfg(feature = "host-pg")]
    s1_copy_transition_value: |a0, a1, a2| exec::copy_transition_value(a0.cast(), a1.cast(), a2),
    #[cfg(feature = "host-pg")]
    s1_datum_size: exec::executor::datum_size,
    #[cfg(feature = "host-pg")]
    s1_delete_context: |a0| exec::executor::delete_context(a0.cast()).map(|p| p.cast()),
    #[cfg(feature = "host-pg")]
    s1_deparse_planning: ast::deparse_planning,
    #[cfg(feature = "host-pg")]
    s1_deserialize_state: |a0, a1, a2| exec::deserialize_state(a0.cast(), a1.cast(), a2),
    #[cfg(feature = "host-pg")]
    s1_drop_slot: |a0| exec::executor::drop_slot(a0.cast()),
    #[cfg(feature = "host-pg")]
    s1_evaluate: |a0, a1| exec::executor::evaluate(a0.cast(), a1.cast()),
    #[cfg(feature = "host-pg")]
    s1_expanded: |a0| exec::expanded(a0.cast()),
    #[cfg(feature = "host-pg")]
    s1_expression_context: |a0| exec::executor::expression_context(a0.cast()).map(|p| p.cast()),
    #[cfg(feature = "host-pg")]
    s1_fake_agg_state: |a0| exec::fake_agg_state(a0.cast()),
    #[cfg(feature = "host-pg")]
    s1_finish_tuple_desc: |a0| exec::executor::finish_tuple_desc(a0.cast()),
    #[cfg(feature = "host-pg")]
    s1_fold_approx_row: |a0, a1, a2, a3| exec::fold_approx_row(a0.cast(), a1.cast(), a2, a3),
    #[cfg(feature = "host-pg")]
    s1_free: |a0| exec::executor::free(a0.cast()).map(|p| p.cast()),
    #[cfg(feature = "host-pg")]
    s1_free_expression_context: |a0| exec::executor::free_expression_context(a0.cast()),
    #[cfg(feature = "host-pg")]
    s1_generated_variables: ast::generated_variables,
    #[cfg(feature = "host-pg")]
    s1_grouping_set_count: |a0, a1| exec::grouping_set_count(a0.cast(), a1.cast()),
    #[cfg(feature = "host-pg")]
    s1_grouping_set_info: |a0, a1, a2| exec::grouping_set_info(a0.cast(), a1.cast(), a2),
    #[cfg(feature = "host-pg")]
    s1_init_attribute: |a0, a1, a2, a3, a4| {
        exec::executor::init_attribute(a0.cast(), a1, a2.cast(), a3, a4)
    },
    #[cfg(feature = "host-pg")]
    s1_init_attribute_collation: |a0, a1, a2| {
        exec::executor::init_attribute_collation(a0.cast(), a1, a2)
    },
    #[cfg(feature = "host-pg")]
    s1_init_expr: |a0, a1| exec::executor::init_expr(a0.cast(), a1.cast()).map(|p| p.cast()),
    #[cfg(feature = "host-pg")]
    s1_make_variable: ast::make_variable,
    #[cfg(feature = "host-pg")]
    s1_memory_settings: ast::memory_settings,
    #[cfg(feature = "host-pg")]
    s1_mode_finish: |a0, a1, a2, a3| exec::mode_finish(a0.cast(), a1.cast(), a2, a3),
    #[cfg(feature = "host-pg")]
    s1_mode_take: |a0, a1, a2| exec::mode_take(a0.cast(), a1.cast(), a2),
    #[cfg(feature = "host-pg")]
    s1_next_set_state: |a0, a1, a2, a3| exec::next_set_state(a0.cast(), a1.cast(), a2, a3),
    #[cfg(feature = "host-pg")]
    s1_open_generic_aggregate: |a0, a1, a2, a3| {
        exec::open_generic_aggregate(a0.cast(), a1.cast(), a2, a3)
    },
    #[cfg(feature = "host-pg")]
    s1_open_mode_table: |a0, a1, a2, a3| exec::open_mode_table(a0.cast(), a1.cast(), a2, a3),
    #[cfg(feature = "host-pg")]
    s1_osa_hold: |a0, a1| exec::osa_hold(a0.cast(), a1.cast()),
    #[cfg(feature = "host-pg")]
    s1_osa_put: |a0, a1, a2, a3| exec::osa_put(a0.cast(), a1, a2, a3),
    #[cfg(feature = "host-pg")]
    s1_osa_release: |a0| exec::osa_release(a0.cast()),
    #[cfg(feature = "host-pg")]
    s1_osa_takes: |a0, a1| exec::osa_takes(a0.cast(), a1.cast()),
    #[cfg(feature = "host-pg")]
    s1_plan_read_column: ast::plan_read_column,
    #[cfg(feature = "host-pg")]
    s1_record_function_dependency: ast::record_function_dependency,
    #[cfg(feature = "host-pg")]
    s1_reset_context: |a0| exec::executor::reset_context(a0.cast()).map(|p| p.cast()),
    #[cfg(feature = "host-pg")]
    s1_reset_expression_context: |a0| exec::executor::reset_expression_context(a0.cast()),
    #[cfg(feature = "host-pg")]
    s1_reset_mode_table: |a0| exec::reset_mode_table(a0.cast()),
    #[cfg(feature = "host-pg")]
    s1_serial_function_info: ast::serial_function_info,
    #[cfg(feature = "host-pg")]
    s1_serialize_state: |a0, a1, a2, a3| exec::serialize_state(a0.cast(), a1.cast(), a2, a3),
    #[cfg(feature = "host-pg")]
    s1_set_current_set: |a0, a1| exec::set_current_set(a0.cast(), a1.cast()),
    #[cfg(feature = "host-pg")]
    s1_set_direct_argument: |a0, a1, a2, a3| {
        exec::set_direct_argument(a0.cast(), a1.cast(), a2, a3)
    },
    #[cfg(feature = "host-pg")]
    s1_set_final_argument: |a0, a1, a2| exec::set_final_argument(a0.cast(), a1.cast(), a2),
    #[cfg(feature = "host-pg")]
    s1_set_generated_variables: ast::set_generated_variables,
    #[cfg(feature = "host-pg")]
    s1_set_scan_tuple: |a0, a1| exec::executor::set_scan_tuple(a0.cast(), a1.cast()),
    #[cfg(feature = "host-pg")]
    s1_set_slot_nulls: |a0| exec::executor::set_slot_nulls(a0.cast()),
    #[cfg(feature = "host-pg")]
    s1_set_slot_value: |a0, a1, a2, a3| exec::executor::set_slot_value(a0.cast(), a1, a2, a3),
    #[cfg(feature = "host-pg")]
    s1_set_target_expression: ast::set_target_expression,
    #[cfg(feature = "host-pg")]
    s1_set_transition_argument: |a0, a1, a2, a3, a4| {
        exec::set_transition_argument(a0.cast(), a1.cast(), a2, a3, a4)
    },
    #[cfg(feature = "host-pg")]
    s1_single_slot: |a0, a1| exec::executor::single_slot(a0.cast(), a1).map(|p| p.cast()),
    #[cfg(feature = "host-pg")]
    s1_small_context: |a0, a1| {
        exec::executor::small_context(a0.cast(), a1.cast()).map(|p| p.cast())
    },
    #[cfg(feature = "host-pg")]
    s1_sort_comparator: |a0, a1, a2| exec::sort_comparator(a0.cast(), a1.cast(), a2),
    #[cfg(feature = "host-pg")]
    s1_spill_close: |a0| exec::executor::spill_close(a0.cast()),
    #[cfg(feature = "host-pg")]
    s1_spill_create: || exec::executor::spill_create().map(|p| p.cast()),
    #[cfg(feature = "host-pg")]
    s1_spill_read: |a0, a1, a2| exec::executor::spill_read(a0.cast(), a1.cast(), a2),
    #[cfg(feature = "host-pg")]
    s1_spill_seek: |a0, a1, a2| exec::executor::spill_seek(a0.cast(), a1, a2),
    #[cfg(feature = "host-pg")]
    s1_spill_tell: |a0| exec::executor::spill_tell(a0.cast()),
    #[cfg(feature = "host-pg")]
    s1_spill_write: |a0, a1, a2| exec::executor::spill_write(a0.cast(), a1.cast(), a2),
    #[cfg(feature = "host-pg")]
    s1_store_virtual: |a0| exec::executor::store_virtual(a0.cast()).map(|p| p.cast()),
    #[cfg(feature = "host-pg")]
    s1_strip_placeholders: ast::strip_placeholders,
    #[cfg(feature = "host-pg")]
    s1_switch: |a0| exec::executor::switch(a0.cast()).cast(),
    #[cfg(feature = "host-pg")]
    s1_take_ordered_state: |a0, a1, a2, a3| exec::take_ordered_state(a0.cast(), a1.cast(), a2, a3),
    #[cfg(feature = "host-pg")]
    s1_template_desc: |a0| exec::executor::template_desc(a0).map(|p| p.cast()),
    #[cfg(feature = "host-pg")]
    s1_tuple_memory: |a0| exec::executor::tuple_memory(a0.cast()).cast(),
    #[cfg(feature = "host-pg")]
    s1_append: |a0, a1| exec::executor::append(a0.cast(), a1.cast()).map(|p| p.cast()),
    #[cfg(feature = "host-pg")]
    s1_var_clause: |a0, a1| exec::executor::ast_var_clause(a0.cast(), a1).map(|p| p.cast()),
    #[cfg(feature = "host-pg")]
    s1_has_vars: |a0| exec::executor::ast_has_vars(a0.cast()),
    #[cfg(feature = "host-pg")]
    s1_mutate_tree: |a0, a1, a2| ast::mutate_tree(a0.cast(), a1, a2.cast()).map(|p| p.cast()),
};
