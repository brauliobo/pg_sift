use sift_agg_exec::unnest::exists::{
    cmp_op_from_strategies, elem_null_cast_raises, exists_subplan_flags_ok, find_subplan_param, find_test_info_idx,
    members_cast_type_ok, normalize_exists_fn, outer_cmp_types_ok, resolve_array_length_leaf, reuse_fixed_stream_check,
    select_elems_leaf_type, test_need_code, unnest_exists_cost,
};
pub use sift_agg_exec::unnest::path::path_recheck_rows;
use sift_agg_exec::unnest::path::{
    PathAtomSpec, PathExprNode, PathPredTerm, commute_cmp_op, compile_path_filter_cnf, expand_atom_clause,
    validate_int_pattern,
};
pub fn sift_rs_un_path_commute_op(op: i32) -> i32 {
    commute_cmp_op(op)
}
pub fn sift_rs_un_path_expand_atom(
    atom: &PathAtomSpec,
    atom_idx: i32,
    neg: bool,
    terms_out: &mut [PathPredTerm],
) -> i32 {
    if terms_out.is_empty() {
        return -1;
    }
    let Some(terms) = expand_atom_clause(atom, atom_idx.max(0) as usize, neg) else {
        return -1;
    };
    if terms.len() > terms_out.len() {
        return -1;
    }
    terms_out[..terms.len()].copy_from_slice(&terms);
    terms.len() as i32
}
#[derive(Debug)]
pub struct SiftRsUnPathCompileCnfArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub nodes: &'a0 [PathExprNode],
    pub atoms: &'a1 [PathAtomSpec],
    pub root_idx: i32,
    pub strict: bool,
    pub clause_offs_out: &'a3 mut [i32],
    pub max_clauses: i32,
    pub terms_out: &'a4 mut [PathPredTerm],
    pub nclauses_out: &'a2 mut i32,
}
pub fn sift_rs_un_path_compile_cnf(
    SiftRsUnPathCompileCnfArgs {
        nodes,
        atoms,
        root_idx,
        strict,
        clause_offs_out,
        max_clauses,
        terms_out,
        nclauses_out,
    }: SiftRsUnPathCompileCnfArgs<'_, '_, '_, '_, '_>,
) -> bool {
    if root_idx < 0 || max_clauses <= 0 || terms_out.is_empty() {
        return false;
    }
    let Some(clauses) = compile_path_filter_cnf(nodes, atoms, root_idx as usize, strict) else {
        return false;
    };
    let total_terms: usize = clauses.iter().map(Vec::len).sum();
    if clauses.len() > max_clauses as usize
        || clauses.len() + 1 > clause_offs_out.len()
        || total_terms > terms_out.len()
    {
        return false;
    }
    let mut pos = 0usize;
    for (ci, cl) in clauses.iter().enumerate() {
        clause_offs_out[ci] = pos as i32;
        terms_out[pos..pos + cl.len()].copy_from_slice(cl);
        pos += cl.len();
    }
    clause_offs_out[clauses.len()] = pos as i32;
    *nclauses_out = clauses.len() as i32;
    true
}
pub fn sift_rs_un_path_validate_ints(src: &[i64], member_type: u32, out: &mut [i64]) -> i32 {
    if out.is_empty() {
        return -1;
    }
    let Some(dedup) = validate_int_pattern(src, member_type, out.len()) else {
        return -1;
    };
    out[..dedup.len()].copy_from_slice(&dedup);
    dedup.len() as i32
}
#[derive(Debug)]
pub struct SiftRsUnExistsSubplanFlagsOkArgs {
    pub has_sub_rel: bool,
    pub has_aggs: bool,
    pub has_window_funcs: bool,
    pub has_target_srfs: bool,
    pub has_group_clause: bool,
    pub has_having_qual: bool,
    pub has_limit_count: bool,
    pub has_limit_offset: bool,
    pub has_distinct_clause: bool,
    pub has_row_marks: bool,
    pub has_set_ops: bool,
    pub has_cte_list: bool,
}
pub fn sift_rs_un_exists_subplan_flags_ok(
    SiftRsUnExistsSubplanFlagsOkArgs {
        has_sub_rel,
        has_aggs,
        has_window_funcs,
        has_target_srfs,
        has_group_clause,
        has_having_qual,
        has_limit_count,
        has_limit_offset,
        has_distinct_clause,
        has_row_marks,
        has_set_ops,
        has_cte_list,
    }: SiftRsUnExistsSubplanFlagsOkArgs,
) -> bool {
    exists_subplan_flags_ok(
        has_sub_rel,
        has_aggs,
        has_window_funcs,
        has_target_srfs,
        has_group_clause,
        has_having_qual,
        has_limit_count,
        has_limit_offset,
        has_distinct_clause,
        has_row_marks,
        has_set_ops,
        has_cte_list,
    )
}
pub fn sift_rs_un_exists_cmp_op(op_strats: &[i32], neg_strats: &[i32], op_out: &mut i32) -> bool {
    let Some(op) = cmp_op_from_strategies(op_strats, neg_strats) else {
        return false;
    };
    *op_out = op;
    true
}
pub fn sift_rs_un_exists_outer_cmp_types_ok(elem_type: u32, outer_type: u32) -> bool {
    outer_cmp_types_ok(elem_type, outer_type)
}
pub fn sift_rs_un_exists_find_param(par_params: &[i32], param_id: i32) -> i32 {
    find_subplan_param(par_params, param_id).map_or(-1, |idx| idx as i32)
}
#[derive(Debug)]
pub struct SiftRsUnExistsReuseFixedStreamArgs<'a> {
    pub nfixed: i32,
    pub own_fn: u32,
    pub fn_kind: u32,
    pub same_array: bool,
    pub own_names: &'a [&'a [u8]],
    pub own_types: &'a [u32],
    pub one_names: &'a [&'a [u8]],
    pub one_types: &'a [u32],
    pub map_out: &'a mut [i32],
}
pub fn sift_rs_un_exists_reuse_fixed_stream(
    SiftRsUnExistsReuseFixedStreamArgs {
        nfixed,
        own_fn,
        fn_kind,
        same_array,
        own_names,
        own_types,
        one_names,
        one_types,
        map_out,
    }: SiftRsUnExistsReuseFixedStreamArgs<'_>,
) -> bool {
    reuse_fixed_stream_check(nfixed, own_fn, fn_kind, same_array, own_names, own_types, one_names, one_types, map_out)
}
pub fn sift_rs_un_exists_norm_fn(fn_kind: u32) -> u32 {
    normalize_exists_fn(fn_kind)
}
pub fn sift_rs_un_exists_test_need(has_where: bool, negated: bool) -> i32 {
    test_need_code(has_where, negated)
}
pub fn sift_rs_un_exists_find_test_idx(dims: &[i32], ndims: &[i32], at: i32, by_dim: bool) -> i32 {
    find_test_info_idx(dims, ndims, at, by_dim).map_or(-1, |idx| idx as i32)
}
pub fn sift_rs_un_exists_cost(
    read_share: f64,
    tuples: f64,
    cpu_operator_cost: f64,
    inits_cost: f64,
    test_ops: &[f64],
    part_counts: &[i32],
) -> f64 {
    unnest_exists_cost(read_share, tuples, cpu_operator_cost, inits_cost, test_ops, part_counts)
}
pub fn sift_rs_un_select_elems_type(
    fn_kind: u32,
    holds_text: bool,
    holds_i2: bool,
    holds_i4: bool,
    holds_i8: bool,
) -> u32 {
    select_elems_leaf_type(fn_kind, holds_text, holds_i2, holds_i4, holds_i8)
}
#[derive(Debug)]
pub struct SiftRsUnResolveLengthLeafArgs<'a> {
    pub is_table: bool,
    pub varattno: i16,
    pub elem_attno: i32,
    pub elem_group_leaf: i32,
    pub lane: i32,
    pub index_keys: &'a [i32],
    pub first_leaves: &'a [i32],
    pub is_arrlen_head: &'a [bool],
}
pub fn sift_rs_un_resolve_length_leaf(
    SiftRsUnResolveLengthLeafArgs {
        is_table,
        varattno,
        elem_attno,
        elem_group_leaf,
        lane,
        index_keys,
        first_leaves,
        is_arrlen_head,
    }: SiftRsUnResolveLengthLeafArgs<'_>,
) -> i32 {
    resolve_array_length_leaf(
        is_table,
        varattno,
        elem_attno,
        elem_group_leaf,
        lane,
        index_keys,
        first_leaves,
        is_arrlen_head,
    )
}
pub fn sift_rs_un_members_cast_type_ok(typid: u32) -> bool {
    members_cast_type_ok(typid)
}
pub fn sift_rs_un_elem_null_cast_raises(json_null_cast_raises: bool, fn_kind: u32, col_idx: i32, vread: u32) -> bool {
    elem_null_cast_raises(json_null_cast_raises, fn_kind, col_idx, vread)
}
