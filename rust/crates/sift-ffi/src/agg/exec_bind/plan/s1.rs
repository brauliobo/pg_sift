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
    sift_agg_pgexpr_derive_begin: exports::sift_agg_pgexpr_derive_begin,
    #[cfg(feature = "host-pg")]
    sift_agg_pgexpr_derive_end: exports::sift_agg_pgexpr_derive_end,
    #[cfg(feature = "host-pg")]
    sift_agg_pgexpr_derive_row: exports::sift_agg_pgexpr_derive_row,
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
    sift_agg_spec_expr_serial_why: exports::sift_agg_spec_expr_serial_why,
    #[cfg(feature = "host-pg")]
    sift_agg_spec_serial_why: exports::sift_agg_spec_serial_why,
    #[cfg(feature = "host-pg")]
    sift_vn_derive: exports::sift_vn_derive,
    #[cfg(feature = "host-pg")]
    s1_aggregate_checks: ast::aggregate_checks,
    #[cfg(feature = "host-pg")]
    s1_aggregate_properties: exec::aggregate_properties,
    #[cfg(feature = "host-pg")]
    s1_aggregate_transition_state: exec::aggregate_transition_state,
    #[cfg(feature = "host-pg")]
    s1_allocated: exec::executor::allocated,
    #[cfg(feature = "host-pg")]
    s1_approx_vec_ok: exec::approx_vec_ok,
    #[cfg(feature = "host-pg")]
    s1_ast_type_layout: ast::ast_type_layout,
    #[cfg(feature = "host-pg")]
    s1_ast_volatile: ast::ast_volatile,
    #[cfg(feature = "host-pg")]
    s1_begin_final_call: exec::begin_final_call,
    #[cfg(feature = "host-pg")]
    s1_call_combine: exec::call_combine,
    #[cfg(feature = "host-pg")]
    s1_call_final: exec::call_final,
    #[cfg(feature = "host-pg")]
    s1_call_transition: exec::call_transition,
    #[cfg(feature = "host-pg")]
    s1_clear_tuple: exec::executor::clear_tuple,
    #[cfg(feature = "host-pg")]
    s1_context_alloc: exec::executor::context_alloc,
    #[cfg(feature = "host-pg")]
    s1_context_zero: exec::executor::context_zero,
    #[cfg(feature = "host-pg")]
    s1_copy_datum: exec::executor::copy_datum,
    #[cfg(feature = "host-pg")]
    s1_copy_transition_value: exec::copy_transition_value,
    #[cfg(feature = "host-pg")]
    s1_datum_size: exec::executor::datum_size,
    #[cfg(feature = "host-pg")]
    s1_delete_context: exec::executor::delete_context,
    #[cfg(feature = "host-pg")]
    s1_deparse_planning: ast::deparse_planning,
    #[cfg(feature = "host-pg")]
    s1_deserialize_state: exec::deserialize_state,
    #[cfg(feature = "host-pg")]
    s1_drop_slot: exec::executor::drop_slot,
    #[cfg(feature = "host-pg")]
    s1_evaluate: exec::executor::evaluate,
    #[cfg(feature = "host-pg")]
    s1_expanded: exec::expanded,
    #[cfg(feature = "host-pg")]
    s1_expression_context: exec::executor::expression_context,
    #[cfg(feature = "host-pg")]
    s1_fake_agg_state: exec::fake_agg_state,
    #[cfg(feature = "host-pg")]
    s1_finish_tuple_desc: exec::executor::finish_tuple_desc,
    #[cfg(feature = "host-pg")]
    s1_fold_approx_row: exec::fold_approx_row,
    #[cfg(feature = "host-pg")]
    s1_free: exec::executor::free,
    #[cfg(feature = "host-pg")]
    s1_free_expression_context: exec::executor::free_expression_context,
    #[cfg(feature = "host-pg")]
    s1_generated_variables: ast::generated_variables,
    #[cfg(feature = "host-pg")]
    s1_grouping_set_count: exec::grouping_set_count,
    #[cfg(feature = "host-pg")]
    s1_grouping_set_info: exec::grouping_set_info,
    #[cfg(feature = "host-pg")]
    s1_init_attribute: exec::executor::init_attribute,
    #[cfg(feature = "host-pg")]
    s1_init_attribute_collation: exec::executor::init_attribute_collation,
    #[cfg(feature = "host-pg")]
    s1_init_expr: exec::executor::init_expr,
    #[cfg(feature = "host-pg")]
    s1_make_variable: ast::make_variable,
    #[cfg(feature = "host-pg")]
    s1_memory_settings: ast::memory_settings,
    #[cfg(feature = "host-pg")]
    s1_mode_finish: exec::mode_finish,
    #[cfg(feature = "host-pg")]
    s1_mode_take: exec::mode_take,
    #[cfg(feature = "host-pg")]
    s1_next_set_state: exec::next_set_state,
    #[cfg(feature = "host-pg")]
    s1_open_generic_aggregate: exec::open_generic_aggregate,
    #[cfg(feature = "host-pg")]
    s1_open_mode_table: exec::open_mode_table,
    #[cfg(feature = "host-pg")]
    s1_osa_hold: exec::osa_hold,
    #[cfg(feature = "host-pg")]
    s1_osa_put: exec::osa_put,
    #[cfg(feature = "host-pg")]
    s1_osa_release: exec::osa_release,
    #[cfg(feature = "host-pg")]
    s1_osa_takes: exec::osa_takes,
    #[cfg(feature = "host-pg")]
    s1_plan_read_column: ast::plan_read_column,
    #[cfg(feature = "host-pg")]
    s1_record_function_dependency: ast::record_function_dependency,
    #[cfg(feature = "host-pg")]
    s1_reset_context: exec::executor::reset_context,
    #[cfg(feature = "host-pg")]
    s1_reset_expression_context: exec::executor::reset_expression_context,
    #[cfg(feature = "host-pg")]
    s1_reset_mode_table: exec::reset_mode_table,
    #[cfg(feature = "host-pg")]
    s1_serial_function_info: ast::serial_function_info,
    #[cfg(feature = "host-pg")]
    s1_serialize_state: exec::serialize_state,
    #[cfg(feature = "host-pg")]
    s1_set_current_set: exec::set_current_set,
    #[cfg(feature = "host-pg")]
    s1_set_direct_argument: exec::set_direct_argument,
    #[cfg(feature = "host-pg")]
    s1_set_final_argument: exec::set_final_argument,
    #[cfg(feature = "host-pg")]
    s1_set_generated_variables: ast::set_generated_variables,
    #[cfg(feature = "host-pg")]
    s1_set_scan_tuple: exec::executor::set_scan_tuple,
    #[cfg(feature = "host-pg")]
    s1_set_slot_nulls: exec::executor::set_slot_nulls,
    #[cfg(feature = "host-pg")]
    s1_set_slot_value: exec::executor::set_slot_value,
    #[cfg(feature = "host-pg")]
    s1_set_target_expression: ast::set_target_expression,
    #[cfg(feature = "host-pg")]
    s1_set_transition_argument: exec::set_transition_argument,
    #[cfg(feature = "host-pg")]
    s1_single_slot: exec::executor::single_slot,
    #[cfg(feature = "host-pg")]
    s1_small_context: exec::executor::small_context,
    #[cfg(feature = "host-pg")]
    s1_sort_comparator: exec::sort_comparator,
    #[cfg(feature = "host-pg")]
    s1_spill_close: exec::executor::spill_close,
    #[cfg(feature = "host-pg")]
    s1_spill_create: exec::executor::spill_create,
    #[cfg(feature = "host-pg")]
    s1_spill_read: exec::executor::spill_read,
    #[cfg(feature = "host-pg")]
    s1_spill_seek: exec::executor::spill_seek,
    #[cfg(feature = "host-pg")]
    s1_spill_tell: exec::executor::spill_tell,
    #[cfg(feature = "host-pg")]
    s1_spill_write: exec::executor::spill_write,
    #[cfg(feature = "host-pg")]
    s1_store_virtual: exec::executor::store_virtual,
    #[cfg(feature = "host-pg")]
    s1_strip_placeholders: ast::strip_placeholders,
    #[cfg(feature = "host-pg")]
    s1_switch: exec::executor::switch,
    #[cfg(feature = "host-pg")]
    s1_take_ordered_state: exec::take_ordered_state,
    #[cfg(feature = "host-pg")]
    s1_template_desc: exec::executor::template_desc,
    #[cfg(feature = "host-pg")]
    s1_tuple_memory: exec::executor::tuple_memory,
    #[cfg(feature = "host-pg")]
    s1_append: exec::executor::append,
    #[cfg(feature = "host-pg")]
    s1_var_clause: exec::executor::ast_var_clause,
    #[cfg(feature = "host-pg")]
    s1_has_vars: exec::executor::ast_has_vars,
    #[cfg(feature = "host-pg")]
    s1_mutate_tree: ast::mutate_tree,
};
