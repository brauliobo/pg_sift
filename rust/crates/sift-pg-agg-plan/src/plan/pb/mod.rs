use crate::pg::NodeOpt;
pub(crate) use crate::pg::opt_abi;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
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
#[inline]
pub fn pg_pfree<T>(p: *mut T) -> Result<(), SiftError> {
    if !p.is_null() {
        pg::free(p.cast())?;
    }
    Ok(())
}
pub use sift_pg_base::guard::opt_cstr as cstr_opt;
type Expr<'a> = Option<PgRef<'a, sys::Node>>;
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

fn rel_ref(rel: crate::pg::PlanRelOpt<'_>) -> Option<PgRef<'_, sys::RelOptInfo>> {
    // SAFETY: HostRelOptInfo is the ABI handle of the planner's RelOptInfo.
    unsafe { PgRef::from_raw(rel.as_ptr().cast()) }
}

fn index_ref(index: crate::pg::PlanIndexOpt<'_>) -> Option<PgRef<'_, sys::IndexOptInfo>> {
    // SAFETY: HostIndexOptInfo is the ABI handle of the planner's IndexOptInfo.
    unsafe { PgRef::from_raw(index.as_ptr().cast()) }
}
