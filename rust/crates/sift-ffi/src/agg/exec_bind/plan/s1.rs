#[cfg(feature = "host-pg")]
use crate::agg::plan::s1::{ast, exec, exports};
use sift_pg_agg_exec::host::PlanS1Hooks;
#[cfg(feature = "host-pg")]
use sift_pg_base::pg::{
    borrow::{PgRef, PgRefOpt},
    mcxt::with_current,
};
pub const PLAN_S1: PlanS1Hooks = {
    #[cfg(not(feature = "host-pg"))]
    {
        PlanS1Hooks {}
    }
    #[cfg(feature = "host-pg")]
    unsafe {
        PlanS1Hooks {
            sift_agg_clause_bind: exports::sift_agg_clause_bind,
            sift_agg_has_float_sum_avg: exports::sift_agg_has_float_sum_avg,
            sift_agg_pgexpr_derive: exports::sift_agg_pgexpr_derive,
            sift_agg_pgexpr_derive_begin: |a0, a1| {
                exports::sift_agg_pgexpr_derive_begin(PgRef::from_raw(a0.cast()), PgRef::from_raw(a1.cast()))
            },
            sift_agg_pgexpr_derive_end: |a0, a1, a2, a3| {
                exports::sift_agg_pgexpr_derive_end(
                    PgRef::from_raw(a0.cast()),
                    PgRef::from_raw(a1.cast()),
                    a2,
                    PgRef::from_raw(a3.cast()),
                )
            },
            sift_agg_pgexpr_derive_row: |a0, a1, a2, a3, a4| {
                crate::agg::plan::s1::host::s1_pg_call((), || {
                    use sift_pg_agg_abi::crt_expr_eval::{CSiftAggPgExpr, MAX_COLS};
                    let x = &mut *a0.cast::<CSiftAggPgExpr>();
                    let inputs = sift_pg_base::guard::opt_slice(a1.cast(), (x.nin.max(0) as usize).min(MAX_COLS));
                    crate::agg::plan::expr::eval::derive_row(x, inputs, a2, &mut *a3.cast(), &mut *a4)
                })
            },
            sift_agg_pgexpr_exec: exports::sift_agg_pgexpr_exec,
            sift_agg_pgexpr_open: exports::sift_agg_pgexpr_open,
            sift_agg_pgexpr_renumber: exports::sift_agg_pgexpr_renumber,
            sift_agg_pgexpr_reset_cache: exports::sift_agg_pgexpr_reset_cache,
            sift_agg_pgexpr_sourceless: exports::sift_agg_pgexpr_sourceless,
            sift_agg_pgexpr_vars: exports::sift_agg_pgexpr_vars,
            sift_agg_spec_expr_serial_why: |a0, a1| {
                crate::agg::plan::s1::host::s1_pg_call(core::ptr::null(), || {
                    crate::agg::plan::expr::compile::spec_expr_serial_why(PgRef::from_raw(a0.cast()), &*a1.cast())
                        .map(|reason| reason.map_or(core::ptr::null(), core::ffi::CStr::as_ptr))
                })
            },
            sift_agg_spec_serial_why: exports::sift_agg_spec_serial_why,
            sift_vn_derive: |a0, a1, a2, a3, a4, a5| {
                crate::agg::plan::s1::host::s1_pg_call((), || {
                    let dr = &*a0.cast::<sift_pg_agg_abi::core_expr_str::CSiftAggDerive>();
                    let cond = sift_pg_base::guard::opt_slice(a1.cast(), dr.ncond.max(0) as usize);
                    let prefix = a2.cast::<sift_pg_agg_abi::vector::CSiftVec>().as_ref();
                    use crate::agg::plan::expr::numeric::sift_rs_vn_derive;
                    sift_rs_vn_derive(dr, cond, prefix, a3, &*a4.cast(), &mut *a5.cast())
                })
            },
            s1_aggregate_checks: ast::aggregate_checks,
            s1_aggregate_properties: |a0| exec::aggregate_properties(PgRef::from_raw(a0.cast())),
            s1_aggregate_transition_state: |a0| exec::aggregate_transition_state(PgRef::from_raw(a0.cast())),
            s1_allocated: |a0, a1| exec::executor::allocated(a0.cast(), a1),
            s1_approx_vec_ok: |ga| exec::approx_vec_ok(PgRef::from_raw(ga)),
            s1_ast_type_layout: ast::ast_type_layout,
            s1_ast_volatile: ast::ast_volatile,
            s1_begin_final_call: |a0, a1, a2| {
                exec::begin_final_call(PgRef::from_raw(a0.cast()), PgRef::from_raw(a1.cast()), a2)
            },
            s1_call_combine: |a0, a1, a2, a3, a4, a5| {
                exec::call_combine(PgRef::from_raw(a0.cast()), PgRef::from_raw(a1.cast()), a2, a3, a4, a5)
            },
            s1_call_final: |a0, a1, a2, a3| {
                exec::call_final(PgRef::from_raw(a0.cast()), PgRef::from_raw(a1.cast()), a2, a3)
            },
            s1_call_transition: |a0, a1, a2, a3| {
                exec::call_transition(PgRef::from_raw(a0.cast()), PgRef::from_raw(a1.cast()), a2, a3)
            },
            s1_clear_tuple: |a0| exec::executor::clear_tuple(a0.cast()),
            s1_context_alloc: |a0, a1| exec::executor::context_alloc(a0.cast(), a1).map(|p| p.cast()),
            s1_context_zero: |a0, a1| exec::executor::context_zero(a0.cast(), a1).map(|p| p.cast()),
            s1_copy_datum: exec::executor::copy_datum,
            s1_copy_transition_value: |a0, a1, a2| {
                exec::copy_transition_value(PgRef::from_raw(a0.cast()), PgRef::from_raw(a1.cast()), a2)
            },
            s1_datum_size: exec::executor::datum_size,
            s1_delete_context: |a0| exec::executor::delete_context(a0.cast()).map(|p| p.cast()),
            s1_deparse_planning: ast::deparse_planning,
            s1_deserialize_state: |a0, a1, a2| {
                exec::deserialize_state(PgRef::from_raw(a0.cast()), PgRef::from_raw(a1.cast()), a2)
            },
            s1_drop_slot: |a0| exec::executor::drop_slot(a0.cast()),
            s1_evaluate: |a0, a1| exec::executor::evaluate(PgRef::from_raw(a0.cast()), PgRef::from_raw(a1.cast())),
            s1_expanded: |a0| exec::expanded(a0.addr()),
            s1_expression_context: |a0| {
                exec::executor::expression_context(PgRef::from_raw(a0.cast())).map(|p| p.node().as_ptr().cast())
            },
            s1_fake_agg_state: |a0| exec::fake_agg_state(PgRef::from_raw(a0.cast())),
            s1_fold_approx_row: |a0, a1, a2, a3| exec::fold_approx_row(a0.cast(), a1.cast(), a2, a3),
            s1_free: |a0| exec::executor::free(a0.cast()).map(|p| p.cast()),
            s1_generated_variables: ast::generated_variables,
            s1_grouping_set_count: |a0, a1| {
                exec::grouping_set_count(PgRef::from_raw(a0.cast()), PgRef::from_raw(a1.cast()))
            },
            s1_grouping_set_info: |a0, a1, a2| {
                exec::grouping_set_info(PgRef::from_raw(a0.cast()), PgRef::from_raw(a1.cast()), a2)
            },
            s1_init_expr: |a0, a1| exec::executor::init_expr(a0.cast(), a1.cast()).map(|p| p.cast()),
            s1_make_variable: ast::make_variable,
            s1_memory_settings: ast::memory_settings,
            s1_mode_finish: |a0, a1, a2, a3| {
                exec::mode_finish(PgRef::from_raw(a0.cast()), PgRef::from_raw(a1.cast()), a2, a3)
            },
            s1_mode_take: |a0, a1, a2| exec::mode_take(PgRef::from_raw(a0.cast()), a1.addr() as u32, a2),
            s1_next_set_state: |a0, a1, a2, a3| {
                exec::next_set_state(PgRef::from_raw(a0.cast()), PgRef::from_raw(a1.cast()), a2, a3)
            },
            s1_open_generic_aggregate: |a0, a1, a2, a3| {
                exec::open_generic_aggregate(PgRef::from_raw(a0.cast()), PgRef::from_raw(a1.cast()), a2, a3)
            },
            s1_open_mode_table: |a0, a1, a2, a3| {
                exec::open_mode_table(PgRef::from_raw(a0.cast()), PgRef::from_raw(a1.cast()), a2, a3)
            },
            s1_osa_hold: |a0, a1| exec::osa_hold(PgRef::from_raw(a0.cast()), PgRef::from_raw(a1.cast())),
            s1_osa_put: |a0, a1, a2, a3| exec::osa_put(PgRef::from_raw(a0.cast()), a1, a2, a3),
            s1_osa_release: |a0| exec::osa_release(PgRef::from_raw(a0.cast())),
            s1_osa_takes: |ga, nulls| exec::osa_takes(PgRef::from_raw(ga), PgRef::from_raw(nulls)),
            s1_plan_read_column: ast::plan_read_column,
            s1_record_function_dependency: ast::record_function_dependency,
            s1_reset_context: |a0| exec::executor::reset_context(a0.cast()).map(|p| p.cast()),
            s1_reset_expression_context: |a0| exec::executor::reset_expression_context(a0.cast()),
            s1_reset_mode_table: |a0| exec::reset_mode_table(PgRef::from_raw(a0.cast())),
            s1_serial_function_info: ast::serial_function_info,
            s1_serialize_state: |a0, a1, a2, a3| {
                exec::serialize_state(PgRef::from_raw(a0.cast()), PgRef::from_raw(a1.cast()), a2, a3)
            },
            s1_set_current_set: |a0, a1| exec::set_current_set(PgRef::from_raw(a0.cast()), a1.addr() as u32),
            s1_set_direct_argument: |a0, a1, a2, a3| {
                exec::set_direct_argument(PgRef::from_raw(a0.cast()), a1.addr(), a2, a3)
            },
            s1_set_final_argument: |a0, a1, a2| {
                exec::set_final_argument(PgRef::from_raw(a0.cast()), PgRef::from_raw(a1.cast()), a2)
            },
            s1_set_generated_variables: ast::set_generated_variables,
            s1_set_scan_tuple: |a0, a1| {
                exec::executor::set_scan_tuple(PgRef::from_raw(a0.cast()), PgRef::from_raw(a1.cast()))
            },
            s1_set_slot_nulls: |a0| exec::executor::set_slot_nulls(PgRef::from_raw(a0.cast())),
            s1_set_slot_value: |a0, a1, a2, a3| exec::executor::set_slot_value(PgRef::from_raw(a0.cast()), a1, a2, a3),
            s1_set_target_expression: ast::set_target_expression,
            s1_set_transition_argument: |a0, a1, a2, a3, a4| {
                exec::set_transition_argument(PgRef::from_raw(a0.cast()), PgRef::from_raw(a1.cast()), a2, a3, a4)
            },
            s1_single_slot: |a0, a1| exec::executor::single_slot(a0.cast(), a1).map(|p| p.cast()),
            s1_small_context: |a0, a1| exec::executor::small_context(a0.cast(), a1.cast()).map(|p| p.cast()),
            s1_sort_comparator: |a0, a1, a2| {
                exec::sort_comparator(PgRef::from_raw(a0.cast()), PgRef::from_raw(a1.cast()), a2)
            },
            s1_spill_create: || {
                sift_pg_base::pg::pg_try_call(|| sift_pg_agg_abi::externs::BufFileCreateTemp(false)).map(|p| p.cast())
            },
            s1_store_virtual: |a0| exec::executor::store_virtual(a0.cast()).map(|p| p.cast()),
            s1_strip_placeholders: ast::strip_placeholders,
            s1_take_ordered_state: |a0, a1, a2, a3| {
                exec::take_ordered_state(PgRef::from_raw(a0.cast()), PgRef::from_raw(a1.cast()), a2, a3)
            },
            s1_tuple_memory: |a0| exec::executor::tuple_memory(PgRef::from_raw(a0.cast())).as_ptr().cast(),
            s1_append: |a0, a1| exec::executor::append(a0.cast(), a1.cast()).map(|p| p.cast()),
            s1_var_clause: |a0, a1| exec::executor::ast_var_clause(a0.cast(), a1).map(|p| p.cast()),
            s1_has_vars: |a0| exec::executor::ast_has_vars(a0.cast()),
            s1_mutate_tree: |a0, a1, a2| {
                with_current(|memory| {
                    ast::mutate_tree(memory, PgRef::from_raw(a0.cast()), a1, PgRef::from_raw(a2.cast()))
                        .map(|node| node.as_ptr())
                })
                .map(|p| p.cast())
            },
        }
    }
};
