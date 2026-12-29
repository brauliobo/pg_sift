use crate::abi::pg_leaves::p_u64 as u;
use core::ffi::c_void;
use sift_pg_base::sys as pg;
type RawNode = *const c_void;
macro_rules! fields {
    ($read:ident, $name:ident, $count:literal) => {
        #[inline]
        pub fn $read(node: RawNode) -> [u64; $count] {
            unsafe extern "C" {
                fn $name(node: RawNode, out: *mut u64);
            }
            let mut fields = [0; $count];
            unsafe { $name(node, fields.as_mut_ptr()) };
            fields
        }
    };
}
macro_rules! pg_fields {
    ($($read:ident($n:ident): $count:literal => $body:expr;)*) => {
        $(
            #[inline]
            pub fn $read(node: RawNode) -> [u64; $count] {
                let $n = node.cast();
                unsafe { $body }
            }
        )*
    };
}
fields!(subscript, sift_fields_subscript, 2);
fields!(json_predicate, sift_fields_json_predicate, 1);
fields!(current_date, sift_fields_current_date, 1);
fields!(query, sift_query_fields, 8);
fields!(planner, sift_fields_planner, 8);
fields!(append_rel, sift_fields_append_rel, 2);
fields!(relation, sift_fields_relation, 6);
fields!(restriction, sift_fields_restriction, 3);
pg_fields! {
    from_expr(n): 2 => [u(pg::pg_from_list(n)), u(pg::pg_from_quals(n))];
    join_expr(n): 4 => [pg::pg_join_type(n) as i64 as u64, u(pg::pg_join_left(n)), u(pg::pg_join_right(n)), u(pg::pg_join_quals(n))];
    array_expr(n): 1 => [u64::from(pg::pg_array_multidims(n))];
    set_columns(n): 4 => [u(pg::pg_setop_col_types(n)), u(pg::pg_setop_group_clauses(n)), u(pg::pg_setop_larg(n)), u(pg::pg_setop_rarg(n))];
    window_clause(n): 5 => [u64::from(pg::pg_wclause_frame_options(n) as u32), u(pg::pg_wclause_start_offset(n)), u(pg::pg_wclause_end_offset(n)), u(pg::pg_wclause_partition(n)), u(pg::pg_wclause_order(n))];
    sort_group(n): 2 => [u64::from(pg::pg_sgc_sortop(n)), u64::from(pg::pg_sgc_eqop(n))];
    aggregate(n): 4 => [u(pg::pg_agg_directargs(n)), u(pg::pg_agg_order(n)), u(pg::pg_agg_distinct(n)), u(pg::pg_agg_args(n))];
    window_func(n): 3 => [u64::from(pg::pg_winfunc_fnoid(n)), u64::from(pg::pg_winfunc_star(n)), u(pg::pg_winfunc_args(n))];
    row_compare(n): 5 => [u(pg::pg_rowcmp_opnos(n)), u(pg::pg_rowcmp_opfamilies(n)), u(pg::pg_rowcmp_inputcollids(n)), u(pg::pg_rowcmp_largs(n)), u(pg::pg_rowcmp_rargs(n))];
    min_max(n): 3 => [u64::from(pg::pg_minmax_type(n)), u64::from(pg::pg_minmax_inputcollid(n)), u(pg::pg_minmax_args(n))];
    subplan(n): 8 => [u64::from(pg::pg_subplan_plan_id(n) as u32), pg::pg_subplan_type(n) as i64 as u64, u64::from(pg::pg_subplan_first_col_type(n)), u64::from(pg::pg_subplan_use_hash_table(n)), u(pg::pg_subplan_testexpr(n)), u(pg::pg_subplan_par_param(n)), u(pg::pg_subplan_args(n)), u(pg::pg_subplan_set_param(n))];
    cte(n): 3 => [u(pg::pg_cte_name(n)), u64::from(pg::pg_cte_recursive(n)), u(pg::pg_cte_query(n))];
    range_function(n): 1 => [u(pg::pg_rtfunc_expr(n))];
    rte(n): 8 => {
        let flags = u64::from(pg::pg_rte_security_barrier(n)) | (u64::from(pg::pg_rte_self_reference(n)) << 1) | (u64::from(pg::pg_rte_inh(n)) << 2) | (u64::from(!pg::pg_rte_security_quals(n).is_null()) << 3) | (u64::from(!pg::pg_rte_tablesample(n).is_null()) << 4) | (u64::from(pg::pg_rte_relkind(n)) << 8) | (u64::from(pg::pg_rte_funcordinality(n)) << 16);
        [pg::pg_rte_kind(n) as i64 as u64, u64::from(pg::pg_rte_relid(n)), flags, u64::from(pg::pg_rte_perminfoindex(n)), u(pg::pg_rte_functions(n)), u(pg::pg_rte_values_lists(n)), u(pg::pg_rte_ctename(n)), u64::from(pg::pg_rte_ctelevelsup(n))]
    };
    global(n): 1 => [u(pg::pg_pglob_subroots(n))];
    index(n): 5 => [u64::from(pg::pg_idxopt_hypothetical(n)), u(pg::pg_idxopt_indpred(n)), u64::from(pg::pg_idxopt_pred_ok(n)), i64::from(pg::pg_idxopt_ncolumns(n)) as u64, u(pg::pg_idxopt_indexkeys(n))];
    set_operation(n): 3 => [pg::pg_setop_op(n) as i64 as u64, u64::from(pg::pg_setop_all(n)), u(pg::pg_setop_larg(n))];
}
