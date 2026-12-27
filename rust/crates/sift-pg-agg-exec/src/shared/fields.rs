//! Planner node fields used during aggregate planning and execution.

use core::ffi::c_void;

macro_rules! fields {
    ($read:ident, $name:ident, $count:literal) => {
        #[inline]
        pub fn $read(node: u64) -> [u64; $count] {
            unsafe extern "C" {
                fn $name(node: *const c_void, out: *mut u64);
            }
            let mut fields = [0; $count];
            // SAFETY: the planner supplies the corresponding PG node and the output has its exact field count.
            unsafe { $name(node as *const c_void, fields.as_mut_ptr()) };
            fields
        }
    };
}

fields!(from_expr, sift_fields_from_expr, 2);
fields!(join_expr, sift_fields_join_expr, 4);
fields!(array_expr, sift_fields_array_expr, 1);
fields!(subscript, sift_fields_subscript, 2);
fields!(json_predicate, sift_fields_json_predicate, 1);
fields!(current_date, sift_fields_current_date, 1);
fields!(set_columns, sift_fields_set_columns, 4);
fields!(window_clause, sift_fields_window_clause, 5);
fields!(sort_group, sift_fields_sort_group, 2);
fields!(aggregate, sift_fields_aggregate, 4);
fields!(window_func, sift_fields_window_func, 3);
fields!(row_compare, sift_fields_row_compare, 5);
fields!(min_max, sift_fields_min_max, 3);
fields!(subplan, sift_fields_subplan, 8);
fields!(cte, sift_fields_cte, 3);
fields!(range_function, sift_fields_range_function, 1);
fields!(rte, sift_fields_rte, 8);
fields!(query, sift_query_fields, 8);
fields!(planner, sift_fields_planner, 8);
fields!(global, sift_fields_global, 1);
fields!(append_rel, sift_fields_append_rel, 2);
fields!(index, sift_fields_index, 5);
fields!(relation, sift_fields_relation, 6);
fields!(restriction, sift_fields_restriction, 3);
fields!(set_operation, sift_fields_set_operation, 3);
