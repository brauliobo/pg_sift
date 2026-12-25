//! Thin C-ABI FFI shims for unnest path CNF/recheck, EXISTS test planning, and
//! array/member element helpers (`src/agg/unnest/{path,exists,array_elem,members}.c`).

use core::ffi::{CStr, c_char};
use core::slice;

use sift_agg_exec::unnest_exists::{
    cmp_op_from_strategies, elem_null_cast_raises, exists_subplan_flags_ok, find_subplan_param,
    find_test_info_idx, members_cast_type_ok, normalize_exists_fn, outer_cmp_types_ok,
    resolve_array_length_leaf, reuse_fixed_stream_check, select_elems_leaf_type, test_need_code,
    unnest_exists_cost,
};
use sift_agg_exec::unnest_path::{
    PathAtomSpec, PathExprNode, PathPredTerm, commute_cmp_op, compile_path_filter_cnf,
    expand_atom_clause, path_recheck_rows, validate_int_pattern,
};

use super::two_plan_ffi::{opt_slice, opt_slice_mut};

// ---- src/agg/unnest/path.c ----

pub(crate) fn sift_rs_un_path_commute_op(op: i32) -> i32 {
    commute_cmp_op(op)
}

/// # Safety
/// `atom` must be valid; `terms_out` must be writable for `max_terms` elements.
pub(crate) unsafe fn sift_rs_un_path_expand_atom(
    atom: *const PathAtomSpec,
    atom_idx: i32,
    neg: bool,
    terms_out: *mut PathPredTerm,
    max_terms: i32,
) -> i32 {
    if atom.is_null() || terms_out.is_null() || max_terms <= 0 {
        return -1;
    }
    // SAFETY: caller guarantees `atom` is valid.
    let Some(terms) = expand_atom_clause(unsafe { &*atom }, atom_idx.max(0) as usize, neg) else {
        return -1;
    };
    if terms.len() > max_terms as usize {
        return -1;
    }
    // SAFETY: caller guarantees `terms_out` covers `max_terms`.
    let dst = unsafe { slice::from_raw_parts_mut(terms_out, terms.len()) };
    dst.copy_from_slice(&terms);
    terms.len() as i32
}

/// # Safety
/// Input arrays and output arrays must cover their declared lengths.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_un_path_compile_cnf(
    nodes: *const PathExprNode,
    nnodes: i32,
    atoms: *const PathAtomSpec,
    natoms: i32,
    root_idx: i32,
    strict: bool,
    clause_offs_out: *mut i32,
    max_clauses: i32,
    terms_out: *mut PathPredTerm,
    max_terms: i32,
    nclauses_out: *mut i32,
) -> bool {
    if clause_offs_out.is_null()
        || terms_out.is_null()
        || nclauses_out.is_null()
        || root_idx < 0
        || max_clauses <= 0
        || max_terms <= 0
    {
        return false;
    }
    // SAFETY: caller upholds pointer contracts.
    let rnodes = unsafe { opt_slice(nodes, nnodes) };
    // SAFETY: caller upholds pointer contracts.
    let ratoms = unsafe { opt_slice(atoms, natoms) };
    let Some(clauses) = compile_path_filter_cnf(rnodes, ratoms, root_idx as usize, strict) else {
        return false;
    };
    let total_terms: usize = clauses.iter().map(Vec::len).sum();
    if clauses.len() > max_clauses as usize || total_terms > max_terms as usize {
        return false;
    }
    // SAFETY: caller guarantees `clause_offs_out` has `max_clauses + 1` slots.
    let offs = unsafe { slice::from_raw_parts_mut(clause_offs_out, clauses.len() + 1) };
    // SAFETY: caller guarantees `terms_out` has `max_terms` slots.
    let dst = unsafe { slice::from_raw_parts_mut(terms_out, total_terms) };
    let mut pos = 0usize;
    for (ci, cl) in clauses.iter().enumerate() {
        offs[ci] = pos as i32;
        dst[pos..pos + cl.len()].copy_from_slice(cl);
        pos += cl.len();
    }
    offs[clauses.len()] = pos as i32;
    // SAFETY: caller guarantees `nclauses_out` is writable.
    unsafe { *nclauses_out = clauses.len() as i32 };
    true
}

/// # Safety
/// `vals` must cover `nvals`; `out` must cover `max_parts`.
pub(crate) unsafe fn sift_rs_un_path_validate_ints(
    vals: *const i64,
    nvals: i32,
    member_type: u32,
    max_parts: i32,
    out: *mut i64,
) -> i32 {
    if out.is_null() || max_parts <= 0 {
        return -1;
    }
    // SAFETY: caller upholds pointer contract for `vals`.
    let src = unsafe { opt_slice(vals, nvals) };
    let Some(dedup) = validate_int_pattern(src, member_type, max_parts as usize) else {
        return -1;
    };
    // SAFETY: caller guarantees `out` covers `max_parts`.
    let dst = unsafe { slice::from_raw_parts_mut(out, dedup.len()) };
    dst.copy_from_slice(&dedup);
    dedup.len() as i32
}

/// # Safety
/// `held` covers `ceil(nrows/64)` words; `offsets` covers `nrows + 1`; `values` and `valid` cover `offsets[nrows]`.
pub(crate) unsafe fn sift_rs_un_path_recheck_rows(
    held: *mut u64,
    nrows: u32,
    values: *const f64,
    valid: *const u64,
    offsets: *const u32,
    bound: f64,
) {
    if held.is_null() || values.is_null() || valid.is_null() || offsets.is_null() || nrows == 0 {
        return;
    }
    let nwords = (nrows as usize).div_ceil(64);
    // SAFETY: caller guarantees `offsets` covers `nrows + 1`.
    let offs = unsafe { slice::from_raw_parts(offsets, (nrows as usize) + 1) };
    let nelems = offs[nrows as usize] as usize;
    let vwords = nelems.div_ceil(64);
    // SAFETY: caller guarantees `held` covers `nwords`.
    let h = unsafe { slice::from_raw_parts_mut(held, nwords) };
    let vals = if nelems == 0 {
        &[][..]
    } else {
        // SAFETY: caller guarantees `values` covers `nelems`.
        unsafe { slice::from_raw_parts(values, nelems) }
    };
    let val_bits = if vwords == 0 {
        &[][..]
    } else {
        // SAFETY: caller guarantees `valid` covers `vwords`.
        unsafe { slice::from_raw_parts(valid, vwords) }
    };
    path_recheck_rows(h, nrows, vals, val_bits, offs, bound);
}

// ---- src/agg/unnest/{exists,array_elem,members}.c ----

#[allow(clippy::too_many_arguments)]
pub(crate) fn sift_rs_un_exists_subplan_flags_ok(
    has_sub_rel: bool,
    has_aggs: bool,
    has_window_funcs: bool,
    has_target_srfs: bool,
    has_group_clause: bool,
    has_having_qual: bool,
    has_limit_count: bool,
    has_limit_offset: bool,
    has_distinct_clause: bool,
    has_row_marks: bool,
    has_set_ops: bool,
    has_cte_list: bool,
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

/// # Safety
/// Strategy arrays must cover their lengths; `op_out` must be writable when non-null.
pub(crate) unsafe fn sift_rs_un_exists_cmp_op(
    op_strats: *const i32,
    n_op: i32,
    neg_strats: *const i32,
    n_neg: i32,
    op_out: *mut i32,
) -> bool {
    // SAFETY: caller upholds pointer contracts.
    let Some(op) = cmp_op_from_strategies(unsafe { opt_slice(op_strats, n_op) }, unsafe {
        opt_slice(neg_strats, n_neg)
    }) else {
        return false;
    };
    if !op_out.is_null() {
        // SAFETY: caller guarantees `op_out` is writable.
        unsafe { *op_out = op };
    }
    true
}

pub(crate) fn sift_rs_un_exists_outer_cmp_types_ok(elem_type: u32, outer_type: u32) -> bool {
    outer_cmp_types_ok(elem_type, outer_type)
}

/// # Safety
/// `par_params` must cover `nparams` elements.
pub(crate) unsafe fn sift_rs_un_exists_find_param(
    par_params: *const i32,
    nparams: i32,
    param_id: i32,
) -> i32 {
    // SAFETY: caller upholds pointer contract.
    find_subplan_param(unsafe { opt_slice(par_params, nparams) }, param_id)
        .map_or(-1, |idx| idx as i32)
}

/// # Safety
/// Name pointer arrays and type arrays must cover their counts; `map_out` must cover `n_one`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_un_exists_reuse_fixed_stream(
    nfixed: i32,
    own_fn: u32,
    fn_kind: u32,
    same_array: bool,
    own_names: *const *const c_char,
    own_types: *const u32,
    n_own: i32,
    one_names: *const *const c_char,
    one_types: *const u32,
    n_one: i32,
    map_out: *mut i32,
) -> bool {
    // SAFETY: caller upholds pointer contracts for all arrays.
    let own_ptrs = unsafe { opt_slice(own_names, n_own) };
    // SAFETY: caller upholds pointer contracts.
    let own_t = unsafe { opt_slice(own_types, n_own) };
    // SAFETY: caller upholds pointer contracts.
    let one_ptrs = unsafe { opt_slice(one_names, n_one) };
    // SAFETY: caller upholds pointer contracts.
    let one_t = unsafe { opt_slice(one_types, n_one) };
    // SAFETY: caller upholds pointer contracts.
    let dst = unsafe { opt_slice_mut(map_out, n_one) };

    let mut own_b: Vec<&[u8]> = Vec::with_capacity(own_ptrs.len());
    for &p in own_ptrs {
        if p.is_null() {
            return false;
        }
        // SAFETY: caller guarantees each C string is NUL-terminated.
        own_b.push(unsafe { CStr::from_ptr(p) }.to_bytes());
    }
    let mut one_b: Vec<&[u8]> = Vec::with_capacity(one_ptrs.len());
    for &p in one_ptrs {
        if p.is_null() {
            return false;
        }
        // SAFETY: caller guarantees each C string is NUL-terminated.
        one_b.push(unsafe { CStr::from_ptr(p) }.to_bytes());
    }
    reuse_fixed_stream_check(
        nfixed, own_fn, fn_kind, same_array, &own_b, own_t, &one_b, one_t, dst,
    )
}

pub(crate) fn sift_rs_un_exists_norm_fn(fn_kind: u32) -> u32 {
    normalize_exists_fn(fn_kind)
}

pub(crate) fn sift_rs_un_exists_test_need(has_where: bool, negated: bool) -> i32 {
    test_need_code(has_where, negated)
}

/// # Safety
/// `dims` and `ndims` must cover `ntests` elements.
pub(crate) unsafe fn sift_rs_un_exists_find_test_idx(
    dims: *const i32,
    ndims: *const i32,
    ntests: i32,
    at: i32,
    by_dim: bool,
) -> i32 {
    // SAFETY: caller upholds pointer contracts.
    find_test_info_idx(
        unsafe { opt_slice(dims, ntests) },
        unsafe { opt_slice(ndims, ntests) },
        at,
        by_dim,
    )
    .map_or(-1, |idx| idx as i32)
}

/// # Safety
/// `test_ops` and `part_counts` must cover `ntests` elements.
pub(crate) unsafe fn sift_rs_un_exists_cost(
    read_share: f64,
    tuples: f64,
    cpu_operator_cost: f64,
    inits_cost: f64,
    test_ops: *const f64,
    part_counts: *const i32,
    ntests: i32,
) -> f64 {
    // SAFETY: caller upholds pointer contracts.
    unnest_exists_cost(
        read_share,
        tuples,
        cpu_operator_cost,
        inits_cost,
        unsafe { opt_slice(test_ops, ntests) },
        unsafe { opt_slice(part_counts, ntests) },
    )
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_un_select_elems_type(
    fn_kind: u32,
    holds_text: bool,
    holds_i2: bool,
    holds_i4: bool,
    holds_i8: bool,
) -> u32 {
    select_elems_leaf_type(fn_kind, holds_text, holds_i2, holds_i4, holds_i8)
}

/// # Safety
/// `index_keys`, `first_leaves`, and `is_arrlen_head` must cover `ncols` elements.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_un_resolve_length_leaf(
    is_table: bool,
    varattno: i16,
    elem_attno: i32,
    elem_group_leaf: i32,
    lane: i32,
    index_keys: *const i32,
    first_leaves: *const i32,
    is_arrlen_head: *const bool,
    ncols: i32,
) -> i32 {
    // SAFETY: caller upholds pointer contracts.
    resolve_array_length_leaf(
        is_table,
        varattno,
        elem_attno,
        elem_group_leaf,
        lane,
        unsafe { opt_slice(index_keys, ncols) },
        unsafe { opt_slice(first_leaves, ncols) },
        unsafe { opt_slice(is_arrlen_head, ncols) },
    )
}

pub(crate) fn sift_rs_un_members_cast_type_ok(typid: u32) -> bool {
    members_cast_type_ok(typid)
}

pub(crate) fn sift_rs_un_elem_null_cast_raises(
    json_null_cast_raises: bool,
    fn_kind: u32,
    col_idx: i32,
    vread: u32,
) -> bool {
    elem_null_cast_raises(json_null_cast_raises, fn_kind, col_idx, vread)
}
