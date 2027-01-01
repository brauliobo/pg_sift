#![cfg(feature = "host-pg")]
use crate::pg::NodeOpt;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::{PgIntList, PgListRef, PgOidList, PgRef, PgRefOpt, PgSet};
use sift_pg_base::pg::frame::global as pg_global;
pub(crate) mod planner;
pub(crate) mod planner_reads;
use crate::plan::bridge::rewrite::u2p;
use crate::plan::cte::leaf::p_list_nth_oid;
use crate::plan::host::rewrite::{set, throwing};
use crate::plan::host::{client as ap_host, pg};
use core::ffi::CStr;
use sift_host::SiftError;
use sift_pg_sys::pg as sys;
#[inline]
pub fn list_free(l: NodeOpt<'_>) -> Result<(), SiftError> {
    let _ = pg::free_list(l.as_ptr())?;
    Ok(())
}
#[inline]
pub fn copy_object(n: NodeOpt<'_>) -> Result<u64, SiftError> {
    if n.is_none() {
        return Ok(0);
    }
    Ok((throwing::copy(n.as_ptr())?) as usize as u64)
}
#[inline]
pub fn expr_type_mod_coll(n: NodeOpt<'_>) -> Result<(u32, i32, u32), SiftError> {
    let n = n.as_ptr();
    let constant = crate::pg::planner_node(&n);
    use ap_host::read;
    let layout = sift_pg_sys::pg_layout();
    let tag = read::node_tag(n) as i32;
    if tag == layout.t_var {
        return Ok((read::var_type(n) as u32, read::var_typmod(n) as i32, read::var_collid(n) as u32));
    }
    if tag == layout.t_const {
        return Ok((
            read::const_type(constant) as u32,
            read::const_typmod(constant) as i32,
            read::const_collid(constant) as u32,
        ));
    }
    let info = pg::expression_info(n)?;
    Ok((info.ty as u32, info.typmod as i32, info.collation as u32))
}
#[inline]
pub fn bms_free(b: NodeOpt<'_>) -> Result<(), SiftError> {
    if b.is_some() {
        pg::bms_free(b.as_ptr())?;
    }
    Ok(())
}
#[inline]
pub fn pfree(p: NodeOpt<'_>) -> Result<(), SiftError> {
    if p.is_some() {
        let _ = pg::free(p.as_ptr())?;
    }
    Ok(())
}
fn terminated(s: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(s.len() + 1);
    bytes.extend_from_slice(s);
    if bytes.last() != Some(&0) {
        bytes.push(0);
    }
    bytes
}
#[inline]
pub fn pstrdup_bytes<'pg>(s: &[u8]) -> Result<NodeOpt<'pg>, SiftError> {
    let v = terminated(s);
    Ok(unsafe { PgRef::from_raw(pg::duplicate(v.as_ptr().cast())?) })
}
#[inline]
pub fn make_var(varno: u32, attno: i16, typ: u32, typmod: i32, coll: u32, lvl: u32) -> Result<u64, SiftError> {
    let result = crate::plan::host::cte::expressions::make_var(varno, attno, typ, typmod, coll, lvl)?;
    Ok(result.map_or(0, |node| crate::pg::p2u(node.as_ptr())))
}
#[inline]
pub fn tlist_add<'pg>(
    tlist: &mut PgListRef<'pg, sys::Node>,
    expr: u64,
    name: NodeOpt<'_>,
    junk: bool,
) -> Result<NodeOpt<'pg>, SiftError> {
    let resno = (tlist.len() + 1) as i16;
    let te = make_tlist_entry(expr, resno, name, junk)?;
    *tlist = unsafe { PgListRef::from_raw(crate::pg::node_raw(lappend(*tlist, te)?).cast()) };
    Ok(unsafe { PgRef::from_raw(crate::pg::node_ptr(te)) })
}
#[inline]
pub fn make_rtr(rti: u32) -> Result<u64, SiftError> {
    let result = crate::plan::host::cte::expressions::range_ref(rti)?;
    Ok(result.map_or(0, |node| crate::pg::p2u(node.as_ptr())))
}
#[inline]
pub fn make_string_node(s: &[u8]) -> Result<u64, SiftError> {
    let ps = pstrdup_bytes(s)?;
    Ok(throwing::make_string(unsafe { PgRef::from_raw(ps.as_ptr().cast()) })?)
}
#[inline]
pub fn make_alias(name: &[u8], colnames: NodeOpt<'_>) -> Result<u64, SiftError> {
    let v = terminated(name);
    Ok(throwing::make_alias(
        unsafe { PgRef::from_raw((v.as_ptr() as *mut PgNode).cast()) },
        crate::pg::planner_list(&colnames.as_ptr().cast()),
    )?)
}
#[inline]
pub fn make_null_test(arg: u64, is_not_null: bool, loc: i32) -> Result<u64, SiftError> {
    let nt = pg::make_or_copy(9, core::ptr::null_mut())?;
    set::null_arg(crate::pg::required_node(&nt)?, arg);
    set::null_test(crate::pg::required_node(&nt)?, u64::from(is_not_null), loc as i64 as u64);
    Ok(nt as usize as u64)
}
#[inline]
pub fn cstr_eq(a: NodeOpt<'_>, b: NodeOpt<'_>) -> bool {
    let (Some(a), Some(b)) = (a, b) else { return false };
    unsafe { CStr::from_ptr(a.as_ptr().cast()).to_bytes() == CStr::from_ptr(b.as_ptr().cast()).to_bytes() }
}
use crate::plan::cte::tree::{TreeChildren, tree_children};
#[inline]
pub fn expr_kids(n: NodeOpt<'_>, mutator: bool) -> Result<TreeChildren, SiftError> {
    use crate::plan::abi::rewrite::REWRITE_TAG_RTE;
    let n = n.as_ptr();
    let node = if matches!(tag_of(crate::pg::planner_node(&n)), 0 | REWRITE_TAG_RTE) {
        core::ptr::null_mut::<PgNode>()
    } else {
        n.cast()
    };
    tree_children(node.cast(), false, mutator, 0)
}
#[inline]
pub fn make_case_when_node(cond: u64, then_e: u64, else_e: u64, typ: u32, coll: u32) -> Result<u64, SiftError> {
    let w = pg::make_or_copy(12, core::ptr::null_mut())?;
    let ce = pg::make_or_copy(11, core::ptr::null_mut())?;
    set::when_results(crate::pg::required_node(&w)?, cond, then_e);
    set::when_location(crate::pg::required_node(&w)?, (-1i64) as u64);
    set::case_type(crate::pg::required_node(&ce)?, u64::from(typ), u64::from(coll) | (((-1i32) as u32 as u64) << 32));
    let node = crate::pg::required_node(&ce)?;
    set::case_args(node, crate::pg::planner_list(&list_make1(w)?));
    set::case_results(node, 0, else_e);
    Ok(ce as usize as u64)
}
#[inline]
pub fn make_sgc_node(sref: u32, ops: [u64; 4]) -> Result<u64, SiftError> {
    let sgc = pg::make_or_copy(7, core::ptr::null_mut())?;
    set::sort_operators(crate::pg::required_node(&sgc)?, u64::from(sref), (ops[1] & 0xFFFF_FFFF) | (ops[0] << 32));
    set::hashable(crate::pg::required_node(&sgc)?, ops[2]);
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
    let opno = crate::plan::host::pg::lookup_operator(
        u64::from(ltype),
        u64::from(rtype),
        u64::from(pg_cat),
        name.as_ptr().cast_mut().cast(),
    )? as u32;
    let op = make_opclause(opno, ret, l, r, 0)?;
    set::operator_function(op, crate::plan::host::rewrite::catalog::operator_info(u64::from(opno))?[0]);
    Ok(op)
}
#[inline]
pub fn make_saop_node(opno: u32, coll: u32, lhs: u64, rhs: u64) -> Result<u64, SiftError> {
    let saop = pg::make_or_copy(18, core::ptr::null_mut())?;
    let opf = crate::plan::host::rewrite::catalog::operator_info(u64::from(opno))?[0] as u32;
    set::array_operator(crate::pg::required_node(&saop)?, u64::from(opno), u64::from(opf) | (u64::from(coll) << 32));
    set::array_args(crate::pg::required_node(&saop)?, crate::pg::planner_list(&(list_make2(lhs, rhs)?).as_ptr()));
    Ok(saop as usize as u64)
}
pub fn vec_to_list<'pg>(v: &[u64]) -> Result<NodeOpt<'pg>, SiftError> {
    let mut l: NodeOpt<'_> = None;
    for &x in v {
        l = lappend(unsafe { PgListRef::from_raw(l.as_ptr().cast()) }, x)?;
    }
    Ok(l)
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
            crate::guard::run_ffi(eb, || {
                *out_ptr = f()?;
                Ok(())
            })
        };
        pg_global::call(cb);
        out
    }
}
pub fn list_nth_oid(l: u64, idx: i32) -> Result<u32, SiftError> {
    Ok(p_list_nth_oid(crate::pg::node_ptr(l), idx as usize))
}
pub fn list_member_int(l: u64, v: i32) -> Result<bool, SiftError> {
    Ok(crate::plan::host::client::contains_int(crate::pg::planner_ints(&(l as *mut PgNode)), i64::from(v)) != 0)
}
pub fn lappend_oid(l: u64, oid: u32) -> Result<u64, SiftError> {
    Ok((pg::append_oid(l as *mut _, u64::from(oid))?) as usize as u64)
}
pub fn list_make2<'pg>(a: u64, b: u64) -> Result<NodeOpt<'pg>, SiftError> {
    Ok(unsafe { PgRef::from_raw(pg::list2(a as *mut _, b as *mut _)?) })
}
pub fn list_make1_oid(oid: u32) -> Result<u64, SiftError> {
    Ok((pg::oid_list(u64::from(oid))?) as usize as u64)
}
pub fn list_make1_int<'pg>(v: i32) -> Result<PgIntList<'pg>, SiftError> {
    lappend_int(PgIntList::NIL, v)
}
pub fn bms_is_empty(b: u64) -> bool {
    b == 0
}
pub fn bms_equal(a: u64, b: u64) -> Result<bool, SiftError> {
    Ok(ap_host::bitmap(u2p(a)).equals(ap_host::bitmap(u2p(b))))
}
pub fn bms_make_singleton<'pg>(x: i32) -> Result<NodeOpt<'pg>, SiftError> {
    Ok(unsafe { PgRef::from_raw(pg::bms_singleton(i64::from(x))?) })
}
pub fn bms_copy<'pg>(b: u64) -> Result<NodeOpt<'pg>, SiftError> {
    Ok(unsafe { PgRef::from_raw(pg::bms_copy(u2p(b))?) })
}
pub fn palloc<'pg>(sz: usize) -> Result<NodeOpt<'pg>, SiftError> {
    Ok(unsafe { PgRef::from_raw(pg::alloc(sz as u64)?) })
}
pub fn palloc0(sz: usize) -> Result<u64, SiftError> {
    Ok((pg::alloc_zero(sz as u64)?) as usize as u64)
}
pub fn make_const(
    typ: u32,
    typmod: i32,
    coll: u32,
    len: i32,
    val: u64,
    isnull: bool,
    byval: bool,
) -> Result<u64, SiftError> {
    Ok((crate::plan::host::pg::make_const(
        u64::from(typ),
        typmod as i64,
        u64::from(coll),
        len as i64,
        val,
        u64::from(isnull),
        u64::from(byval),
    )?) as usize as u64)
}
pub fn make_opclause(opno: u32, ret: u32, l: u64, r: u64, coll: u32) -> Result<u64, SiftError> {
    Ok((crate::plan::host::pg::make_op(
        u64::from(opno),
        u64::from(ret),
        0,
        crate::pg::node_ptr(l),
        crate::pg::node_ptr(r),
        0,
        u64::from(coll),
        0,
    )?) as usize as u64)
}
pub fn make_arg_list<'pg>(expr: u64) -> Result<NodeOpt<'pg>, SiftError> {
    Ok(unsafe { PgRef::from_raw(list_make1(crate::pg::node_ptr(make_tlist_entry(expr, 1, None, false)?))?) })
}
pub fn make_null_const(typ: u32, typmod: i32, coll: u32) -> Result<u64, SiftError> {
    Ok((crate::plan::host::pg::null_const(u64::from(typ), typmod as i64, u64::from(coll))?) as usize as u64)
}
pub fn make_bool_const(val: bool, isnull: bool) -> Result<u64, SiftError> {
    Ok((throwing::bool_const(u64::from(val), u64::from(isnull))?) as usize as u64)
}
pub fn make_int4_const(val: i32) -> Result<u64, SiftError> {
    make_const(sift_abi::pg::INT4OID, -1, 0, 4, val as i64 as u64, false, true)
}
pub fn make_int8_const(val: i64) -> Result<u64, SiftError> {
    make_const(sift_abi::pg::INT8OID, -1, 0, 8, val as u64, false, true)
}
pub(crate) use crate::pg::{list_first, list_len, list_nth, list_nth_int};
pub(crate) use crate::plan::host::rewrite::pl_tag_code as tag_of;
pub fn list_member(l: NodeOpt<'_>, elem: NodeOpt<'_>) -> Result<bool, SiftError> {
    Ok(pg::list_member(l.as_ptr(), elem.as_ptr())? != 0)
}
pub fn list_member_oid(l: PgOidList<'_>, oid: u32) -> bool {
    l.iter().any(|value| value == oid)
}
pub fn lappend(l: PgListRef<'_, sys::Node>, elem: u64) -> Result<NodeOpt<'_>, SiftError> {
    Ok(unsafe { PgRef::from_raw(pg::append(l.as_ptr().cast(), elem as *mut _)?) })
}
pub use crate::ile::pg::list_append_int as lappend_int;
pub fn lcons(elem: NodeOpt<'_>, l: u64) -> Result<NodeOpt<'_>, SiftError> {
    Ok(unsafe { PgRef::from_raw(pg::prepend(l as *mut _, elem.as_ptr())?) })
}
pub(crate) use pg::{
    bms_union, concat as list_concat, concat_copy as list_concat_copy, copy_list as list_copy, list1 as list_make1,
    list3 as list_make3,
};
pub(crate) use throwing::ands_implicit as make_ands_implicit;
pub fn list_copy_head(l: NodeOpt<'_>, n: i32) -> Result<NodeOpt<'_>, SiftError> {
    Ok(unsafe { PgRef::from_raw(pg::copy_head(l.as_ptr(), i64::from(n))?) })
}
pub fn rt_fetch(rti: u32, rtable: PgListRef<'_, sys::Node>) -> Option<PgRef<'_, sys::RangeTblEntry>> {
    rtable.get((rti as usize).checked_sub(1)?).and_then(PgRef::cast)
}
pub(crate) use sift_pg_base::pg::exprs::equal as pg_equal;
pub fn bms_membership(b: PgSet<'_>) -> u64 {
    ap_host::bitmap(b.as_ptr().cast()).membership()
}
pub fn bms_singleton_member(b: PgSet<'_>) -> Result<i32, SiftError> {
    Ok(ap_host::bitmap(b.as_ptr().cast()).next(-1))
}
pub fn bms_is_member(x: i32, b: PgSet<'_>) -> Result<bool, SiftError> {
    Ok(ap_host::bitmap(b.as_ptr().cast()).member(x))
}
pub fn bms_is_subset(a: PgSet<'_>, b: PgSet<'_>) -> Result<bool, SiftError> {
    Ok(ap_host::bitmap(a.as_ptr().cast()).subset(ap_host::bitmap(b.as_ptr().cast())))
}
pub fn bms_add_member(b: NodeOpt<'_>, x: i32) -> Result<NodeOpt<'_>, SiftError> {
    Ok(unsafe { PgRef::from_raw(pg::bms_add_member(b.as_ptr(), i64::from(x))?) })
}
pub fn make_tlist_entry(expr: u64, resno: i16, name: NodeOpt<'_>, junk: bool) -> Result<u64, SiftError> {
    Ok((crate::plan::host::pg::target_entry(
        crate::pg::node_ptr(expr),
        resno as i64,
        name.as_ptr(),
        0,
        u64::from(junk) as i64,
    )?) as usize as u64)
}
pub fn make_from_expr(fromlist: NodeOpt<'_>, quals: u64) -> Result<NodeOpt<'_>, SiftError> {
    Ok(unsafe { PgRef::from_raw(throwing::from_expr(fromlist.as_ptr(), crate::pg::node_ptr(quals))?) })
}
pub fn make_ands_explicit(l: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok((throwing::ands_explicit(l.as_ptr())?) as usize as u64)
}
pub fn make_and_qual(a: NodeOpt<'_>, b: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok((throwing::and_qual(a.as_ptr(), b.as_ptr())?) as usize as u64)
}
pub fn make_andclause(l: PgListRef<'_, sys::Node>) -> Result<u64, SiftError> {
    Ok((throwing::make_and(l.as_ptr().cast())?) as usize as u64)
}
pub fn make_orclause(l: PgListRef<'_, sys::Node>) -> Result<NodeOpt<'_>, SiftError> {
    Ok(unsafe { PgRef::from_raw(throwing::make_or(l.as_ptr().cast())?) })
}
pub fn query_kids(q: NodeOpt<'_>, mutator: bool, flags: i32) -> Result<TreeChildren, SiftError> {
    tree_children(q.as_ptr(), true, mutator, flags as u64)
}
pub fn rte_kids(rte: NodeOpt<'_>, flags: i32) -> Result<impl Iterator<Item = NodeOpt<'_>>, SiftError> {
    let items = crate::hooks::pg_children_iter((rte.as_ptr()) as usize as u64, 2, flags, false)?;
    Ok(items.map(|word| unsafe { PgRef::from_raw(crate::pg::node_ptr(word)) }))
}
pub fn expr_replace_kids(n: NodeOpt<'_>, vals: &mut [u64]) -> Result<u64, SiftError> {
    crate::plan::host::pg::mutate_expr_buffer(n.as_ptr(), vals.as_mut_ptr().cast(), vals.len(), true)
}
pub fn query_replace_kids(q: NodeOpt<'_>, vals: &mut [u64], flags: i32) -> Result<u64, SiftError> {
    crate::plan::host::pg::mutate_query_buffer(q.as_ptr(), vals.as_mut_ptr().cast(), vals.len(), true, flags)
}
#[inline]
pub(crate) fn copy_node(n: NodeOpt<'_>) -> Result<NodeOpt<'_>, SiftError> {
    if n.is_none() {
        return Ok(None);
    }
    Ok(unsafe { PgRef::from_raw(throwing::copy(n.as_ptr())?) })
}
pub(crate) use crate::plan::host::client::list_ptrs;
pub fn list_to_vec(l: PgListRef<'_, sys::Node>) -> Result<sift_host::StackVec<u64, 16>, SiftError> {
    Ok(sift_host::StackVec::from_slice(ap_host::ptr_list_slice(crate::pg::planner_list(&(l.as_ptr() as *mut PgNode)))))
}
