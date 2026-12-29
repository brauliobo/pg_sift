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
#[inline]
pub fn from_expr(node: RawNode) -> [u64; 2] {
    unsafe {
        [
            u(pg::pg_from_list(node.cast())),
            u(pg::pg_from_quals(node.cast())),
        ]
    }
}
#[inline]
pub fn join_expr(node: RawNode) -> [u64; 4] {
    unsafe {
        let n = node.cast();
        [
            pg::pg_join_type(n) as i64 as u64,
            u(pg::pg_join_left(n)),
            u(pg::pg_join_right(n)),
            u(pg::pg_join_quals(n)),
        ]
    }
}
#[inline]
pub fn array_expr(node: RawNode) -> [u64; 1] {
    unsafe { [u64::from(pg::pg_array_multidims(node.cast()))] }
}
fields!(subscript, sift_fields_subscript, 2);
fields!(json_predicate, sift_fields_json_predicate, 1);
fields!(current_date, sift_fields_current_date, 1);
#[inline]
pub fn set_columns(node: RawNode) -> [u64; 4] {
    unsafe {
        let n = node.cast();
        [
            u(pg::pg_setop_col_types(n)),
            u(pg::pg_setop_group_clauses(n)),
            u(pg::pg_setop_larg(n)),
            u(pg::pg_setop_rarg(n)),
        ]
    }
}
#[inline]
pub fn window_clause(node: RawNode) -> [u64; 5] {
    unsafe {
        let n = node.cast();
        [
            u64::from(pg::pg_wclause_frame_options(n) as u32),
            u(pg::pg_wclause_start_offset(n)),
            u(pg::pg_wclause_end_offset(n)),
            u(pg::pg_wclause_partition(n)),
            u(pg::pg_wclause_order(n)),
        ]
    }
}
#[inline]
pub fn sort_group(node: RawNode) -> [u64; 2] {
    unsafe {
        let n = node.cast();
        [
            u64::from(pg::pg_sgc_sortop(n)),
            u64::from(pg::pg_sgc_eqop(n)),
        ]
    }
}
#[inline]
pub fn aggregate(node: RawNode) -> [u64; 4] {
    unsafe {
        let n = node.cast();
        [
            u(pg::pg_agg_directargs(n)),
            u(pg::pg_agg_order(n)),
            u(pg::pg_agg_distinct(n)),
            u(pg::pg_agg_args(n)),
        ]
    }
}
#[inline]
pub fn window_func(node: RawNode) -> [u64; 3] {
    unsafe {
        let n = node.cast();
        [
            u64::from(pg::pg_winfunc_fnoid(n)),
            u64::from(pg::pg_winfunc_star(n)),
            u(pg::pg_winfunc_args(n)),
        ]
    }
}
#[inline]
pub fn row_compare(node: RawNode) -> [u64; 5] {
    unsafe {
        let n = node.cast();
        [
            u(pg::pg_rowcmp_opnos(n)),
            u(pg::pg_rowcmp_opfamilies(n)),
            u(pg::pg_rowcmp_inputcollids(n)),
            u(pg::pg_rowcmp_largs(n)),
            u(pg::pg_rowcmp_rargs(n)),
        ]
    }
}
#[inline]
pub fn min_max(node: RawNode) -> [u64; 3] {
    unsafe {
        let n = node.cast();
        [
            u64::from(pg::pg_minmax_type(n)),
            u64::from(pg::pg_minmax_inputcollid(n)),
            u(pg::pg_minmax_args(n)),
        ]
    }
}
#[inline]
pub fn subplan(node: RawNode) -> [u64; 8] {
    unsafe {
        let n = node.cast();
        [
            u64::from(pg::pg_subplan_plan_id(n) as u32),
            pg::pg_subplan_type(n) as i64 as u64,
            u64::from(pg::pg_subplan_first_col_type(n)),
            u64::from(pg::pg_subplan_use_hash_table(n)),
            u(pg::pg_subplan_testexpr(n)),
            u(pg::pg_subplan_par_param(n)),
            u(pg::pg_subplan_args(n)),
            u(pg::pg_subplan_set_param(n)),
        ]
    }
}
#[inline]
pub fn cte(node: RawNode) -> [u64; 3] {
    unsafe {
        let n = node.cast();
        [
            u(pg::pg_cte_name(n)),
            u64::from(pg::pg_cte_recursive(n)),
            u(pg::pg_cte_query(n)),
        ]
    }
}
#[inline]
pub fn range_function(node: RawNode) -> [u64; 1] {
    unsafe { [u(pg::pg_rtfunc_expr(node.cast()))] }
}
#[inline]
pub fn rte(node: RawNode) -> [u64; 8] {
    unsafe {
        let n = node.cast();
        let flags = u64::from(pg::pg_rte_security_barrier(n))
            | (u64::from(pg::pg_rte_self_reference(n)) << 1)
            | (u64::from(pg::pg_rte_inh(n)) << 2)
            | (u64::from(!pg::pg_rte_security_quals(n).is_null()) << 3)
            | (u64::from(!pg::pg_rte_tablesample(n).is_null()) << 4)
            | (u64::from(pg::pg_rte_relkind(n)) << 8)
            | (u64::from(pg::pg_rte_funcordinality(n)) << 16);
        [
            pg::pg_rte_kind(n) as i64 as u64,
            u64::from(pg::pg_rte_relid(n)),
            flags,
            u64::from(pg::pg_rte_perminfoindex(n)),
            u(pg::pg_rte_functions(n)),
            u(pg::pg_rte_values_lists(n)),
            u(pg::pg_rte_ctename(n)),
            u64::from(pg::pg_rte_ctelevelsup(n)),
        ]
    }
}
fields!(query, sift_query_fields, 8);
fields!(planner, sift_fields_planner, 8);
#[inline]
pub fn global(node: RawNode) -> [u64; 1] {
    unsafe { [u(pg::pg_pglob_subroots(node.cast()))] }
}
fields!(append_rel, sift_fields_append_rel, 2);
#[inline]
pub fn index(node: RawNode) -> [u64; 5] {
    unsafe {
        let n = node.cast();
        [
            u64::from(pg::pg_idxopt_hypothetical(n)),
            u(pg::pg_idxopt_indpred(n)),
            u64::from(pg::pg_idxopt_pred_ok(n)),
            i64::from(pg::pg_idxopt_ncolumns(n)) as u64,
            u(pg::pg_idxopt_indexkeys(n)),
        ]
    }
}
fields!(relation, sift_fields_relation, 6);
fields!(restriction, sift_fields_restriction, 3);
#[inline]
pub fn set_operation(node: RawNode) -> [u64; 3] {
    unsafe {
        let n = node.cast();
        [
            pg::pg_setop_op(n) as i64 as u64,
            u64::from(pg::pg_setop_all(n)),
            u(pg::pg_setop_larg(n)),
        ]
    }
}
