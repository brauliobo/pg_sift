use crate::pg::{NodeOpt, PlanRootOpt, planner_ints, planner_list, planner_node, planner_oids};
use crate::plan::abi::unnest::CLit;
pub use crate::plan::host::unnest::node_inspect_hint;
use crate::plan::host::{client, pg};
use crate::plan::unnest::PlanResult;
pub use crate::plan::unnest::host_plan::*;
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, PgNode, SiftErrBuf, SiftStatus};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
pub(super) use sift_plan_ir::unnest_host_abi_types::{
    UNNEST_TAG_AGGREF as TAG_AGGREF, UNNEST_TAG_BOOLEANTEST as TAG_BOOLEANTEST, UNNEST_TAG_BOOLEXPR as TAG_BOOLEXPR,
    UNNEST_TAG_CASEEXPR as TAG_CASEEXPR, UNNEST_TAG_COALESCE as TAG_COALESCE,
    UNNEST_TAG_COERCEVIAIO as TAG_COERCEVIAIO, UNNEST_TAG_CONST as TAG_CONST,
    UNNEST_TAG_DISTINCTEXPR as TAG_DISTINCTEXPR, UNNEST_TAG_FUNCEXPR as TAG_FUNCEXPR, UNNEST_TAG_LIST as TAG_LIST,
    UNNEST_TAG_MINMAX as TAG_MINMAX, UNNEST_TAG_NULLTEST as TAG_NULLTEST, UNNEST_TAG_OPEXPR as TAG_OPEXPR,
    UNNEST_TAG_PARAM as TAG_PARAM, UNNEST_TAG_PHV as TAG_PHV, UNNEST_TAG_QUERY as TAG_QUERY,
    UNNEST_TAG_RESTRICTINFO as TAG_RESTRICTINFO, UNNEST_TAG_SAOP as TAG_SAOP, UNNEST_TAG_SUBLINK as TAG_SUBLINK,
    UNNEST_TAG_SUBPLAN as TAG_SUBPLAN, UNNEST_TAG_TARGETENTRY as TAG_TARGETENTRY, UNNEST_TAG_VAR as TAG_VAR,
    UNNEST_TAG_WINDOWFUNC as TAG_WINDOWFUNC,
};
/* Normalized node tags returned by `sift_pg_un_node_inspect`. */
pub use sift_plan_ir::unnest_host_abi_types::{
    TAG_ALTSUBPLAN, TAG_ARRAYEXPR, TAG_CASETESTEXPR, TAG_JSONEXPR, TAG_RELABELTYPE, TAG_ROWCOMPARE, TAG_SUBSCRIPTING,
    UNNEST_TAG_AGGREF, UNNEST_TAG_BOOLEANTEST, UNNEST_TAG_BOOLEXPR, UNNEST_TAG_CASEEXPR, UNNEST_TAG_COALESCE,
    UNNEST_TAG_COERCEVIAIO, UNNEST_TAG_CONST, UNNEST_TAG_DISTINCTEXPR, UNNEST_TAG_FROMEXPR, UNNEST_TAG_FUNCEXPR,
    UNNEST_TAG_JOINEXPR, UNNEST_TAG_LIST, UNNEST_TAG_MINMAX, UNNEST_TAG_NULLTEST, UNNEST_TAG_OPEXPR, UNNEST_TAG_PARAM,
    UNNEST_TAG_PHV, UNNEST_TAG_QUERY, UNNEST_TAG_RESTRICTINFO, UNNEST_TAG_RTE, UNNEST_TAG_RTR, UNNEST_TAG_SAOP,
    UNNEST_TAG_SUBLINK, UNNEST_TAG_SUBPLAN, UNNEST_TAG_TARGETENTRY, UNNEST_TAG_VAR, UNNEST_TAG_WINDOWFUNC,
};
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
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
impl SiftUnPgNode {
    pub(super) fn child<'un>(&self, index: usize) -> NodeOpt<'un> {
        unsafe { PgRef::from_raw(self.ptrs[index].cast()) }
    }
    pub(super) fn child_list<'un>(&self, index: usize) -> impl Iterator<Item = NodeOpt<'un>> {
        list_nodes(self.child(index))
    }
}
pub(crate) mod requests {
    use sift_abi::PgNode;

    macro_rules! request {
    ($name:ident { $($field:ident: $ty:ty),* }) => {
        #[derive(Default, Copy, Clone, Debug)]
        pub(crate) struct $name { $(pub(crate) $field:$ty,)* }
    };
}
    request!(PlannerInfo { arg0: *mut PgNode, arg1: *mut PgNode, arg2: *mut PgNode, arg3: *mut PgNode, arg4: *mut PgNode, arg5: *mut PgNode, arg6: *mut PgNode, arg7: *mut PgNode, u64s: [u64;4], i32s: [i32;8] });
    request!(RelationPaths { arg0: *mut PgNode, arg1: *mut PgNode, arg2: *mut PgNode, arg3: *mut PgNode, arg4: *mut PgNode, arg5: *mut PgNode, arg6: *mut PgNode, arg7: *mut PgNode, f64s: [f64;4], u32s: [u32;8], i32s: [i32;8] });
    request!(VectorExpr { arg0: *mut PgNode, arg1: *mut PgNode, arg2: *mut PgNode, arg3: *mut PgNode, arg4: *mut PgNode, u64s: [u64;4], u32s: [u32;8], i32s: [i32;8] });
    request!(PipeExec { arg0: *mut PgNode, arg1: *mut PgNode, arg2: *mut PgNode, arg3: *mut PgNode, arg4: *mut PgNode, i32s: [i32;8] });
}
/* ---- List & Bitmapset convenience wrappers ---- */
pub(crate) use crate::plan::host::client::list_ptrs;
pub(crate) fn list_nodes<'pg>(l: NodeOpt<'pg>) -> impl Iterator<Item = NodeOpt<'pg>> {
    list_ptrs(l.as_ptr()).map(|p| unsafe { PgRef::from_raw(p) })
}
macro_rules! map_node {
    ($expr:expr) => {
        ($expr).map(|p| unsafe { PgRef::from_raw(p) })
    };
}
pub(crate) fn list_ref_nodes<'pg>(
    l: sift_pg_base::pg::borrow::PgListRef<'pg, sift_pg_sys::pg::Node>,
) -> impl Iterator<Item = NodeOpt<'pg>> {
    list_ptrs(l.as_ptr().cast()).map(|p| unsafe { PgRef::from_raw(p) })
}
pub(crate) fn node_append<'un>(list: NodeOpt<'un>, item: NodeOpt<'un>) -> PlanResult<NodeOpt<'un>> {
    map_node!(pg::append(list.as_ptr(), item.as_ptr()))
}
pub(crate) fn node_list1<'un>(a: NodeOpt<'un>) -> PlanResult<NodeOpt<'un>> {
    map_node!(pg::list1(a.as_ptr()))
}
pub(crate) fn node_list2<'un>(a: NodeOpt<'un>, b: NodeOpt<'un>) -> PlanResult<NodeOpt<'un>> {
    map_node!(pg::list2(a.as_ptr(), b.as_ptr()))
}
pub(crate) fn node_list_ref<'un>(l: NodeOpt<'un>) -> crate::plan::unnest::NodeList<'un> {
    unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(l.as_ptr().cast()) }
}
pub(crate) fn pg_list_ref<'un>(l: NodeOpt<'un>) -> sift_pg_base::pg::borrow::PgListRef<'un, sift_pg_sys::Node> {
    unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(l.as_ptr().cast()) }
}
pub(crate) fn ands_explicit<'un>(list: NodeOpt<'un>) -> PlanResult<NodeOpt<'un>> {
    map_node!(pg::ast_ands_explicit(list.as_ptr()))
}
pub(crate) use pg::append as lappend;
pub(crate) use pg::{list1 as list_make1, list2 as list_make2, list3 as list_make3};
#[inline]
pub(crate) fn planner_info(root: NodeOpt<'_>) -> PlanResult<requests::PlannerInfo> {
    requests::PlannerInfo { arg0: root.as_ptr(), ..Default::default() }.execute()
}
#[inline]
pub(crate) fn rel_paths(rel: NodeOpt<'_>) -> PlanResult<requests::RelationPaths> {
    requests::RelationPaths { arg0: rel.as_ptr(), ..Default::default() }.execute()
}
#[inline]
pub(crate) fn elem_col(attno: i32, typid: u32, slot: i32) -> CSiftAggCol {
    CSiftAggCol { attno, typid, src: crate::abi::consts::SAGG_SRC_ELEM, slot, ..Default::default() }
}
/* ---- Catalog helpers ---- */
sift_pg_base::pg_backend_local! {
    static TYPE_LAYOUT_CACHE: core::cell::RefCell<[(u32, i16, bool, i8); 64]> =
        const { core::cell::RefCell::new([(0, 0, false, 0); 64]) };
}
pub fn get_typlenbyvalalign(oid: u32) -> PlanResult<(i16, bool, i8)> {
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
pub fn pg_globals() -> PlanResult<(f64, f64, i64, bool, bool)> {
    let s = crate::plan::host::snapshot::planner_settings();
    Ok((s.operator_cost, s.tuple_cost, s.work_mem, (s.flags & 8) != 0, (s.flags & 128) != 0))
}
pub(crate) use crate::plan::node::datum::{key_is_generic as agg_key_generic, type_native as agg_type_native};
pub use sift_pg_agg_exec::vexpr::host::equal_by_bytes as text_bytes_equal;
/* ---- Shared callback, AST mutation, memory, array & JSONB helpers ---- */
/// Runs the body of a callback that reports through `st` and `err`. An error or a panic of `body` gives `fallback`.
pub fn cb_finish<T>(
    body: impl FnOnce() -> PlanResult<T>,
    fallback: T,
    st: Option<PgRef<'_, SiftStatus>>,
    err: Option<PgRef<'_, SiftErrBuf>>,
) -> T {
    let mut out = None;
    unsafe {
        let status = crate::guard::run_ffi(err.as_ptr(), || {
            sift_pg_base::fault::visit(core::any::type_name_of_val(&body));
            out = Some(body()?);
            Ok(())
        });
        match out {
            Some(value) if status.is_ok() => value,
            _ => {
                if let Some(st) = st {
                    *st.as_ptr() = status;
                }
                fallback
            }
        }
    }
}
pub(crate) fn jb_iter_init<'un>(root: NodeOpt<'un>) -> PlanResult<NodeOpt<'un>> {
    map_node!(pg::json_iter(root.as_ptr()))
}
pub(crate) use crate::plan::host::pg::mutate_expr as mutator_recurse;
pub(crate) struct JsonStep<'un> {
    pub iterator: NodeOpt<'un>,
    pub data: NodeOpt<'un>,
    pub token: i32,
    pub kind: i32,
    pub len: i32,
    pub flags: u32,
}
pub(crate) fn jb_iter_next<'un>(
    it: NodeOpt<'un>,
    out_jbv: NodeOpt<'_>,
    skip_nested: bool,
) -> PlanResult<JsonStep<'un>> {
    let v = pg::json_next(it.as_ptr(), out_jbv.as_ptr(), skip_nested.into())?;
    let (token, kind, len, flags) = (v.token as i32, v.kind as i32, v.len as i32, v.flags as u32);
    Ok(JsonStep {
        iterator: unsafe { PgRef::from_raw(v.iterator) },
        data: unsafe { PgRef::from_raw(v.data) },
        token,
        kind,
        len,
        flags,
    })
}
pub(crate) fn jb_iter_next_buf<'un>(
    it: NodeOpt<'un>,
    out_jbv: Option<&mut [u8]>,
    skip_nested: bool,
) -> PlanResult<JsonStep<'un>> {
    let out_ptr = out_jbv.map_or(ptr::null_mut(), |b| b.as_mut_ptr().cast());
    jb_iter_next(it, unsafe { PgRef::from_raw(out_ptr) }, skip_nested)
}
pub fn mcxt_alloc<'un>(cx: Option<sift_pg_base::pg::McxtRef<'un>>, sz: usize, zero: bool) -> PlanResult<NodeOpt<'un>> {
    let alloc = if zero { pg::context_zero } else { pg::context_alloc };
    map_node!(alloc(cx.map_or(ptr::null_mut(), |c| c.as_ptr().cast()), sz as u64))
}
pub fn alloc_if<'cx, T>(
    cx: sift_pg_base::pg::McxtRef<'cx>,
    cond: bool,
    count: usize,
    zero: bool,
) -> PlanResult<Option<PgRef<'cx, core::mem::MaybeUninit<T>>>> {
    if !cond {
        return Ok(None);
    }
    unsafe { Ok(PgRef::from_raw(mcxt_alloc(Some(cx), count * core::mem::size_of::<T>(), zero)?.as_ptr().cast())) }
}
pub fn mcxt_alloc_aligned<'un>(
    cx: Option<sift_pg_base::pg::McxtRef<'un>>,
    sz: usize,
    align: usize,
    flags: i32,
) -> PlanResult<NodeOpt<'un>> {
    map_node!(pg::aligned(cx.map_or(ptr::null_mut(), |c| c.as_ptr().cast()), sz as u64, align as u64, flags.into()))
}
pub unsafe fn mcxt_pfree(ptr: NodeOpt<'_>) -> PlanResult<()> {
    if ptr.is_none() {
        return Ok(());
    }
    // SAFETY: caller transfers ownership of a live palloc'd pointer.
    unsafe { crate::c::sift_host_free(ptr.as_ptr()) };
    Ok(())
}
pub fn mcxt_current<'un>() -> PlanResult<Option<PgRef<'un, HostMemCtx>>> {
    Ok(unsafe { PgRef::from_raw(crate::plan::host::snapshot::planner_settings().current_context.cast()) })
}
pub fn text_datum_to_cstr<'pg>(d: u64) -> PlanResult<Option<PgRef<'pg, c_char>>> {
    Ok(unsafe { PgRef::from_raw(pg::text_to_cstring(d)?.cast()) })
}
pub fn cstr_to_text_datum(s: &CStr) -> PlanResult<u64> {
    pg::text_datum(s.as_ptr() as *mut PgNode)
}
pub fn jb_lit(jbv: NodeOpt<'_>) -> PlanResult<Option<CLit>> {
    let mut lit = CLit { kind: 0, s: ptr::null(), len: 0, num: ptr::null_mut(), b: false };

    Ok((pg::json_literal(jbv.as_ptr(), (&raw mut lit).cast())? != 0).then_some(lit))
}
pub(crate) fn jb_lit_buf(jbv: &[u8]) -> PlanResult<Option<CLit>> {
    jb_lit(unsafe { PgRef::from_raw(jbv.as_ptr().cast_mut().cast()) })
}
pub fn node_inspect(n: NodeOpt<'_>) -> PlanResult<SiftUnPgNode> {
    node_inspect_hint(unsafe { PgRef::from_raw((n.as_ptr().cast_const()).cast()) }, 0)
}
pub fn list_len(l: NodeOpt<'_>) -> PlanResult<i32> {
    Ok(client::list_length(l.as_ptr().cast()) as i32)
}
pub fn list_nth<'un>(l: NodeOpt<'un>, i: i32) -> PlanResult<NodeOpt<'un>> {
    Ok(unsafe { PgRef::from_raw(client::list_ptr(l.as_ptr().cast(), i.into()).cast()) })
}
#[inline]
pub fn list_first<'un>(l: NodeOpt<'un>) -> PlanResult<NodeOpt<'un>> {
    list_nth(l, 0)
}
#[inline]
pub fn list_pair<'un>(l: NodeOpt<'un>) -> PlanResult<(NodeOpt<'un>, NodeOpt<'un>)> {
    Ok((list_nth(l, 0)?, list_nth(l, 1)?))
}
pub fn list_nth_int(l: NodeOpt<'_>, i: i32) -> PlanResult<i32> {
    Ok(crate::plan::host::client::list_int(planner_ints(&(l.as_ptr() as *mut PgNode)), i.into()) as i32)
}
pub fn list_nth_oid(l: NodeOpt<'_>, i: i32) -> PlanResult<u32> {
    Ok(crate::plan::host::client::list_oid(planner_oids(&(l.as_ptr() as *mut PgNode)), i.into()) as u32)
}
pub fn list_copy<'un>(l: NodeOpt<'un>) -> PlanResult<NodeOpt<'un>> {
    map_node!(pg::copy_list(l.as_ptr()))
}
pub fn list_concat_copy<'un>(a: NodeOpt<'un>, b: NodeOpt<'un>) -> PlanResult<NodeOpt<'un>> {
    map_node!(pg::concat_copy(a.as_ptr(), b.as_ptr()))
}
pub fn list_member(l: NodeOpt<'_>, x: NodeOpt<'_>) -> PlanResult<bool> {
    Ok(pg::list_member(l.as_ptr(), x.as_ptr())? != 0)
}
pub fn list_member_ptr(l: NodeOpt<'_>, x: NodeOpt<'_>) -> PlanResult<bool> {
    Ok(crate::plan::host::client::contains_ptr(
        planner_list(&(l.as_ptr() as *mut PgNode)),
        planner_node(&(x.as_ptr() as *mut PgNode)),
    ) != 0)
}
pub fn list_member_int(l: NodeOpt<'_>, x: i32) -> PlanResult<bool> {
    Ok(crate::plan::host::client::contains_int(planner_ints(&(l.as_ptr() as *mut PgNode)), x.into()) != 0)
}
pub fn pg_equal(a: NodeOpt<'_>, b: NodeOpt<'_>) -> PlanResult<bool> {
    Ok(pg::ast_equal(a.as_ptr(), b.as_ptr())? != 0)
}
pub fn pg_copy<'un>(n: NodeOpt<'un>) -> PlanResult<NodeOpt<'un>> {
    map_node!(pg::ast_copy(n.as_ptr()))
}
pub fn expr_type(n: NodeOpt<'_>) -> PlanResult<u32> {
    Ok(pg::expression_info(n.as_ptr())?.ty as u32)
}
pub fn expr_typmod(n: NodeOpt<'_>) -> PlanResult<i32> {
    Ok(pg::expression_info(n.as_ptr())?.typmod as i32)
}
pub fn expr_collation(n: NodeOpt<'_>) -> PlanResult<u32> {
    Ok(pg::expression_info(n.as_ptr())?.collation as u32)
}
pub fn expr_input_collation(n: NodeOpt<'_>) -> PlanResult<u32> {
    Ok(pg::expression_info(n.as_ptr())?.input_collation as u32)
}
pub fn strip_relabel<'un>(n: NodeOpt<'un>) -> PlanResult<NodeOpt<'un>> {
    Ok(unsafe { PgRef::from_raw(pg::ast_strip_relabel(n.as_ptr())) })
}
pub(crate) use pg::{ast_ands_explicit as make_ands_explicit, ast_func_args as func_args};
pub fn make_var<'un>(
    varno: u32,
    attno: i32,
    vartype: u32,
    typmod: i32,
    collid: u32,
    levelsup: u32,
) -> PlanResult<NodeOpt<'un>> {
    map_node!(pg::make_var(varno.into(), attno.into(), vartype.into(), typmod.into(), collid.into(), levelsup.into()))
}
pub fn make_const<'un>(
    typid: u32,
    typmod: i32,
    collid: u32,
    len: i32,
    val: u64,
    isnull: bool,
    byval: bool,
) -> PlanResult<NodeOpt<'un>> {
    map_node!(pg::make_const(
        typid.into(),
        typmod.into(),
        collid.into(),
        len.into(),
        val,
        u64::from(isnull),
        u64::from(byval),
    ))
}
pub fn make_bool_const<'un>(val: bool, isnull: bool) -> PlanResult<NodeOpt<'un>> {
    map_node!(pg::bool_const(u64::from(val), u64::from(isnull)))
}
pub fn make_null_const<'un>(typid: u32, typmod: i32, collid: u32) -> PlanResult<NodeOpt<'un>> {
    map_node!(pg::null_const(typid.into(), typmod.into(), collid.into()))
}
pub fn make_ands_implicit<'un>(e: NodeOpt<'un>) -> PlanResult<NodeOpt<'un>> {
    map_node!(pg::ast_ands_implicit(e.as_ptr()))
}
pub fn make_string_cstr<'un>(s: &CStr) -> PlanResult<NodeOpt<'un>> {
    map_node!(pg::make_string(s.as_ptr().cast_mut().cast(), 1))
}
pub fn pull_var_clause<'un>(n: NodeOpt<'un>, flags: i32) -> PlanResult<NodeOpt<'un>> {
    map_node!(pg::ast_var_clause(n.as_ptr(), flags.into()))
}
pub fn get_tle_by_resno<'un>(tlist: NodeOpt<'un>, resno: i32) -> PlanResult<NodeOpt<'un>> {
    Ok(unsafe { PgRef::from_raw(pg::ast_tle_by_resno(tlist.as_ptr(), resno.into())) })
}
pub fn contain_volatile(n: NodeOpt<'_>) -> PlanResult<bool> {
    Ok(pg::ast_volatile(n.as_ptr())? != 0)
}
pub fn contain_subplans(n: NodeOpt<'_>) -> PlanResult<bool> {
    Ok(pg::ast_subplans(n.as_ptr())? != 0)
}
pub fn node_children<'un>(n: NodeOpt<'un>) -> PlanResult<NodeOpt<'un>> {
    map_node!(pg::walk_expr_children(n.as_ptr()))
}
pub fn check_stack_and_interrupts() -> PlanResult<()> {
    pg::ast_check_stack()
}
pub fn get_base_type(oid: u32) -> PlanResult<u32> {
    Ok(pg::type_base(oid)? as u32)
}
pub fn get_element_type(oid: u32) -> PlanResult<u32> {
    Ok(pg::type_element(oid)? as u32)
}
pub fn get_opcode(opno: u32) -> PlanResult<u32> {
    Ok(pg::operator_info(u64::from(opno))?.function as u32)
}
pub fn get_commutator(opno: u32) -> PlanResult<u32> {
    Ok(pg::operator_info(u64::from(opno))?.commutator as u32)
}
pub fn get_negator(opno: u32) -> PlanResult<u32> {
    Ok(pg::operator_info(u64::from(opno))?.negator as u32)
}
pub fn list_set_nth(l: NodeOpt<'_>, i: i32, val: NodeOpt<'_>) -> PlanResult<()> {
    crate::plan::host::client::list_replace(
        planner_list(&(l.as_ptr() as *mut PgNode)),
        i.into(),
        planner_node(&(val.as_ptr() as *mut PgNode)),
    )?;
    Ok(())
}
pub fn lappend_int<'un>(l: NodeOpt<'un>, x: i32) -> PlanResult<NodeOpt<'un>> {
    map_node!(pg::append_int(l.as_ptr(), x.into()))
}
pub fn lappend_oid<'un>(l: NodeOpt<'un>, x: u32) -> PlanResult<NodeOpt<'un>> {
    map_node!(pg::append_oid(l.as_ptr(), x.into()))
}
pub fn list_concat<'un>(a: NodeOpt<'un>, b: NodeOpt<'un>) -> PlanResult<NodeOpt<'un>> {
    map_node!(pg::concat(a.as_ptr(), b.as_ptr()))
}
pub fn list_free(l: NodeOpt<'_>) -> PlanResult<()> {
    pg::free_list(l.as_ptr())?;
    Ok(())
}
pub fn bms_add_member<'un>(a: NodeOpt<'un>, x: i32) -> PlanResult<NodeOpt<'un>> {
    map_node!(pg::bms_add_member(a.as_ptr(), x.into()))
}
pub fn make_bool_expr<'un>(boolop: i32, args: NodeOpt<'un>, loc: i32) -> PlanResult<NodeOpt<'un>> {
    map_node!(pg::bool_expr(boolop.into(), args.as_ptr(), loc.into()))
}
pub fn make_opclause<'un>(
    opno: u32,
    resulttype: u32,
    retset: bool,
    left: NodeOpt<'un>,
    right: NodeOpt<'un>,
    opcollid: u32,
    inputcollid: u32,
    set_funcid: bool,
) -> PlanResult<NodeOpt<'un>> {
    map_node!(pg::make_op(
        opno.into(),
        resulttype.into(),
        u64::from(retset),
        left.as_ptr(),
        right.as_ptr(),
        opcollid.into(),
        inputcollid.into(),
        i64::from(set_funcid),
    ))
}
pub fn pull_varnos_of_level<'un>(root: PlanRootOpt<'un>, n: NodeOpt<'un>, level: i32) -> PlanResult<NodeOpt<'un>> {
    map_node!(pg::ast_varnos_at_level(n.as_ptr(), root.as_ptr().cast(), level.into()))
}
type MutStep<'un, C> = fn(NodeOpt<'un>, &mut C) -> PlanResult<NodeOpt<'un>>;
struct MutatorRun<'un, C> {
    ctx: *mut C,
    step: MutStep<'un, C>,
    fault: &'static str,
}
unsafe extern "C" fn mutator_run_cb<C>(
    n: *mut core::ffi::c_void,
    ctx: *mut core::ffi::c_void,
    st: *mut sift_abi::SiftStatus,
    err: *mut sift_abi::SiftErrBuf,
) -> *mut core::ffi::c_void {
    unsafe {
        let MutatorRun { ctx, step, fault } = *ctx.cast::<MutatorRun<'_, C>>();
        cb_finish(
            || {
                if !fault.is_empty() {
                    sift_pg_base::fault::visit(fault);
                }
                step(PgRef::from_raw(n.cast()), &mut *ctx).map(|p| p.as_ptr().cast())
            },
            n,
            PgRef::from_raw(st),
            PgRef::from_raw(err),
        )
    }
}
pub(super) fn mutate_with<'un, C>(n: NodeOpt<'un>, ctx: &mut C, step: MutStep<'un, C>) -> PlanResult<NodeOpt<'un>> {
    mutate_with_fault(n, ctx, "", step)
}
pub(super) fn mutate_with_fault<'un, C>(
    n: NodeOpt<'un>,
    ctx: &mut C,
    fault: &'static str,
    step: MutStep<'un, C>,
) -> PlanResult<NodeOpt<'un>> {
    let mut run = MutatorRun { ctx: ptr::from_mut(ctx), step, fault };
    map_node!(mutator_recurse(n.as_ptr().cast(), mutator_run_cb::<C>, ptr::from_mut(&mut run).cast()))
}
pub(super) fn mutate_query_with_fault<'un, C>(
    n: NodeOpt<'un>,
    ctx: &mut C,
    flags: i32,
    fault: &'static str,
    step: MutStep<'un, C>,
) -> PlanResult<NodeOpt<'un>> {
    let mut run = MutatorRun { ctx: ptr::from_mut(ctx), step, fault };
    map_node!(pg::mutate_query(n.as_ptr().cast(), mutator_run_cb::<C>, ptr::from_mut(&mut run).cast(), flags))
}
pub(super) fn short_mutate_with<'un, C>(
    n: NodeOpt<'un>,
    root: PlanRootOpt<'_>,
    ctx: &mut C,
    in_short_off: usize,
    step: MutStep<'un, C>,
) -> PlanResult<NodeOpt<'un>> {
    let ctx_ptr = ptr::from_mut(ctx);
    let in_short = ctx_ptr.wrapping_byte_add(in_short_off);
    let mut run = MutatorRun { ctx: ctx_ptr, step, fault: "" };
    map_node!(pg::short_mutate(
        n.as_ptr().cast(),
        mutator_run_cb::<C>,
        ptr::from_mut(&mut run).cast(),
        root.as_ptr().cast(),
        in_short.cast(),
    ))
}
