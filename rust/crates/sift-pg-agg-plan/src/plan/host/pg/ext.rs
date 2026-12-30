use super::*;
use core::ffi::c_void;
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApExpressionInfo {
    pub(crate) ty: u64,
    pub(crate) collation: u64,
    pub(crate) input_collation: u64,
    pub(crate) typmod: i64,
}
pg_call!(expression_info, sift_ap_expression_info, (node: Ptr), ApExpressionInfo);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApTypeLayout {
    pub(crate) byval: u64,
    pub(crate) align: u64,
    pub(crate) collation: u64,
    pub(crate) len: i64,
    pub(crate) width: i64,
}
pg_call!(type_layout, sift_ap_type_layout, (oid:u32), ApTypeLayout);
pg_direct!(pub(crate) type_base(oid: u32) -> u64 => u64::from(sift_pg_agg_abi::externs::getBaseType(oid)));
pg_direct!(pub(crate) type_element(oid: u32) -> u64 => u64::from(externs::get_element_type(oid)));
pg_call!(type_array, sift_ap_type_array, (oid:u32), u64);
pg_call!(type_row, sift_ap_type_row, (oid:u32), u64);
pg_call!(type_is_array, sift_ap_type_is_array, (oid:u32), u64);
pg_call!(type_collatable, sift_ap_type_collatable, (oid:u32), u64);
pg_call!(type_byval, sift_ap_type_byval, (oid:u32), u64);
pg_direct!(pub(crate) type_len(oid: u32) -> i64 => i64::from(externs::get_typlen(oid)));
pg_call!(equal_image, sift_ap_equal_image, (oid:u32), u64);
pg_call!(binary_coercible, sift_ap_binary_coercible, (source:u32, target:u32), u64);
pg_direct!(pub(crate) deterministic(oid: u32) -> u64 => u64::from(sift_pg_agg_abi::externs::get_collation_isdeterministic(oid)));
pg_call!(btree_class, sift_ap_btree_class, (oid:u32), u64);
pg_call!(btree_family, sift_ap_btree_family, (oid:u32), u64);
pg_direct!(pub(crate) opclass_family(oid: u32) -> u64 => u64::from(externs::get_opclass_family(oid)));
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApSortOperators {
    pub(crate) sort: u64,
    pub(crate) eq: u64,
    pub(crate) hashable: u64,
}
pg_call!(sort_operators, sift_ap_sort_operators, (ty:u64, ordering:u64, equality:u64), ApSortOperators);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApEqualityOperator {
    pub(crate) eq: u64,
    pub(crate) reverse: u64,
}
pg_call!(equality_operator, sift_ap_equality_operator, (ordering:u64), ApEqualityOperator);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApJoinSupport {
    pub(crate) flags: u64,
    pub(crate) lhs: u64,
    pub(crate) rhs: u64,
}
pg_call!(join_support, sift_ap_join_support, (op:u64, ty:u64), ApJoinSupport);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApHashOperators {
    pub(crate) compatible: u64,
    pub(crate) lhs: u64,
    pub(crate) rhs: u64,
}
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
pg_direct!(pub(crate) in_family(left: u64, right: u64) -> u64 => u64::from(externs::op_in_opfamily(left as u32, right as u32)));
pg_call!(compatible_equality, sift_ap_compatible_equality, (left:u64, right:u64), u64);
pg_call!(family_member, sift_ap_family_member, (family:u64, lhs:u64, rhs:u64, number:i64), u64);
pg_direct!(pub(crate) family_proc(family: u64, lhs: u64, rhs: u64, number: i64) -> u64 => u64::from(server::get_opfamily_proc(family as u32, lhs as u32, rhs as u32, number as i16)));
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApAttrType {
    pub(crate) ty: u64,
    pub(crate) collation: u64,
    pub(crate) typmod: i64,
}
pg_direct!(pub(crate) attribute_layout(oid: u64, attno: i64) -> ApAttrType => {
    let (mut ty, mut typmod, mut coll) = (0u32, 0i32, 0u32);
    server::get_atttypetypmodcoll(oid as u32, attno as i16, &raw mut ty, &raw mut typmod, &raw mut coll);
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
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApConstraint {
    pub(crate) ok: u64,
    pub(crate) family: u64,
    pub(crate) collation: u64,
}
pg_call!(constraint_info, sift_ap_constraint_info, (foreign_key:i64, oid:u64, attno:i64, ref_oid:u64, ref_attno:i64, op:u64, family:u64, collation:u64), ApConstraint);
pg_action!(attribute_statistics, sift_ap_attribute_statistics, (entry:Ptr, data:Ptr, attno:i64));
pg_direct!(pub(crate) attribute_type(oid: u64, attno: i64) -> u64 => u64::from(externs::get_atttype(oid as u32, attno as i16)));
pg_direct!(pub(crate) relation_kind(oid: u64) -> u64 => u64::from(externs::get_rel_relkind(oid as u32) as u8));
pg_direct!(pub(crate) relation_am(oid: u64) -> u64 => u64::from(server::get_rel_relam(oid as u32)));
pg_call!(has_subclass, sift_ap_has_subclass, (oid:u64), u64);
pg_direct!(pub(crate) index_relation(oid: u64, missing_ok: u64) -> u64 => u64::from(externs::IndexGetRelation(oid as u32, missing_ok != 0)));
pg_direct!(pub(crate) table_close(rel: Ptr, lock: sift_pg_base::pg::LockMode) -> () => externs::table_close(rel.cast(), lock.as_raw()));
pg_direct!(pub(crate) table_open(oid: u64, lock: sift_pg_base::pg::LockMode) -> Ptr => server::table_open(oid as u32, lock.as_raw()).cast());
pg_direct!(pub(crate) relation_close(rel: Ptr, lock: sift_pg_base::pg::LockMode) -> () => externs::relation_close(rel.cast(), lock.as_raw()));
pg_direct!(pub(crate) relation_open(oid: u64, lock: sift_pg_base::pg::LockMode, optional: u64) -> Ptr => if optional != 0 { externs::try_relation_open(oid as u32, lock.as_raw()) } else { server::relation_open(oid as u32, lock.as_raw()) }.cast());
pg_direct!(pub(crate) index_close(rel: Ptr, lock: sift_pg_base::pg::LockMode) -> () => externs::index_close(rel.cast(), lock.as_raw()));
pg_direct!(pub(crate) index_open(oid: u64, lock: sift_pg_base::pg::LockMode) -> Ptr => server::index_open(oid as u32, lock.as_raw()).cast());
pg_call!(attribute_name, sift_ap_attribute_name, (oid:u64, attno:i64, missing_ok:u64), Ptr);
pg_direct!(pub(crate) relation_name(oid: u64) -> Ptr => externs::get_rel_name(oid as u32).cast());
pg_call!(inheritors, sift_ap_inheritors, (oid:u64, lock:i64), Ptr);
pg_call!(relation_indexes, sift_ap_relation_indexes, (rel:Ptr), Ptr);
pg_call!(index_predicate, sift_ap_index_predicate, (rel:Ptr), Ptr);
pg_call!(column_default, sift_ap_column_default, (rel:Ptr, attno:i64), Ptr);
pg_direct!(pub(crate) attribute_number(oid: u64, name: Ptr) -> u64 => i64::from(externs::get_attnum(oid as u32, name.cast())) as u64);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApProcedure {
    pub(crate) found: u64,
    pub(crate) flags: u64,
    pub(crate) namespace: u64,
    pub(crate) json_builder: u64,
    pub(crate) series: u64,
}
pg_call!(lookup_procedure, sift_ap_lookup_procedure, (oid:u64), ApProcedure);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApAggregate {
    pub(crate) found: u64,
    pub(crate) transition: u64,
    pub(crate) internal: u64,
    pub(crate) cost: f64,
}
pg_call!(lookup_aggregate, sift_ap_lookup_aggregate, (oid:u64, root:Ptr), ApAggregate);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApClass {
    pub(crate) found: u64,
    pub(crate) am: u64,
    pub(crate) tablespace: u64,
    pub(crate) pages: f64,
    pub(crate) tuples: f64,
}
pg_call!(lookup_class, sift_ap_lookup_class, (oid:u64), ApClass);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApIndex {
    pub(crate) found: u64,
    pub(crate) flags: u64,
    pub(crate) relation: u64,
    pub(crate) keys: i64,
    pub(crate) attributes: i64,
    pub(crate) first: i64,
    pub(crate) key: i64,
}
pg_call!(lookup_index, sift_ap_lookup_index, (oid:u64, att:i64), ApIndex);
pg_call!(lookup_not_null, sift_ap_lookup_not_null, (oid:u64, att:i64), u64);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApColumnStats {
    pub(crate) found: u64,
    pub(crate) nan: u64,
    pub(crate) distinct_count: f64,
    pub(crate) width: f64,
}
pg_call!(lookup_column_stats, sift_ap_lookup_column_stats, (oid:u64, att:i64, ty:u64), ApColumnStats);
pg_call!(index_am, sift_ap_index_am, (name:Ptr, len:u64), u64);
pg_call!(qualified_name, sift_ap_qualified_name, (oid:u64), Ptr);
pg_call!(literal, sift_ap_literal, (value:Ptr, len:u64), Ptr);
pg_call!(namespace, sift_ap_namespace, (name:Ptr), u64);
pg_call!(average_width, sift_ap_average_width, (oid:u64, att:u64), i64);
pg_direct!(pub(crate) clauselist_selectivity(root: Ptr, clauses: Ptr, rel: i64, join_type: i64, join_info: Ptr) -> f64 => server::clauselist_selectivity(root.cast(), clauses.cast(), rel as c_int, join_type as c_int, join_info.cast()));
pg_call!(clause_selectivity, sift_ap_clause_selectivity, (root:Ptr, clauses:Ptr, rel:i64, join_type:i64, join_info:Ptr), f64);
pg_nothrow!(pub(crate) clamp_rows(rows: f64) -> f64 => externs::clamp_row_est(rows));
pg_direct!(pub(crate) estimate_groups(root: Ptr, expressions: Ptr, rows: f64) -> f64 => server::estimate_num_groups(root.cast(), expressions.cast(), rows, ptr::null_mut(), ptr::null_mut()));
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApQualCost {
    pub(crate) startup: f64,
    pub(crate) per_tuple: f64,
}
pg_call!(qual_cost, sift_ap_qual_cost, (qual:Ptr, root:Ptr, is_list:i64), ApQualCost);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApPageCosts {
    pub(crate) random: f64,
    pub(crate) sequential: f64,
}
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
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApRestrictionStats {
    pub(crate) found: u64,
    pub(crate) has_stats: u64,
}
pg_call!(restriction_stats, sift_ap_restriction_stats, (root:Ptr, node:Ptr, rel:i64), ApRestrictionStats);
pg_call!(mcv_hit, sift_ap_mcv_hit, (root:Ptr, node:Ptr, rel:i64), u64);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApVariableRange {
    pub(crate) found: u64,
    pub(crate) default_estimate: u64,
    pub(crate) lo: i64,
    pub(crate) hi: i64,
    pub(crate) distinct_count: f64,
}
pg_call!(variable_range, sift_ap_variable_range, (root:Ptr, node:Ptr, unique_only:u64), ApVariableRange);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApConstant {
    pub(crate) is_null: u64,
    pub(crate) ty: u64,
    pub(crate) value: u64,
    pub(crate) finite: u64,
    pub(crate) date_or_sign: u64,
    pub(crate) months_days: u64,
    pub(crate) time: u64,
}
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
pg_call!(bytea_const, sift_ap_bytea_const, (len:u64, data:Ptr), Ptr);
pg_action!(copy_interval, sift_ap_copy_interval, (value:u64, dest:Ptr));
pg_call!(text_datum, sift_ap_text_datum, (value:Ptr), u64);
pg_call!(text_cstring, sift_ap_text_cstring, (value:u64), Ptr);
pg_direct!(pub(crate) text_with_len(value: Ptr, len: i64) -> Ptr => server::cstring_to_text_with_len(value.cast(), len as c_int).cast());
pg_direct!(pub(crate) call_unary(fn_oid: u64, coll: u64, value: u64) -> u64 => externs::OidFunctionCall1Coll(fn_oid as u32, coll as u32, value as usize) as u64);
pg_direct!(pub(crate) call_binary_bool(fn_oid: u64, coll: u64, lhs: u64, rhs: u64) -> u64 => u64::from(externs::OidFunctionCall2Coll(fn_oid as u32, coll as u32, lhs as usize, rhs as usize) != 0));
pg_call!(compare_range, sift_ap_compare_range, (cache:Ptr, lhs:u64, rhs:u64), i64);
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
pub(crate) struct ApArrayValues {
    pub(crate) values: Ptr,
    pub(crate) nulls: Ptr,
    pub(crate) count: i64,
}
pg_call!(array_values, sift_ap_array_values, (array:Ptr, ty:u64, len:i64, byval:i64, align:i64), ApArrayValues);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApInteger {
    pub(crate) exact: u64,
    pub(crate) integer: i64,
}
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApDouble {
    pub(crate) finite: u64,
    pub(crate) value: f64,
}
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApTimestampBounds {
    pub(crate) lo: u64,
    pub(crate) hi: u64,
    pub(crate) next: u64,
}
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
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApIntervalBounds {
    pub(crate) ok: u64,
    pub(crate) lo: i64,
    pub(crate) hi: i64,
}
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApNumericKey {
    pub(crate) key: u64,
    pub(crate) lo: i64,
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
pg_call!(interval_bounds, sift_ap_interval_bounds, (node:Ptr), ApIntervalBounds);
pg_call!(numeric_key, sift_ap_numeric_key, (value:u64, nearest:u64, digits:i64), ApNumericKey);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApRangeBounds {
    pub(crate) flags: u64,
    pub(crate) lo: u64,
    pub(crate) hi: u64,
}
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApRangeDates {
    pub(crate) valid: u64,
    pub(crate) lo: f64,
    pub(crate) hi: f64,
}
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApTransaction {
    pub(crate) subclass: u64,
    pub(crate) user_id: u64,
    pub(crate) finite: u64,
    pub(crate) timestamp: u64,
}
pg_call!(range_empty, sift_ap_range_empty, (value:u64), u64);
pg_call!(make_range, sift_ap_make_range, (cache:Ptr, lower:u64, upper:u64, flags:u64), u64);
pg_call!(range_bounds, sift_ap_range_bounds, (ty:u64, value:u64), ApRangeBounds);
pg_call!(range_dates, sift_ap_range_dates, (node:Ptr), ApRangeDates);
pg_call!(range_value, sift_ap_range_value, (value:u64), Ptr);
pg_call!(transaction_info, sift_ap_transaction_info, (oid:u64), ApTransaction);
pg_call!(range_compare, sift_ap_range_compare, (cache:Ptr, lhs:Ptr, rhs:Ptr), i64);
pg_call!(range_overlap, sift_ap_range_overlap, (cache:Ptr, lhs:Ptr, rhs:Ptr), u64);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApJsonRoot {
    pub(crate) root: Ptr,
    pub(crate) numeric: Ptr,
    pub(crate) flags: u64,
    pub(crate) count: i64,
    pub(crate) kind: i64,
}
pg_call!(json_root, sift_ap_json_root, (datum:u64, scalar:Ptr), ApJsonRoot);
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
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApJsonSizes {
    pub(crate) value: u64,
    pub(crate) build: u64,
    pub(crate) item: u64,
}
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
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApPathNext {
    pub(crate) current: i64,
    pub(crate) found: u64,
    pub(crate) kind: i64,
}
pg_call!(path_next, sift_ap_path_next, (item:Ptr, next:Ptr), ApPathNext);
pg_call!(path_arg, sift_ap_path_arg, (item:Ptr, arg:Ptr), i64);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApPathArgs {
    pub(crate) lhs: i64,
    pub(crate) rhs: i64,
}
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
pg_call!(upper_rel, sift_ap_upper_rel, (root:Ptr, kind:u64, relids:Ptr), Ptr);
#[inline]
pub(crate) fn planner_rte(root: *mut c_void, index: u64) -> Result<*mut c_void, SiftError> {
    use crate::plan::host::client::{fd_ptr, list_node, read};
    use crate::plan::host::fields::FD_PLANNERINFO_SIMPLE_RTE_ARRAY;
    if root.is_null() || index == 0 {
        return Ok(core::ptr::null_mut());
    }
    let rtes =
        fd_ptr(root.cast_const().cast(), FD_PLANNERINFO_SIMPLE_RTE_ARRAY).cast::<*mut c_void>();
    if !rtes.is_null() {
        // SAFETY: `root` is a live `PlannerInfo`; bounds-checked against `simple_rel_array_size`.
        let sz = unsafe { sift_pg_sys::pg_planner_rel_count(root.cast()) }.max(0) as u64;
        return Ok(if index < sz {
            unsafe { *rtes.add(index as usize) }
        } else {
            core::ptr::null_mut()
        });
    }
    let rtable = read::query_rtable(read::planner_parse(root));
    Ok(list_node(rtable, (index as i64) - 1).cast())
}
pg_call!(placeholder_eval, sift_ap_placeholder_eval, (root:Ptr, var:Ptr), Ptr);
pg_call!(pathkeys_contained, sift_ap_pathkeys_contained, (keys:Ptr, other:Ptr), u64);
pg_call!(sort_pathkeys, sift_ap_sort_pathkeys, (root:Ptr, clauses:Ptr, targets:Ptr), Ptr);
pg_call!(group_hashable, sift_ap_group_hashable, (group:Ptr), u64);
pg_nothrow!(pub(crate) hash_limit() -> u64 => externs::get_hash_memory_limit() as u64);
pg_call!(parallel_safe, sift_ap_parallel_safe, (root:Ptr, node:Ptr), u64);
pg_direct!(pub(crate) sort_expression(clause: Ptr, targets: Ptr) -> Ptr => server::get_sortgroupclause_expr(clause.cast(), targets.cast()));
pg_call!(sort_expressions, sift_ap_sort_expressions, (clauses:Ptr, targets:Ptr), Ptr);
pg_call!(assign_group_ref, sift_ap_assign_group_ref, (entry:Ptr, targets:Ptr), u64);
pg_call!(target_member, sift_ap_target_member, (expr:Ptr, targets:Ptr), Ptr);
#[inline]
pub(crate) fn nonjunk_count(targets: Ptr) -> Result<u64, SiftError> {
    let mut n = 0u64;
    // SAFETY: `targets` is NIL or a live PG `List` of `TargetEntry`.
    for tle in unsafe { ast::list_iter_ptr::<sys::TargetEntry>(targets.cast()) } {
        // SAFETY: every element of `targets` is a live `TargetEntry`.
        if !tle.is_null() && !unsafe { sys::pg_tle_resjunk(tle) } {
            n += 1;
        }
    }
    Ok(n)
}
pg_call!(group_sets, sift_ap_group_sets, (sets:Ptr, distinct:u64, limit:i64), Ptr);
pg_call!(group_clause, sift_ap_group_clause, (refno:u64, clauses:Ptr), Ptr);
pg_call!(deparse, sift_ap_deparse, (expr:Ptr, oid:u64, prefix:u64, implicit:u64), Ptr);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApPathPrefix {
    pub(crate) contained: u64,
    pub(crate) prefix: i64,
}
pg_call!(pathkeys_prefix, sift_ap_pathkeys_prefix, (keys:Ptr, other:Ptr), ApPathPrefix);
pg_call!(equivalent_members, sift_ap_equivalent_members, (group:Ptr, relid:i64), Ptr);
pg_direct!(pub(crate) explain_text(state: Ptr, key: Ptr, value: Ptr) -> () => server::ExplainPropertyText(key.cast(), value.cast(), state.cast()));
pg_direct!(pub(crate) explain_integer(state: Ptr, key: Ptr, value: i64) -> () => server::ExplainPropertyInteger(key.cast(), ptr::null(), value, state.cast()));
pg_direct!(pub(crate) explain_list(state: Ptr, key: Ptr, value: Ptr) -> () => server::ExplainPropertyList(key.cast(), value.cast(), state.cast()));
pg_action!(add_path, sift_ap_add_path, (rel:Ptr, path:Ptr));
pg_action!(add_partial_path, sift_ap_add_partial_path, (rel:Ptr, path:Ptr));
pg_action!(cheapest, sift_ap_cheapest, (rel:Ptr));
pg_call!(sort_path, sift_ap_sort_path, (root:Ptr, rel:Ptr, path:Ptr, keys:Ptr, limit:f64), Ptr);
pg_call!(incremental_sort, sift_ap_incremental_sort, (root:Ptr, rel:Ptr, path:Ptr, keys:Ptr, presorted:i64, limit:f64), Ptr);
pg_call!(project_path, sift_ap_project_path, (root:Ptr, rel:Ptr, path:Ptr, target:Ptr), Ptr);
pg_call!(subquery_path, sift_ap_subquery_path, (root:Ptr, rel:Ptr, path:Ptr, trivial:u64, keys:Ptr, outer:Ptr), Ptr);
pg_call!(aggregate_path, sift_ap_aggregate_path, (root:Ptr, rel:Ptr, path:Ptr, target:Ptr, strategy:u64, group:Ptr, qual:Ptr, groups:f64), Ptr);
pg_call!(grouping_path, sift_ap_grouping_path, (root:Ptr, rel:Ptr, path:Ptr, having:Ptr, strategy:u64, rollups:Ptr), Ptr);
pg_direct!(pub(crate) empty_target() -> Ptr => server::create_empty_pathtarget().cast());
pg_direct!(pub(crate) copy_target(target: Ptr) -> Ptr => externs::copy_pathtarget(target.cast()).cast());
pg_direct!(pub(crate) add_column(target: Ptr, expr: Ptr, refno: u64) -> () => server::add_column_to_pathtarget(target.cast(), expr, refno as u32));
pg_direct!(pub(crate) cost_target(root: Ptr, target: Ptr) -> () => server::set_pathtarget_cost_width(root.cast(), target.cast()));
pg_action!(adjust_disabled, sift_ap_adjust_disabled, (path:Ptr, lhs:Ptr, rhs:Ptr));
pg_call!(sort_operator, sift_ap_sort_operator, (key:Ptr, ty:u64), u64);
pg_call!(nulls_equal, sift_ap_nulls_equal, (index:Ptr), u64);
pg_call!(outer_nulling, sift_ap_outer_nulling, (root:Ptr, var:Ptr), Ptr);
pg_call!(copy_custom, sift_ap_copy_custom, (path:Ptr), Ptr);
pg_call!(hashjoin_path, sift_ap_hashjoin_path, (root:Ptr, rel:Ptr, kind:u64, outer:Ptr, inner:Ptr, extra:Ptr, clauses:Ptr, parallel:i64, aware:u64, restricts:Ptr, required:Ptr), Ptr);
pg_direct!(pub(crate) target_from_list(targets: Ptr) -> Ptr => externs::make_pathtarget_from_tlist(targets.cast()).cast());
pg_call!(custom_path, sift_ap_custom_path, (rel:Ptr, paths:Ptr, private_data:Ptr, keys:Ptr, methods:Ptr, rows:f64, startup:f64, total:f64), Ptr);
pg_call!(postgres_path, sift_ap_postgres_path, (root:Ptr, rel:Ptr, input:Ptr, target:Ptr, keys:Ptr, rows:f64), Ptr);
pg_call!(copy_path, sift_ap_copy_path, (path:Ptr), Ptr);
pg_call!(sort_tle, sift_ap_sort_tle, (clause:Ptr, targets:Ptr), Ptr);
pg_call!(restrict_info, sift_ap_restrict_info, (root:Ptr, expr:Ptr), Ptr);
pg_call!(join_clause, sift_ap_join_clause, (root:Ptr, lhs:Ptr, rhs:Ptr), u64);
pg_call!(index_operand, sift_ap_index_operand, (index:Ptr, expr:Ptr, column:i64), u64);
pg_call!(parallel_inner, sift_ap_parallel_inner, (paths:Ptr), Ptr);
pg_call!(compare_total, sift_ap_compare_total, (lhs:Ptr, rhs:Ptr), i64);
pg_call!(compare_startup, sift_ap_compare_startup, (lhs:Ptr, rhs:Ptr, fractional:u64, fraction:f64), i64);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApSortCost {
    pub(crate) startup: f64,
    pub(crate) total: f64,
}
pg_call!(sort_cost, sift_ap_sort_cost, (root:Ptr, input:f64, rows:f64, width:i64, comparison:f64, memory:i64, limit:f64), ApSortCost);
pg_call!(disabled_sort_cost, sift_ap_disabled_sort_cost, (), f64);
pg_call!(unique_path, sift_ap_unique_path, (root:Ptr, rel:Ptr, path:Ptr, info:Ptr), Ptr);
pg_call!(boolean_node, sift_ap_boolean_node, (value:u64), Ptr);
pg_call!(float_node, sift_ap_float_node, (value:f64), Ptr);
pg_call!(join_callback, sift_ap_join_callback, (index:u64), Ptr);
pg_action!(left_join_paths, sift_ap_left_join_paths, (planner:Ptr, left_rel:Ptr, right_rel:Ptr, info:Ptr, ids:Ptr));
pg_action!(materialize_paths, sift_ap_materialize_paths, (planner:Ptr, join_rel:Ptr, inner_rel:Ptr, extra:Ptr, kind:u64, paths:Ptr, count:i64));
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApDisabled {
    pub(crate) more: u64,
    pub(crate) less: u64,
}
pg_action!(count_join, sift_ap_count_join, ());
pg_call!(disabled_nodes, sift_ap_disabled_nodes, (path:Ptr), u64);
pg_call!(compare_disabled, sift_ap_compare_disabled, (lhs:Ptr, rhs:Ptr), ApDisabled);
pg_action!(set_disabled, sift_ap_set_disabled, (path:Ptr, count:i64));
pg_call!(allow_materialize, sift_ap_allow_materialize, (extra:Ptr), u64);
pg_call!(unique_subpath, sift_ap_unique_subpath, (path:Ptr), Ptr);
pg_call!(join_type, sift_ap_join_type, (kind:u64), u64);
pg_direct!(pub(crate) node_string(node: Ptr) -> Ptr => sift_pg_agg_exec::abi::pg_sys::nodeToString(node.cast()).cast());
pg_direct!(pub(crate) format_type(oid: u64) -> Ptr => super::format_type_be(oid as u32).cast());
pg_call!(pushed_down, sift_ap_pushed_down, (info:Ptr, ids:Ptr), u64);
pg_action!(record_open, sift_ap_record_open, (record:Ptr, value:u64, context:Ptr, ordinal:i64, error:Ptr));
pg_call!(record_check, sift_ap_record_check, (record:Ptr, value:u64, context:Ptr), Ptr);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApRecordInput {
    pub(crate) error: Ptr,
    pub(crate) ok: u64,
    pub(crate) value: u64,
}
pg_call!(record_input, sift_ap_record_input, (record:Ptr, text:Ptr, index:i64), ApRecordInput);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApRecordValue {
    pub(crate) valid: u64,
    pub(crate) value: u64,
}
pg_call!(record_value, sift_ap_record_value, (record:Ptr, value:u64), ApRecordValue);
pg_call!(pipe_filter, sift_ap_pipe_filter, (pipe:Ptr, callback:Ptr, context:Ptr), Ptr);
pg_action!(raise_error, sift_ap_raise_error, (error:Ptr));
pg_call!(extra_slot, sift_ap_extra_slot, (estate:Ptr, desc:Ptr), Ptr);
unsafe extern "C" {
    pub(crate) fn sift_ap_raise_reader() -> Ptr;
}
pg_call!(init_node, sift_ap_init_node, (plan:Ptr, estate:Ptr, flags:i64), Ptr);
pg_call!(pub init_expr, sift_ap_init_expr, (expr:Ptr, state:Ptr), Ptr);
pg_call!(init_qual, sift_ap_init_qual, (qual:Ptr, state:Ptr), Ptr);
pg_call!(pub store_virtual, sift_ap_store_virtual, (slot:Ptr), Ptr);
pg_call!(copy_slot, sift_ap_copy_slot, (dest:Ptr, src:Ptr), Ptr);
pg_call!(project, sift_ap_project, (projection:Ptr), Ptr);
pg_call!(pub single_slot, sift_ap_single_slot, (desc:Ptr, minimal:i64), Ptr);
pg_call!(null_tuple, sift_ap_null_tuple, (slot:Ptr), Ptr);
pg_direct!(pub template_desc(natts: i64) -> Ptr => server::CreateTemplateTupleDesc(natts as c_int).cast());
pg_direct!(pub(crate) create_estate() -> Ptr => server::CreateExecutorState().cast());
pg_direct!(pub(crate) expr_context(estate: Ptr) -> Ptr => server::CreateExprContext(estate.cast()).cast());
pg_call!(result_desc, sift_ap_result_desc, (state:Ptr), Ptr);
pg_call!(route_callback, sift_ap_route_callback, (), Ptr);
pg_direct!(pub(crate) end_node(state: Ptr) -> () => server::ExecEndNode(state));
pg_action!(rescan, sift_ap_rescan, (state:Ptr));
pg_action!(runtime_keys, sift_ap_runtime_keys, (context:Ptr, keys:Ptr, count:i64));
pg_action!(custom_rescan, sift_ap_custom_rescan, (state:Ptr));
pg_action!(pub clear_tuple, sift_ap_clear_tuple, (slot:Ptr));
pg_direct!(pub drop_slot(slot: Ptr) -> () => server::ExecDropSingleTupleTableSlot(slot.cast()));
pg_action!(store_minimal, sift_ap_store_minimal, (tuple:Ptr, slot:Ptr));
pg_direct!(pub(crate) init_attribute(desc: Ptr, att: i64, ty: u64) -> () => server::TupleDescInitEntry(desc.cast(), att as i16, ptr::null(), ty as u32, -1, 0));
pg_direct!(pub(crate) free_estate(estate: Ptr) -> () => externs::FreeExecutorState(estate.cast()));
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApProcNode {
    pub(crate) slot: Ptr,
    pub(crate) is_null: *mut c_void,
}
pg_call!(proc_node, sift_ap_proc_node, (state:Ptr), ApProcNode);
#[repr(C)]
#[derive(Default)]
pub(crate) struct ApEvalValue {
    pub(crate) value: u64,
    pub(crate) is_null: u64,
    pub(crate) ty: u64,
}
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
pg_call!(result_count, sift_ap_result_count, (state:Ptr), u64);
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
pg_call!(json_scalar, sift_ap_json_scalar, (data: Ptr, length: u64, render: bool), ApJsonScalar);
pg_call!(parse_input, sift_ap_parse_input, (input: Ptr, text: Ptr), ApRecordValue);
pg_call!(session_zone, sift_ap_session_zone, (name: Ptr), Ptr);
pg_call!(window_run, sift_ap_window_run, (context: Ptr, spec: Ptr, source: Ptr, carry: Ptr, emit: Ptr, arg: Ptr), Ptr);
pg_action!(datebin_check, sift_ap_datebin_check, (status: u64));
pg_action!(bigint_overflow, sift_ap_bigint_overflow, ());
pub(crate) fn widen(value: u64) -> Result<f64, SiftError> {
    Ok(float4::wide(f32::from_bits(value as u32)))
}
pub(crate) fn float4(value: f64) -> Result<u64, SiftError> {
    Ok(u64::from(float4::narrow(value).to_bits()))
}
pub fn float8(value: f64) -> Result<u64, SiftError> {
    Ok(value.to_bits())
}
pub(crate) fn outer_first(path: Ptr) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::plan::host::inlines::sift_agg_join_hash_outer_first(path),
    ))
}
pub(crate) fn sorts_outer(path: Ptr) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::plan::host::inlines::sift_agg_join_merge_sorts_outer(path)?,
    ))
}
pub(crate) fn is_aggregate(path: Ptr) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::pb::misc_plan::sift_is_agg_path(
        path.cast(),
    )))
}
