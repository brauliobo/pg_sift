//! Ergonomic PG List, Bitmapset, AST constructor, and tree-walk helpers
//! built over `crate::plan::bridge::rewrite_host`.

#![cfg(feature = "host-pg")]

use core::ffi::CStr;
use core::ptr;

use crate::plan::cte::leaf::{p_list_len, p_list_nth, p_list_nth_int, p_list_nth_oid};
use sift_host::SiftError;

use crate::plan::bridge::rewrite_host::{p2u, u2p};
use crate::plan::host::client as ap_host;
use crate::plan::host::pg_leaf;
use crate::plan::host::rewrite::node_set::node_set;
use crate::plan::host::rewrite::throwing::pg_try;

// Common PG List / AST helpers
#[inline]
pub fn tag_of(n: u64) -> u64 {
    crate::plan::host::rewrite::pl_tag_code(u2p(n))
}

#[inline]
pub fn list_len(l: u64) -> i32 {
    p_list_len(l) as i32
}

#[inline]
pub fn list_nth(l: u64, idx: i32) -> Result<u64, SiftError> {
    Ok(p_list_nth(l, idx as usize))
}

#[inline]
pub fn list_nth_int(l: u64, idx: i32) -> Result<i32, SiftError> {
    Ok(p_list_nth_int(l, idx as usize))
}

#[inline]
pub fn list_nth_oid(l: u64, idx: i32) -> Result<u32, SiftError> {
    Ok(p_list_nth_oid(l, idx as usize))
}

#[inline]
pub fn list_member(l: u64, elem: u64) -> Result<bool, SiftError> {
    Ok(pg_leaf::list_member(l as *mut _, elem as *mut _)? != 0)
}

#[inline]
pub fn list_member_int(l: u64, v: i32) -> Result<bool, SiftError> {
    Ok(crate::plan::host::client::contains_int(l as *mut _, i64::from(v)) != 0)
}

#[inline]
pub fn list_member_ptr(l: u64, elem: u64) -> Result<bool, SiftError> {
    Ok(crate::plan::host::client::contains_ptr(l as *mut _, elem as *mut _) != 0)
}

#[inline]
pub fn list_member_oid(l: u64, oid: u32) -> Result<bool, SiftError> {
    Ok(crate::plan::host::client::contains_oid(l as *mut _, u64::from(oid)) != 0)
}

#[inline]
pub fn lappend(l: u64, elem: u64) -> Result<u64, SiftError> {
    Ok(pg_leaf::append(l as *mut _, elem as *mut _)? as u64)
}

#[inline]
pub fn lappend_int(l: u64, v: i32) -> Result<u64, SiftError> {
    Ok(pg_leaf::append_int(l as *mut _, i64::from(v))? as u64)
}

#[inline]
pub fn lappend_oid(l: u64, oid: u32) -> Result<u64, SiftError> {
    Ok(pg_leaf::append_oid(l as *mut _, u64::from(oid))? as u64)
}

#[inline]
pub fn lcons(elem: u64, l: u64) -> Result<u64, SiftError> {
    Ok(pg_leaf::prepend(l as *mut _, elem as *mut _)? as u64)
}

#[inline]
pub fn list_concat(a: u64, b: u64) -> Result<u64, SiftError> {
    Ok(pg_leaf::concat(a as *mut _, b as *mut _)? as u64)
}

#[inline]
pub fn list_concat_copy(a: u64, b: u64) -> Result<u64, SiftError> {
    Ok(pg_leaf::concat_copy(a as *mut _, b as *mut _)? as u64)
}

#[inline]
pub fn list_copy(l: u64) -> Result<u64, SiftError> {
    Ok(pg_leaf::copy_list(l as *mut _)? as u64)
}

#[inline]
pub fn list_copy_head(l: u64, n: i32) -> Result<u64, SiftError> {
    Ok(pg_leaf::copy_head(l as *mut _, i64::from(n))? as u64)
}

#[inline]
pub fn list_copy_tail(l: u64, n: i32) -> Result<u64, SiftError> {
    Ok(pg_leaf::copy_tail(l as *mut _, i64::from(n))? as u64)
}

#[inline]
pub fn list_free(l: u64) -> Result<(), SiftError> {
    let _ = pg_leaf::free_list(l as *mut _)?;
    Ok(())
}

#[inline]
pub fn list_make1(a: u64) -> Result<u64, SiftError> {
    Ok(pg_leaf::list1(a as *mut _)? as u64)
}

#[inline]
pub fn list_make2(a: u64, b: u64) -> Result<u64, SiftError> {
    Ok(pg_leaf::list2(a as *mut _, b as *mut _)? as u64)
}

#[inline]
pub fn list_make3(a: u64, b: u64, c: u64) -> Result<u64, SiftError> {
    Ok(pg_leaf::list3(a as *mut _, b as *mut _, c as *mut _)? as u64)
}

#[inline]
pub fn list_make1_oid(oid: u32) -> Result<u64, SiftError> {
    Ok(pg_leaf::oid_list(u64::from(oid))? as u64)
}

#[inline]
pub fn list_make1_int(v: i32) -> Result<u64, SiftError> {
    Ok(pg_leaf::int_list(i64::from(v))? as u64)
}

#[inline]
pub fn rt_fetch(rti: u32, rtable: u64) -> Result<u64, SiftError> {
    list_nth(rtable, (rti as i32) - 1)
}

#[inline]
pub fn copy_object(n: u64) -> Result<u64, SiftError> {
    if n == 0 {
        return Ok(0);
    }
    Ok(pg_try(41, &[n, 0, 1])?[0])
}

#[inline]
pub fn pg_equal(a: u64, b: u64) -> Result<bool, SiftError> {
    Ok(pg_try(41, &[a, b, 0])?[0] != 0)
}

#[inline]
pub fn expr_type_mod_coll(n: u64) -> Result<(u32, i32, u32), SiftError> {
    use ap_host::read;
    let layout = sift_pg_sys::pg_layout();
    let tag = read::node_tag(n) as i32;
    if tag == layout.t_var {
        return Ok((
            read::var_type(n) as u32,
            read::var_typmod(n) as i32,
            read::var_collid(n) as u32,
        ));
    }
    if tag == layout.t_const {
        return Ok((
            read::const_type(n) as u32,
            read::const_typmod(n) as i32,
            read::const_collid(n) as u32,
        ));
    }
    let info = pg_leaf::expression_info(u2p(n))?;
    Ok((info.ty as u32, info.typmod as i32, info.collation as u32))
}

#[inline]
pub fn bms_is_empty(b: u64) -> bool {
    b == 0
}

#[inline]
pub fn bms_membership(b: u64) -> u64 {
    ap_host::bitmap(u2p(b)).membership()
}

#[inline]
pub fn bms_singleton_member(b: u64) -> Result<i32, SiftError> {
    Ok(ap_host::bitmap(u2p(b)).next(-1))
}

#[inline]
pub fn bms_is_member(x: i32, b: u64) -> Result<bool, SiftError> {
    Ok(ap_host::bitmap(u2p(b)).member(x))
}

#[inline]
pub fn bms_equal(a: u64, b: u64) -> Result<bool, SiftError> {
    Ok(ap_host::bitmap(u2p(a)).equals(ap_host::bitmap(u2p(b))))
}

#[inline]
pub fn bms_is_subset(a: u64, b: u64) -> Result<bool, SiftError> {
    Ok(ap_host::bitmap(u2p(a)).subset(ap_host::bitmap(u2p(b))))
}

#[inline]
pub fn bms_next_member(b: u64, prev: i32) -> Result<i32, SiftError> {
    Ok(ap_host::bitmap(u2p(b)).next(prev))
}

#[inline]
pub fn bms_make_singleton(x: i32) -> Result<u64, SiftError> {
    Ok(pg_leaf::bms_singleton(i64::from(x))? as u64)
}

#[inline]
pub fn bms_copy(b: u64) -> Result<u64, SiftError> {
    Ok(pg_leaf::bms_copy(u2p(b))? as u64)
}

#[inline]
pub fn bms_union(a: u64, b: u64) -> Result<u64, SiftError> {
    Ok(pg_leaf::bms_union(u2p(a), u2p(b))? as u64)
}

#[inline]
pub fn bms_add_member(b: u64, x: i32) -> Result<u64, SiftError> {
    Ok(pg_leaf::bms_add_member(u2p(b), i64::from(x))? as u64)
}

#[inline]
pub fn bms_free(b: u64) -> Result<(), SiftError> {
    if b != 0 {
        pg_leaf::bms_free(u2p(b))?;
    }
    Ok(())
}

#[inline]
pub fn palloc(sz: usize) -> Result<u64, SiftError> {
    Ok(pg_leaf::alloc(sz as u64)? as u64)
}

#[inline]
pub fn palloc0(sz: usize) -> Result<u64, SiftError> {
    Ok(pg_leaf::alloc_zero(sz as u64)? as u64)
}

#[inline]
pub fn pfree(p: u64) -> Result<(), SiftError> {
    if p != 0 {
        let _ = pg_leaf::free(p as *mut _)?;
    }
    Ok(())
}

#[inline]
pub fn pstrdup_bytes(s: &[u8]) -> Result<u64, SiftError> {
    let mut v = Vec::with_capacity(s.len() + 1);
    v.extend_from_slice(s);
    if v.last() != Some(&0) {
        v.push(0);
    }
    Ok(pg_leaf::duplicate(p2u(v.as_ptr()) as *mut _)? as u64)
}

#[inline]
pub fn make_var(
    varno: u32,
    attno: i16,
    typ: u32,
    typmod: i32,
    coll: u32,
    lvl: u32,
) -> Result<u64, SiftError> {
    Ok(pg_try(22, &var_args(varno, attno, typ, typmod, coll, lvl))?[0])
}

#[inline]
pub fn make_const(
    typ: u32,
    typmod: i32,
    coll: u32,
    len: i32,
    val: u64,
    isnull: bool,
    byval: bool,
) -> Result<u64, SiftError> {
    Ok(pg_try(
        24,
        &[
            u64::from(typ),
            typmod as i64 as u64,
            u64::from(coll),
            len as i64 as u64,
            val,
            u64::from(isnull),
            u64::from(byval),
        ],
    )?[0])
}

#[inline]
pub fn make_opclause(opno: u32, ret: u32, l: u64, r: u64, coll: u32) -> Result<u64, SiftError> {
    Ok(pg_try(
        27,
        &[u64::from(opno), u64::from(ret), l, r, u64::from(coll)],
    )?[0])
}

#[inline]
pub fn make_tlist_entry(expr: u64, resno: i16, name: u64, junk: bool) -> Result<u64, SiftError> {
    Ok(pg_try(28, &[expr, resno as i64 as u64, name, u64::from(junk), 2])?[0])
}

#[inline]
pub fn tlist_add(tlist: &mut u64, expr: u64, name: u64, junk: bool) -> Result<u64, SiftError> {
    let resno = (list_len(*tlist) + 1) as i16;
    let te = make_tlist_entry(expr, resno, name, junk)?;
    *tlist = lappend(*tlist, te)?;
    Ok(te)
}

#[inline]
pub fn make_rtr(rti: u32) -> Result<u64, SiftError> {
    let r = pg_leaf::make_or_copy(3, core::ptr::null_mut())? as u64;
    node_set(21, r, 5, u64::from(rti), 0);
    Ok(r)
}

#[inline]
pub fn make_arg_list(expr: u64) -> Result<u64, SiftError> {
    list_make1(make_tlist_entry(expr, 1, 0, false)?)
}

#[inline]
pub fn make_string_node(s: &[u8]) -> Result<u64, SiftError> {
    let ps = pstrdup_bytes(s)?;
    Ok(pg_try(28, &[ps, 0, 0, 0, 8])?[0])
}

#[inline]
pub fn make_alias(name: &[u8], colnames: u64) -> Result<u64, SiftError> {
    let mut v = Vec::with_capacity(name.len() + 1);
    v.extend_from_slice(name);
    if v.last() != Some(&0) {
        v.push(0);
    }
    Ok(pg_try(28, &[p2u(v.as_ptr()), colnames, 0, 0, 6])?[0])
}

#[inline]
pub fn make_from_expr(fromlist: u64, quals: u64) -> Result<u64, SiftError> {
    Ok(pg_try(28, &[fromlist, quals, 0, 0, 7])?[0])
}

#[inline]
pub fn make_null_const(typ: u32, typmod: i32, coll: u32) -> Result<u64, SiftError> {
    Ok(pg_try(
        28,
        &[u64::from(typ), typmod as i64 as u64, u64::from(coll), 0, 4],
    )?[0])
}

#[inline]
pub fn make_bool_const(val: bool, isnull: bool) -> Result<u64, SiftError> {
    Ok(pg_try(28, &[u64::from(val), u64::from(isnull), 0, 0, 3])?[0])
}

#[inline]
pub fn make_int4_const(val: i32) -> Result<u64, SiftError> {
    make_const(
        sift_abi::pg::INT4OID,
        -1,
        0,
        4,
        val as i64 as u64,
        false,
        true,
    )
}

#[inline]
pub fn make_int8_const(val: i64) -> Result<u64, SiftError> {
    make_const(sift_abi::pg::INT8OID, -1, 0, 8, val as u64, false, true)
}

#[inline]
pub fn make_null_test(arg: u64, is_not_null: bool, loc: i32) -> Result<u64, SiftError> {
    let nt = pg_leaf::make_or_copy(9, core::ptr::null_mut())? as u64;
    node_set(22, nt, 8, arg, 0);
    node_set(22, nt, 25, u64::from(is_not_null), loc as i64 as u64);
    Ok(nt)
}

#[inline]
pub fn make_ands_implicit(q: u64) -> Result<u64, SiftError> {
    Ok(pg_try(34, &[q, 0, 4])?[0])
}

#[inline]
pub fn make_ands_explicit(l: u64) -> Result<u64, SiftError> {
    Ok(pg_try(34, &[l, 0, 5])?[0])
}

#[inline]
pub fn make_and_qual(a: u64, b: u64) -> Result<u64, SiftError> {
    Ok(pg_try(34, &[a, b, 3])?[0])
}

#[inline]
pub fn make_andclause(l: u64) -> Result<u64, SiftError> {
    Ok(pg_try(34, &[l, 0, 0])?[0])
}

#[inline]
pub fn make_orclause(l: u64) -> Result<u64, SiftError> {
    Ok(pg_try(34, &[l, 0, 1])?[0])
}

#[inline]
pub fn cstr_eq(a: u64, b: u64) -> bool {
    if a == 0 || b == 0 {
        return false;
    }
    // SAFETY: callers pass valid NUL-terminated C strings.
    unsafe { CStr::from_ptr(u2p(a)).to_bytes() == CStr::from_ptr(u2p(b)).to_bytes() }
}

#[inline]
pub fn expr_kids(n: u64, mutator: bool) -> Result<Vec<u64>, SiftError> {
    use crate::plan::abi::rewrite::{
        REWRITE_TAG_CONST, REWRITE_TAG_PARAM, REWRITE_TAG_RTE, REWRITE_TAG_VAR,
    };
    match tag_of(n) {
        0 | REWRITE_TAG_RTE | REWRITE_TAG_VAR | REWRITE_TAG_CONST | REWRITE_TAG_PARAM => {
            return Ok(Vec::new());
        }
        _ => {}
    }
    if !mutator {
        return crate::hooks::pg_children(n, 0, 0, false);
    }
    let l = pg_try(49, &[n, 1, 0])?[0];
    list_to_vec(l)
}

#[inline]
pub fn query_kids(q: u64, mutator: bool, flags: i32) -> Result<Vec<u64>, SiftError> {
    if !mutator {
        return crate::hooks::pg_children(q, 1, flags, false);
    }
    let l = pg_try(49, &[q, 3, flags as u64])?[0];
    list_to_vec(l)
}

#[inline]
pub fn rte_kids(rte: u64, flags: i32) -> Result<Vec<u64>, SiftError> {
    crate::hooks::pg_children(rte, 2, flags, false)
}

#[inline]
pub fn expr_replace_kids(n: u64, vals: &[u64]) -> Result<u64, SiftError> {
    Ok(pg_try(50, &[n, p2u(vals.as_ptr()), vals.len() as u64, 0, 0])?[0])
}

#[inline]
pub fn query_replace_kids(q: u64, vals: &[u64], flags: i32) -> Result<u64, SiftError> {
    Ok(pg_try(
        50,
        &[q, p2u(vals.as_ptr()), vals.len() as u64, 1, flags as u64],
    )?[0])
}

pub fn list_to_vec(l: u64) -> Result<Vec<u64>, SiftError> {
    Ok(ap_host::ptr_list_vec(
        l as usize as *const core::ffi::c_void,
    ))
}

#[inline]
pub fn make_case_when_node(
    cond: u64,
    then_e: u64,
    else_e: u64,
    typ: u32,
    coll: u32,
) -> Result<u64, SiftError> {
    let w = pg_leaf::make_or_copy(12, core::ptr::null_mut())? as u64;
    let ce = pg_leaf::make_or_copy(11, core::ptr::null_mut())? as u64;
    node_set(22, w, 4, cond, then_e);
    node_set(22, w, 24, (-1i64) as u64, 0);
    node_set(
        22,
        ce,
        22,
        u64::from(typ),
        u64::from(coll) | (((-1i32) as u32 as u64) << 32),
    );
    node_set(22, ce, 23, list_make1(w)?, 0);
    node_set(22, ce, 3, 0, else_e);
    Ok(ce)
}

#[inline]
pub fn make_sgc_node(sref: u32, ops: [u64; 4]) -> Result<u64, SiftError> {
    let sgc = pg_leaf::make_or_copy(7, core::ptr::null_mut())? as u64;
    node_set(
        22,
        sgc,
        13,
        u64::from(sref),
        (ops[1] & 0xFFFF_FFFF) | (ops[0] << 32),
    );
    node_set(22, sgc, 14, ops[2], 0);
    Ok(sgc)
}

#[inline]
pub fn make_named_binop(
    pg_cat: bool,
    name: &[u8],
    ltype: u32,
    rtype: u32,
    ret: u32,
    l: u64,
    r: u64,
) -> Result<u64, SiftError> {
    let opno = pg_try(
        73,
        &[
            u64::from(pg_cat),
            p2u(name.as_ptr()),
            u64::from(ltype),
            u64::from(rtype),
            3,
        ],
    )?[0] as u32;
    let op = make_opclause(opno, ret, l, r, 0)?;
    node_set(22, op, 6, pg_try(70, &[u64::from(opno)])?[0], 0);
    Ok(op)
}

#[inline]
pub fn make_saop_node(opno: u32, coll: u32, lhs: u64, rhs: u64) -> Result<u64, SiftError> {
    let saop = pg_leaf::make_or_copy(18, core::ptr::null_mut())? as u64;
    let opf = pg_try(70, &[u64::from(opno)])?[0] as u32;
    node_set(
        22,
        saop,
        30,
        u64::from(opno),
        u64::from(opf) | (u64::from(coll) << 32),
    );
    node_set(22, saop, 9, list_make2(lhs, rhs)?, 0);
    Ok(saop)
}

pub fn vec_to_list(v: &[u64]) -> Result<u64, SiftError> {
    let mut l = 0u64;
    for &x in v {
        l = lappend(l, x)?;
    }
    Ok(l)
}

/// Runs a fallible Rust closure inside `pg_rs_call` (zero live `Drop` locals
/// across the C `siglongjmp` boundary!).
#[inline]
pub unsafe fn run_pg<T: Copy, F>(default: T, f: F) -> T
where
    F: FnOnce() -> Result<T, SiftError>,
{
    let mut out = default;
    let out_ptr = &raw mut out;
    let cb = move |eb| {
        crate::ffi_guard!(eb, {
            // SAFETY: `out_ptr` points to live stack `out` on the caller frame.
            unsafe { *out_ptr = f()? };
            Ok(())
        })
    };
    // SAFETY: `pg_rs_call` moves and drops `cb` before `sift_pg_raise_status`;
    // `T: Copy` has no destructor so zero live `Drop` locals exist on stack.
    unsafe {
        sift_pg_base::pg::frame::pg_rs_call(ptr::null_mut(), cb);
    }
    out
}

pub(crate) fn var_args(
    varno: u32,
    attno: i16,
    typ: u32,
    typmod: i32,
    coll: u32,
    lvl: u32,
) -> [u64; 6] {
    [
        u64::from(varno),
        attno as i64 as u64,
        u64::from(typ),
        typmod as i64 as u64,
        u64::from(coll),
        u64::from(lvl),
    ]
}
