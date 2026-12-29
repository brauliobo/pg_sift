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
use crate::plan::host::pg;
use crate::plan::pb::backend::run;
use ::core::ffi::{CStr, c_char};
use ::core::ptr;
use sift_abi::{HostMemCtx, PgBitmapset, PgList, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
pub const TAG_OTHER: u64 = 0;
pub const PB_TAG_SAOP: u64 = 6;
pub const PB_TAG_BOOLEXPR: u64 = 8;
pub const PB_TAG_RELABEL: u64 = 10;
pub const PB_TAG_AGGREF: u64 = 11;
pub const PB_TAG_GROUPINGFUNC: u64 = 12;
pub const PB_TAG_SUBPLAN: u64 = 15;
pub const PB_TAG_PHV: u64 = 16;
pub const TAG_SUBSCR: u64 = 17;
pub const PB_TAG_NULLIF: u64 = 19;
pub const PB_TAG_QUERY: u64 = 20;
pub const PB_TAG_RTE: u64 = 21;
pub const PB_TAG_JOINEXPR: u64 = 22;
pub const PB_TAG_FROMEXPR: u64 = 23;
pub const TAG_RINFO: u64 = 24;
pub const PB_TAG_LIST: u64 = 25;
pub const TAG_EXECUTESTMT: u64 = 27;
pub const PB_TAG_PROJ_PATH: u64 = 30;
pub const TAG_GATHER_PATH: u64 = 31;
pub const PB_TAG_GATHER_MERGE_PATH: u64 = 32;
pub const PB_TAG_CUSTOM_PATH: u64 = 33;
pub const PB_TAG_INDEX_PATH: u64 = 34;
pub const PB_TAG_BITMAP_HEAP_PATH: u64 = 35;
pub const PB_TAG_LIMIT_PATH: u64 = 36;
pub const TAG_SUBQUERY_PATH: u64 = 37;
pub const PB_TAG_SORT_PATH: u64 = 38;
pub const PB_TAG_INCSORT_PATH: u64 = 39;
pub const PB_TAG_MEMOIZE_PATH: u64 = 40;
pub const PB_TAG_AGG_PATH: u64 = 41;
pub const TAG_UNIQUE_PATH: u64 = 42;
pub const PB_TAG_NEST_PATH: u64 = 43;
pub const PB_TAG_MERGE_PATH: u64 = 44;
pub const PB_TAG_HASH_PATH: u64 = 45;
pub const TAG_MATERIAL_PATH: u64 = 46;
pub const PB_TAG_CUSTOM_SCAN: u64 = 50;
pub const PB_TAG_SUBQUERY_SCAN: u64 = 51;
pub const PB_TAG_APPEND: u64 = 52;
pub const PB_TAG_MERGE_APPEND: u64 = 53;
pub const TAG_BITMAP_AND: u64 = 54;
pub const TAG_BITMAP_OR: u64 = 55;
pub const PB_TAG_INDEX_SCAN: u64 = 56;
pub const PB_TAG_INDEX_ONLY_SCAN: u64 = 57;
pub const TAG_BITMAP_INDEX_SCAN: u64 = 58;
pub const PB_TAG_BITMAP_HEAP_SCAN: u64 = 59;
pub const TAG_CTE_SCAN: u64 = 60;
pub const TAG_FUNCTION_SCAN: u64 = 61;
pub const PB_TAG_NESTLOOP: u64 = 62;
pub const TAG_HASHJOIN: u64 = 63;
pub const TAG_MERGEJOIN: u64 = 64;
pub const PB_TAG_AGG: u64 = 65;
pub const TAG_GROUP: u64 = 66;
pub const PB_TAG_SORT: u64 = 67;
pub const TAG_INCSORT: u64 = 68;
pub const PB_TAG_LIMIT: u64 = 69;
pub const TAG_RESULT: u64 = 70;
pub const TAG_WINDOWAGG: u64 = 71;
pub const TAG_PROJECTSET: u64 = 72;
pub const PB_TAG_UNIQUE: u64 = 73;
pub const PB_TAG_MATERIAL: u64 = 74;
pub const TAG_GATHER: u64 = 75;
pub const TAG_GATHER_MERGE: u64 = 76;
pub const TAG_MEMOIZE: u64 = 77;
pub const PB_TAG_HASH: u64 = 78;
pub const PB_TAG_SEQ_SCAN: u64 = 79;
use crate::plan::cte::tree::{WalkCtrl, walk_expr, walk_query};
use crate::plan::host::client;
pub use backend::query::map_pb_tag as node_tag;
pub fn list_len(list: *const sift_abi::PgNode) -> i32 {
    client::list_length(list.cast()) as i32
}
pub fn list_nth(list: *const sift_abi::PgNode, idx: i32) -> *mut sift_abi::PgNode {
    (client::list_ptr(list.cast(), idx as i64).cast::<::core::ffi::c_void>()).cast()
}
pub fn list_nth_int(list: *const PgList, idx: i32) -> i32 {
    client::list_int(list, idx as i64) as i32
}
pub fn list_nth_oid(list: *const PgList, idx: i32) -> u32 {
    client::list_oid(list, idx as i64) as u32
}
pub fn list_member_ptr(list: *const PgList, ptr: *const sift_abi::PgNode) -> bool {
    client::contains_ptr(list, ptr.cast_mut()) != 0
}
pub fn list_member_int(list: *const PgList, v: i32) -> bool {
    client::contains_int(list, v as i64) != 0
}
pub fn bms_next_member(bms: *const PgBitmapset, prev: i32) -> i32 {
    if bms.is_null() {
        return -2;
    }
    client::bitmap(bms).next(prev)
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
pub(crate) use crate::plan::host::pg::{
    append as pg_lappend, list1 as pg_list_make1, list2 as pg_list_make2, list3 as pg_list_make3,
};
pub fn pg_list_free(list: *mut PgList) -> Result<(), SiftError> {
    if !list.is_null() {
        pg::free_list(list.cast())?;
    }
    Ok(())
}
pub fn pg_copy_object(node: *const sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::ast_copy(node.cast_mut())
}
pub fn pg_equal(x: *const sift_abi::PgNode, y: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    Ok(pg::ast_equal(x.cast_mut(), y.cast_mut())? != 0)
}
pub fn pg_pstrdup(s: &str) -> Result<*mut c_char, SiftError> {
    Ok(pg::duplicate_n(s.as_ptr().cast_mut().cast(), s.len() as u64)?.cast())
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
pub fn pg_mcxt_switch(cx: *mut HostMemCtx) -> Result<*mut HostMemCtx, SiftError> {
    Ok(pg::switch(cx.cast()).cast())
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
    if zero {
        pg::alloc_zero(sz as u64)
    } else {
        pg::alloc(sz as u64)
    }
}
#[inline]
pub fn pg_pfree<T>(p: *mut T) -> Result<(), SiftError> {
    if !p.is_null() {
        pg::free(p.cast())?;
    }
    Ok(())
}
#[inline]
pub fn pg_check_interrupts() -> Result<(), SiftError> {
    pg::ast_check_stack().map(|_| ())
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
        n: *mut ::core::ffi::c_void,
        flags: i32,
        visit: &mut impl FnMut(*mut sift_abi::PgNode, u64) -> Result<WalkCtrl, SiftError>,
    ) -> Result<WalkCtrl, SiftError> {
        let node = n;
        let tag = node_tag(node.cast_const().cast());
        match visit(node.cast(), tag)? {
            WalkCtrl::Recurse if tag == PB_TAG_QUERY => {
                let hit = walk_query(n.cast(), flags as u64, false, &mut |child| {
                    step(child as usize as *mut ::core::ffi::c_void, flags, visit)
                })?;
                Ok(if hit { WalkCtrl::Stop } else { WalkCtrl::Skip })
            }
            ctrl => Ok(ctrl),
        }
    }
    walk_expr((node) as usize as u64, false, &mut |child| {
        step(child as usize as *mut ::core::ffi::c_void, flags, visit)
    })
}
pub fn pg_expr_walk(
    node: *mut sift_abi::PgNode,
    f: &mut dyn FnMut(*mut sift_abi::PgNode) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    if let Some(hit) = crate::plan::host::client::try_visit_expr_children(node, false, |c| f(c))? {
        return Ok(hit);
    }
    let mut ctx = PlannerWalkContext { f };
    Ok(pg::walk_expr(
        node,
        run::ap_pb_walk_tramp as *mut sift_abi::PgNode,
        (&raw mut ctx).cast(),
    )? != 0)
}
pub fn pg_query_walk(
    q: *mut sift_abi::PgNode,
    flags: i32,
    f: &mut dyn FnMut(*mut sift_abi::PgNode) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    let mut ctx = PlannerWalkContext { f };
    Ok(pg::walk_query(
        q,
        run::ap_pb_walk_tramp as *mut sift_abi::PgNode,
        (&raw mut ctx).cast(),
        flags,
    )? != 0)
}
pub fn pg_expr_mut(
    node: *mut sift_abi::PgNode,
    f: &mut dyn FnMut(*mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError>,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut ctx = MutCtx { f };
    pg::mutate_expr(
        node,
        run::ap_pb_mut_tramp as *mut sift_abi::PgNode,
        (&raw mut ctx).cast(),
    )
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
pub static sift_vtbl_agg_plan_plan_pb: sift_pg_base::FnTable<9> = sift_pg_base::FnTable([
    (core::sift_agg_choose_workers as *const ::core::ffi::c_void).cast(),
    (core::sift_agg_cold_share as *const ::core::ffi::c_void).cast(),
    (core::sift_freg_add as *const ::core::ffi::c_void).cast(),
    (misc_plan::sift_has_agg_spec as *const ::core::ffi::c_void).cast(),
    (misc_plan::sift_is_agg_family_scan as *const ::core::ffi::c_void).cast(),
    (misc_plan::sift_is_agg_path as *const ::core::ffi::c_void).cast(),
    (misc_plan::sift_is_agg_scan as *const ::core::ffi::c_void).cast(),
    (misc_plan::sift_is_agg_scan_excl_join_filter as *const ::core::ffi::c_void).cast(),
    (misc_plan::sift_is_scope_scan as *const ::core::ffi::c_void).cast(),
]);
