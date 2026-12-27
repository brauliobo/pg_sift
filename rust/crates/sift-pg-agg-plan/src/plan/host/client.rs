#![allow(dead_code)]

use crate::plan::host::pg as host_pg;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;
use sift_pg_sys as pg;

pub use crate::abi::sift_types::SiftApArgs;
pub(crate) mod read {
    macro_rules! fields {
        ($($name:ident => $getter:ident $(, $convert:ident)?);* $(;)?) => {$(
            #[inline]
            pub(crate) fn $name(ptr: u64) -> u64 {
                if ptr == 0 { return 0; }
                // SAFETY: planner handles address the live node of the getter's declared type.
                unsafe { fields!(@value sift_pg_sys::$getter(ptr as *const _) $(, $convert)?) }
            }
        )*};
        (@value $value:expr) => { $value as u64 };
        (@value $value:expr, to_bits) => { $value.to_bits() };
        (@value $value:expr, cast_unsigned) => { u64::from($value.cast_unsigned()) };
    }
    fields! {
        path_safe => pg_path_safe;
        path_aware => pg_path_aware;
        path_keys => pg_path_keys;
        path_type => pg_path_type;
        path_target => pg_path_target;
        planner_joins => pg_planner_joins;
        planner_classes => pg_planner_classes;
        planner_parent => pg_planner_parent;
        planner_baserels => pg_planner_baserels;
        planner_groups => pg_planner_groups;
        planner_group_keys => pg_planner_group_keys;
        planner_sort_keys => pg_planner_sort_keys;
        special_join_type => pg_special_join_type;
        join_type => pg_join_type;
        join_index => pg_join_index;
        join_left => pg_join_left;
        join_right => pg_join_right;
        join_quals => pg_join_quals;
        from_list => pg_from_list;
        range_index => pg_range_index;
        sublink_type => pg_sublink_type;
        sublink_test => pg_sublink_test;
        sublink_select => pg_sublink_select;
        sublink_location => pg_sublink_location;
        param_id => pg_param_id;
        param_type => pg_param_type;
        relopt_eclass => pg_relopt_eclass;
        path_param => pg_path_param;
        relopt_parallel => pg_relopt_parallel;
        relopt_partial_paths => pg_relopt_partial_paths;
        relopt_subroot => pg_relopt_subroot;
        relopt_scheme => pg_relopt_scheme;
        relopt_visible => pg_relopt_visible, to_bits;
        relopt_startup => pg_relopt_startup, to_bits;
        relopt_per_tuple => pg_relopt_per_tuple, to_bits;
        target_exprs => pg_target_exprs;
        target_width => pg_target_width;
        from_quals => pg_from_quals;
        bool_op => pg_bool_op;
        bool_args => pg_bool_args;
        boolean_test => pg_boolean_test;
        boolean_arg => pg_boolean_arg;
        null_test => pg_null_test;
        null_arg => pg_null_arg;
        null_row => pg_null_row;
        query_group_clause => pg_query_group_clause;
        query_grouping_sets => pg_query_grouping_sets;
        query_distinct_clause => pg_query_distinct_clause;
        query_sort_clause => pg_query_sort_clause;
        query_cte_list => pg_query_cte_list;
        query_window_clause => pg_query_window_clause;
        query_rteperminfos => pg_query_rteperminfos;
        query_row_marks => pg_query_row_marks;
        query_having_qual => pg_query_having_qual;
        query_set_operations => pg_query_set_operations;
        query_limit_count => pg_query_limit_count;
        query_limit_offset => pg_query_limit_offset;
        query_has_aggs => pg_query_has_aggs;
        query_has_sub_links => pg_query_has_sub_links;
        query_has_window_funcs => pg_query_has_window_funcs;
        query_has_target_srfs => pg_query_has_target_srfs;
        query_has_distinct_on => pg_query_has_distinct_on;
        query_has_modifying_cte => pg_query_has_modifying_cte;
        query_has_row_security => pg_query_has_row_security;
        query_group_distinct => pg_query_group_distinct;
        query_can_set_tag => pg_query_can_set_tag;
        query_jointree => pg_query_jointree;
        query_command_type => pg_query_command_type;
        query_limit_option => pg_query_limit_option;
        query_query_source => pg_query_query_source;
        query_stmt_location => pg_query_stmt_location;
        query_stmt_len => pg_query_stmt_len;
        rte_inh => pg_rte_inh;
        rte_lateral => pg_rte_lateral;
        rte_security_barrier => pg_rte_security_barrier;
        rte_self_reference => pg_rte_self_reference;
        rte_in_from_cl => pg_rte_in_from_cl;
        rte_funcordinality => pg_rte_funcordinality;
        rte_security_quals => pg_rte_security_quals;
        rte_functions => pg_rte_functions;
        rte_values_lists => pg_rte_values_lists;
        rte_coltypes => pg_rte_coltypes;
        rte_coltypmods => pg_rte_coltypmods;
        rte_colcollations => pg_rte_colcollations;
        rte_joinleftcols => pg_rte_joinleftcols;
        rte_relkind => pg_rte_relkind;
        rte_tablesample => pg_rte_tablesample;
        rte_alias => pg_rte_alias;
        rte_eref => pg_rte_eref;
        rte_subquery => pg_rte_subquery_ptr;
        rte_perminfoindex => pg_rte_perminfoindex;
        rte_jointype => pg_rte_jointype;
        rte_joinmergedcols => pg_rte_joinmergedcols;
        agg_argtypes => pg_agg_argtypes;
        agg_distinct => pg_agg_distinct;
        agg_order => pg_agg_order;
        agg_directargs => pg_agg_directargs;
        agg_levelsup => pg_agg_levelsup;
        agg_kind => pg_agg_kind;
        agg_star => pg_agg_star;
        agg_variadic => pg_agg_variadic;
        agg_location => pg_agg_location;
        agg_no => pg_agg_no;
        relopt_baserestrictinfo => pg_relopt_baserestrictinfo;
        relopt_indexlist => pg_relopt_indexlist;
        relopt_joininfo => pg_relopt_joininfo;
        relopt_pathlist => pg_relopt_pathlist;
        relopt_relids => pg_relopt_relids;
        relopt_notnullattnums => pg_relopt_notnullattnums;
        relopt_lateral_relids => pg_relopt_lateral_relids;
        relopt_top_parent_relids => pg_relopt_top_parent_relids;
        relopt_reloptkind => pg_relopt_reloptkind;
        relopt_rtekind => pg_relopt_rtekind;
        relopt_max_attr => pg_relopt_max_attr;
        relopt_cheapest_total_path => pg_relopt_cheapest_total_path;
        relopt_reltarget => pg_relopt_reltarget;
        relopt_reltablespace => pg_relopt_reltablespace;
        relopt_pages => pg_relopt_pages;
        relopt_tuples => pg_relopt_tuples, to_bits;
        func_retset => pg_func_retset;
        var_nosyn => pg_var_nosyn;
        const_typmod => pg_const_typmod;
        const_collid => pg_const_collid;
        const_byval => pg_const_byval;
        const_len => pg_const_len;
        op_funcid => pg_op_funcid;
        op_resulttype => pg_op_resulttype;
        op_inputcollid => pg_op_inputcollid;
        op_retset => pg_op_retset;
        func_resulttype => pg_func_resulttype;
        func_inputcollid => pg_func_inputcollid;
        agg_type => pg_agg_type;
        agg_collid => pg_agg_collid;
        agg_inputcollid => pg_agg_inputcollid;
        agg_filter => pg_agg_filter;
        tle_sortgroupref => pg_tle_sortgroupref;
        tle_resname => pg_tle_resname;
        agg_args => pg_agg_args;
        agg_fnoid => pg_agg_fnoid;
        const_isnull => pg_const_isnull;
        const_type => pg_const_type;
        const_value => pg_const_value;
        func_args => pg_func_args;
        func_id => pg_func_id;
        op_args => pg_op_args;
        op_no => pg_op_no;
        path_parent => pg_path_parent;
        param_kind => pg_param_kind;
        planner_parse => pg_planner_parse;
        query_rtable => pg_query_rtable;
        query_target_list => pg_query_target_list;
        relopt_relid => pg_relopt_relid;
        node_tag => pg_node_tag;
        rte_ctename => pg_rte_ctename;
        rte_ctelevelsup => pg_rte_ctelevelsup;
        rte_joinaliasvars => pg_rte_joinaliasvars;
        plan_targetlist => pg_plan_targetlist;
        array_elements => pg_array_elements;
        array_multidims => pg_array_multidims;
        rte_kind => pg_rte_kind;
        rte_relid => pg_rte_relid;
        tle_expr => pg_tle_expr;
        tle_resjunk => pg_tle_resjunk;
        tle_resno => pg_tle_resno;
        path_rows => pg_path_rows, to_bits;
        path_startup => pg_path_startup, to_bits;
        path_total => pg_path_total, to_bits;
        relopt_rows => pg_relopt_rows, to_bits;
        var_no => pg_var_no, cast_unsigned;
        var_attno => pg_var_attno;
        var_collid => pg_var_collid;
        var_levelsup => pg_var_levelsup;
        var_location => pg_var_location;
        var_nulling => pg_var_nulling;
        var_type => pg_var_type;
        var_typmod => pg_var_typmod;
    }
}

#[inline]
pub fn fd_get(p: *const c_void, id: u16) -> u64 {
    // SAFETY: planner field IDs describe the live host struct or a null handle.
    unsafe { pg::pg_ap_field(id).read(p) }
}

#[inline]
pub fn fd_set(p: *mut c_void, id: u16, val: u64) {
    // SAFETY: planner setters have exclusive access to this host field.
    unsafe { pg::pg_ap_field(id).write(p, val) }
}

#[inline]
pub fn fd_addr(p: *mut c_void, id: u16) -> *mut c_void {
    pg::pg_ap_field(id).addr(p)
}

#[inline(always)]
pub fn fd_batch<const N: usize>(p: *const c_void, ids: [u16; N]) -> [u64; N] {
    let mut values = [0; N];
    for (value, id) in values.iter_mut().zip(ids) {
        *value = fd_get(p, id);
    }
    values
}

#[inline]
pub fn fd_set_batch<const N: usize>(p: *mut c_void, pairs: [(u16, u64); N]) {
    for (id, value) in pairs {
        fd_set(p, id, value);
    }
}

#[inline]
pub fn arr_rw(base: *mut c_void, elem_sz: u64, idx: u64, wr: bool, val_or_sgn: u64) -> u64 {
    let field = pg::ApField::element(elem_sz as u8, val_or_sgn != 0);
    let p = base.wrapping_byte_add((elem_sz * idx) as usize);
    if base.is_null() {
        return 0;
    }
    // SAFETY: caller supplies a live array and the index and width of its element.
    unsafe {
        if wr {
            field.write(p, val_or_sgn);
            0
        } else {
            field.read(p)
        }
    }
}

#[inline]
pub fn node_tags(mut n: *const c_void, strip_relabel: bool) -> (u32, u8, u8, u8, *mut c_void) {
    while !n.is_null() {
        // SAFETY: n is a live node, and only RelabelType has its argument followed.
        unsafe {
            let tag = pg::pg_node_tag(n.cast());
            if !strip_relabel || tag != pg::pg_layout().t_relabeltype {
                let [ast, plan, path] = pg::pg_ap_tags(tag);
                return (tag as u32, ast, plan, path, n.cast_mut());
            }
            n = pg::pg_relabel_arg(n.cast()).cast();
        }
    }
    (0, 0, 0, 0, ptr::null_mut())
}

#[inline]
fn list_cell(l: *const sift_abi::PgList, idx: i64) -> *mut sift_pg_sys::ListCell {
    // SAFETY: the caller supplies an index into the live list.
    unsafe { pg::pg_list_nth_cell(l.cast(), idx as usize).expect("valid list index") }
}
pub(crate) fn list_int(l: *const sift_abi::PgList, idx: i64) -> u64 {
    // SAFETY: the list is an IntList.
    unsafe { pg::pg_cell_int(list_cell(l, idx)) as u64 }
}
pub(crate) fn list_oid(l: *const sift_abi::PgList, idx: i64) -> u64 {
    // SAFETY: the list is an OidList.
    unsafe { pg::pg_cell_oid(list_cell(l, idx)) as u64 }
}
pub(crate) fn list_slot(l: *const sift_abi::PgList, idx: i64) -> u64 {
    // SAFETY: the list is a pointer list.
    unsafe { list_cell(l, idx).byte_add(pg::pg_layout().cell_ptr) as u64 }
}
pub(crate) fn list_replace(l: *const sift_abi::PgList, idx: i64, value: *mut c_void) {
    // SAFETY: the planner owns this mutable list cell.
    unsafe { (list_slot(l, idx) as *mut *mut c_void).write(value) }
}
pub(crate) fn contains_int(l: *const sift_abi::PgList, v: i64) -> u64 {
    u64::from((0..list_length(l)).any(|i| list_int(l, i as i64) as i32 == v as i32))
}
pub(crate) fn contains_oid(l: *const sift_abi::PgList, v: u64) -> u64 {
    u64::from((0..list_length(l)).any(|i| list_oid(l, i as i64) == v))
}
pub(crate) fn contains_ptr(l: *const sift_abi::PgList, v: *mut c_void) -> u64 {
    u64::from((0..list_length(l)).any(|i| list_ptr(l, i as i64) == v as u64))
}

#[inline]
pub(crate) fn list_length(l: *const sift_abi::PgList) -> u64 {
    // SAFETY: planner lists are NIL or live in the current PG context.
    unsafe { pg::pg_list_len(l.cast()) as u64 }
}

#[inline]
pub(crate) fn list_ptr(l: *const sift_abi::PgList, idx: i64) -> u64 {
    // SAFETY: the caller supplies a pointer list and a valid index.
    unsafe { pg::pg_list_nth_ptr(l.cast(), idx as usize).expect("valid list index") as u64 }
}

#[inline]
pub(crate) fn ptr_list_slice<'a>(l: *const sift_abi::PgList) -> &'a [u64] {
    let n = list_length(l) as usize;
    if n == 0 {
        return &[];
    }
    // SAFETY: a non-empty pointer list stores n contiguous pointer-sized cells.
    unsafe { core::slice::from_raw_parts(pg::pg_list_elements(l.cast()).cast::<u64>(), n) }
}

#[inline]
pub(crate) fn ptr_list_vec(l: *const sift_abi::PgList) -> Vec<u64> {
    ptr_list_slice(l).to_vec()
}

#[inline]
fn emit_node<E>(
    v: u64,
    mutate: bool,
    visit: &mut impl FnMut(u64) -> Result<bool, E>,
) -> Result<bool, E> {
    if !mutate && v == 0 {
        return Ok(false);
    }
    visit(v)
}

#[inline]
fn emit_list<E>(
    list: u64,
    mutate: bool,
    visit: &mut impl FnMut(u64) -> Result<bool, E>,
) -> Result<bool, E> {
    if mutate {
        return emit_node(list, true, visit);
    }
    for &item in ptr_list_slice(list as *const _) {
        if item != 0 && visit(item)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Visits direct children of common expression nodes (`!query`) without FFI.
/// Returns `Ok(Some(stopped))` when handled directly, or `Ok(None)` to fall back to C.
#[inline]
pub(crate) fn try_visit_expr_children<E>(
    node: u64,
    mutate: bool,
    mut visit: impl FnMut(u64) -> Result<bool, E>,
) -> Result<Option<bool>, E> {
    if node == 0 {
        return Ok(Some(false));
    }
    let ast = node_tags(node as *const _, false).1;
    let stopped = match ast {
        2 | 6 | 7 | 8 | 32 => false,
        20 => {
            let mut hit = false;
            for &item in ptr_list_slice(node as *const _) {
                if (mutate || item != 0) && visit(item)? {
                    hit = true;
                    break;
                }
            }
            hit
        }
        9 | 38 | 39 => emit_list(read::op_args(node), mutate, &mut visit)?,
        10 => emit_list(read::func_args(node), mutate, &mut visit)?,
        12 => emit_list(read::bool_args(node), mutate, &mut visit)?,
        19 => emit_node(read::tle_expr(node), mutate, &mut visit)?,
        16 => {
            // SAFETY: node is a live RelabelType.
            let arg = unsafe { pg::pg_relabel_arg(node as *const _) as u64 };
            emit_node(arg, mutate, &mut visit)?
        }
        11 => emit_node(read::null_arg(node), mutate, &mut visit)?,
        13 => emit_node(read::boolean_arg(node), mutate, &mut visit)?,
        3 => {
            emit_list(read::from_list(node), mutate, &mut visit)?
                || emit_node(read::from_quals(node), mutate, &mut visit)?
        }
        4 => {
            emit_node(read::join_left(node), mutate, &mut visit)?
                || emit_node(read::join_right(node), mutate, &mut visit)?
                || emit_node(read::join_quals(node), mutate, &mut visit)?
        }
        15 => {
            emit_node(read::sublink_test(node), mutate, &mut visit)?
                || emit_node(read::sublink_select(node), mutate, &mut visit)?
        }
        14 => emit_list(
            fd_get(node as *const _, crate::plan::cte::leaf::FD_SCALAR_ARR_ARGS),
            mutate,
            &mut visit,
        )?,
        18 => emit_list(
            fd_get(
                node as *const _,
                crate::plan::host::fields::FD_COALESCEEXPR_ARGS,
            ),
            mutate,
            &mut visit,
        )?,
        21 => emit_node(
            fd_get(
                node as *const _,
                crate::plan::host::fields::FD_PLACEHOLDERVAR_PHEXPR,
            ),
            mutate,
            &mut visit,
        )?,
        30 => {
            use crate::plan::host::fields::*;
            let np = node as *const c_void;
            emit_node(fd_get(np, FD_CASEEXPR_ARG), mutate, &mut visit)?
                || emit_list(fd_get(np, FD_CASEEXPR_ARGS), mutate, &mut visit)?
                || emit_node(fd_get(np, FD_CASEEXPR_DEFRESULT), mutate, &mut visit)?
        }
        31 => {
            use crate::plan::host::fields::*;
            let np = node as *const c_void;
            emit_node(fd_get(np, FD_CASEWHEN_EXPR), mutate, &mut visit)?
                || emit_node(fd_get(np, FD_CASEWHEN_RESULT), mutate, &mut visit)?
        }
        17 if !mutate => {
            emit_list(read::agg_directargs(node), false, &mut visit)?
                || emit_list(read::agg_args(node), false, &mut visit)?
                || emit_list(read::agg_order(node), false, &mut visit)?
                || emit_list(read::agg_distinct(node), false, &mut visit)?
                || emit_node(read::agg_filter(node), false, &mut visit)?
        }
        _ => return Ok(None),
    };
    Ok(Some(stopped))
}

/// Fast-path direct Rust child collection for common expression nodes (`!query`).
/// Returns `Some(count)` when handled directly without FFI, or `None` to fall back to C.
#[inline]
pub(crate) fn try_expr_children_fast(
    node: u64,
    mutate: bool,
    local: &mut [u64; 8],
    wide: &mut Vec<u64>,
) -> Option<usize> {
    let mut n = 0usize;
    let Ok(Some(_)) = try_visit_expr_children::<core::convert::Infallible>(node, mutate, |val| {
        if wide.is_empty() {
            if n < local.len() {
                local[n] = val;
                n += 1;
                return Ok(false);
            }
            wide.reserve(n + 4);
            wide.extend_from_slice(local);
        }
        wide.push(val);
        n += 1;
        Ok(false)
    }) else {
        return None;
    };
    Some(n)
}

#[inline(always)]
pub(crate) fn bitmap(p: *const sift_abi::PgBitmapset) -> Bitmap {
    Bitmap(p)
}

pub(crate) struct Bitmap(*const sift_abi::PgBitmapset);
impl Bitmap {
    #[inline(always)]
    fn words(&self) -> &[usize] {
        // SAFETY: the plan owns the live set for the duration of this read.
        unsafe { pg::pg_bitmap_words(self.0.cast()) }
    }
    pub(crate) fn equals(&self, other: Self) -> bool {
        self.words() == other.words()
    }

    pub(crate) fn count(&self) -> u64 {
        self.words()
            .iter()
            .map(|word| u64::from(word.count_ones()))
            .sum()
    }

    pub(crate) fn membership(&self) -> u64 {
        let Some((last, rest)) = self.words().split_last() else {
            return 0;
        };
        if last.is_power_of_two() && rest.iter().all(|word| *word == 0) {
            1
        } else {
            2
        }
    }

    pub(crate) fn member(&self, index: i32) -> bool {
        let bit = index as usize;
        self.words()
            .get(bit / usize::BITS as usize)
            .is_some_and(|w| w & (1usize << (bit % usize::BITS as usize)) != 0)
    }

    pub(crate) fn next(&self, prev: i32) -> i32 {
        let start = (prev + 1) as usize;
        let width = usize::BITS as usize;
        let first = start / width;
        for (i, &word) in self.words().iter().enumerate().skip(first) {
            let bits = if i == first {
                word & (usize::MAX << (start % width))
            } else {
                word
            };
            if bits != 0 {
                return (i * width) as i32 + bits.trailing_zeros() as i32;
            }
        }
        -2
    }

    pub(crate) fn subset(&self, other: Self) -> bool {
        self.words().len() <= other.words().len()
            && self
                .words()
                .iter()
                .zip(other.words())
                .all(|(a, b)| a & !b == 0)
    }

    pub(crate) fn overlaps(&self, other: Self) -> bool {
        self.words()
            .iter()
            .zip(other.words())
            .any(|(a, b)| a & b != 0)
    }

    pub(crate) fn window(&self, start: i32) -> [u64; 4] {
        let mut out = [0; 4];
        let mut bit = self.next(start - 1);
        while bit >= 0 {
            let offset = (bit - start) as usize;
            if offset >= 192 {
                out[3] = bit as u64;
                break;
            }
            out[offset / 64] |= 1 << (offset % 64);
            bit = self.next(bit);
        }
        out
    }
}

/// `pull_var_clause(node, flags)`; `flags` are the `PVC_*` constants.
#[inline]
pub fn pull_vars(node: *mut c_void, flags: c_int) -> Result<*mut c_void, SiftError> {
    Ok(host_pg::ast_var_clause(node, i64::from(flags))?)
}

pub use super::inspect::struct_size;
#[inline]
pub(crate) fn slot_has_row(slot: *const sift_abi::HostSlot) -> bool {
    // SAFETY: A non-null executor result is a live TupleTableSlot.
    !slot.is_null()
        && unsafe { pg::pg_slot_flags(slot.cast()) } & pg::pg_layout().tts_flag_empty as u16 == 0
}
