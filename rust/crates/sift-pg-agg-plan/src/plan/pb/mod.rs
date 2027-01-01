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
pub mod leaf;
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
use crate::plan::host::client;
use crate::plan::host::pg;
pub(crate) use crate::plan::host::pg::{
    append as pg_lappend, list1 as pg_list_make1, list2 as pg_list_make2, list3 as pg_list_make3,
};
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
#[inline]
pub fn pg_pfree<T>(p: *mut T) -> Result<(), SiftError> {
    if !p.is_null() {
        pg::free(p.cast())?;
    }
    Ok(())
}
pub use sift_pg_base::guard::opt_cstr as cstr_opt;
struct PlannerWalkContext<'a> {
    f: &'a mut dyn FnMut(*mut sift_abi::PgNode) -> Result<bool, SiftError>,
}
struct MutCtx<'a> {
    f: &'a mut dyn FnMut(*mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError>,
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
pub fn pg_expr_walk(
    node: *mut sift_abi::PgNode,
    f: &mut dyn FnMut(*mut sift_abi::PgNode) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    if let Some(hit) = crate::plan::host::client::try_visit_expr_children(node, false, |c| f(c))? {
        return Ok(hit);
    }
    let mut ctx = PlannerWalkContext { f };
    Ok(pg::walk_expr(node, run::ap_pb_walk_tramp as *mut sift_abi::PgNode, (&raw mut ctx).cast())? != 0)
}
pub fn pg_query_walk(
    q: *mut sift_abi::PgNode,
    flags: i32,
    f: &mut dyn FnMut(*mut sift_abi::PgNode) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    let mut ctx = PlannerWalkContext { f };
    Ok(pg::walk_query(q, run::ap_pb_walk_tramp as *mut sift_abi::PgNode, (&raw mut ctx).cast(), flags)? != 0)
}
pub fn pg_expr_mut(
    node: *mut sift_abi::PgNode,
    f: &mut dyn FnMut(*mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError>,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut ctx = MutCtx { f };
    pg::mutate_expr(node, run::ap_pb_mut_tramp as *mut sift_abi::PgNode, (&raw mut ctx).cast())
}
pub unsafe fn sift_rs_pb_walk_step(
    ctx: *mut sift_abi::PgNode,
    node: *mut sift_abi::PgNode,
    stop_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let w = unsafe { &mut *ctx.cast::<PlannerWalkContext<'_>>() };
    let stop = (w.f)(node)?;
    *stop_out = stop;
    Ok(())
}
pub unsafe fn sift_rs_pb_mut_step(
    ctx: *mut sift_abi::PgNode,
    node: *mut sift_abi::PgNode,
    out: &mut *mut sift_abi::PgNode,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let m = &mut *ctx.cast::<MutCtx<'_>>();
        let res = (m.f)(node)?;
        *out = res;
        Ok(())
    }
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
pub fn list_pair(list: *const sift_abi::PgNode) -> (*mut sift_abi::PgNode, *mut sift_abi::PgNode) {
    (list_nth(list, 0), list_nth(list, 1))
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
pub(crate) fn switch_cx(cx: Option<sift_pg_base::pg::borrow::PgRef<'_, HostMemCtx>>) -> sift_pg_base::pg::PgMcxtGuard {
    // SAFETY: `cx` is null or a live PostgreSQL memory context.
    unsafe { sift_pg_base::pg::PgMcxtGuard::switch(opt_ptr(cx)) }
}
#[inline]
pub(crate) fn bms_members<'a>(bms: *const PgBitmapset) -> sift_pg_base::pg::ast::PgBmsIter<'a> {
    // SAFETY: `bms` is null or a live PostgreSQL `Bitmapset`.
    unsafe { bms_iter(bms.cast()) }
}
#[inline]
pub(crate) fn opt_ptr<T>(r: Option<sift_pg_base::pg::borrow::PgRef<'_, T>>) -> *mut T {
    r.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr)
}
#[inline]
pub(crate) fn opt_abi<'a, T>(
    r: Option<sift_pg_base::pg::borrow::PgRef<'a, T>>,
) -> Option<sift_pg_base::pg::borrow::PgRef<'a, sift_abi::PgNode>> {
    // SAFETY: `r` is null or a live PostgreSQL/planner object; `PgNode` is an opaque node handle.
    r.and_then(|r| unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(r.as_ptr().cast()) })
}
pub(crate) fn pg_copy_ref<'a, T>(
    node: Option<sift_pg_base::pg::borrow::PgRef<'a, T>>,
) -> Result<Option<sift_pg_base::pg::borrow::PgRef<'a, T>>, SiftError> {
    let copied = pg_copy_object(opt_ptr(node).cast())?;
    // SAFETY: `pg_copy_object` returns null or a live copy of the same node type `T`.
    Ok(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(copied.cast()) })
}
pub(crate) fn pg_lappend_ref<'a>(
    list: sift_pg_base::pg::borrow::PgListRef<'a, sift_pg_sys::pg::Node>,
    item: Option<sift_pg_base::pg::borrow::PgRef<'a, sift_pg_sys::pg::Node>>,
) -> Result<sift_pg_base::pg::borrow::PgListRef<'a, sift_pg_sys::pg::Node>, SiftError> {
    let next = pg_lappend(list.as_ptr().cast(), opt_ptr(item).cast())?;
    // SAFETY: `pg_lappend` returns NIL or a live PG `List`.
    Ok(unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(next.cast()) })
}
pub(crate) fn pg_expr_walk_ref<'a>(
    node: Option<sift_pg_base::pg::borrow::PgRef<'a, sift_pg_sys::pg::Node>>,
    f: &mut dyn FnMut(Option<sift_pg_base::pg::borrow::PgRef<'a, sift_pg_sys::pg::Node>>) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    pg_expr_walk(opt_ptr(node).cast(), &mut |child| {
        // SAFETY: `child` is null or a live PG node passed by `pg_expr_walk`.
        f(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(child.cast()) })
    })
}
pub(crate) fn pg_expr_mut_ref<'a>(
    node: Option<sift_pg_base::pg::borrow::PgRef<'a, sift_pg_sys::pg::Node>>,
    f: &mut dyn FnMut(
        Option<sift_pg_base::pg::borrow::PgRef<'a, sift_pg_sys::pg::Node>>,
    ) -> Result<Option<sift_pg_base::pg::borrow::PgRef<'a, sift_pg_sys::pg::Node>>, SiftError>,
) -> Result<Option<sift_pg_base::pg::borrow::PgRef<'a, sift_pg_sys::pg::Node>>, SiftError> {
    // SAFETY: `child` and `out` are null or live PG nodes passed through `pg_expr_mut`.
    unsafe {
        let out = pg_expr_mut(opt_ptr(node).cast(), &mut |child| {
            Ok(opt_ptr(f(sift_pg_base::pg::borrow::PgRef::from_raw(child.cast()))?).cast())
        })?;
        Ok(sift_pg_base::pg::borrow::PgRef::from_raw(out.cast()))
    }
}
pub(crate) fn pg_query_walk_ref<'a>(
    q: sift_pg_base::pg::borrow::PgRef<'a, sift_pg_sys::pg::Query>,
    flags: i32,
    f: &mut dyn FnMut(Option<sift_pg_base::pg::borrow::PgRef<'a, sift_pg_sys::pg::Node>>) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    pg_query_walk(q.as_ptr().cast(), flags, &mut |child| {
        // SAFETY: `child` is null or a live PG node passed by `pg_query_walk`.
        f(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(child.cast()) })
    })
}
