//! Unified `SIFT_HOST_TRY`-guarded PG leaf host client (`sift_ap_query` /
//! `sift_ap_op`) shared by all planner and plan-bridge
//! Rust modules (`agg::plan`, `agg::plan`, `agg::plan`,
//! `flip6_planner`, `agg::plan`, `r3_apc_ffi`, `agg::plan`, `agg::plan::unnest`).

#![allow(dead_code)]

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_sys as pg;

pub use crate::abi::sift_types::SiftApArgs;
use crate::guard::host_try;
use crate::pg::externs::sift_ap_query;
unsafe extern "C" {
    pub(crate) fn sift_ap_op(op: u32, a: *mut SiftApArgs, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_ap_try_fn(
        sig: u32,
        fn_ptr: *mut c_void,
        a: *const u64,
        na: c_int,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

/// Calls a C function pointer safely inside `sift_ap_try_fn`'s `SIFT_HOST_TRY`.
#[inline]
pub fn try_fn(sig: u32, fn_ptr: *mut c_void, args: &[u64]) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    host_try(|eb| {
        // SAFETY: `sift_ap_try_fn` wraps the call in `SIFT_HOST_TRY`.
        unsafe {
            sift_ap_try_fn(
                sig,
                fn_ptr,
                args.as_ptr(),
                args.len() as c_int,
                out.as_mut_ptr(),
                eb,
            )
        }
    })?;
    Ok(out)
}

/// Convenience wrapper returning the primary `u64` result of `try_fn`.
#[inline]
pub fn tfn(sig: u32, fn_ptr: *mut c_void, args: &[u64]) -> Result<u64, SiftError> {
    Ok(try_fn(sig, fn_ptr, args)?[0])
}

/// Calls a pure non-throwing PG struct/list/bms/GUC query in `agg_plan_pg_ast.c`.
#[inline]
pub fn ap_q(op: u32, a: &mut SiftApArgs) -> u64 {
    // SAFETY: `sift_ap_query` performs only non-throwing field/list/bms/GUC reads.
    unsafe { sift_ap_query(op, a as *mut SiftApArgs) }
}

/// Calls a throwing PG C-API leaf inside `sift_ap_op`'s single `SIFT_HOST_TRY`.
#[inline]
pub fn ap_op(op: u32, a: &mut SiftApArgs) -> Result<(), SiftError> {
    if (300..=306).contains(&op) && crate::plan::host::scope::handle(op, a)? {
        return Ok(());
    }
    if (400..=409).contains(&op) && crate::plan::host::exec::handle(op, a)? {
        return Ok(());
    }
    ap_op_raw(op, a)
}

/// Calls `sift_ap_op` directly in C (used by `ap_host_d`/`ap_host_e` fallbacks).
#[inline]
pub fn ap_op_raw(op: u32, a: &mut SiftApArgs) -> Result<(), SiftError> {
    host_try(|eb| {
        // SAFETY: `a` and `eb` are valid writable pointers; `sift_ap_op` wraps PG in `SIFT_HOST_TRY`.
        unsafe { sift_ap_op(op, a as *mut SiftApArgs, eb) }
    })
}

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

#[inline]
pub fn fd_batch<const N: usize>(p: *const c_void, ids: [u16; N]) -> [u64; N] {
    core::array::from_fn(|i| fd_get(p, ids[i]))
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

/// Pure non-throwing `List` read (`sub`: 0=len, 1=nth, 2=nth_int, 3=nth_oid, 4=set_nth, 5=nth_addr, 6=mem_ptr, 7=mem_int, 8=mem_oid).
#[inline]
pub fn list_q(sub: u64, l: *const c_void, idx: i64, p1: *mut c_void, u1: u64) -> u64 {
    match sub {
        0 => return list_length(l),
        1 => return list_ptr(l, idx),
        2..=5 => {
            // SAFETY: The selector identifies the active union field. Only set_nth writes it.
            unsafe {
                let cell = pg::pg_list_nth_cell(l.cast(), idx as usize).expect("valid list index");
                let ptr = cell
                    .byte_add(pg::pg_layout().cell_ptr)
                    .cast::<*mut c_void>();
                return match sub {
                    2 => pg::pg_cell_int(cell) as u64,
                    3 => u64::from(pg::pg_cell_oid(cell)),
                    4 => {
                        ptr.write(p1);
                        0
                    }
                    _ => ptr as u64,
                };
            }
        }
        _ => {}
    }
    let mut a = SiftApArgs::default();
    a.p[0] = l.cast_mut();
    a.p[1] = p1;
    a.u[0] = sub;
    a.u[1] = u1;
    a.i[0] = idx;
    ap_q(8, &mut a)
}

#[inline]
pub(crate) fn list_length(l: *const c_void) -> u64 {
    // SAFETY: planner lists are NIL or live in the current PG context.
    unsafe { pg::pg_list_len(l.cast()) as u64 }
}

#[inline]
pub(crate) fn list_ptr(l: *const c_void, idx: i64) -> u64 {
    // SAFETY: the caller supplies a pointer list and a valid index.
    unsafe { pg::pg_list_nth_ptr(l.cast(), idx as usize).expect("valid list index") as u64 }
}

#[inline]
pub(crate) fn ptr_list_vec(l: *const c_void) -> Vec<u64> {
    let n = list_length(l) as usize;
    if n == 0 {
        return Vec::new();
    }
    // SAFETY: a non-empty pointer list stores n contiguous pointer-sized cells.
    unsafe { core::slice::from_raw_parts(pg::pg_list_elements(l.cast()).cast::<u64>(), n) }.to_vec()
}

/// Pure non-throwing `Bitmapset` read (`sub`: 0=empty, 1=num, 2=is_member, 3=next, 4=singleton, 5=get_singleton, 6=eq, 7=subset, 8=overlap, 9=membership).
#[inline]
pub fn bms_q(sub: u64, b0: *const c_void, b1: *const c_void, i0: i64) -> u64 {
    if sub == 0 {
        return u64::from(b0.is_null());
    }
    let mut a = SiftApArgs::default();
    a.p[0] = b0.cast_mut();
    a.p[1] = b1.cast_mut();
    a.u[0] = sub;
    a.i[0] = i0;
    ap_q(9, &mut a)
}

/// Throwing `List` mutation (`op 1`) returning resulting `p[0]` or `u[0]`.
#[inline]
pub fn list_op(
    sub: u64,
    p0: *mut c_void,
    p1: *mut c_void,
    i0: i64,
    u1: u64,
) -> Result<SiftApArgs, SiftError> {
    let mut a = SiftApArgs::default();
    a.p[0] = p0;
    a.p[1] = p1;
    a.u[0] = sub;
    a.u[1] = u1;
    a.i[0] = i0;
    ap_op(1, &mut a)?;
    Ok(a)
}

/// Throwing `Bitmapset` mutation (`op 2`) returning resulting `*mut c_void`.
#[inline]
pub fn bms_op(
    sub: u64,
    p0: *mut c_void,
    p1: *mut c_void,
    i0: i64,
    i1: i64,
) -> Result<*mut c_void, SiftError> {
    let mut a = SiftApArgs::default();
    a.p[0] = p0;
    a.p[1] = p1;
    a.u[0] = sub;
    a.i[0] = i0;
    a.i[1] = i1;
    ap_op(2, &mut a)?;
    Ok(a.p[0])
}

/// Throwing memory/context op (`op 3`).
#[inline]
pub fn mem_op(
    sub: u64,
    p0: *mut c_void,
    p1: *mut c_void,
    p2: *mut c_void,
    u1: u64,
    u2: u64,
    i0: i64,
) -> Result<*mut c_void, SiftError> {
    let mut a = SiftApArgs::default();
    a.p[0] = p0;
    a.p[1] = p1;
    a.p[2] = p2;
    a.u[0] = sub;
    a.u[1] = u1;
    a.u[2] = u2;
    a.i[0] = i0;
    ap_op(3, &mut a)?;
    Ok(a.p[0])
}

/// Throwing AST predicate / transform (`op 4`).
#[inline]
pub fn ast_op(
    sub: u64,
    p0: *mut c_void,
    p1: *mut c_void,
    p2: *mut c_void,
    u1: u64,
    u2: u64,
    i0: i64,
    i1: i64,
) -> Result<SiftApArgs, SiftError> {
    let mut a = SiftApArgs::default();
    a.p[0] = p0;
    a.p[1] = p1;
    a.p[2] = p2;
    a.u[0] = sub;
    a.u[1] = u1;
    a.u[2] = u2;
    a.i[0] = i0;
    a.i[1] = i1;
    ap_op(4, &mut a)?;
    Ok(a)
}

/// `pull_var_clause(node, flags)`; `flags` are the `PVC_*` constants.
#[inline]
pub fn pull_vars(node: *mut c_void, flags: c_int) -> Result<*mut c_void, SiftError> {
    let nil = core::ptr::null_mut();
    Ok(ast_op(45, node, nil, nil, 0, 0, i64::from(flags), 0)?.p[0])
}

/// Throwing PG node constructor / shallow copy (`op 6`).
#[inline]
pub fn make_node_op(a: &mut SiftApArgs) -> Result<*mut c_void, SiftError> {
    ap_op(6, a)?;
    Ok(a.p[0])
}

/// Compiler-computed `sizeof(T)` from `ap_sizes[]` (`ap_q(12)`).
#[inline]
pub fn struct_size(id: u64) -> u64 {
    let mut a = SiftApArgs::default();
    a.u[0] = id;
    ap_q(12, &mut a)
}

#[inline]
pub(crate) fn slot_has_row(slot: *const c_void) -> bool {
    // SAFETY: A non-null executor result is a live TupleTableSlot.
    !slot.is_null()
        && unsafe { pg::pg_slot_flags(slot.cast()) } & pg::pg_layout().tts_flag_empty as u16 == 0
}
