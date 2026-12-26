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
use crate::plan::cte::leaf::{
    NK_AGGREF, NK_CONST, NK_FUNC, NK_LIST, NK_OP, NK_PARAM, NK_QUERY, NK_RTE, NK_TE, NK_VAR,
};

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

/// Calls a pure non-throwing PG struct/list/bms/GUC query in `agg_plan_pg_a.c`.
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

/// Reads field `id` from C struct `p` via `ap_fds[]`.
#[inline]
pub fn fd_get(p: *const c_void, id: u16) -> u64 {
    if p.is_null() {
        return 0;
    }
    let mut a = SiftApArgs::default();
    a.p[0] = p.cast_mut();
    a.u[0] = u64::from(id);
    ap_q(1, &mut a)
}

/// Writes `val` to field `id` of C struct `p` via `ap_fds[]`.
#[inline]
pub fn fd_set(p: *mut c_void, id: u16, val: u64) {
    if p.is_null() {
        return;
    }
    let mut a = SiftApArgs::default();
    a.p[0] = p;
    a.u[0] = u64::from(id);
    a.u[1] = val;
    ap_q(2, &mut a);
}

/// Returns the byte address of field `id` within C struct `p`.
#[inline]
pub fn fd_addr(p: *mut c_void, id: u16) -> *mut c_void {
    if p.is_null() {
        return ptr::null_mut();
    }
    let mut a = SiftApArgs::default();
    a.p[0] = p;
    a.u[0] = u64::from(id);
    ap_q(3, &mut a) as usize as *mut c_void
}

/// Reads up to 8 fields of C struct `p` in a single FFI call.
#[inline]
pub fn fd_batch<const N: usize>(p: *const c_void, ids: [u16; N]) -> [u64; N] {
    let mut out = [0u64; N];
    if p.is_null() || N == 0 {
        return out;
    }
    let mut a = SiftApArgs::default();
    a.p[0] = p.cast_mut();
    a.i[0] = N as i64;
    for k in 0..N.min(8) {
        a.u[k] = u64::from(ids[k]);
    }
    ap_q(4, &mut a);
    for k in 0..N.min(8) {
        out[k] = a.u[k];
    }
    out
}

/// Writes up to 4 `(field_id, value)` pairs of C struct `p` in a single FFI call.
#[inline]
pub fn fd_set_batch<const N: usize>(p: *mut c_void, pairs: [(u16, u64); N]) {
    if p.is_null() || N == 0 {
        return;
    }
    let mut a = SiftApArgs::default();
    a.p[0] = p;
    a.i[0] = N as i64;
    for k in 0..N.min(4) {
        a.u[2 * k] = u64::from(pairs[k].0);
        a.u[2 * k + 1] = pairs[k].1;
    }
    ap_q(5, &mut a);
}

/// Raw C array element read/write helper.
#[inline]
pub fn arr_rw(base: *mut c_void, elem_sz: u64, idx: u64, wr: bool, val_or_sgn: u64) -> u64 {
    if base.is_null() {
        return 0;
    }
    let mut a = SiftApArgs::default();
    a.p[0] = base;
    a.u[0] = elem_sz;
    a.u[1] = idx;
    a.u[2] = u64::from(wr);
    a.u[3] = val_or_sgn;
    ap_q(6, &mut a)
}

/// Returns `(raw_tag, ast_tag, plan_tag, path_tag)` for PG `Node *n`.
#[inline]
pub fn node_tags(n: *const c_void, strip_relabel: bool) -> (u32, u8, u8, u8, *mut c_void) {
    if n.is_null() {
        return (0, 0, 0, 0, ptr::null_mut());
    }
    // SAFETY: n is a live PG node. These AST tags are disjoint from plan and path tags.
    let tag = unsafe { pg::pg_node_tag(n.cast()) };
    let layout = pg::pg_layout();
    let kind = match tag {
        t if t == layout.t_var => NK_VAR,
        t if t == layout.t_const => NK_CONST,
        t if t == layout.t_opexpr => NK_OP,
        t if t == layout.t_funcexpr => NK_FUNC,
        t if t == layout.t_targetentry => NK_TE,
        t if t == layout.t_aggref => NK_AGGREF,
        t if t == layout.t_query => NK_QUERY,
        t if t == layout.t_rangetblentry => NK_RTE,
        t if t == layout.t_param => NK_PARAM,
        t if t == layout.t_list => NK_LIST,
        _ => return other_node_tags(n, strip_relabel),
    };
    (tag as u32, kind, 0, 0, n.cast_mut())
}

fn other_node_tags(n: *const c_void, strip_relabel: bool) -> (u32, u8, u8, u8, *mut c_void) {
    let mut a = SiftApArgs::default();
    a.p[0] = n.cast_mut();
    a.i[0] = i64::from(strip_relabel);
    ap_q(7, &mut a);
    (
        a.u[0] as u32,
        a.u[1] as u8,
        a.u[2] as u8,
        a.u[3] as u8,
        a.p[1],
    )
}

/// Pure non-throwing `List` read (`sub`: 0=len, 1=nth, 2=nth_int, 3=nth_oid, 4=set_nth, 5=nth_addr, 6=mem_ptr, 7=mem_int, 8=mem_oid).
#[inline]
pub fn list_q(sub: u64, l: *const c_void, idx: i64, p1: *mut c_void, u1: u64) -> u64 {
    match sub {
        0 => return list_length(l),
        1 => return list_ptr(l, idx),
        2 | 3 => {
            // SAFETY: sub selects the matching integer or Oid list cell.
            unsafe {
                let cell = pg::pg_list_nth_cell(l.cast(), idx as usize).expect("valid list index");
                return if sub == 2 {
                    pg::pg_cell_int(cell) as u64
                } else {
                    u64::from(pg::pg_cell_oid(cell))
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
