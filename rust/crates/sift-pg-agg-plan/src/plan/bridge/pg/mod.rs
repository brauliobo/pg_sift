#![cfg(feature = "host-pg")]
use sift_pg_base::pg::frame::global as pg_global;
pub(crate) mod planner;
pub(crate) mod planner_reads;
use crate::plan::bridge::rewrite::u2p;
use crate::plan::cte::leaf::{p_list_len, p_list_nth, p_list_nth_int, p_list_nth_oid};
use crate::plan::host::rewrite::set;
use crate::plan::host::rewrite::throwing;
use crate::plan::host::{client as ap_host, pg};
use core::ffi::CStr;
use core::ffi::c_void;
use sift_abi::PgList;
use sift_host::SiftError;
#[inline]
pub fn tag_of(n: *mut sift_abi::PgNode) -> u64 {
    crate::plan::host::rewrite::pl_tag_code(n.cast())
}
#[inline]
pub fn list_len(l: *mut sift_abi::PgNode) -> i32 {
    p_list_len(l) as i32
}
#[inline]
pub fn list_nth(l: *mut sift_abi::PgNode, idx: i32) -> Result<*mut sift_abi::PgList, SiftError> {
    Ok((p_list_nth(l, idx as usize)).cast())
}
#[inline]
pub fn list_nth_int(l: *mut sift_abi::PgNode, idx: i32) -> Result<i32, SiftError> {
    Ok(p_list_nth_int(l, idx as usize))
}
#[inline]
pub fn list_nth_oid(l: u64, idx: i32) -> Result<u32, SiftError> {
    Ok(p_list_nth_oid(
        l as usize as *mut sift_abi::PgNode,
        idx as usize,
    ))
}
#[inline]
pub fn list_member(
    l: *mut sift_abi::PgNode,
    elem: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    Ok(pg::list_member(l, elem)? != 0)
}
#[inline]
pub fn list_member_int(l: u64, v: i32) -> Result<bool, SiftError> {
    Ok(crate::plan::host::client::contains_int(l as *mut _, i64::from(v)) != 0)
}
#[inline]
pub fn list_member_ptr(l: *mut PgList, elem: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    Ok(crate::plan::host::client::contains_ptr(l, elem) != 0)
}
#[inline]
pub fn list_member_oid(l: *mut PgList, oid: u32) -> Result<bool, SiftError> {
    Ok(crate::plan::host::client::contains_oid(l, u64::from(oid)) != 0)
}
#[inline]
pub fn lappend(l: *mut sift_abi::PgNode, elem: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::append(l, elem as *mut _)?)
}
#[inline]
pub fn lappend_int(l: *mut sift_abi::PgNode, v: i32) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::append_int(l, i64::from(v))?)
}
#[inline]
pub fn lappend_oid(l: u64, oid: u32) -> Result<u64, SiftError> {
    Ok((pg::append_oid(l as *mut _, u64::from(oid))?) as usize as u64)
}
#[inline]
pub fn lcons(elem: *mut sift_abi::PgNode, l: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::prepend(l as *mut _, elem)?)
}
#[inline]
pub fn list_concat(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::concat(a, b)?)
}
#[inline]
pub fn list_concat_copy(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::concat_copy(a, b)?)
}
#[inline]
pub fn list_copy(l: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::copy_list(l)?)
}
#[inline]
pub fn list_copy_head(
    l: *mut sift_abi::PgNode,
    n: i32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::copy_head(l, i64::from(n))?)
}
#[inline]
pub fn list_copy_tail(
    l: *mut sift_abi::PgNode,
    n: i32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::copy_tail(l, i64::from(n))?)
}
#[inline]
pub fn list_free(l: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    let _ = pg::free_list(l)?;
    Ok(())
}
#[inline]
pub fn list_make1(a: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::list1(a)?)
}
#[inline]
pub fn list_make2(a: u64, b: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::list2(a as *mut _, b as *mut _)?)
}
#[inline]
pub fn list_make3(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    c: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::list3(a, b, c)?)
}
#[inline]
pub fn list_make1_oid(oid: u32) -> Result<u64, SiftError> {
    Ok((pg::oid_list(u64::from(oid))?) as usize as u64)
}
#[inline]
pub fn list_make1_int(v: i32) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::int_list(i64::from(v))?)
}
#[inline]
pub fn rt_fetch(
    rti: u32,
    rtable: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgList, SiftError> {
    list_nth(rtable, (rti as i32) - 1)
}
#[inline]
pub fn copy_object(n: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    if n.is_null() {
        return Ok(0);
    }
    Ok((throwing::copy(n)?) as usize as u64)
}
#[inline]
pub fn pg_equal(a: *mut sift_abi::PgNode, b: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    Ok(throwing::equal(a, b)? != 0)
}
#[inline]
pub fn expr_type_mod_coll(n: *mut sift_abi::PgNode) -> Result<(u32, i32, u32), SiftError> {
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
    let info = pg::expression_info(n)?;
    Ok((info.ty as u32, info.typmod as i32, info.collation as u32))
}
#[inline]
pub fn bms_is_empty(b: u64) -> bool {
    b == 0
}
#[inline]
pub fn bms_membership(b: *mut sift_abi::PgBitmapset) -> u64 {
    ap_host::bitmap(b).membership()
}
#[inline]
pub fn bms_singleton_member(b: *mut sift_abi::PgBitmapset) -> Result<i32, SiftError> {
    Ok(ap_host::bitmap(b).next(-1))
}
#[inline]
pub fn bms_is_member(x: i32, b: *mut sift_abi::PgBitmapset) -> Result<bool, SiftError> {
    Ok(ap_host::bitmap(b).member(x))
}
#[inline]
pub fn bms_equal(a: u64, b: u64) -> Result<bool, SiftError> {
    Ok(ap_host::bitmap(u2p(a)).equals(ap_host::bitmap(u2p(b))))
}
#[inline]
pub fn bms_is_subset(
    a: *mut sift_abi::PgBitmapset,
    b: *mut sift_abi::PgBitmapset,
) -> Result<bool, SiftError> {
    Ok(ap_host::bitmap(a).subset(ap_host::bitmap(b)))
}
#[inline]
pub fn bms_next_member(b: *mut sift_abi::PgBitmapset, prev: i32) -> Result<i32, SiftError> {
    Ok(ap_host::bitmap(b).next(prev))
}
#[inline]
pub fn bms_make_singleton(x: i32) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::bms_singleton(i64::from(x))?)
}
#[inline]
pub fn bms_copy(b: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::bms_copy(u2p(b))?)
}
#[inline]
pub fn bms_union(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::bms_union(a, b)?)
}
#[inline]
pub fn bms_add_member(
    b: *mut sift_abi::PgNode,
    x: i32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::bms_add_member(b, i64::from(x))?)
}
#[inline]
pub fn bms_free(b: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    if !b.is_null() {
        pg::bms_free(b)?;
    }
    Ok(())
}
#[inline]
pub fn palloc(sz: usize) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::alloc(sz as u64)?)
}
#[inline]
pub fn palloc0(sz: usize) -> Result<u64, SiftError> {
    Ok((pg::alloc_zero(sz as u64)?) as usize as u64)
}
#[inline]
pub fn pfree(p: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    if !p.is_null() {
        let _ = pg::free(p)?;
    }
    Ok(())
}
#[inline]
pub fn pstrdup_bytes(s: &[u8]) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut v = Vec::with_capacity(s.len() + 1);
    v.extend_from_slice(s);
    if v.last() != Some(&0) {
        v.push(0);
    }
    Ok(pg::duplicate(
        v.as_ptr().cast_mut().cast::<c_void>().cast(),
    )?)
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
    let var = pg::make_var(
        u64::from(varno),
        i64::from(attno),
        u64::from(typ),
        i64::from(typmod),
        u64::from(coll),
        u64::from(lvl),
    )?;
    Ok(var as usize as u64)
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
    Ok((throwing::make_const(
        u64::from(typ),
        typmod as i64 as u64,
        u64::from(coll),
        len as i64 as u64,
        val,
        u64::from(isnull),
        u64::from(byval),
    )?) as usize as u64)
}
#[inline]
pub fn make_opclause(opno: u32, ret: u32, l: u64, r: u64, coll: u32) -> Result<u64, SiftError> {
    Ok((throwing::make_op(
        u64::from(opno),
        u64::from(ret),
        l as usize as *mut sift_abi::PgNode,
        r as usize as *mut sift_abi::PgNode,
        u64::from(coll),
    )?) as usize as u64)
}
#[inline]
pub fn make_tlist_entry(
    expr: u64,
    resno: i16,
    name: *mut sift_abi::PgNode,
    junk: bool,
) -> Result<u64, SiftError> {
    Ok((throwing::target_entry(
        expr as usize as *mut sift_abi::PgNode,
        resno as i64 as u64,
        name,
        u64::from(junk),
    )?) as usize as u64)
}
#[inline]
pub fn tlist_add(
    tlist: &mut *mut PgList,
    expr: u64,
    name: *mut sift_abi::PgNode,
    junk: bool,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let resno = (list_len((*tlist).cast()) + 1) as i16;
    let te = make_tlist_entry(expr, resno, name, junk)?;
    *tlist = lappend((*tlist).cast(), te)?.cast();
    Ok(te as usize as *mut sift_abi::PgNode)
}
#[inline]
pub fn make_rtr(rti: u32) -> Result<u64, SiftError> {
    let r = pg::make_or_copy(3, core::ptr::null_mut())?;
    set::range_index(r, u64::from(rti));
    Ok(r as usize as u64)
}
#[inline]
pub fn make_arg_list(expr: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    list_make1(
        make_tlist_entry(expr, 1, core::ptr::null_mut(), false)? as usize as *mut sift_abi::PgNode,
    )
}
#[inline]
pub fn make_string_node(s: &[u8]) -> Result<u64, SiftError> {
    let ps = pstrdup_bytes(s)?;
    Ok(throwing::make_string(ps)?)
}
#[inline]
pub fn make_alias(name: &[u8], colnames: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let mut v = Vec::with_capacity(name.len() + 1);
    v.extend_from_slice(name);
    if v.last() != Some(&0) {
        v.push(0);
    }
    Ok(throwing::make_alias(
        v.as_ptr().cast_mut().cast::<c_void>().cast(),
        colnames,
    )?)
}
#[inline]
pub fn make_from_expr(
    fromlist: *mut sift_abi::PgNode,
    quals: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(throwing::from_expr(
        fromlist,
        quals as usize as *mut sift_abi::PgNode,
    )?)
}
#[inline]
pub fn make_null_const(typ: u32, typmod: i32, coll: u32) -> Result<u64, SiftError> {
    Ok(
        (throwing::null_const(u64::from(typ), typmod as i64 as u64, u64::from(coll))?) as usize
            as u64,
    )
}
#[inline]
pub fn make_bool_const(val: bool, isnull: bool) -> Result<u64, SiftError> {
    Ok((throwing::bool_const(u64::from(val), u64::from(isnull))?) as usize as u64)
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
    let nt = pg::make_or_copy(9, core::ptr::null_mut())?;
    set::null_arg(nt, arg);
    set::null_test(nt, u64::from(is_not_null), loc as i64 as u64);
    Ok(nt as usize as u64)
}
#[inline]
pub fn make_ands_implicit(q: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(throwing::ands_implicit(q)?)
}
#[inline]
pub fn make_ands_explicit(l: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok((throwing::ands_explicit(l)?) as usize as u64)
}
#[inline]
pub fn make_and_qual(a: *mut sift_abi::PgNode, b: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok((throwing::and_qual(a, b)?) as usize as u64)
}
#[inline]
pub fn make_andclause(l: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok((throwing::make_and(l)?) as usize as u64)
}
#[inline]
pub fn make_orclause(l: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(throwing::make_or(l)?)
}
#[inline]
pub fn cstr_eq(a: *mut sift_abi::PgNode, b: *mut sift_abi::PgNode) -> bool {
    if a.is_null() || b.is_null() {
        return false;
    }
    unsafe { CStr::from_ptr(a.cast()).to_bytes() == CStr::from_ptr(b.cast()).to_bytes() }
}
use crate::plan::cte::tree::{TreeChildren, tree_children};
#[inline]
pub fn expr_kids(n: *mut sift_abi::PgNode, mutator: bool) -> Result<TreeChildren, SiftError> {
    use crate::plan::abi::rewrite::REWRITE_TAG_RTE;
    let node = if matches!(tag_of(n), 0 | REWRITE_TAG_RTE) {
        core::ptr::null_mut::<sift_abi::PgNode>()
    } else {
        n.cast()
    };
    tree_children(node.cast(), false, mutator, 0)
}
#[inline]
pub fn query_kids(
    q: *mut sift_abi::PgNode,
    mutator: bool,
    flags: i32,
) -> Result<TreeChildren, SiftError> {
    tree_children(q, true, mutator, flags as u64)
}
#[inline]
pub fn rte_kids(rte: *mut sift_abi::PgNode, flags: i32) -> Result<Vec<u64>, SiftError> {
    crate::hooks::pg_children((rte) as usize as u64, 2, flags, false)
}
#[inline]
pub fn expr_replace_kids(n: *mut sift_abi::PgNode, vals: &[u64]) -> Result<u64, SiftError> {
    Ok(throwing::mutate_expr_buffer(
        n,
        vals.as_ptr().cast_mut().cast(),
        vals.len() as u64,
    )?)
}
#[inline]
pub fn query_replace_kids(
    q: *mut sift_abi::PgNode,
    vals: &[u64],
    flags: i32,
) -> Result<u64, SiftError> {
    Ok(throwing::mutate_query_buffer(
        q,
        vals.as_ptr().cast_mut().cast(),
        vals.len() as u64,
        flags as u64,
    )?)
}
pub fn list_to_vec(l: *mut PgList) -> Result<sift_host::StackVec<u64, 16>, SiftError> {
    Ok(sift_host::StackVec::from_slice(ap_host::ptr_list_slice(
        l.cast_const(),
    )))
}
#[inline]
pub fn make_case_when_node(
    cond: u64,
    then_e: u64,
    else_e: u64,
    typ: u32,
    coll: u32,
) -> Result<u64, SiftError> {
    let w = pg::make_or_copy(12, core::ptr::null_mut())?;
    let ce = pg::make_or_copy(11, core::ptr::null_mut())?;
    set::when_results(w, cond, then_e);
    set::when_location(w, (-1i64) as u64);
    set::case_type(
        ce,
        u64::from(typ),
        u64::from(coll) | (((-1i32) as u32 as u64) << 32),
    );
    set::case_args(ce, list_make1(w)?);
    set::case_results(ce, 0, else_e);
    Ok(ce as usize as u64)
}
#[inline]
pub fn make_sgc_node(sref: u32, ops: [u64; 4]) -> Result<u64, SiftError> {
    let sgc = pg::make_or_copy(7, core::ptr::null_mut())?;
    set::sort_operators(
        sgc,
        u64::from(sref),
        (ops[1] & 0xFFFF_FFFF) | (ops[0] << 32),
    );
    set::hashable(sgc, ops[2]);
    Ok(sgc as usize as u64)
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
    let opno = crate::plan::host::rewrite::catalog::lookup_operator(
        u64::from(pg_cat),
        name.as_ptr().cast_mut().cast(),
        u64::from(ltype),
        u64::from(rtype),
    )? as u32;
    let op = make_opclause(opno, ret, l, r, 0)?;
    set::operator_function(
        op,
        crate::plan::host::rewrite::catalog::operator_info(u64::from(opno))?[0],
    );
    Ok(op)
}
#[inline]
pub fn make_saop_node(opno: u32, coll: u32, lhs: u64, rhs: u64) -> Result<u64, SiftError> {
    let saop = pg::make_or_copy(18, core::ptr::null_mut())?;
    let opf = crate::plan::host::rewrite::catalog::operator_info(u64::from(opno))?[0] as u32;
    set::array_operator(
        saop,
        u64::from(opno),
        u64::from(opf) | (u64::from(coll) << 32),
    );
    set::array_args(saop, list_make2(lhs, rhs)?);
    Ok(saop as usize as u64)
}
pub fn vec_to_list(v: &[u64]) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut l = core::ptr::null_mut::<sift_abi::PgNode>();
    for &x in v {
        l = lappend(l.cast(), x)?.cast();
    }
    Ok(l.cast())
}
#[inline]
pub unsafe fn run_pg<T: Copy, F>(default: T, f: F) -> T
where
    F: FnOnce() -> Result<T, SiftError>,
{
    unsafe {
        let mut out = default;
        let out_ptr = &raw mut out;
        let cb = move |eb: &mut sift_abi::SiftErrBuf| {
            let _f = || {
                *out_ptr = f()?;
                Ok(())
            };
            crate::guard::run_ffi(eb, _f)
        };
        pg_global::call(cb);
        out
    }
}
