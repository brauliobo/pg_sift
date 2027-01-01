use super::*;
use crate::pg::NodeOpt;
use core::ffi::c_void;
use sift_pg_base::pg::borrow::PgRefOpt;
pub(crate) use sift_plan_ir::pg_ext_types::{
    ApAggregate, ApAttrType, ApClass, ApColumnStats, ApConstant, ApConstraint, ApDisabled, ApDouble,
    ApEqualityOperator, ApEvalValue, ApExpressionInfo, ApHashOperators, ApIndex, ApInteger, ApJoinSupport, ApJsonSizes,
    ApNumericKey, ApPageCosts, ApPathArgs, ApPathNext, ApPathPrefix, ApProcedure, ApQualCost, ApRangeBounds,
    ApRangeDates, ApRecordValue, ApRestrictionStats, ApSortCost, ApSortOperators, ApTimestampBounds, ApTransaction,
    ApTypeLayout, ApVariableRange,
};
pg_call!(expression_info, sift_ap_expression_info, (node: Ptr), ApExpressionInfo);
pg_call!(type_layout, sift_ap_type_layout, (oid:u32), ApTypeLayout);
pg_direct!(pub(crate) type_base(oid: u32) -> u64 => u64::from(sift_pg_agg_abi::externs::getBaseType(oid)));
pg_direct!(pub(crate) type_element(oid: u32) -> u64 => u64::from(sift_pg_sys::pg::get_element_type(oid)));
pg_call!(type_array, sift_ap_type_array, (oid:u32), u64);
pg_call!(type_row, sift_ap_type_row, (oid:u32), u64);
pg_call!(type_is_array, sift_ap_type_is_array, (oid:u32), u64);
pg_call!(type_collatable, sift_ap_type_collatable, (oid:u32), u64);
pg_call!(type_byval, sift_ap_type_byval, (oid:u32), u64);
pg_direct!(pub(crate) type_len(oid: u32) -> i64 => i64::from(sift_pg_sys::pg::get_typlen(oid)));
pg_call!(equal_image, sift_ap_equal_image, (oid:u32), u64);
pg_call!(binary_coercible, sift_ap_binary_coercible, (source:u32, target:u32), u64);
pg_direct!(pub(crate) deterministic(oid: u32) -> u64 => u64::from(sift_pg_sys::pg::get_collation_isdeterministic(oid)));
pg_call!(btree_class, sift_ap_btree_class, (oid:u32), u64);
pg_call!(btree_family, sift_ap_btree_family, (oid:u32), u64);
pg_direct!(pub(crate) opclass_family(oid: u32) -> u64 => u64::from(sift_pg_sys::pg::get_opclass_family(oid)));
pg_call!(sort_operators, sift_ap_sort_operators, (ty:u64, ordering:u64, equality:u64), ApSortOperators);
pg_call!(equality_operator, sift_ap_equality_operator, (ordering:u64), ApEqualityOperator);
pg_call!(join_support, sift_ap_join_support, (op:u64, ty:u64), ApJoinSupport);
pg_call!(hash_operators, sift_ap_hash_operators, (op:u64), ApHashOperators);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApOperatorInfo {
    pub(crate) name: Ptr,
    pub(crate) function: u64,
    pub(crate) strict: u64,
    pub(crate) commutator: u64,
    pub(crate) negator: u64,
    pub(crate) restriction: u64,
    pub(crate) volatility: u64,
}
pg_call!(operator_info, sift_ap_operator_info, (oid:u64), ApOperatorInfo);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApFunctionInfo {
    pub(crate) name: Ptr,
    pub(crate) namespace: u64,
    pub(crate) result_type: u64,
    pub(crate) strict: u64,
    pub(crate) volatility: u64,
    pub(crate) parallel: u64,
}
pg_call!(function_info, sift_ap_function_info, (oid:u64), ApFunctionInfo);
pg_call!(lookup_function, sift_ap_lookup_function, (ty:u64, name:Ptr), u64);
pg_call!(lookup_operator, sift_ap_lookup_operator, (lhs:u64, rhs:u64, catalog:u64, name:Ptr), u64);
pg_direct!(pub(crate) operator_strategy(left: u64, right: u64) -> u64 => i64::from(externs::get_op_opfamily_strategy(left as u32, right as u32)) as u64);
pg_direct!(pub(crate) in_family(left: u64, right: u64) -> u64 => u64::from(sift_pg_sys::pg::op_in_opfamily(left as u32, right as u32)));
pg_call!(compatible_equality, sift_ap_compatible_equality, (left:u64, right:u64), u64);
pg_call!(family_member, sift_ap_family_member, (family:u64, lhs:u64, rhs:u64, number:i64), u64);
pg_direct!(pub(crate) family_proc(family: u64, lhs: u64, rhs: u64, number: i64) -> u64 => u64::from(server::get_opfamily_proc(family as u32, lhs as u32, rhs as u32, number as i16)));
pg_direct!(pub(crate) attribute_layout(oid: u64, attno: i64) -> ApAttrType => {
    let (mut ty, mut typmod, mut coll) = (0u32, 0i32, 0u32);
    sift_pg_sys::pg::get_atttypetypmodcoll(oid as u32, attno as i16, &raw mut ty, &raw mut typmod, &raw mut coll);
    ApAttrType { ty: u64::from(ty), collation: u64::from(coll), typmod: i64::from(typmod) }
});
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApTypeCache {
    pub(crate) cache: Ptr,
    pub(crate) element: Ptr,
    pub(crate) eq: u64,
    pub(crate) lt: u64,
    pub(crate) gt: u64,
    pub(crate) btree_family: u64,
    pub(crate) hash_proc: u64,
    pub(crate) collation: u64,
    pub(crate) element_type: u64,
    pub(crate) input_type: u64,
}
pg_call!(type_cache, sift_ap_type_cache, (oid:u64, flags:i64), ApTypeCache);
pg_call!(constraint_info, sift_ap_constraint_info, (foreign_key:i64, oid:u64, attno:i64, ref_oid:u64, ref_attno:i64, op:u64, family:u64, collation:u64), ApConstraint);
pg_action!(attribute_statistics, sift_ap_attribute_statistics, (entry: Borrowed, data: Borrowed, attno:i64));
pg_direct!(pub(crate) attribute_type(oid: u64, attno: i64) -> u64 => u64::from(externs::get_atttype(oid as u32, attno as i16)));
pg_direct!(pub(crate) relation_kind(oid: u64) -> u64 => u64::from(sift_pg_sys::pg::get_rel_relkind(oid as u32) as u8));
pg_direct!(pub(crate) relation_am(oid: u64) -> u64 => u64::from(sift_pg_sys::pg::get_rel_relam(oid as u32)));
pg_call!(has_subclass, sift_ap_has_subclass, (oid:u64), u64);
pg_direct!(pub(crate) index_relation(oid: u64, missing_ok: u64) -> u64 => u64::from(sift_pg_sys::pg::IndexGetRelation(oid as u32, missing_ok != 0)));
pg_direct!(pub(crate) table_close(rel: Ptr, lock: sift_pg_base::pg::LockMode) -> () => externs::table_close(rel.cast(), lock.as_raw()));
pg_direct!(pub(crate) table_open(oid: u64, lock: sift_pg_base::pg::LockMode) -> Ptr => server::table_open(oid as u32, lock.as_raw()).cast());
pg_direct!(pub(crate) relation_close(rel: Ptr, lock: sift_pg_base::pg::LockMode) -> () => externs::relation_close(rel.cast(), lock.as_raw()));
pg_direct!(pub(crate) relation_open(oid: u64, lock: sift_pg_base::pg::LockMode, optional: u64) -> Ptr => if optional != 0 { externs::try_relation_open(oid as u32, lock.as_raw()) } else { server::relation_open(oid as u32, lock.as_raw()) }.cast());
pg_direct!(pub(crate) index_close(rel: Ptr, lock: sift_pg_base::pg::LockMode) -> () => externs::index_close(rel.cast(), lock.as_raw()));
pg_direct!(pub(crate) index_open(oid: u64, lock: sift_pg_base::pg::LockMode) -> Ptr => server::index_open(oid as u32, lock.as_raw()).cast());
pg_call!(attribute_name, sift_ap_attribute_name, (oid:u64, attno:i64, missing_ok:u64), Ptr);
pg_direct!(pub(crate) relation_name(oid: u64) -> Ptr => sift_pg_sys::pg::get_rel_name(oid as u32).cast());
pg_call!(inheritors, sift_ap_inheritors, (oid:u64, lock:i64), Ptr);
pg_call!(relation_indexes, sift_ap_relation_indexes, (rel:Ptr), Ptr);
pg_call!(index_predicate, sift_ap_index_predicate, (rel:Ptr), Ptr);
pg_call!(column_default, sift_ap_column_default, (rel:Ptr, attno:i64), Ptr);
pg_direct!(pub(crate) attribute_number(oid: u64, name: NodeOpt<'_>) -> u64 => i64::from(sift_pg_sys::pg::get_attnum(oid as u32, name.as_ptr().cast())) as u64);
pg_call!(lookup_procedure, sift_ap_lookup_procedure, (oid:u64), ApProcedure);
pg_call!(lookup_aggregate, sift_ap_lookup_aggregate, (oid:u64, root:Ptr), ApAggregate);
pg_call!(lookup_class, sift_ap_lookup_class, (oid:u64), ApClass);
pg_call!(lookup_index, sift_ap_lookup_index, (oid:u64, att:i64), ApIndex);
pg_call!(lookup_not_null, sift_ap_lookup_not_null, (oid:u64, att:i64), u64);
pg_call!(lookup_column_stats, sift_ap_lookup_column_stats, (oid:u64, att:i64, ty:u64), ApColumnStats);
pg_call!(index_am, sift_ap_index_am, (name:Ptr, len:u64), u64);
pg_call!(qualified_name, sift_ap_qualified_name, (oid:u64), Ptr);
pg_call!(literal, sift_ap_literal, (value:ConstPtr, len:u64), Ptr);
pg_call!(namespace, sift_ap_namespace, (name:Ptr), u64);
pg_call!(average_width, sift_ap_average_width, (oid:u64, att:u64), i64);
pg_direct!(pub(crate) clauselist_selectivity(root: Ptr, clauses: Ptr, rel: i64, join_type: i64, join_info: Ptr) -> f64 => server::clauselist_selectivity(root.cast(), clauses.cast(), rel as c_int, join_type as c_int, join_info.cast()));
pg_call!(clause_selectivity, sift_ap_clause_selectivity, (root:Ptr, clauses:Ptr, rel:i64, join_type:i64, join_info:Ptr), f64);
pub(crate) fn clamp_rows(rows: f64) -> Result<f64, SiftError> {
    Ok(sift_pg_sys::pg::clamp_row_est(rows))
}
pg_direct!(pub(crate) estimate_groups(root: Ptr, expressions: Ptr, rows: f64) -> f64 => server::estimate_num_groups(root.cast(), expressions.cast(), rows, ptr::null_mut(), ptr::null_mut()));
pg_call!(qual_cost, sift_ap_qual_cost, (qual:Ptr, root:Ptr, is_list:i64), ApQualCost);
pg_call!(page_costs, sift_ap_page_costs, (oid:u64), ApPageCosts);
pg_action!(free_stats_slot, sift_ap_free_stats_slot, (slot:Ptr));
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApVariableStats {
    pub(crate) numbers: Ptr,
    pub(crate) slot: Ptr,
    pub(crate) count: i64,
    pub(crate) found: u64,
    pub(crate) default_estimate: u64,
    pub(crate) unique: u64,
    pub(crate) distinct_count: f64,
    pub(crate) value: f64,
}
pg_call!(variable_stats, sift_ap_variable_stats, (root:Ptr, node:Ptr, kind:i64, initial:f64), ApVariableStats);
pg_call!(restriction_stats, sift_ap_restriction_stats, (root:Ptr, node:Ptr, rel:i64), ApRestrictionStats);
pg_call!(mcv_hit, sift_ap_mcv_hit, (root: Borrowed, node: Borrowed, rel:i64), u64);
pg_call!(variable_range, sift_ap_variable_range, (root: Borrowed, node: Borrowed, unique_only:u64), ApVariableRange);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApPacked {
    pub(crate) data: Ptr,
    pub(crate) packed: Ptr,
    pub(crate) len: u64,
}
pg_call!(constant_value, sift_ap_constant_value, (node:Ptr, mode:i64), ApConstant);
pg_call!(pub copy_datum, sift_ap_copy_datum, (value:u64, byval:i64, len:i64), u64);
pg_direct!(pub(crate) datum_equal(lhs: u64, rhs: u64, byval: i64, len: i64) -> u64 => u64::from(externs::datumIsEqual(lhs as usize, rhs as usize, byval != 0, len as c_int)));
pg_call!(image_hash, sift_ap_image_hash, (value:u64, byval:i64, len:i64), u64);
pg_call!(image_equal, sift_ap_image_equal, (lhs:u64, rhs:u64, byval:i64, len:i64), u64);
pg_call!(datum_hash, sift_ap_datum_hash, (value:u64, byval:i64, len:i64), u64);
pg_call!(packed_bytes, sift_ap_packed_bytes, (value:u64), ApPacked);
pg_call!(bytea_const, sift_ap_bytea_const, (len:u64, data: Borrowed), Ptr);
pg_action!(copy_interval, sift_ap_copy_interval, (value:u64, dest:Ptr));
pg_call!(text_datum, sift_ap_text_datum, (value:Ptr), u64);
unsafe extern "C" {
    fn sift_ap_text_cstring(value: u64, out: *mut *mut core::ffi::c_char, err: *mut SiftErrBuf) -> SiftStatus;
}
pub(crate) fn text_to_cstring(value: u64) -> Result<*mut core::ffi::c_char, SiftError> {
    let mut out = ptr::null_mut();
    unsafe { sift_pg_base::host_result!(sift_ap_text_cstring(value, &raw mut out)) }?;
    Ok(out)
}
pg_direct!(pub(crate) text_with_len(value: Ptr, len: i64) -> Ptr => server::cstring_to_text_with_len(value.cast(), len as c_int).cast());
pg_direct!(pub(crate) call_unary(fn_oid: u64, coll: u64, value: u64) -> u64 => externs::OidFunctionCall1Coll(fn_oid as u32, coll as u32, value as usize) as u64);
pg_direct!(pub(crate) call_binary_bool(fn_oid: u64, coll: u64, lhs: u64, rhs: u64) -> u64 => u64::from(externs::OidFunctionCall2Coll(fn_oid as u32, coll as u32, lhs as usize, rhs as usize) != 0));
pg_call!(compare_range, sift_ap_compare_range, (cache: Borrowed, lhs:u64, rhs:u64), i64);
pg_call!(timezone, sift_ap_timezone, (name:Ptr), Ptr);
pg_call!(pages_fetched, sift_ap_pages_fetched, (tuples:f64, pages:f64, index_pages:f64, root:Ptr), f64);
pg_call!(pub datum_size, sift_ap_datum_size, (value:u64, byval:u64, len:i64), u64);
pg_call!(expanded, sift_ap_expanded, (value:u64), u64);
pg_call!(numeric, sift_ap_numeric, (value:i64), u64);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApArrayInfo {
    pub(crate) array: Ptr,
    pub(crate) element: u64,
    pub(crate) dimensions: i64,
    pub(crate) count: i64,
    pub(crate) has_nulls: i64,
}
pg_call!(array_info, sift_ap_array_info, (value:u64), ApArrayInfo);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApEvaluation {
    pub(crate) ok: u64,
    pub(crate) node: Ptr,
}
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApStep {
    pub(crate) ok: u64,
    pub(crate) comparison: u64,
    pub(crate) node: Ptr,
    pub(crate) next: u64,
}
pg_call!(construct_array, sift_ap_construct_array, (values:Ptr, nulls:Ptr, ty:u64, layout:u64, count:i64, len:i64), Ptr);
pg_call!(exact_integer, sift_ap_exact_integer, (value:Ptr), ApInteger);
pg_call!(finite_double, sift_ap_finite_double, (value:Ptr), ApDouble);
pg_call!(numeric_compare, sift_ap_numeric_compare, (lhs:u64, rhs:u64, integer:i64), i64);
pg_call!(numeric_out, sift_ap_numeric_out, (value:u64), Ptr);
pg_call!(truncate_date, sift_ap_truncate_date, (unit:u64, date:i64), i64);
pg_call!(timestamp_bounds, sift_ap_timestamp_bounds, (kind:u64, unit:Ptr, step:Ptr, start:i64, end:i64), ApTimestampBounds);
pg_call!(evaluate_node, sift_ap_evaluate_node, (kind:i64, node:Ptr), ApEvaluation);
pg_call!(evaluate_step, sift_ap_evaluate_step, (flags:u64, temporal:i64, start:Ptr, end:Ptr, step:Ptr), ApStep);
pg_call!(numeric_key, sift_ap_numeric_key, (value:u64, nearest:u64, digits:i64), ApNumericKey);
pg_call!(range_empty, sift_ap_range_empty, (value:u64), u64);
pg_call!(make_range, sift_ap_make_range, (cache:Ptr, lower:u64, upper:u64, flags:u64), u64);
pg_call!(range_bounds, sift_ap_range_bounds, (ty:u64, value:u64), ApRangeBounds);
pg_call!(range_dates, sift_ap_range_dates, (node: Borrowed), ApRangeDates);
pg_call!(range_value, sift_ap_range_value, (value:u64), Ptr);
pg_call!(transaction_info, sift_ap_transaction_info, (oid:u64), ApTransaction);
pg_call!(range_compare, sift_ap_range_compare, (cache: Borrowed, lhs: Borrowed, rhs: Borrowed), i64);
pg_call!(range_overlap, sift_ap_range_overlap, (cache: Borrowed, lhs: Borrowed, rhs: Borrowed), u64);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApJsonRoot {
    pub(crate) root: Ptr,
    pub(crate) numeric: Ptr,
    pub(crate) flags: u64,
    pub(crate) count: i64,
    pub(crate) kind: i64,
}
pg_call!(json_root, sift_ap_json_root, (datum:u64, scalar: Borrowed), ApJsonRoot);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApJsonNext {
    pub(crate) iterator: Ptr,
    pub(crate) data: Ptr,
    pub(crate) flags: u64,
    pub(crate) token: i64,
    pub(crate) kind: i64,
    pub(crate) len: i64,
}
pg_call!(json_next, sift_ap_json_next, (iterator:Ptr, value:Ptr, skip:i64), ApJsonNext);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApJsonKey {
    pub(crate) data: Ptr,
    pub(crate) kind: i64,
    pub(crate) len: i64,
}
pg_call!(json_key, sift_ap_json_key, (json:Ptr, key:Ptr, len:i64), ApJsonKey);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApJsonPush {
    pub(crate) value: Ptr,
    pub(crate) pairs: i64,
}
pg_call!(json_push, sift_ap_json_push, (build:Ptr, token:i64, value:Ptr), ApJsonPush);
pg_call!(json_sizes, sift_ap_json_sizes, (), ApJsonSizes);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApJsonPath {
    pub(crate) path: Ptr,
    pub(crate) header: u64,
}
pg_call!(json_path, sift_ap_json_path, (datum:u64), ApJsonPath);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApJsonFind {
    pub(crate) value: Ptr,
    pub(crate) size: *mut c_void,
}
pg_call!(json_find, sift_ap_json_find, (json:Ptr, name:Ptr), ApJsonFind);
pg_call!(json_iter, sift_ap_json_iter, (root:Ptr), Ptr);
pg_call!(json_datum, sift_ap_json_datum, (value:Ptr), u64);
pg_call!(json_literal, sift_ap_json_literal, (value:Ptr, lit:Ptr), u64);
pg_call!(path_init, sift_ap_path_init, (path:Ptr, item:Ptr), i64);
pg_call!(path_next, sift_ap_path_next, (item:Ptr, next:Ptr), ApPathNext);
pg_call!(path_arg, sift_ap_path_arg, (item:Ptr, arg:Ptr), i64);
pg_call!(path_args, sift_ap_path_args, (item:Ptr, lhs:Ptr, rhs:Ptr), ApPathArgs);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApPathString {
    pub(crate) data: Ptr,
    pub(crate) len: i64,
}
pg_call!(path_string, sift_ap_path_string, (item:Ptr), ApPathString);
pg_call!(path_key, sift_ap_path_key, (item:Ptr), Ptr);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApPathVars {
    pub(crate) vars: Ptr,
    pub(crate) ok: u64,
}
pg_call!(path_vars, sift_ap_path_vars, (node:Ptr), ApPathVars);
pg_call!(path_has_next, sift_ap_path_has_next, (item:Ptr), u64);
pg_call!(path_compare, sift_ap_path_compare, (item:Ptr), u64);
pg_call!(path_literal, sift_ap_path_literal, (item:Ptr, vars:Ptr, lit:Ptr), u64);
pg_direct!(pub(crate) base_rel(root: Ptr, relid: i64) -> Ptr => externs::find_base_rel(root.cast(), relid as c_int).cast());
pg_direct!(pub(crate) join_rel(root: Ptr, relids: Ptr) -> Ptr => externs::find_join_rel(root.cast(), relids.cast()).cast());
pg_call!(placeholder_eval, sift_ap_placeholder_eval, (root:Ptr, var:Ptr), Ptr);
pg_call!(pathkeys_contained, sift_ap_pathkeys_contained, (keys:Ptr, other:Ptr), u64);
pg_call!(sort_pathkeys, sift_ap_sort_pathkeys, (root:Ptr, clauses:Ptr, targets:Ptr), Ptr);
pg_call!(group_hashable, sift_ap_group_hashable, (group:Ptr), u64);
pub(crate) fn hash_limit() -> Result<u64, SiftError> {
    Ok(sift_pg_sys::pg::get_hash_memory_limit() as u64)
}
pg_call!(parallel_safe, sift_ap_parallel_safe, (root:Ptr, node:Ptr), u64);
pg_direct!(pub(crate) sort_expression(clause: Ptr, targets: Ptr) -> Ptr => server::get_sortgroupclause_expr(clause.cast(), targets.cast()));
pg_call!(sort_expressions, sift_ap_sort_expressions, (clauses:Ptr, targets:Ptr), Ptr);
pg_call!(assign_group_ref, sift_ap_assign_group_ref, (entry:Ptr, targets:Ptr), u64);
pg_call!(target_member, sift_ap_target_member, (expr:Ptr, targets:Ptr), Ptr);
#[inline]
pub(crate) fn nonjunk_count(targets: Ptr) -> Result<u64, SiftError> {
    // SAFETY: targets is NIL or a live list of target entries.
    let entries = unsafe { sift_pg_base::pg::borrow::PgListRef::<sys::TargetEntry>::from_raw(targets.cast()) };
    Ok(entries.iter().flatten().filter(|e| !e.resjunk()).count() as u64)
}
pg_call!(group_sets, sift_ap_group_sets, (sets:Ptr, distinct:u64, limit:i64), Ptr);
pg_call!(group_clause, sift_ap_group_clause, (refno:u64, clauses:Ptr), Ptr);
pg_call!(deparse, sift_ap_deparse, (expr:Ptr, oid:u64, prefix:u64, implicit:u64), Ptr);
pg_call!(pathkeys_prefix, sift_ap_pathkeys_prefix, (keys: Borrowed, other: Borrowed), ApPathPrefix);
pg_call!(equivalent_members, sift_ap_equivalent_members, (group: Borrowed, relid:i64), Ptr);
pg_direct!(pub(crate) explain_text(state: Ptr, key: Ptr, value: Ptr) -> () => server::ExplainPropertyText(key.cast(), value.cast(), state.cast()));
pg_direct!(pub(crate) explain_integer(state: Ptr, key: Ptr, value: i64) -> () => server::ExplainPropertyInteger(key.cast(), ptr::null(), value, state.cast()));
pg_direct!(pub(crate) explain_list(state: Ptr, key: Ptr, value: Ptr) -> () => server::ExplainPropertyList(key.cast(), value.cast(), state.cast()));
pg_action!(cheapest, sift_ap_cheapest, (rel:Ptr));
pg_call!(sort_path, sift_ap_sort_path, (root:Ptr, rel:Ptr, path:Ptr, keys:Ptr, limit:f64), Ptr);
pg_call!(incremental_sort, sift_ap_incremental_sort, (root:Ptr, rel:Ptr, path:Ptr, keys:Ptr, presorted:i64, limit:f64), Ptr);
pg_call!(project_path, sift_ap_project_path, (root:Ptr, rel:Ptr, path:Ptr, target:Ptr), Ptr);
pg_call!(subquery_path, sift_ap_subquery_path, (root:Ptr, rel:Ptr, path:Ptr, trivial:u64, keys:Ptr, outer:Ptr), Ptr);
pg_call!(aggregate_path, sift_ap_aggregate_path, (root: Borrowed, rel: Borrowed, path: Borrowed, target: Borrowed, strategy:u64, group: Borrowed, qual: Borrowed, groups:f64), Ptr);
pg_call!(grouping_path, sift_ap_grouping_path, (root:Ptr, rel:Ptr, path:Ptr, having:Ptr, strategy:u64, rollups:Ptr), Ptr);
pg_direct!(pub(crate) empty_target() -> Ptr => server::create_empty_pathtarget().cast());
pg_direct!(pub(crate) copy_target(target: Ptr) -> Ptr => externs::copy_pathtarget(target.cast()).cast());
pg_direct!(pub(crate) add_column(target: Ptr, expr: Ptr, refno: u64) -> () => server::add_column_to_pathtarget(target.cast(), expr, refno as u32));
pg_direct!(pub(crate) cost_target(root: Ptr, target: Ptr) -> () => server::set_pathtarget_cost_width(root.cast(), target.cast()));
pg_action!(adjust_disabled, sift_ap_adjust_disabled, (path: Borrowed, lhs: Borrowed, rhs: Borrowed));
pg_call!(sort_operator, sift_ap_sort_operator, (key:Ptr, ty:u64), u64);
pg_call!(outer_nulling, sift_ap_outer_nulling, (root:Ptr, var:Ptr), Ptr);
pg_call!(copy_custom, sift_ap_copy_custom, (path:Ptr), Ptr);
pg_call!(hashjoin_path, sift_ap_hashjoin_path, (root:Ptr, rel:Ptr, kind:u64, outer:Ptr, inner:Ptr, extra:Ptr, clauses:Ptr, parallel:i64, aware:u64, restricts:Ptr, required:Ptr), Ptr);
pg_direct!(pub(crate) target_from_list(targets: NodeOpt<'_>) -> Option<sift_pg_base::pg::borrow::PgRef<'_, sys::pg::PathTarget>> => sift_pg_base::pg::borrow::PgRef::from_raw(externs::make_pathtarget_from_tlist(targets.as_ptr().cast()).cast()));
pg_call!(postgres_path, sift_ap_postgres_path, (root: Borrowed, rel: Borrowed, input: Borrowed, target: Borrowed, keys: Borrowed, rows:f64), Ptr);
pg_call!(copy_path, sift_ap_copy_path, (path: Borrowed), Ptr);
pg_call!(sort_tle, sift_ap_sort_tle, (clause:Ptr, targets:Ptr), Ptr);
pg_call!(restrict_info, sift_ap_restrict_info, (root:Ptr, expr:Ptr), Ptr);
pg_call!(join_clause, sift_ap_join_clause, (root:Ptr, lhs:Ptr, rhs:Ptr), u64);
pg_call!(index_operand, sift_ap_index_operand, (index: Borrowed, expr: Borrowed, column:i64), u64);
pg_call!(parallel_inner, sift_ap_parallel_inner, (paths: Borrowed), Ptr);
pg_call!(compare_total, sift_ap_compare_total, (lhs:Ptr, rhs:Ptr), i64);
pg_call!(compare_startup, sift_ap_compare_startup, (lhs:Ptr, rhs:Ptr, fractional:u64, fraction:f64), i64);
pg_call!(sort_cost, sift_ap_sort_cost, (root:Ptr, input:f64, rows:f64, width:i64, comparison:f64, memory:i64, limit:f64), ApSortCost);
pg_call!(disabled_sort_cost, sift_ap_disabled_sort_cost, (), f64);
pg_call!(unique_path, sift_ap_unique_path, (root:Ptr, rel:Ptr, path:Ptr, info:Ptr), Ptr);
pg_call!(boolean_node, sift_ap_boolean_node, (value:u64), Ptr);
pg_call!(join_callback, sift_ap_join_callback, (index:u64), Ptr);
pg_action!(left_join_paths, sift_ap_left_join_paths, (planner:Ptr, left_rel:Ptr, right_rel:Ptr, info:Ptr, ids:Ptr));
pg_action!(materialize_paths, sift_ap_materialize_paths, (planner: Borrowed, join_rel: Borrowed, inner_rel: Borrowed, extra: Borrowed, kind:u64, paths: Borrowed, count:i64));
pg_action!(count_join, sift_ap_count_join, ());
pg_call!(disabled_nodes, sift_ap_disabled_nodes, (path:Ptr), u64);
pg_call!(compare_disabled, sift_ap_compare_disabled, (lhs: Borrowed, rhs: Borrowed), ApDisabled);
pg_action!(set_disabled, sift_ap_set_disabled, (path:Ptr, count:i64));
pg_call!(allow_materialize, sift_ap_allow_materialize, (extra: Borrowed), u64);
pg_call!(unique_subpath, sift_ap_unique_subpath, (path:Ptr), Ptr);
pg_call!(join_type, sift_ap_join_type, (kind:u64), u64);
pg_direct!(pub(crate) node_string(node: NodeOpt<'_>) -> Ptr => sift_pg_agg_exec::abi::pg_sys::nodeToString(node.as_ptr().cast()).cast());
pg_direct!(pub(crate) format_type(oid: u64) -> Ptr => sift_pg_sys::pg::format_type_be(oid as u32).cast());
pg_call!(pushed_down, sift_ap_pushed_down, (info:Ptr, ids:Ptr), u64);
pg_action!(record_open, sift_ap_record_open, (record: Borrowed, value:u64, context: Borrowed, ordinal:i64, error: Borrowed));
pg_call!(record_check, sift_ap_record_check, (record: Borrowed, value:u64, context: Borrowed), Ptr);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApRecordInput {
    pub(crate) error: Ptr,
    pub(crate) ok: u64,
    pub(crate) value: u64,
}
pg_call!(record_input, sift_ap_record_input, (record: Borrowed, text: Borrowed, index:i64), ApRecordInput);
pg_call!(record_value, sift_ap_record_value, (record: Borrowed, value:u64), ApRecordValue);
type PipeFilter = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
pg_call!(pipe_filter, sift_ap_pipe_filter, (pipe: Ptr, callback: PipeFilter, context: Ptr), Ptr);
pg_action!(raise_error, sift_ap_raise_error, (error: Borrowed));
pg_call!(extra_slot, sift_ap_extra_slot, (estate:Ptr, desc:Ptr), Ptr);
unsafe extern "C" {
    pub(crate) fn sift_ap_raise_reader() -> Ptr;
}
pg_call!(init_node, sift_ap_init_node, (plan:Ptr, estate:Ptr, flags:i64), Ptr);
pg_call!(pub init_expr, sift_ap_init_expr, (expr:Ptr, state:Ptr), Ptr);
pg_call!(init_qual, sift_ap_init_qual, (qual:Ptr, state:Ptr), Ptr);
pg_call!(pub store_virtual, sift_ap_store_virtual, (slot:Ptr), Ptr);
pg_call!(copy_slot, sift_ap_copy_slot, (dest:Ptr, src:Ptr), Ptr);
pg_call!(project, sift_ap_project, (projection: Borrowed), Ptr);
pg_call!(pub single_slot, sift_ap_single_slot, (desc:Ptr, minimal:i64), Ptr);
pg_call!(null_tuple, sift_ap_null_tuple, (slot:Ptr), Ptr);
pg_direct!(pub template_desc(natts: i64) -> Ptr => server::CreateTemplateTupleDesc(natts as c_int).cast());
pg_direct!(pub(crate) create_estate() -> Ptr => server::CreateExecutorState().cast());
pg_direct!(pub(crate) store_ops(oid: u64, table: bool) -> Ptr => crate::hooks::sift_store_ops_require(oid as u32, table).cast_mut().cast());
pg_direct!(pub(crate) table_slot(rel: Ptr) -> Ptr => server::table_slot_create(rel.cast(), ptr::null_mut()).cast());
pg_direct!(pub(crate) standalone_context() -> Ptr => crate::plan::host::externs::CreateStandaloneExprContext().cast());
pg_direct!(pub(crate) expr_context(estate: Ptr) -> Ptr => server::CreateExprContext(estate.cast()).cast());
pg_call!(result_desc, sift_ap_result_desc, (state: Borrowed), Ptr);
pg_call!(route_callback, sift_ap_route_callback, (), Ptr);
pg_direct!(pub(crate) end_node(state: Ptr) -> () => server::ExecEndNode(state));
pg_action!(rescan, sift_ap_rescan, (state:Ptr));
pg_action!(runtime_keys, sift_ap_runtime_keys, (context:Ptr, keys:Ptr, count:i64));
pg_action!(custom_rescan, sift_ap_custom_rescan, (state: Borrowed));
pg_action!(pub clear_tuple, sift_ap_clear_tuple, (slot:Ptr));
pg_direct!(pub drop_slot(slot: Ptr) -> () => server::ExecDropSingleTupleTableSlot(slot.cast()));
pg_action!(store_minimal, sift_ap_store_minimal, (tuple: Borrowed, slot: Borrowed));
pg_direct!(pub(crate) init_attribute(desc: Ptr, att: i64, ty: u64) -> () => server::TupleDescInitEntry(desc.cast(), att as i16, ptr::null(), ty as u32, -1, 0));
pg_direct!(pub(crate) free_estate(estate: Ptr) -> () => externs::FreeExecutorState(estate.cast()));
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApProcNode {
    pub(crate) slot: Ptr,
    pub(crate) is_null: *mut c_void,
}
pg_call!(proc_node, sift_ap_proc_node, (state:Ptr), ApProcNode);
pg_call!(eval_switch, sift_ap_eval_switch, (expr:Ptr, context:Ptr), ApEvalValue);
pg_call!(eval_expr, sift_ap_eval_expr, (expr:Ptr, context:Ptr), ApEvalValue);
pg_call!(exec_qual, sift_ap_exec_qual, (expr:Ptr, context:Ptr, slot:Ptr), u64);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApSlotInfo {
    pub(crate) values: Ptr,
    pub(crate) nulls: Ptr,
    pub(crate) desc: Ptr,
    pub(crate) is_null: u64,
    pub(crate) natts: u64,
}
pg_call!(slot_info, sift_ap_slot_info, (slot:Ptr, all:i64), ApSlotInfo);
pg_call!(slot_attr, sift_ap_slot_attr, (slot:Ptr, att:i64), ApEvalValue);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApMinimalTuple {
    pub(crate) tuple: Ptr,
    pub(crate) len: *mut c_void,
}
pg_call!(minimal_tuple, sift_ap_minimal_tuple, (slot:Ptr), ApMinimalTuple);
pg_call!(scope_shell, sift_ap_scope_shell, (shell:Ptr, state:Ptr, write:i64), Ptr);

#[repr(C)]
#[derive(Default, Debug)]
pub(crate) struct ApJsonScalar {
    pub(crate) data: Ptr,
    pub(crate) length: u64,
    pub(crate) kind: u32,
    pub(crate) scalar: bool,
    pub(crate) boolean: bool,
}
unsafe extern "C" {
    fn sift_ap_json_scalar(
        data: *const u8,
        length: u64,
        render: bool,
        out: *mut ApJsonScalar,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
pub(crate) fn json_scalar(data: &[u8], render: bool) -> Result<ApJsonScalar, SiftError> {
    let mut out = ApJsonScalar::default();
    unsafe { sift_pg_base::host_result!(sift_ap_json_scalar(data.as_ptr(), data.len() as u64, render, &raw mut out)) }?;
    Ok(out)
}
pub type InputFunction = unsafe extern "C" fn(*mut sift_abi::HostCallInfo) -> u64;
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApRegistration {
    pub(crate) ok: u64,
    pub(crate) id: u64,
}
pg_call!(register_qual,sift_ap_register_qual,(plan:Ptr,quals:Ptr),ApRegistration);
pg_call!(scope_layout,sift_ap_scope_layout,(scope:Ptr,rel:Ptr,ord:i32,layout:Ptr),bool);
pg_call!(base_plan,sift_ap_base_plan,(query:Ptr,text:Ptr,options:i32,params:Ptr),Ptr);
pg_call!(plan_resolver, sift_ap_plan_resolver, (plan:Ptr), crate::plan::abi::rewrite::CSiftAggResolver);
pub(crate) fn open_scan_source(oid: u32, table: bool) -> Result<Ptr, SiftError> {
    let open = if table { table_open } else { index_open };
    open(oid.into(), sift_pg_base::pg::LockMode::ACCESS_SHARE)
}
pub(crate) fn close_scan_source(rel: Ptr, table: bool) -> Result<(), SiftError> {
    let close = if table { table_close } else { index_close };
    close(rel, sift_pg_base::pg::LockMode::NO_LOCK)
}
pg_action!(pipe_sink, sift_ap_pipe_sink,(pipe:Ptr,batch:Ptr,keys:Ptr,args:Ptr));
pg_call!(quals_keys, sift_ap_quals_keys, (ops: Ptr, quals: Ptr, keys: Ptr, count: Ptr), bool);
pg_call!(zone_compile, sift_ap_zone_compile, (ops: Ptr, heap: Ptr, index_quals: Ptr, json_quals: Ptr, context: Ptr), Ptr);
pg_action!(zone_bind, sift_ap_zone_bind, (ops: Ptr, heap: Ptr, quals: Ptr, econtext: Ptr));
pg_action!(key_members, sift_ap_key_members, (ops: Ptr, heap: Ptr, index_rel: Ptr, ord: i32, snap: Ptr, key_type: u32, keys: Ptr, nkeys: i32, member_type: u32, quals: Ptr, nquals: i32, context: Ptr, by_key: bool, members: Ptr, router: Ptr));
pg_action!(router_counts, sift_ap_router_counts, (ops: Ptr, router: Ptr, kept: Ptr, total: Ptr));
pg_call!(range_prune, sift_ap_range_prune, (ops: Ptr, index_oid: u32, quals: Ptr), f64);
pg_call!(preagg_answered, sift_ap_preagg_answered, (ops: Ptr, relid: u32, is_table: bool, spec: Ptr, quals: Ptr), f64);
pg_call!(keeps_cubes, sift_ap_keeps_cubes, (ops: Ptr, relid: u32, is_table: bool), bool);
pg_call!(probe_members, sift_ap_probe_members, (ops: Ptr, index_rel: Ptr, summary: Ptr, ord: i32, snap: Ptr, keys: Ptr, nkeys: i32, members: Ptr, nmembers: i32, keep: Ptr), bool);
pg_action!(ensure_col, sift_ap_ensure_col, (ops: Ptr, col: u32));
pg_call!(connection, sift_ap_connection, (ops: Ptr, heap: Ptr, index_rel: Ptr, fk: i16, parent: u32, key: i16, parent_index: Ptr), i32);
pg_call!(connection_proof, sift_ap_connection_proof, (ops: Ptr, index_rel: Ptr, connection: i32, stamp: Ptr, clean: Ptr), Ptr);
pg_call!(source_next, sift_ap_source_next, (ops: Ptr, batch: Ptr), bool);
pg_action!(source_raise, sift_ap_source_raise, (ops: Ptr, col: i32, tag: u64));
pg_action!(source_finish, sift_ap_source_finish, (ops: Ptr));
pg_call!(store_schema, sift_ap_store_schema, (ops: Ptr, relid: u32, is_table: bool, schema: Ptr), bool);
pg_call!(scope_readable, sift_ap_scope_readable, (ops: Ptr, rel: Ptr), bool);
pg_call!(scope_count, sift_ap_scope_count, (ops: Ptr, rel: Ptr), i32);
pg_action!(scope_topk, sift_ap_scope_topk, (ops: Ptr, root: Ptr, input_rel: Ptr, output_rel: Ptr));
pg_action!(scope_upper, sift_ap_scope_upper, (ops: Ptr, root: Ptr, input_rel: Ptr, output_rel: Ptr, extra: Ptr));
pg_call!(leading_attribute, sift_ap_leading_attribute, (ops: Ptr, relid: u32, is_table: bool), i32);
pg_call!(resolve_column, sift_ap_resolve_column, (ops: Ptr, expr: Ptr, numeric: bool, column: Ptr), bool);
pg_direct!(pub(crate) direct_function(function: InputFunction, datum: u64) -> u64 => sift_pg_agg_abi::externs::DirectFunctionCall1Coll(function,0,datum));
pg_call!(parse_input, sift_ap_parse_input, (input: InputFunction, text: Ptr), ApRecordValue);
pg_call!(session_zone, sift_ap_session_zone, (name: Ptr), Ptr);
pg_call!(window_run, sift_ap_window_run, (context: Borrowed, spec: Borrowed, source: Borrowed, carry: Borrowed, emit: Borrowed, arg: Borrowed), Ptr);
pg_action!(datebin_check, sift_ap_datebin_check, (status: u64));
pg_action!(bigint_overflow, sift_ap_bigint_overflow, ());
pub(crate) fn widen(value: u64) -> Result<f64, SiftError> {
    Ok(float4::wide(f32::from_bits(value as u32)))
}
pub(crate) fn float4(value: f64) -> Result<u64, SiftError> {
    Ok(float4::datum(value) as u64)
}
pub fn float8(value: f64) -> Result<u64, SiftError> {
    Ok(value.to_bits())
}
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApCteRead {
    pub(crate) read: Ptr,
    pub(crate) found: bool,
}
pg_call!(cte_plan, sift_ap_cte_plan, (adaptive: Borrowed, query: Borrowed, plain: Borrowed), Ptr);
pg_call!(cte_plan_context, sift_ap_cte_plan_context, (adaptive: Borrowed), Ptr);
pg_action!(cte_memo_tables, sift_ap_cte_memo_tables, (memo: Borrowed));
pg_call!(cte_read_enter, sift_ap_cte_read_enter, (memo: Borrowed, owner: Borrowed, cte: Borrowed), ApCteRead);
pg_action!(cte_mark, sift_ap_cte_mark, (walk: Borrowed, owner: Borrowed, cte: Borrowed, read: Borrowed));
pub(crate) type RelationStatsHook = unsafe extern "C" fn(*mut sift_abi::HostPlannerInfo, Ptr, i16, Ptr) -> bool;
type StatsHook = Option<RelationStatsHook>;
pg_call!(swap_relation_stats_hook, sift_ap_cte_swap_relation_stats_hook, (hook: StatsHook), StatsHook);
pg_action!(cte_member_col, sift_ap_cte_member_col, (plan: Borrowed, attno: i32, column: Ptr));
pg_call!(cte_datum_resolver, sift_ap_cte_datum_resolver, (), Ptr);
pg_call!(cte_unnest_elems, sift_ap_cte_unnest_elems, (plan: Borrowed, node: Borrowed), Ptr);
pg_action!(cte_copy_att, sift_ap_cte_copy_att, (dst: Ptr, index: i64, src: Ptr, attribute: i64));
pg_action!(cte_test_inval, sift_ap_cte_test_inval, (relid: u32, index: Ptr));
