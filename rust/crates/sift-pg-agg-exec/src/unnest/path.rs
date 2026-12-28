use crate::two::plan_exports::{opt_slice, opt_slice_mut};
use core::ffi::{CStr, c_char};
use core::slice;
use sift_agg_exec::unnest::exists::{
    ExistsSubplanFlagsOkArgs, ResolveArrayLengthLeafArgs, ReuseFixedStreamCheckArgs,
    cmp_op_from_strategies, elem_null_cast_raises, exists_subplan_flags_ok, find_subplan_param,
    find_test_info_idx, members_cast_type_ok, normalize_exists_fn, outer_cmp_types_ok,
    resolve_array_length_leaf, reuse_fixed_stream_check, select_elems_leaf_type, test_need_code,
    unnest_exists_cost,
};
use sift_agg_exec::unnest::path::{
    PathAtomSpec, PathExprNode, PathPredTerm, commute_cmp_op, compile_path_filter_cnf,
    expand_atom_clause, path_recheck_rows, validate_int_pattern,
};
pub fn sift_rs_un_path_commute_op(op: i32) -> i32 {
    commute_cmp_op(op)
}
pub unsafe fn sift_rs_un_path_expand_atom(
    atom: &PathAtomSpec,
    atom_idx: i32,
    neg: bool,
    terms_out: *mut PathPredTerm,
    max_terms: i32,
) -> i32 {
    if terms_out.is_null() || max_terms <= 0 {
        return -1;
    }
    let Some(terms) = expand_atom_clause(&*atom, atom_idx.max(0) as usize, neg) else {
        return -1;
    };
    if terms.len() > max_terms as usize {
        return -1;
    }
    let dst = unsafe { slice::from_raw_parts_mut(terms_out, terms.len()) };
    dst.copy_from_slice(&terms);
    terms.len() as i32
}
#[derive(Debug)]
pub struct SiftRsUnPathCompileCnfArgs<'a0, 'a1, 'a2> {
    pub nodes: &'a0 [PathExprNode],
    pub atoms: &'a1 [PathAtomSpec],
    pub root_idx: i32,
    pub strict: bool,
    pub clause_offs_out: *mut i32,
    pub max_clauses: i32,
    pub terms_out: *mut PathPredTerm,
    pub max_terms: i32,
    pub nclauses_out: &'a2 mut i32,
}
pub unsafe fn sift_rs_un_path_compile_cnf(
    SiftRsUnPathCompileCnfArgs {
        nodes,
        atoms,
        root_idx,
        strict,
        clause_offs_out,
        max_clauses,
        terms_out,
        max_terms,
        nclauses_out,
    }: SiftRsUnPathCompileCnfArgs<'_, '_, '_>,
) -> bool {
    unsafe {
        if clause_offs_out.is_null()
            || terms_out.is_null()
            || root_idx < 0
            || max_clauses <= 0
            || max_terms <= 0
        {
            return false;
        }
        let (rnodes, ratoms) = (nodes, atoms);
        let Some(clauses) = compile_path_filter_cnf(rnodes, ratoms, root_idx as usize, strict)
        else {
            return false;
        };
        let total_terms: usize = clauses.iter().map(Vec::len).sum();
        if clauses.len() > max_clauses as usize || total_terms > max_terms as usize {
            return false;
        }
        let (offs, dst) = (
            slice::from_raw_parts_mut(clause_offs_out, clauses.len() + 1),
            slice::from_raw_parts_mut(terms_out, total_terms),
        );
        let mut pos = 0usize;
        for (ci, cl) in clauses.iter().enumerate() {
            offs[ci] = pos as i32;
            dst[pos..pos + cl.len()].copy_from_slice(cl);
            pos += cl.len();
        }
        offs[clauses.len()] = pos as i32;
        *nclauses_out = clauses.len() as i32;
        true
    }
}
pub unsafe fn sift_rs_un_path_validate_ints(
    vals: *const i64,
    nvals: i32,
    member_type: u32,
    max_parts: i32,
    out: *mut i64,
) -> i32 {
    unsafe {
        if out.is_null() || max_parts <= 0 {
            return -1;
        }
        let src = opt_slice(vals, nvals);
        let Some(dedup) = validate_int_pattern(src, member_type, max_parts as usize) else {
            return -1;
        };
        let dst = slice::from_raw_parts_mut(out, dedup.len());
        dst.copy_from_slice(&dedup);
        dedup.len() as i32
    }
}
pub unsafe fn sift_rs_un_path_recheck_rows(
    held: *mut u64,
    nrows: u32,
    values: *const f64,
    valid: *const u64,
    offsets: &[u32],
    bound: f64,
) {
    unsafe {
        if held.is_null() || values.is_null() || valid.is_null() || offsets.is_empty() || nrows == 0
        {
            return;
        }
        let nwords = (nrows as usize).div_ceil(64);
        let offs = offsets;
        let nelems = offs[nrows as usize] as usize;
        let vwords = nelems.div_ceil(64);
        let h = slice::from_raw_parts_mut(held, nwords);
        let vals = if nelems == 0 {
            &[][..]
        } else {
            slice::from_raw_parts(values, nelems)
        };
        let val_bits = if vwords == 0 {
            &[][..]
        } else {
            slice::from_raw_parts(valid, vwords)
        };
        path_recheck_rows(h, nrows, vals, val_bits, offs, bound);
    }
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
    exists_subplan_flags_ok(ExistsSubplanFlagsOkArgs {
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
    })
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
pub struct SiftRsUnExistsReuseFixedStreamArgs {
    pub nfixed: i32,
    pub own_fn: u32,
    pub fn_kind: u32,
    pub same_array: bool,
    pub own_names: *const *const c_char,
    pub own_types: *const u32,
    pub n_own: i32,
    pub one_names: *const *const c_char,
    pub one_types: *const u32,
    pub n_one: i32,
    pub map_out: *mut i32,
}
pub unsafe fn sift_rs_un_exists_reuse_fixed_stream(
    SiftRsUnExistsReuseFixedStreamArgs {
        nfixed,
        own_fn,
        fn_kind,
        same_array,
        own_names,
        own_types,
        n_own,
        one_names,
        one_types,
        n_one,
        map_out,
    }: SiftRsUnExistsReuseFixedStreamArgs,
) -> bool {
    unsafe {
        let (own_ptrs, own_t, one_ptrs, one_t) = (
            opt_slice(own_names, n_own),
            opt_slice(own_types, n_own),
            opt_slice(one_names, n_one),
            opt_slice(one_types, n_one),
        );
        let dst = opt_slice_mut(map_out, n_one);
        let mut own_b: Vec<&[u8]> = Vec::with_capacity(own_ptrs.len());
        for &p in own_ptrs {
            if p.is_null() {
                return false;
            }
            own_b.push(CStr::from_ptr(p).to_bytes());
        }
        let mut one_b: Vec<&[u8]> = Vec::with_capacity(one_ptrs.len());
        for &p in one_ptrs {
            if p.is_null() {
                return false;
            }
            one_b.push(CStr::from_ptr(p).to_bytes());
        }
        reuse_fixed_stream_check(ReuseFixedStreamCheckArgs {
            nfixed,
            own_fn,
            fn_kind,
            same_array,
            own_names: &own_b,
            own_types: own_t,
            one_names: &one_b,
            one_types: one_t,
            map_out: dst,
        })
    }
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
    unnest_exists_cost(
        read_share,
        tuples,
        cpu_operator_cost,
        inits_cost,
        test_ops,
        part_counts,
    )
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
pub struct SiftRsUnResolveLengthLeafArgs {
    pub is_table: bool,
    pub varattno: i16,
    pub elem_attno: i32,
    pub elem_group_leaf: i32,
    pub lane: i32,
    pub index_keys: *const i32,
    pub first_leaves: *const i32,
    pub is_arrlen_head: *const bool,
    pub ncols: i32,
}
pub unsafe fn sift_rs_un_resolve_length_leaf(
    SiftRsUnResolveLengthLeafArgs {
        is_table,
        varattno,
        elem_attno,
        elem_group_leaf,
        lane,
        index_keys,
        first_leaves,
        is_arrlen_head,
        ncols,
    }: SiftRsUnResolveLengthLeafArgs,
) -> i32 {
    unsafe {
        resolve_array_length_leaf(ResolveArrayLengthLeafArgs {
            is_table,
            varattno,
            elem_attno,
            elem_group_leaf,
            lane,
            index_keys: opt_slice(index_keys, ncols),
            first_leaves: opt_slice(first_leaves, ncols),
            is_arrlen_head: opt_slice(is_arrlen_head, ncols),
        })
    }
}
pub fn sift_rs_un_members_cast_type_ok(typid: u32) -> bool {
    members_cast_type_ok(typid)
}
pub fn sift_rs_un_elem_null_cast_raises(
    json_null_cast_raises: bool,
    fn_kind: u32,
    col_idx: i32,
    vread: u32,
) -> bool {
    elem_null_cast_raises(json_null_cast_raises, fn_kind, col_idx, vread)
}
