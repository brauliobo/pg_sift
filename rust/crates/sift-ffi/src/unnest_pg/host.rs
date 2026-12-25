//! Ergonomic Rust wrappers around the 6 `SIFT_HOST_TRY`-guarded C leaf
//! functions in `src/host_pg/agg_plan_pg_unnest.c`.

use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::guard::host_try;
use crate::unnest_pg::abi::{CLit, CSiftAggCol, CSiftAggSpec};
pub(crate) use crate::unnest_pg::host_plan::*;

/* Normalized node tags returned by `sift_pg_un_node_inspect`. */
pub(crate) const TAG_VAR: u16 = 1;
pub(crate) const TAG_CONST: u16 = 2;
pub(crate) const TAG_PARAM: u16 = 3;
pub(crate) const TAG_OPEXPR: u16 = 4;
pub(crate) const TAG_FUNCEXPR: u16 = 5;
pub(crate) const TAG_BOOLEXPR: u16 = 6;
pub(crate) const TAG_NULLTEST: u16 = 7;
pub(crate) const TAG_BOOLEANTEST: u16 = 8;
pub(crate) const TAG_CASEEXPR: u16 = 9;
pub(crate) const TAG_CASETESTEXPR: u16 = 11;
pub(crate) const TAG_SAOP: u16 = 12;
pub(crate) const TAG_DISTINCTEXPR: u16 = 13;
pub(crate) const TAG_RELABELTYPE: u16 = 14;
pub(crate) const TAG_COERCEVIAIO: u16 = 15;
pub(crate) const TAG_PHV: u16 = 16;
pub(crate) const TAG_SUBLINK: u16 = 17;
pub(crate) const TAG_SUBPLAN: u16 = 18;
pub(crate) const TAG_ALTSUBPLAN: u16 = 19;
pub(crate) const TAG_AGGREF: u16 = 20;
pub(crate) const TAG_WINDOWFUNC: u16 = 21;
pub(crate) const TAG_TARGETENTRY: u16 = 22;
pub(crate) const TAG_RESTRICTINFO: u16 = 23;
pub(crate) const TAG_QUERY: u16 = 24;
pub(crate) const TAG_FROMEXPR: u16 = 25;
pub(crate) const TAG_JOINEXPR: u16 = 26;
pub(crate) const TAG_RTE: u16 = 27;
pub(crate) const TAG_RTR: u16 = 29;
pub(crate) const TAG_LIST: u16 = 30;
pub(crate) const TAG_COALESCE: u16 = 32;
pub(crate) const TAG_MINMAX: u16 = 33;
pub(crate) const TAG_ROWCOMPARE: u16 = 34;
pub(crate) const TAG_JSONEXPR: u16 = 35;
pub(crate) const TAG_ARRAYEXPR: u16 = 36;
pub(crate) const TAG_SUBSCRIPTING: u16 = 37;

/// Matches `SiftUnPgNode` in `src/host_pg/agg_plan_pg_unnest.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct SiftUnPgNode {
    pub u64s: [u64; 2],
    pub f64: f64,
    pub ptrs: [*mut c_void; 8],
    pub cstr: *const c_char,
    pub u32s: [u32; 4],
    pub i32s: [i32; 8],
    pub tag: u16,
    pub _pad: [u16; 3],
}

impl Default for SiftUnPgNode {
    fn default() -> Self {
        Self {
            u64s: [0; 2],
            f64: 0.0,
            ptrs: [ptr::null_mut(); 8],
            cstr: ptr::null(),
            u32s: [0; 4],
            i32s: [0; 8],
            tag: 0,
            _pad: [0; 3],
        }
    }
}

/// Matches `SiftUnPgReq` in `src/host_pg/agg_plan_pg_unnest.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct SiftUnPgReq {
    pub u64s: [u64; 4],
    pub i64s: [i64; 4],
    pub f64s: [f64; 4],
    pub p: [*mut c_void; 8],
    pub u32s: [u32; 8],
    pub i32s: [i32; 8],
}

impl Default for SiftUnPgReq {
    fn default() -> Self {
        Self {
            u64s: [0; 4],
            i64s: [0; 4],
            f64s: [0.0; 4],
            p: [ptr::null_mut(); 8],
            u32s: [0; 8],
            i32s: [0; 8],
        }
    }
}

unsafe extern "C" {
    fn sift_pg_un_node_inspect(
        node_ptr: *const c_void,
        hint: u32,
        out: *mut SiftUnPgNode,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_un_list_op(op: u32, r: *mut SiftUnPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_pg_un_ast_op(op: u32, r: *mut SiftUnPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_pg_un_cat_op(op: u32, r: *mut SiftUnPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_pg_un_plan_op(op: u32, r: *mut SiftUnPgReq, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_pg_un_exec_op(op: u32, r: *mut SiftUnPgReq, err: *mut SiftErrBuf) -> SiftStatus;
}

#[inline]
pub(crate) fn node_inspect(n: *const c_void) -> Result<SiftUnPgNode, SiftError> {
    node_inspect_hint(n, 0)
}

#[inline]
pub(crate) fn node_inspect_hint(n: *const c_void, hint: u32) -> Result<SiftUnPgNode, SiftError> {
    let mut out = SiftUnPgNode::default();
    // SAFETY: `sift_pg_un_node_inspect` runs under `SIFT_HOST_TRY`.
    host_try(|eb| unsafe { sift_pg_un_node_inspect(n, hint, &mut out, eb) })?;
    Ok(out)
}

#[inline]
pub(crate) fn list_op(op: u32, mut r: SiftUnPgReq) -> Result<SiftUnPgReq, SiftError> {
    // SAFETY: `sift_pg_un_list_op` runs under `SIFT_HOST_TRY`.
    host_try(|eb| unsafe { sift_pg_un_list_op(op, &mut r, eb) })?;
    Ok(r)
}

#[inline]
pub(crate) fn ast_op(op: u32, mut r: SiftUnPgReq) -> Result<SiftUnPgReq, SiftError> {
    // SAFETY: `sift_pg_un_ast_op` runs under `SIFT_HOST_TRY`.
    host_try(|eb| unsafe { sift_pg_un_ast_op(op, &mut r, eb) })?;
    Ok(r)
}

#[inline]
pub(crate) fn cat_op(op: u32, mut r: SiftUnPgReq) -> Result<SiftUnPgReq, SiftError> {
    // SAFETY: `sift_pg_un_cat_op` runs under `SIFT_HOST_TRY`.
    host_try(|eb| unsafe { sift_pg_un_cat_op(op, &mut r, eb) })?;
    Ok(r)
}

#[inline]
pub(crate) fn plan_op(op: u32, mut r: SiftUnPgReq) -> Result<SiftUnPgReq, SiftError> {
    // SAFETY: `sift_pg_un_plan_op` runs under `SIFT_HOST_TRY`.
    host_try(|eb| unsafe { sift_pg_un_plan_op(op, &mut r, eb) })?;
    Ok(r)
}

#[inline]
pub(crate) fn exec_op(op: u32, mut r: SiftUnPgReq) -> Result<SiftUnPgReq, SiftError> {
    // SAFETY: `sift_pg_un_exec_op` runs under `SIFT_HOST_TRY`.
    host_try(|eb| unsafe { sift_pg_un_exec_op(op, &mut r, eb) })?;
    Ok(r)
}

/* ---- List & Bitmapset convenience wrappers ---- */

pub(crate) fn list_len(l: *const c_void) -> Result<i32, SiftError> {
    if l.is_null() {
        return Ok(0);
    }
    let mut r = SiftUnPgReq::default();
    r.p[0] = l.cast_mut();
    Ok(list_op(1, r)?.i64s[0] as i32)
}

pub(crate) fn list_nth(l: *const c_void, i: i32) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = l.cast_mut();
    r.i32s[0] = i;
    Ok(list_op(2, r)?.p[0])
}

pub(crate) fn list_nth_int(l: *const c_void, i: i32) -> Result<i32, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = l.cast_mut();
    r.i32s[0] = i;
    Ok(list_op(3, r)?.i64s[0] as i32)
}

pub(crate) fn list_nth_oid(l: *const c_void, i: i32) -> Result<u32, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = l.cast_mut();
    r.i32s[0] = i;
    Ok(list_op(4, r)?.i64s[0] as u32)
}

pub(crate) fn list_nth_cell_ptr_addr(
    l: *const c_void,
    i: i32,
) -> Result<*mut *mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = l.cast_mut();
    r.i32s[0] = i;
    Ok(list_op(5, r)?.p[0].cast())
}

pub(crate) fn list_set_nth(l: *mut c_void, i: i32, val: *mut c_void) -> Result<(), SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = l;
    r.i32s[0] = i;
    r.p[1] = val;
    list_op(6, r)?;
    Ok(())
}

pub(crate) fn lappend(l: *mut c_void, x: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = l;
    r.p[1] = x;
    Ok(list_op(7, r)?.p[0])
}

pub(crate) fn lappend_int(l: *mut c_void, x: i32) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = l;
    r.i32s[0] = x;
    Ok(list_op(8, r)?.p[0])
}

pub(crate) fn lappend_oid(l: *mut c_void, x: u32) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = l;
    r.u32s[0] = x;
    Ok(list_op(9, r)?.p[0])
}

pub(crate) fn list_make1(a: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = a;
    Ok(list_op(10, r)?.p[0])
}

pub(crate) fn list_make2(a: *mut c_void, b: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = a;
    r.p[1] = b;
    Ok(list_op(11, r)?.p[0])
}

pub(crate) fn list_make3(
    a: *mut c_void,
    b: *mut c_void,
    c: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = a;
    r.p[1] = b;
    r.p[2] = c;
    Ok(list_op(12, r)?.p[0])
}

pub(crate) fn list_copy(l: *const c_void) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = l.cast_mut();
    Ok(list_op(13, r)?.p[0])
}

pub(crate) fn list_concat(a: *mut c_void, b: *const c_void) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = a;
    r.p[1] = b.cast_mut();
    Ok(list_op(14, r)?.p[0])
}

pub(crate) fn list_concat_copy(
    a: *const c_void,
    b: *const c_void,
) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = a.cast_mut();
    r.p[1] = b.cast_mut();
    Ok(list_op(15, r)?.p[0])
}

pub(crate) fn list_insert_nth(
    l: *mut c_void,
    pos: i32,
    x: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = l;
    r.i32s[0] = pos;
    r.p[1] = x;
    Ok(list_op(16, r)?.p[0])
}

pub(crate) fn list_free(l: *mut c_void) -> Result<(), SiftError> {
    if l.is_null() {
        return Ok(());
    }
    let mut r = SiftUnPgReq::default();
    r.p[0] = l;
    list_op(17, r)?;
    Ok(())
}

pub(crate) fn list_member(l: *const c_void, x: *const c_void) -> Result<bool, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = l.cast_mut();
    r.p[1] = x.cast_mut();
    Ok(list_op(18, r)?.i64s[0] != 0)
}

pub(crate) fn list_member_ptr(l: *const c_void, x: *const c_void) -> Result<bool, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = l.cast_mut();
    r.p[1] = x.cast_mut();
    Ok(list_op(19, r)?.i64s[0] != 0)
}

pub(crate) fn list_member_int(l: *const c_void, x: i32) -> Result<bool, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = l.cast_mut();
    r.i32s[0] = x;
    Ok(list_op(20, r)?.i64s[0] != 0)
}

pub(crate) fn bms_is_empty(a: *const c_void) -> Result<bool, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = a.cast_mut();
    Ok(list_op(21, r)?.i64s[0] != 0)
}

pub(crate) fn bms_is_member(x: i32, a: *const c_void) -> Result<bool, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = x;
    r.p[0] = a.cast_mut();
    Ok(list_op(22, r)?.i64s[0] != 0)
}

pub(crate) fn bms_equal(a: *const c_void, b: *const c_void) -> Result<bool, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = a.cast_mut();
    r.p[1] = b.cast_mut();
    Ok(list_op(23, r)?.i64s[0] != 0)
}

pub(crate) fn bms_is_subset(a: *const c_void, b: *const c_void) -> Result<bool, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = a.cast_mut();
    r.p[1] = b.cast_mut();
    Ok(list_op(24, r)?.i64s[0] != 0)
}

pub(crate) fn bms_overlap(a: *const c_void, b: *const c_void) -> Result<bool, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = a.cast_mut();
    r.p[1] = b.cast_mut();
    Ok(list_op(25, r)?.i64s[0] != 0)
}

pub(crate) fn bms_num_members(a: *const c_void) -> Result<i32, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = a.cast_mut();
    Ok(list_op(26, r)?.i64s[0] as i32)
}

pub(crate) fn bms_next_member(a: *const c_void, prev: i32) -> Result<i32, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = a.cast_mut();
    r.i32s[0] = prev;
    Ok(list_op(27, r)?.i64s[0] as i32)
}

pub(crate) fn bms_singleton_member(a: *const c_void) -> Result<i32, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = a.cast_mut();
    Ok(list_op(28, r)?.i64s[0] as i32)
}

pub(crate) fn bms_make_singleton(x: i32) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = x;
    Ok(list_op(29, r)?.p[0])
}

pub(crate) fn bms_add_member(a: *mut c_void, x: i32) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = a;
    r.i32s[0] = x;
    Ok(list_op(30, r)?.p[0])
}

pub(crate) fn bms_free(a: *mut c_void) -> Result<(), SiftError> {
    if a.is_null() {
        return Ok(());
    }
    let mut r = SiftUnPgReq::default();
    r.p[0] = a;
    list_op(32, r)?;
    Ok(())
}

/* ---- AST helpers ---- */

pub(crate) fn pg_equal(a: *const c_void, b: *const c_void) -> Result<bool, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = a.cast_mut();
    r.p[1] = b.cast_mut();
    Ok(ast_op(1, r)?.u64s[0] != 0)
}

pub(crate) fn pg_copy(n: *const c_void) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = n.cast_mut();
    Ok(ast_op(2, r)?.p[0])
}

pub(crate) fn expr_type(n: *const c_void) -> Result<u32, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = n.cast_mut();
    Ok(ast_op(3, r)?.u64s[0] as u32)
}

pub(crate) fn expr_typmod(n: *const c_void) -> Result<i32, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = n.cast_mut();
    Ok(ast_op(4, r)?.u64s[0] as i32)
}

pub(crate) fn expr_collation(n: *const c_void) -> Result<u32, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = n.cast_mut();
    Ok(ast_op(5, r)?.u64s[0] as u32)
}

pub(crate) fn expr_input_collation(n: *const c_void) -> Result<u32, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = n.cast_mut();
    Ok(ast_op(6, r)?.u64s[0] as u32)
}

pub(crate) fn strip_relabel(n: *const c_void) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = n.cast_mut();
    Ok(ast_op(7, r)?.p[0])
}

pub(crate) fn strip_relabel_const(n: *const c_void) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = n.cast_mut();
    Ok(ast_op(8, r)?.p[0])
}

pub(crate) fn func_args(n: *const c_void) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = n.cast_mut();
    Ok(ast_op(9, r)?.p[0])
}

pub(crate) fn make_var(
    varno: u32,
    attno: i32,
    vartype: u32,
    typmod: i32,
    collid: u32,
    levelsup: u32,
) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.u32s[0] = varno;
    r.i32s[0] = attno;
    r.u32s[1] = vartype;
    r.i32s[1] = typmod;
    r.u32s[2] = collid;
    r.u32s[3] = levelsup;
    Ok(ast_op(10, r)?.p[0])
}

pub(crate) fn make_const(
    typid: u32,
    typmod: i32,
    collid: u32,
    len: i32,
    val: u64,
    isnull: bool,
    byval: bool,
) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.u32s[0] = typid;
    r.i32s[0] = typmod;
    r.u32s[1] = collid;
    r.i32s[1] = len;
    r.u64s[0] = val;
    r.i32s[2] = i32::from(isnull);
    r.i32s[3] = i32::from(byval);
    Ok(ast_op(11, r)?.p[0])
}

pub(crate) fn make_bool_const(val: bool, isnull: bool) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = i32::from(val);
    r.i32s[1] = i32::from(isnull);
    Ok(ast_op(12, r)?.p[0])
}

pub(crate) fn make_null_const(
    typid: u32,
    typmod: i32,
    collid: u32,
) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.u32s[0] = typid;
    r.i32s[0] = typmod;
    r.u32s[1] = collid;
    Ok(ast_op(13, r)?.p[0])
}

pub(crate) fn make_bool_expr(
    boolop: i32,
    args: *mut c_void,
    loc: i32,
) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = boolop;
    r.p[0] = args;
    r.i32s[1] = loc;
    Ok(ast_op(14, r)?.p[0])
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn make_opclause(
    opno: u32,
    resulttype: u32,
    retset: bool,
    left: *mut c_void,
    right: *mut c_void,
    opcollid: u32,
    inputcollid: u32,
    set_funcid: bool,
) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.u32s[0] = opno;
    r.u32s[1] = resulttype;
    r.i32s[0] = i32::from(retset);
    r.p[0] = left;
    r.p[1] = right;
    r.u32s[2] = opcollid;
    r.u32s[3] = inputcollid;
    r.i32s[1] = i32::from(set_funcid);
    Ok(ast_op(15, r)?.p[0])
}

pub(crate) fn make_ands_implicit(e: *const c_void) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = e.cast_mut();
    Ok(ast_op(16, r)?.p[0])
}

pub(crate) fn make_ands_explicit(l: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = l;
    Ok(ast_op(17, r)?.p[0])
}

pub(crate) fn make_string_cstr(s: *const c_char) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = s.cast_mut().cast();
    Ok(ast_op(20, r)?.p[0])
}

pub(crate) fn pull_var_clause(n: *const c_void, flags: i32) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = n.cast_mut();
    r.i32s[0] = flags;
    Ok(ast_op(21, r)?.p[0])
}

pub(crate) fn pull_varnos(root: *mut c_void, n: *const c_void) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = root;
    r.p[1] = n.cast_mut();
    Ok(ast_op(22, r)?.p[0])
}

pub(crate) fn pull_varnos_of_level(
    root: *mut c_void,
    n: *const c_void,
    level: i32,
) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = root;
    r.p[1] = n.cast_mut();
    r.i32s[0] = level;
    Ok(ast_op(23, r)?.p[0])
}

pub(crate) fn get_tle_by_resno(tlist: *const c_void, resno: i32) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = tlist.cast_mut();
    r.i32s[0] = resno;
    Ok(ast_op(24, r)?.p[0])
}

pub(crate) fn contain_volatile(n: *const c_void) -> Result<bool, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = n.cast_mut();
    Ok(ast_op(27, r)?.u64s[0] != 0)
}

pub(crate) fn contain_subplans(n: *const c_void) -> Result<bool, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = n.cast_mut();
    Ok(ast_op(28, r)?.u64s[0] != 0)
}

pub(crate) fn node_children(n: *const c_void) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = n.cast_mut();
    Ok(ast_op(32, r)?.p[0])
}

pub(crate) fn check_stack_and_interrupts() -> Result<(), SiftError> {
    ast_op(37, SiftUnPgReq::default())?;
    Ok(())
}

/* ---- Catalog helpers ---- */

pub(crate) fn cat_u32_to_u32(op: u32, a: u32) -> Result<u32, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.u32s[0] = a;
    Ok(cat_op(op, r)?.u64s[0] as u32)
}

pub(crate) fn cat_u32_to_bool(op: u32, a: u32) -> Result<bool, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.u32s[0] = a;
    Ok(cat_op(op, r)?.u64s[0] != 0)
}

pub(crate) fn get_base_type(oid: u32) -> Result<u32, SiftError> {
    cat_u32_to_u32(1, oid)
}

pub(crate) fn get_element_type(oid: u32) -> Result<u32, SiftError> {
    cat_u32_to_u32(2, oid)
}

pub(crate) fn get_opcode(opno: u32) -> Result<u32, SiftError> {
    cat_u32_to_u32(4, opno)
}

pub(crate) fn get_commutator(opno: u32) -> Result<u32, SiftError> {
    cat_u32_to_u32(5, opno)
}

pub(crate) fn get_negator(opno: u32) -> Result<u32, SiftError> {
    cat_u32_to_u32(6, opno)
}

pub(crate) fn get_typlenbyvalalign(oid: u32) -> Result<(i16, bool, i8), SiftError> {
    let mut r = SiftUnPgReq::default();
    r.u32s[0] = oid;
    let out = cat_op(14, r)?;
    Ok((out.i32s[0] as i16, out.i32s[1] != 0, out.i32s[2] as i8))
}

pub(crate) fn pg_globals() -> Result<(f64, f64, i64, bool, bool), SiftError> {
    let out = cat_op(29, SiftUnPgReq::default())?;
    Ok((
        out.f64s[0],
        out.f64s[1],
        out.i64s[0],
        (out.u32s[0] & 1) != 0,
        (out.u32s[0] & 2) != 0,
    ))
}

pub(crate) fn agg_type_native(oid: u32) -> Result<bool, SiftError> {
    cat_u32_to_bool(35, oid)
}

pub(crate) fn agg_key_generic(
    spec: *const CSiftAggSpec,
    k: *const CSiftAggCol,
) -> Result<bool, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = spec.cast_mut().cast();
    r.p[1] = k.cast_mut().cast();
    Ok(cat_op(36, r)?.u64s[0] != 0)
}

pub(crate) fn text_bytes_equal(collid: u32) -> Result<bool, SiftError> {
    cat_u32_to_bool(34, collid)
}

/* ---- Shared callback, AST mutation, memory, array & JSONB helpers ---- */

/// Marshals a Rust `Result` back into C mutator/walker `(st, err)` slots.
#[inline]
pub(crate) unsafe fn cb_finish<T>(
    res: Result<T, SiftError>,
    fallback: T,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> T {
    match res {
        Ok(v) => v,
        Err(e) => {
            // SAFETY: `st` and `err` are valid C callback error slots.
            unsafe {
                if let Some(eb) = err.as_mut() {
                    e.write_to_buf(eb);
                }
                *st = e.status();
            }
            fallback
        }
    }
}

/// Calls `expression_tree_mutator` via `ast_op(33)` with `(n, cb, ctx)`.
#[inline]
pub(crate) fn mutator_recurse(
    n: *mut c_void,
    cb: *mut c_void,
    ctx: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let mut mr = SiftUnPgReq::default();
    mr.p[0] = n;
    mr.p[1] = cb;
    mr.p[2] = ctx;
    Ok(ast_op(33, mr)?.p[0])
}

/// Sets the LHS / operand of a copied PG node via `ast_op(36)` sub-op `kind`.
#[inline]
pub(crate) fn ast_set_lhs(kind: i32, node: *mut c_void, val: *mut c_void) -> Result<(), SiftError> {
    let mut sr = SiftUnPgReq::default();
    sr.i32s[0] = kind;
    sr.p[0] = node;
    sr.p[1] = val;
    ast_op(36, sr)?;
    Ok(())
}

/// Deconstructs an already-detoasted PG `ArrayType *` pointer via `exec_op(4)`.
pub(crate) fn deconstruct_array_datum(
    arr_ptr: *mut c_void,
    elem_oid: u32,
) -> Result<(SiftUnPgReq, i16, bool), SiftError> {
    let (len, byval, align) = get_typlenbyvalalign(elem_oid)?;
    let mut dr = SiftUnPgReq::default();
    dr.i32s[0] = 1;
    dr.i32s[1] = i32::from(len);
    dr.i32s[2] = i32::from(byval);
    dr.i32s[3] = i32::from(align as u8);
    dr.u32s[0] = elem_oid;
    dr.p[0] = arr_ptr;
    Ok((exec_op(4, dr)?, len, byval))
}

#[inline]
pub(crate) fn jb_iter_init(container: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut ir = SiftUnPgReq::default();
    ir.i32s[0] = 1;
    ir.p[0] = container;
    Ok(exec_op(9, ir)?.p[0])
}

#[inline]
pub(crate) fn jb_iter_next(
    it: *mut c_void,
    out_jbv: *mut c_void,
    skip_nested: bool,
) -> Result<SiftUnPgReq, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = i32::from(skip_nested);
    r.p[0] = it;
    r.p[1] = out_jbv;
    exec_op(9, r)
}

pub(crate) fn mcxt_switch(cx: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = cx;
    Ok(exec_op(1, r)?.p[0])
}

pub(crate) fn mcxt_alloc(cx: *mut c_void, sz: usize, zero: bool) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = i32::from(zero);
    r.p[0] = cx;
    r.u64s[0] = sz as u64;
    Ok(exec_op(2, r)?.p[0])
}

pub(crate) fn alloc_if<T>(
    cx: *mut c_void,
    cond: bool,
    count: usize,
    zero: bool,
) -> Result<*mut T, SiftError> {
    if !cond {
        return Ok(ptr::null_mut());
    }
    Ok(mcxt_alloc(cx, count * core::mem::size_of::<T>(), zero)?.cast())
}

pub(crate) fn mcxt_alloc_aligned(
    cx: *mut c_void,
    sz: usize,
    align: usize,
    flags: i32,
) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = flags;
    r.p[0] = cx;
    r.u64s[0] = sz as u64;
    r.u64s[1] = align as u64;
    Ok(exec_op(2, r)?.p[0])
}

pub(crate) fn mcxt_repalloc(ptr: *mut c_void, sz: usize) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = 3;
    r.p[1] = ptr;
    r.u64s[0] = sz as u64;
    Ok(exec_op(2, r)?.p[0])
}

pub(crate) fn mcxt_pfree(ptr: *mut c_void) -> Result<(), SiftError> {
    if ptr.is_null() {
        return Ok(());
    }
    // SAFETY: `sift_host_free` is a non-throwing wrapper around `pfree`.
    unsafe { crate::c_host::sift_host_free(ptr) };
    Ok(())
}

pub(crate) fn mcxt_current() -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = 9;
    Ok(exec_op(2, r)?.p[0])
}

pub(crate) fn text_datum_to_cstr(d: u64) -> Result<*mut c_char, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = 2;
    r.u64s[0] = d;
    Ok(exec_op(3, r)?.p[0].cast())
}

pub(crate) fn cstr_to_text_datum(s: &CStr) -> Result<u64, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = 1;
    r.p[0] = s.as_ptr().cast_mut().cast();
    Ok(exec_op(3, r)?.u64s[0])
}

pub(crate) fn jb_lit(jbv: *const c_void, out: *mut CLit) -> Result<bool, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = 6;
    r.p[0] = jbv.cast_mut();
    r.p[1] = out.cast();
    Ok(exec_op(9, r)?.u64s[0] != 0)
}

pub(crate) fn rs_own(
    cx: *mut c_void,
    ptr: *mut c_void,
    drop_fn: unsafe extern "C" fn(*mut c_void),
) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = 13;
    r.p[0] = cx;
    r.p[1] = ptr;
    r.p[2] = drop_fn as *mut c_void;
    Ok(exec_op(6, r)?.p[0])
}
