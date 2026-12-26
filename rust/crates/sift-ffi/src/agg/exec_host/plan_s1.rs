//! plan targets of the aggregate executor's host table.

use sift_pg_agg_exec::host::PlanS1Hooks;

pub const PLAN_S1: PlanS1Hooks = PlanS1Hooks {
    #[cfg(feature = "host-pg")]
    sift_agg_clause_bind: crate::agg::plan::s1::exports::sift_agg_clause_bind,
    #[cfg(feature = "host-pg")]
    sift_agg_has_float_sum_avg: crate::agg::plan::s1::exports::sift_agg_has_float_sum_avg,
    #[cfg(feature = "host-pg")]
    sift_agg_pgexpr_derive: crate::agg::plan::s1::exports::sift_agg_pgexpr_derive,
    #[cfg(feature = "host-pg")]
    sift_agg_pgexpr_derive_begin: crate::agg::plan::s1::exports::sift_agg_pgexpr_derive_begin,
    #[cfg(feature = "host-pg")]
    sift_agg_pgexpr_derive_end: crate::agg::plan::s1::exports::sift_agg_pgexpr_derive_end,
    #[cfg(feature = "host-pg")]
    sift_agg_pgexpr_derive_row: crate::agg::plan::s1::exports::sift_agg_pgexpr_derive_row,
    #[cfg(feature = "host-pg")]
    sift_agg_pgexpr_exec: crate::agg::plan::s1::exports::sift_agg_pgexpr_exec,
    #[cfg(feature = "host-pg")]
    sift_agg_pgexpr_open: crate::agg::plan::s1::exports::sift_agg_pgexpr_open,
    #[cfg(feature = "host-pg")]
    sift_agg_pgexpr_renumber: crate::agg::plan::s1::exports::sift_agg_pgexpr_renumber,
    #[cfg(feature = "host-pg")]
    sift_agg_pgexpr_reset_cache: crate::agg::plan::s1::exports::sift_agg_pgexpr_reset_cache,
    #[cfg(feature = "host-pg")]
    sift_agg_pgexpr_sourceless: crate::agg::plan::s1::exports::sift_agg_pgexpr_sourceless,
    #[cfg(feature = "host-pg")]
    sift_agg_pgexpr_vars: crate::agg::plan::s1::exports::sift_agg_pgexpr_vars,
    #[cfg(feature = "host-pg")]
    sift_agg_spec_expr_serial_why: crate::agg::plan::s1::exports::sift_agg_spec_expr_serial_why,
    #[cfg(feature = "host-pg")]
    sift_agg_spec_serial_why: crate::agg::plan::s1::exports::sift_agg_spec_serial_why,
    #[cfg(feature = "host-pg")]
    sift_vn_derive: crate::agg::plan::s1::exports::sift_vn_derive,
    #[cfg(feature = "host-pg")]
    pg_list_op: crate::agg::plan::s1::host::pg_list_op,
    #[cfg(feature = "host-pg")]
    s1_ast_6: crate::agg::plan::s1::host::s1_ast_6,
    #[cfg(feature = "host-pg")]
    s1_ast_q: crate::agg::plan::s1::host::s1_ast_q,
    #[cfg(feature = "host-pg")]
    s1_bms: crate::agg::plan::s1::host::s1_bms,
    #[cfg(feature = "host-pg")]
    s1_exec_6: crate::agg::plan::s1::host::s1_exec_6,
    #[cfg(feature = "host-pg")]
    s1_exec_q: crate::agg::plan::s1::host::s1_exec_q,
    #[cfg(feature = "host-pg")]
    s1_tree_mut: crate::agg::plan::s1::host::s1_tree_mut,
};
