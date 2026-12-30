use crate::plan::abi::unnest::CLit;
pub use crate::plan::host::unnest::node_inspect_hint;
use crate::plan::host::{client, pg};
pub use crate::plan::unnest::host_plan::*;
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostPlannerInfo, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
/* Normalized node tags returned by `sift_pg_un_node_inspect`. */
pub const UNNEST_TAG_VAR: u16 = 1;
pub const UNNEST_TAG_CONST: u16 = 2;
pub const UNNEST_TAG_PARAM: u16 = 3;
pub const UNNEST_TAG_OPEXPR: u16 = 4;
pub const UNNEST_TAG_FUNCEXPR: u16 = 5;
pub const UNNEST_TAG_BOOLEXPR: u16 = 6;
pub const UNNEST_TAG_NULLTEST: u16 = 7;
pub const UNNEST_TAG_BOOLEANTEST: u16 = 8;
pub const UNNEST_TAG_CASEEXPR: u16 = 9;
pub const TAG_CASETESTEXPR: u16 = 11;
pub const UNNEST_TAG_SAOP: u16 = 12;
pub const UNNEST_TAG_DISTINCTEXPR: u16 = 13;
pub const TAG_RELABELTYPE: u16 = 14;
pub const UNNEST_TAG_COERCEVIAIO: u16 = 15;
pub const UNNEST_TAG_PHV: u16 = 16;
pub const UNNEST_TAG_SUBLINK: u16 = 17;
pub const UNNEST_TAG_SUBPLAN: u16 = 18;
pub const TAG_ALTSUBPLAN: u16 = 19;
pub const UNNEST_TAG_AGGREF: u16 = 20;
pub const UNNEST_TAG_WINDOWFUNC: u16 = 21;
pub const UNNEST_TAG_TARGETENTRY: u16 = 22;
pub const UNNEST_TAG_RESTRICTINFO: u16 = 23;
pub const UNNEST_TAG_QUERY: u16 = 24;
pub const UNNEST_TAG_FROMEXPR: u16 = 25;
pub const UNNEST_TAG_JOINEXPR: u16 = 26;
pub const UNNEST_TAG_RTE: u16 = 27;
pub const UNNEST_TAG_RTR: u16 = 29;
pub const UNNEST_TAG_LIST: u16 = 30;
pub const UNNEST_TAG_COALESCE: u16 = 32;
pub const UNNEST_TAG_MINMAX: u16 = 33;
pub const TAG_ROWCOMPARE: u16 = 34;
pub const TAG_JSONEXPR: u16 = 35;
pub const TAG_ARRAYEXPR: u16 = 36;
pub const TAG_SUBSCRIPTING: u16 = 37;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftUnPgNode {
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
pub(crate) mod requests {

    macro_rules! request {
    ($name:ident { $($field:ident: $ty:ty),* }) => {
        #[derive(Default, Copy, Clone, Debug)]
        pub(crate) struct $name { $(pub(crate) $field:$ty,)* }
    };
}
    request!(Mutate { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, arg2: *mut sift_abi::PgNode, arg3: *mut sift_abi::HostPlannerInfo, arg4: *mut sift_abi::PgNode, i32s: [i32;8] });
    request!(Walk { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, arg2: *mut sift_abi::PgNode, u64s: [u64;4], i32s: [i32;8] });
    request!(EditNode { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, arg2: *mut sift_abi::PgNode, arg3: *mut sift_abi::PgNode, arg4: *mut sift_abi::PgNode, u32s: [u32;8], i32s: [i32;8] });
    request!(CatalogCheck { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, u64s: [u64;4], u32s: [u32;8] });
    request!(AllocatePlan { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, arg2: *mut sift_abi::PgNode, arg3: *mut sift_abi::PgNode });
    request!(PlannerInfo { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, arg2: *mut sift_abi::PgNode, arg3: *mut sift_abi::PgNode, arg4: *mut sift_abi::PgNode, arg5: *mut sift_abi::PgNode, arg6: *mut sift_abi::PgNode, arg7: *mut sift_abi::PgNode, u64s: [u64;4], i32s: [i32;8] });
    request!(PlannerRelation { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, u32s: [u32;8], i32s: [i32;8] });
    request!(RelationPaths { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, arg2: *mut sift_abi::PgNode, arg3: *mut sift_abi::PgNode, arg4: *mut sift_abi::PgNode, arg5: *mut sift_abi::PgNode, arg6: *mut sift_abi::PgNode, arg7: *mut sift_abi::PgNode, f64s: [f64;4], u32s: [u32;8], i32s: [i32;8] });
    request!(SetRows { arg0: *mut sift_abi::PgNode, f64s: [f64;4] });
    request!(PathRows { arg0: *mut sift_abi::PgNode, u64s: [u64;4], f64s: [f64;4], i32s: [i32;8] });
    request!(PathInfo { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, u32s: [u32;8], i32s: [i32;8] });
    request!(PathTarget { arg0: *mut sift_abi::PgNode });
    request!(Sources { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, i32s: [i32;8] });
    request!(SourceInfo { arg0: *mut sift_abi::PgNode, u32s: [u32;8], i32s: [i32;8] });
    request!(CloseSource { arg0: *mut sift_abi::PgNode, i32s: [i32;8] });
    request!(JoinPath { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, arg2: *mut sift_abi::PgNode, arg3: *mut sift_abi::PgNode, f64s: [f64;4] });
    request!(PlanTarget { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, i32s: [i32;8] });
    request!(PlanCosts { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, u64s: [u64;4], i32s: [i32;8] });
    request!(PricePlan { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, u64s: [u64;4], f64s: [f64;4], u32s: [u32;8], i32s: [i32;8] });
    request!(PlanInput { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, u64s: [u64;4], u32s: [u32;8], i32s: [i32;8] });
    request!(PlanOutput { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, arg2: *mut sift_abi::PgNode, u64s: [u64;4], f64s: [f64;4], u32s: [u32;8], i32s: [i32;8] });
    request!(PlanAction { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, arg2: *mut sift_abi::PgNode, arg3: *mut sift_abi::PgNode, u64s: [u64;4], u32s: [u32;8], i32s: [i32;8] });
    request!(Allocate { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, u64s: [u64;4], i32s: [i32;8] });
    request!(Datum { arg0: *mut sift_abi::PgNode, u64s: [u64;4], f64s: [f64;4], u32s: [u32;8], i32s: [i32;8] });
    request!(Array { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, u64s: [u64;4], i64s: [i64;4], f64s: [f64;4], u32s: [u32;8], i32s: [i32;8] });
    request!(VectorExpr { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, arg2: *mut sift_abi::PgNode, arg3: *mut sift_abi::PgNode, arg4: *mut sift_abi::PgNode, u64s: [u64;4], u32s: [u32;8], i32s: [i32;8] });
    request!(PipeExec { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, arg2: *mut sift_abi::PgNode, arg3: *mut sift_abi::PgNode, arg4: *mut sift_abi::PgNode, i32s: [i32;8] });
    request!(TupleExec { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, arg2: *mut sift_abi::PgNode, arg3: *mut sift_abi::PgNode, arg4: *mut sift_abi::PgNode, arg5: *mut sift_abi::PgNode, u64s: [u64;4], i32s: [i32;8] });
    request!(RecordFunction { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, arg2: *mut sift_abi::PgNode, u64s: [u64;4], u32s: [u32;8], i32s: [i32;8] });
    request!(JsonValue { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, u64s: [u64;4], u32s: [u32;8], i32s: [i32;8] });
    request!(JsonPath { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, arg2: *mut sift_abi::PgNode, u64s: [u64;4], u32s: [u32;8], i32s: [i32;8] });
}
/* ---- List & Bitmapset convenience wrappers ---- */
pub(crate) use pg::append as lappend;
pub(crate) use pg::{list1 as list_make1, list2 as list_make2, list3 as list_make3};
#[inline]
pub(crate) fn list_ptrs(
    l: *const sift_abi::PgNode,
) -> sift_pg_base::pg::ast::PgListPtrIter<sift_abi::PgNode> {
    // SAFETY: Caller guarantees `l` is null or a live PostgreSQL pointer `List`.
    unsafe { sift_pg_base::pg::ast::list_iter_ptr(l.cast()) }
}
#[inline]
pub(crate) fn list_ints(l: *const sift_abi::PgNode) -> sift_pg_base::pg::ast::PgListIntIter {
    // SAFETY: Caller guarantees `l` is null or a live PostgreSQL `IntList`.
    unsafe { sift_pg_base::pg::ast::list_iter_int(l.cast()) }
}
#[inline]
pub(crate) fn list_oids(l: *const sift_abi::PgNode) -> sift_pg_base::pg::ast::PgListOidIter {
    // SAFETY: Caller guarantees `l` is null or a live PostgreSQL `OidList`.
    unsafe { sift_pg_base::pg::ast::list_iter_oid(l.cast()) }
}
#[inline]
pub(crate) fn bms_members<'a>(b: *const sift_abi::PgNode) -> sift_pg_base::pg::ast::PgBmsIter<'a> {
    // SAFETY: Caller guarantees `b` is null or a live PostgreSQL `Bitmapset`.
    unsafe { sift_pg_base::pg::ast::bms_iter(b.cast()) }
}
#[inline]
pub(crate) fn planner_info(
    root: *const sift_abi::PgNode,
) -> Result<requests::PlannerInfo, SiftError> {
    requests::PlannerInfo {
        arg0: root.cast_mut(),
        ..Default::default()
    }
    .execute()
}
#[inline]
pub(crate) fn rel_paths(rel: *mut sift_abi::PgNode) -> Result<requests::RelationPaths, SiftError> {
    requests::RelationPaths {
        arg0: rel,
        ..Default::default()
    }
    .execute()
}
#[inline]
pub(crate) fn planner_rel(
    root: *mut sift_abi::PgNode,
    kind: i32,
    idx: i32,
) -> Result<requests::PlannerRelation, SiftError> {
    let mut i32s = [0; 8];
    i32s[0] = kind;
    i32s[1] = idx;
    requests::PlannerRelation {
        arg0: root,
        i32s,
        ..Default::default()
    }
    .execute()
}
#[inline]
pub(crate) fn elem_col(attno: i32, typid: u32, slot: i32) -> CSiftAggCol {
    CSiftAggCol {
        attno,
        typid,
        src: crate::abi::consts::SAGG_SRC_ELEM,
        slot,
        ..Default::default()
    }
}
pub fn bms_free(a: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    if !a.is_null() {
        pg::bms_free(a)?;
    }
    Ok(())
}
/* ---- AST helpers ---- */
/* ---- Catalog helpers ---- */
sift_pg_base::pg_backend_local! {
    static TYPE_LAYOUT_CACHE: core::cell::RefCell<[(u32, i16, bool, i8); 64]> =
        const { core::cell::RefCell::new([(0, 0, false, 0); 64]) };
}
pub fn get_typlenbyvalalign(oid: u32) -> Result<(i16, bool, i8), SiftError> {
    if oid != 0 && oid < 16384 {
        let slot = (oid as usize) & 63;
        if let Some(hit) = TYPE_LAYOUT_CACHE.with_borrow(|tbl| {
            let e = tbl[slot];
            (e.0 == oid).then_some((e.1, e.2, e.3))
        }) {
            return Ok(hit);
        }
        let a = pg::type_layout(oid)?;
        let val = (a.len as i16, a.byval != 0, a.align as i8);
        TYPE_LAYOUT_CACHE.with_borrow_mut(|tbl| tbl[slot] = (oid, val.0, val.1, val.2));
        return Ok(val);
    }
    let a = pg::type_layout(oid)?;
    Ok((a.len as i16, a.byval != 0, a.align as i8))
}
pub fn pg_globals() -> Result<(f64, f64, i64, bool, bool), SiftError> {
    let s = crate::plan::host::snapshot::planner_settings();
    Ok((
        s.operator_cost,
        s.tuple_cost,
        s.work_mem,
        (s.flags & 8) != 0,
        (s.flags & 128) != 0,
    ))
}
pub fn agg_type_native(oid: u32) -> Result<bool, SiftError> {
    let mut r = requests::CatalogCheck::default();
    r.u32s[0] = oid;
    Ok(r.execute(35)?.u64s[0] != 0)
}
pub fn agg_key_generic(
    spec: *const CSiftAggSpec,
    k: *const CSiftAggCol,
) -> Result<bool, SiftError> {
    let r = requests::CatalogCheck {
        arg0: spec.cast_mut().cast(),
        arg1: k.cast_mut().cast(),
        ..Default::default()
    };
    Ok(r.execute(36)?.u64s[0] != 0)
}
pub fn text_bytes_equal(collid: u32) -> Result<bool, SiftError> {
    let mut r = requests::CatalogCheck::default();
    r.u32s[0] = collid;
    Ok(r.execute(34)?.u64s[0] != 0)
}
/* ---- Shared callback, AST mutation, memory, array & JSONB helpers ---- */
#[inline]
pub unsafe fn cb_finish<T>(
    res: Result<T, SiftError>,
    fallback: T,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> T {
    match res {
        Ok(v) => v,
        Err(e) => {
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
#[inline]
pub fn mutator_recurse(
    n: *mut sift_abi::PgNode,
    cb: *mut sift_abi::PgNode,
    ctx: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mr = requests::Mutate {
        arg0: n,
        arg1: cb,
        arg2: ctx,
        ..Default::default()
    };
    Ok(mr.execute()?.arg0)
}
#[inline]
pub fn ast_set_lhs(
    kind: i32,
    node: *mut sift_abi::PgNode,
    val: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let mut sr = requests::EditNode::default();
    sr.i32s[0] = kind;
    sr.arg0 = node;
    sr.arg1 = val;
    sr.execute(36)?;
    Ok(())
}
pub(crate) fn deconstruct_array_datum(
    arr_ptr: *mut sift_abi::PgNode,
    elem_oid: u32,
) -> Result<(requests::Array, i16, bool), SiftError> {
    let (len, byval, align) = get_typlenbyvalalign(elem_oid)?;
    let mut dr = requests::Array::default();
    dr.i32s[0] = 1;
    dr.i32s[1] = i32::from(len);
    dr.i32s[2] = i32::from(byval);
    dr.i32s[3] = i32::from(align as u8);
    dr.u32s[0] = elem_oid;
    dr.arg0 = arr_ptr;
    Ok((dr.execute()?, len, byval))
}
#[inline]
pub fn jb_iter_init(container: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut ir = requests::JsonValue::default();
    ir.i32s[0] = 1;
    ir.arg0 = container;
    Ok(ir.execute()?.arg0)
}
#[inline]
pub(crate) fn jb_iter_next(
    it: *mut sift_abi::PgNode,
    out_jbv: *mut sift_abi::PgNode,
    skip_nested: bool,
) -> Result<requests::JsonValue, SiftError> {
    let mut r = requests::JsonValue::default();
    r.i32s[0] = 2;
    r.i32s[1] = i32::from(skip_nested);
    r.arg0 = it;
    r.arg1 = out_jbv;
    r.execute()
}
pub fn mcxt_alloc(
    cx: *mut HostMemCtx,
    sz: usize,
    zero: bool,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut r = requests::Allocate::default();
    r.i32s[0] = i32::from(zero);
    r.arg0 = cx.cast();
    r.u64s[0] = sz as u64;
    Ok(r.execute()?.arg0)
}
pub fn alloc_if<T>(
    cx: *mut HostMemCtx,
    cond: bool,
    count: usize,
    zero: bool,
) -> Result<*mut T, SiftError> {
    if !cond {
        return Ok(ptr::null_mut());
    }
    Ok(mcxt_alloc(cx, count * core::mem::size_of::<T>(), zero)?.cast())
}
pub fn mcxt_alloc_aligned(
    cx: *mut HostMemCtx,
    sz: usize,
    align: usize,
    flags: i32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut r = requests::Allocate::default();
    r.i32s[0] = 2;
    r.i32s[1] = flags;
    r.arg0 = cx.cast();
    r.u64s[0] = sz as u64;
    r.u64s[1] = align as u64;
    Ok(r.execute()?.arg0)
}
pub fn mcxt_repalloc(
    ptr: *mut sift_abi::PgNode,
    sz: usize,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut r = requests::Allocate::default();
    r.i32s[0] = 3;
    r.arg1 = ptr;
    r.u64s[0] = sz as u64;
    Ok(r.execute()?.arg0)
}
pub fn mcxt_pfree(ptr: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    if ptr.is_null() {
        return Ok(());
    }
    unsafe { crate::c::sift_host_free(ptr) };
    Ok(())
}
pub fn mcxt_current() -> Result<*mut HostMemCtx, SiftError> {
    let mut r = requests::Allocate::default();
    r.i32s[0] = 9;
    Ok(r.execute()?.arg0.cast())
}
pub fn text_datum_to_cstr(d: u64) -> Result<*mut c_char, SiftError> {
    let mut r = requests::Datum::default();
    r.i32s[0] = 2;
    r.u64s[0] = d;
    Ok(r.execute()?.arg0.cast())
}
pub fn cstr_to_text_datum(s: &CStr) -> Result<u64, SiftError> {
    let mut r = requests::Datum::default();
    r.i32s[0] = 1;
    r.arg0 = s.as_ptr().cast_mut().cast();
    Ok(r.execute()?.u64s[0])
}
pub fn jb_lit(jbv: *const sift_abi::PgNode, out: *mut CLit) -> Result<bool, SiftError> {
    let mut r = requests::JsonValue::default();
    r.i32s[0] = 6;
    r.arg0 = jbv.cast_mut();
    r.arg1 = out.cast();
    Ok(r.execute()?.u64s[0] != 0)
}
pub fn rs_own(
    cx: *mut HostMemCtx,
    ptr: *mut sift_abi::PgNode,
    drop_fn: unsafe extern "C" fn(*mut c_void),
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut r = requests::PipeExec::default();
    r.i32s[0] = 13;
    r.arg0 = cx.cast();
    r.arg1 = ptr;
    r.arg2 = drop_fn as *mut sift_abi::PgNode;
    Ok(r.execute()?.arg0)
}
pub fn node_inspect(n: *const sift_abi::PgNode) -> Result<SiftUnPgNode, SiftError> {
    node_inspect_hint(n, 0)
}
pub fn list_len(l: *const sift_abi::PgNode) -> Result<i32, SiftError> {
    Ok(client::list_length(l.cast()) as i32)
}
pub fn list_nth(l: *const sift_abi::PgNode, i: i32) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(client::list_ptr(l.cast(), i.into()).cast())
}
pub fn list_nth_int(l: *const sift_abi::PgNode, i: i32) -> Result<i32, SiftError> {
    Ok(crate::plan::host::client::list_int(l.cast(), i.into()) as i32)
}
pub fn list_nth_oid(l: *const sift_abi::PgNode, i: i32) -> Result<u32, SiftError> {
    Ok(crate::plan::host::client::list_oid(l.cast(), i.into()) as u32)
}
pub fn list_nth_cell_ptr_addr(
    l: *const sift_abi::PgNode,
    i: i32,
) -> Result<*mut *mut sift_abi::PgNode, SiftError> {
    Ok(crate::plan::host::client::list_slot(l.cast(), i.into()).cast())
}
pub fn list_copy(l: *const sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::copy_list(l.cast_mut())
}
pub fn list_concat_copy(
    a: *const sift_abi::PgNode,
    b: *const sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::concat_copy(a.cast_mut(), b.cast_mut())
}
pub fn list_member(
    l: *const sift_abi::PgNode,
    x: *const sift_abi::PgNode,
) -> Result<bool, SiftError> {
    Ok(pg::list_member(l.cast_mut(), x.cast_mut())? != 0)
}
pub fn list_member_ptr(
    l: *const sift_abi::PgNode,
    x: *const sift_abi::PgNode,
) -> Result<bool, SiftError> {
    Ok(crate::plan::host::client::contains_ptr(l.cast(), x.cast_mut()) != 0)
}
pub fn list_member_int(l: *const sift_abi::PgNode, x: i32) -> Result<bool, SiftError> {
    Ok(crate::plan::host::client::contains_int(l.cast(), x.into()) != 0)
}
pub fn bms_is_empty(a: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    Ok(a.is_null())
}
pub fn bms_is_member(x: i32, a: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    Ok(client::bitmap(a.cast()).member(x))
}
pub fn bms_equal(
    a: *const sift_abi::PgNode,
    b: *const sift_abi::PgNode,
) -> Result<bool, SiftError> {
    Ok(client::bitmap(a.cast()).equals(client::bitmap(b.cast())))
}
pub fn bms_is_subset(
    a: *const sift_abi::PgNode,
    b: *const sift_abi::PgNode,
) -> Result<bool, SiftError> {
    Ok(client::bitmap(a.cast()).subset(client::bitmap(b.cast())))
}
pub fn bms_overlap(
    a: *const sift_abi::PgNode,
    b: *const sift_abi::PgNode,
) -> Result<bool, SiftError> {
    Ok(client::bitmap(a.cast()).overlaps(client::bitmap(b.cast())))
}
pub fn bms_num_members(a: *const sift_abi::PgNode) -> Result<i32, SiftError> {
    Ok(client::bitmap(a.cast()).count() as i32)
}
pub fn bms_singleton_member(a: *const sift_abi::PgNode) -> Result<i32, SiftError> {
    Ok(client::bitmap(a.cast()).next(-1))
}
pub fn bms_make_singleton(x: i32) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::bms_singleton(x.into())
}
pub fn pg_equal(a: *const sift_abi::PgNode, b: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    Ok(pg::ast_equal(a.cast_mut(), b.cast_mut())? != 0)
}
pub fn pg_copy(n: *const sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::ast_copy(n.cast_mut())
}
pub fn expr_type(n: *const sift_abi::PgNode) -> Result<u32, SiftError> {
    Ok(pg::expression_info(n.cast_mut())?.ty as u32)
}
pub fn expr_typmod(n: *const sift_abi::PgNode) -> Result<i32, SiftError> {
    Ok(pg::expression_info(n.cast_mut())?.typmod as i32)
}
pub fn expr_collation(n: *const sift_abi::PgNode) -> Result<u32, SiftError> {
    Ok(pg::expression_info(n.cast_mut())?.collation as u32)
}
pub fn expr_input_collation(n: *const sift_abi::PgNode) -> Result<u32, SiftError> {
    Ok(pg::expression_info(n.cast_mut())?.input_collation as u32)
}
pub fn strip_relabel(n: *const sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::ast_strip_relabel(n.cast_mut()))
}
pub fn strip_relabel_const(n: *const sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::ast_strip_relabel(n.cast_mut()))
}
pub fn func_args(n: *const sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::ast_func_args(n.cast_mut())
}
pub fn make_var(
    varno: u32,
    attno: i32,
    vartype: u32,
    typmod: i32,
    collid: u32,
    levelsup: u32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::make_var(
        varno.into(),
        attno.into(),
        vartype.into(),
        typmod.into(),
        collid.into(),
        levelsup.into(),
    )
}
pub fn make_const(
    typid: u32,
    typmod: i32,
    collid: u32,
    len: i32,
    val: u64,
    isnull: bool,
    byval: bool,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::make_const(
        typid.into(),
        typmod.into(),
        collid.into(),
        len.into(),
        val,
        u64::from(isnull),
        u64::from(byval),
    )
}
pub fn make_bool_const(val: bool, isnull: bool) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::bool_const(u64::from(val), u64::from(isnull))
}
pub fn make_null_const(
    typid: u32,
    typmod: i32,
    collid: u32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::null_const(typid.into(), typmod.into(), collid.into())
}
pub fn make_ands_implicit(e: *const sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::ast_ands_implicit(e.cast_mut())
}
pub fn make_string_cstr(s: *const c_char) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::make_string(s.cast_mut().cast(), 1)
}
pub fn pull_var_clause(
    n: *const sift_abi::PgNode,
    flags: i32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::ast_var_clause(n.cast_mut(), flags.into())
}
pub fn get_tle_by_resno(
    tlist: *const sift_abi::PgNode,
    resno: i32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::ast_tle_by_resno(tlist.cast_mut(), resno.into()))
}
pub fn contain_volatile(n: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    Ok(pg::ast_volatile(n.cast_mut())? != 0)
}
pub fn contain_subplans(n: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    Ok(pg::ast_subplans(n.cast_mut())? != 0)
}
pub fn node_children(n: *const sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::walk_expr_children(n.cast_mut())
}
pub fn check_stack_and_interrupts() -> Result<(), SiftError> {
    pg::ast_check_stack()
}
pub fn get_base_type(oid: u32) -> Result<u32, SiftError> {
    Ok(pg::type_base(oid)? as u32)
}
pub fn get_element_type(oid: u32) -> Result<u32, SiftError> {
    Ok(pg::type_element(oid)? as u32)
}
pub fn get_opcode(opno: u32) -> Result<u32, SiftError> {
    Ok(pg::operator_info(u64::from(opno))?.function as u32)
}
pub fn get_commutator(opno: u32) -> Result<u32, SiftError> {
    Ok(pg::operator_info(u64::from(opno))?.commutator as u32)
}
pub fn get_negator(opno: u32) -> Result<u32, SiftError> {
    Ok(pg::operator_info(u64::from(opno))?.negator as u32)
}
pub fn list_set_nth(
    l: *mut sift_abi::PgNode,
    i: i32,
    val: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    crate::plan::host::client::list_replace(l.cast(), i.into(), val);
    Ok(())
}
pub fn lappend_int(l: *mut sift_abi::PgNode, x: i32) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::append_int(l, x.into())
}
pub fn lappend_oid(l: *mut sift_abi::PgNode, x: u32) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::append_oid(l, x.into())
}
pub fn list_concat(
    a: *mut sift_abi::PgNode,
    b: *const sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::concat(a, b.cast_mut())
}
pub fn list_insert_nth(
    l: *mut sift_abi::PgNode,
    pos: i32,
    x: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::insert(l, pos.into(), x)
}
pub fn list_free(l: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    pg::free_list(l)?;
    Ok(())
}
pub fn bms_add_member(
    a: *mut sift_abi::PgNode,
    x: i32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::bms_add_member(a, x.into())
}
pub fn make_bool_expr(
    boolop: i32,
    args: *mut sift_abi::PgNode,
    loc: i32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::bool_expr(boolop.into(), args, loc.into())
}
pub fn make_opclause(
    opno: u32,
    resulttype: u32,
    retset: bool,
    left: *mut sift_abi::PgNode,
    right: *mut sift_abi::PgNode,
    opcollid: u32,
    inputcollid: u32,
    set_funcid: bool,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::make_op(
        opno.into(),
        resulttype.into(),
        u64::from(retset),
        left,
        right,
        opcollid.into(),
        inputcollid.into(),
        i64::from(set_funcid),
    )
}
pub fn make_ands_explicit(l: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::ast_ands_explicit(l)
}
pub fn pull_varnos(
    root: *mut HostPlannerInfo,
    n: *const sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::ast_varnos(n.cast_mut(), root.cast())
}
pub fn pull_varnos_of_level(
    root: *mut HostPlannerInfo,
    n: *const sift_abi::PgNode,
    level: i32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::ast_varnos_at_level(n.cast_mut(), root.cast(), level.into())
}
