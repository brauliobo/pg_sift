use crate::pg::NodeOpt;
pub(crate) use crate::pg::opt_abi;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::nodes::PgNodeType;
use sift_pg_sys::pg as sys;
pub use sift_plan_ir::pb_consts::*;
pub mod backend;
mod callbacks;
pub mod card;
pub mod card_groups;
pub mod card_prune;
pub mod core;
pub mod cost;
pub mod cost_scan;
pub mod cost_share;
pub mod cte;
pub mod cte_alt;
pub mod cte_inline;
pub mod exports;
pub mod fuse;
pub mod gsets;
pub mod join_safety;
pub mod join_star;
pub mod misc;
pub mod misc_plan;
pub mod price;
pub mod price_bytes;
pub mod qual_fuse;
pub mod range;
pub mod range_win;
pub mod read;
pub mod read_plan;
pub mod refuse;
pub mod refuse_why;
pub mod rollup_markers;
pub mod rules;
pub mod rules_cte;
pub mod scope;
use crate::plan::cte::tree::{WalkCtrl, walk_expr, walk_query};
pub(crate) use crate::plan::host::pg::{
    append as pg_lappend, list1 as pg_list_make1, list2 as pg_list_make2, list3 as pg_list_make3,
};
use crate::plan::host::{client, pg};
use crate::plan::pb::backend::run;
use ::core::ffi::{CStr, c_char};
use ::core::ptr;
pub use backend::query::map_pb_tag as node_tag;
use sift_abi::{HostMemCtx, PgBitmapset, PgList, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
pub use sift_pg_base::pg::ast::{bms_iter, list_iter_int, list_iter_oid, list_iter_ptr};
pub fn pg_list_free(list: *mut PgList) -> Result<(), SiftError> {
    if !list.is_null() {
        pg::free_list(list.cast())?;
    }
    Ok(())
}
#[inline]
pub fn pg_pstrdup_c(p: *const c_char) -> Result<*mut c_char, SiftError> {
    if p.is_null() {
        return Ok(ptr::null_mut());
    }
    let s = unsafe { CStr::from_ptr(p) }.to_str().unwrap_or("");
    pg_pstrdup(s)
}
#[inline]
pub fn pg_mcxt_reset(cx: *mut HostMemCtx) -> Result<(), SiftError> {
    crate::plan::host::snapshot::bump_ast_memo_gen();
    pg::reset_context(cx.cast()).map(|_| ())
}
#[inline]
pub fn pg_mcxt_delete(cx: *mut HostMemCtx) -> Result<(), SiftError> {
    crate::plan::host::snapshot::bump_ast_memo_gen();
    pg::delete_context(cx.cast()).map(|_| ())
}
#[inline]
pub fn pg_palloc(sz: usize, zero: bool) -> Result<*mut sift_abi::PgNode, SiftError> {
    if zero { pg::alloc_zero(sz as u64) } else { pg::alloc(sz as u64) }
}
pub use sift_pg_base::guard::opt_cstr as cstr_opt;
pub(crate) type Expr<'a> = Option<PgRef<'a, sys::Node>>;
pub(crate) type RootOpt<'a> = Option<PgRef<'a, sys::PlannerInfo>>;
pub(crate) type RelOpt<'a> = Option<PgRef<'a, sys::RelOptInfo>>;
pub(crate) type PathOpt<'a> = Option<PgRef<'a, sys::Path>>;
pub(crate) type PlanOpt<'a> = Option<PgRef<'a, sys::Plan>>;
pub(crate) type StmtOpt<'a> = Option<PgRef<'a, sys::PlannedStmt>>;
struct PlannerCallback<'f, 'a, R> {
    visit: &'f mut dyn FnMut(Expr<'a>) -> Result<R, SiftError>,
}
fn walk_query_tree(
    node: *mut sift_abi::PgNode,
    flags: i32,
    visit: &mut impl FnMut(*mut sift_abi::PgNode, u64) -> Result<WalkCtrl, SiftError>,
) -> Result<bool, SiftError> {
    fn step(
        node: *mut sift_abi::PgNode,
        flags: i32,
        visit: &mut impl FnMut(*mut sift_abi::PgNode, u64) -> Result<WalkCtrl, SiftError>,
    ) -> Result<WalkCtrl, SiftError> {
        let tag = node_tag(node.cast_const());
        match visit(node, tag)? {
            WalkCtrl::Recurse if tag == PB_TAG_QUERY => {
                let hit = walk_query(node, flags as u64, false, &mut |child| step(child, flags, visit))?;
                Ok(if hit { WalkCtrl::Stop } else { WalkCtrl::Skip })
            }
            ctrl => Ok(ctrl),
        }
    }
    walk_expr(node, false, &mut |child| step(child, flags, visit))
}
fn pg_expr_walk<'a>(
    node: Expr<'a>,
    visit: &mut dyn FnMut(Expr<'a>) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    let raw = node.as_ptr().cast();
    if let Some(hit) = crate::plan::host::client::try_visit_expr_children(raw, false, |child| {
        visit(unsafe { PgRef::from_raw(child.cast()) })
    })? {
        return Ok(hit);
    }
    let mut ctx = PlannerCallback { visit };
    Ok(pg::walk_expr(raw, run::ap_pb_walk_tramp as *mut sift_abi::PgNode, (&raw mut ctx).cast())? != 0)
}
fn pg_query_walk<'a>(
    q: PgRef<'a, sys::Query>,
    flags: i32,
    visit: &mut dyn FnMut(Expr<'a>) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    let mut ctx = PlannerCallback { visit };
    Ok(pg::walk_query(q.as_ptr().cast(), run::ap_pb_walk_tramp as *mut sift_abi::PgNode, (&raw mut ctx).cast(), flags)?
        != 0)
}
fn pg_expr_mut<'a>(
    node: Expr<'a>,
    visit: &mut dyn FnMut(Expr<'a>) -> Result<Expr<'a>, SiftError>,
) -> Result<Expr<'a>, SiftError> {
    let mut ctx = PlannerCallback { visit };
    let out =
        pg::mutate_expr(node.as_ptr().cast(), run::ap_pb_mut_tramp as *mut sift_abi::PgNode, (&raw mut ctx).cast())?;
    Ok(unsafe { PgRef::from_raw(out.cast()) })
}
#[unsafe(no_mangle)]
pub static sift_vtbl_agg_plan_plan_pb: sift_pg_base::FnTable<8> = sift_pg_base::FnTable([
    (core::sift_agg_choose_workers as *const ::core::ffi::c_void).cast(),
    (core::sift_agg_cold_share as *const ::core::ffi::c_void).cast(),
    (core::sift_freg_add as *const ::core::ffi::c_void).cast(),
    (misc_plan::sift_has_agg_spec as *const ::core::ffi::c_void).cast(),
    (misc_plan::sift_is_agg_family_scan as *const ::core::ffi::c_void).cast(),
    (misc_plan::sift_is_agg_scan as *const ::core::ffi::c_void).cast(),
    (misc_plan::sift_is_agg_scan_excl_join_filter as *const ::core::ffi::c_void).cast(),
    (misc_plan::sift_is_scope_scan as *const ::core::ffi::c_void).cast(),
]);
pub fn list_len(list: *const sift_abi::PgNode) -> i32 {
    client::list_length(list.cast()) as i32
}
pub fn list_nth(list: *const sift_abi::PgNode, idx: i32) -> *mut sift_abi::PgNode {
    client::list_ptr(list.cast(), idx as i64).cast()
}
#[inline]
pub fn list_first(list: *const sift_abi::PgNode) -> *mut sift_abi::PgNode {
    list_nth(list, 0)
}
#[inline]
pub fn list_pair(list: NodeOpt<'_>) -> (*mut sift_abi::PgNode, *mut sift_abi::PgNode) {
    (list_nth(list.as_ptr(), 0), list_nth(list.as_ptr(), 1))
}
pub fn list_nth_int(list: *const PgList, idx: i32) -> i32 {
    client::list_int(list, idx as i64) as i32
}
pub fn list_nth_oid(list: *const PgList, idx: i32) -> u32 {
    client::list_oid(list, idx as i64) as u32
}
pub fn list_member_ptr(list: *const PgList, ptr: *const sift_abi::PgNode) -> bool {
    client::contains_ptr(list, ptr) != 0
}
pub fn bms_is_empty(bms: *const PgBitmapset) -> bool {
    bms.is_null()
}
pub fn bms_membership(bms: *const PgBitmapset) -> u64 {
    client::bitmap(bms).membership()
}
pub fn bms_is_member(x: i32, bms: *const PgBitmapset) -> bool {
    client::bitmap(bms).member(x)
}
pub fn pg_copy_object(node: *const sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::ast_copy(node.cast_mut())
}
pub fn pg_equal(x: *const sift_abi::PgNode, y: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    Ok(pg::ast_equal(x.cast_mut(), y.cast_mut())? != 0)
}
pub fn pg_pstrdup(s: &str) -> Result<*mut c_char, SiftError> {
    sift_pg_base::pg::gateway::pstrdup_checked(s)
}
pub fn pg_check_interrupts() -> Result<(), SiftError> {
    pg::ast_check_stack().map(|_| ())
}
#[inline]
pub(crate) fn switch_cx(cx: Option<PgRef<'_, HostMemCtx>>) -> sift_pg_base::pg::PgMcxtGuard {
    // SAFETY: `cx` is null or a live PostgreSQL memory context.
    unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx.as_ptr()) }
}
#[inline]
pub(crate) fn bms_members<'a>(bms: *const PgBitmapset) -> sift_pg_base::pg::ast::PgBmsIter<'a> {
    // SAFETY: `bms` is null or a live PostgreSQL `Bitmapset`.
    unsafe { bms_iter(bms.cast()) }
}
pub(crate) fn pg_copy_ref<'a, T>(node: Option<PgRef<'a, T>>) -> Result<Option<PgRef<'a, T>>, SiftError> {
    let copied = pg_copy_object(node.as_ptr().cast())?;
    // SAFETY: `pg_copy_object` returns null or a live copy of the same node type `T`.
    Ok(unsafe { PgRef::from_raw(copied.cast()) })
}
pub(crate) fn pg_lappend_ref<'a>(
    list: PgListRef<'a, sys::Node>,
    item: Option<PgRef<'a, sys::Node>>,
) -> Result<PgListRef<'a, sys::Node>, SiftError> {
    let next = pg_lappend(list.as_ptr().cast(), item.as_ptr().cast())?;
    // SAFETY: `pg_lappend` returns NIL or a live PG `List`.
    Ok(unsafe { PgListRef::from_raw(next.cast()) })
}
use crate::plan::consts::{
    F_FLOAT8_FLOAT4, F_FLOAT8_INT2, F_FLOAT8_INT4, F_FLOAT8_INT8, F_INT4_INT2, F_INT8_INT2, F_INT8_INT4,
    F_NUMERIC_INT2, F_NUMERIC_INT4, F_NUMERIC_INT8,
};
#[inline]
fn is_widening_int_cast(funcid: u64, include_float4: bool) -> bool {
    matches!(
        funcid,
        F_INT8_INT4
            | F_INT8_INT2
            | F_INT4_INT2
            | F_NUMERIC_INT2
            | F_NUMERIC_INT4
            | F_NUMERIC_INT8
            | F_FLOAT8_INT2
            | F_FLOAT8_INT4
            | F_FLOAT8_INT8
    ) || (include_float4 && funcid == F_FLOAT8_FLOAT4)
}

/// A planner node handle as the PostgreSQL type that its tag names.
pub(crate) fn typed<T: PgNodeType>(node: NodeOpt<'_>) -> Option<PgRef<'_, T>> {
    expr_ref(node).and_then(PgRef::cast)
}

/// A planner node handle as the PostgreSQL node it is.
pub(crate) fn expr_ref(node: NodeOpt<'_>) -> Expr<'_> {
    // SAFETY: `PgNode` is the ABI handle of a PostgreSQL node.
    unsafe { PgRef::from_raw(node.as_ptr().cast()) }
}

/// The folder's code of a node tag, for the tags that the bindings do not name.
pub(crate) fn tag_of<T: PgNodeType>(node: Option<PgRef<'_, T>>) -> u64 {
    node_tag(opt_abi(node).as_ptr())
}

/// A PostgreSQL planner struct that the crate also names by an opaque handle.
///
/// # Safety
/// `Handle` is the ABI handle of `Self`.
pub(crate) unsafe trait PlannerStruct {
    type Handle: PlannerHandle<Struct = Self>;
}
pub(crate) trait PlannerHandle {
    type Struct: PlannerStruct<Handle = Self>;
}
macro_rules! planner_structs {
    ($($handle:ident = $name:ident;)*) => {$(
        // SAFETY: the handle is the opaque name of this struct.
        unsafe impl PlannerStruct for sys::$name {
            type Handle = sift_abi::$handle;
        }
        impl PlannerHandle for sift_abi::$handle {
            type Struct = sys::$name;
        }
    )*};
}
planner_structs! {
    HostPlannerInfo = PlannerInfo;
    HostRelOptInfo = RelOptInfo;
    HostIndexOptInfo = IndexOptInfo;
}
/// The fields of what a planner handle names.
pub(crate) fn sys_ref<H: PlannerHandle>(handle: Option<PgRef<'_, H>>) -> Option<PgRef<'_, H::Struct>> {
    // SAFETY: `PlannerStruct` pairs the handle with its struct.
    unsafe { PgRef::from_raw(handle.as_ptr().cast()) }
}
/// The handle of a planner struct.
pub(crate) fn host_ref<S: PlannerStruct>(node: Option<PgRef<'_, S>>) -> Option<PgRef<'_, S::Handle>> {
    // SAFETY: `PlannerStruct` pairs the struct with its handle.
    unsafe { PgRef::from_raw(node.as_ptr().cast()) }
}

/// A planner node handle as the planner state; `None` when it is no `PlannerInfo`.
pub(crate) fn planner_root(node: NodeOpt<'_>) -> crate::pg::PlanRootOpt<'_> {
    host_ref(typed::<sys::PlannerInfo>(node))
}

/// The items of a node that is a list of nodes; empty for any other.
pub(crate) fn node_list(node: NodeOpt<'_>) -> PgListRef<'_, sys::Node> {
    expr_ref(node).and_then(|node| node.list()).unwrap_or_default()
}
