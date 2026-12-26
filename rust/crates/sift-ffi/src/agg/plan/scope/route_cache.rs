//! Scope route caching, clearing, and static explain reasons for
//! `agg::plan::scope::route_plan`, plus the C-ABI export `sift_agg_scope_route_free`.

use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use crate::agg::plan::bridge::pg_common::host_free_ptr;

/// C-ABI mirror of `SiftAggScopeRoute` (`src/agg/scope/route.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggScopeRoute {
    pub summary_oid: u32,
    pub ord: c_int,
    pub keys: *mut c_void,
    pub dim: c_int,
    pub joined: bool,
    pub once: bool,
    pub _pad0: [u8; 2],
    pub member_col: c_int,
    pub _pad1: c_int,
    pub share: f64,
    pub why: *const c_char,
    pub router: *const c_void,
    pub active_summary_oid: u32,
    pub active_ord: c_int,
    pub kept: i64,
    pub total: i64,
    pub next: *mut CSiftAggScopeRoute,
}

struct SharedRouteEntry {
    cx: usize,
    index: u32,
    summary_oid: u32,
    ord: i32,
    by_member: bool,
    snap: usize,
    keys: Vec<i64>,
    router: usize,
}

thread_local! {
    static SHARED_ROUTES: RefCell<Vec<SharedRouteEntry>> = const { RefCell::new(Vec::new()) };
}

/// Frees a linked list of `SiftAggScopeRoute` (`sift_agg_scope_route_free`).
///
/// # Safety
/// `r` must be null or a valid host-allocated `SiftAggScopeRoute` list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_route_free(mut r: *mut CSiftAggScopeRoute) {
    while !r.is_null() {
        // SAFETY: `r` is a valid `SiftAggScopeRoute*`.
        let next = unsafe { (*r).next };
        // SAFETY: `r` was allocated via `palloc` / `sift_host_alloc`.
        unsafe { host_free_ptr(r.cast()) };
        r = next;
    }
}

pub(crate) fn scope_route_cache_get(
    cx: usize,
    index: u32,
    summary_oid: u32,
    ord: i32,
    by_member: bool,
    snap: usize,
    keys: &[i64],
) -> Option<usize> {
    SHARED_ROUTES.with(|routes| {
        for e in routes.borrow().iter() {
            if e.cx == cx
                && e.index == index
                && e.summary_oid == summary_oid
                && e.ord == ord
                && e.by_member == by_member
                && e.snap == snap
                && e.keys.as_slice() == keys
            {
                return Some(e.router);
            }
        }
        None
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn scope_route_cache_put(
    cx: usize,
    index: u32,
    summary_oid: u32,
    ord: i32,
    by_member: bool,
    snap: usize,
    keys: &[i64],
    router: usize,
) -> bool {
    SHARED_ROUTES.with(|routes| {
        let mut routes = routes.borrow_mut();
        let had_cx = routes.iter().any(|e| e.cx == cx);
        routes.push(SharedRouteEntry {
            cx,
            index,
            summary_oid,
            ord,
            by_member,
            snap,
            keys: keys.to_vec(),
            router,
        });
        !had_cx
    })
}

pub(crate) fn scope_route_cache_clear_cx(cx: usize) {
    SHARED_ROUTES.with(|routes| {
        routes.borrow_mut().retain(|e| e.cx != cx);
    });
}

/// Clears runtime star-bound router pointers on a `SiftAggScopeRoute` chain.
///
/// # Safety
/// `head` must be null or a valid writable `CSiftAggScopeRoute` list.
pub(crate) unsafe fn scope_route_clear_star_list(head: *mut CSiftAggScopeRoute) -> bool {
    if head.is_null() {
        return false;
    }
    // SAFETY: `head` is valid.
    if !unsafe { (*head).keys }.is_null() {
        return false;
    }
    let mut cur = head;
    while !cur.is_null() {
        // SAFETY: `cur` is valid writable.
        unsafe {
            (*cur).router = ptr::null();
            (*cur).active_summary_oid = 0;
            (*cur).active_ord = 0;
            (*cur).kept = 0;
            (*cur).total = 0;
            cur = (*cur).next;
        }
    }
    true
}

pub(crate) fn scope_route_placed_msg(is_array_sublink: bool) -> *const c_char {
    if is_array_sublink {
        c"ARRAY(SELECT ..) over the scope relation is an InitPlan the planner runs before the scan, so this plan joins as written; the statement is also planned with IN (SELECT ..) in its place where the sub-select has no ORDER BY, LIMIT, DISTINCT or aggregate, and the cheaper plan runs (sift.explain_why of the IN form says why it is not read from the units)".as_ptr()
    } else {
        c"a sub-select over the scope relation is a plan of its own (NOT IN, OR, a scalar sub-select, a MATERIALIZED CTE, the select list): only a join, IN or EXISTS that PostgreSQL pulls up into the join is read from the units".as_ptr()
    }
}

pub(crate) fn scope_route_unread_msg(
    agg_scope: bool,
    enable_agg: bool,
    has_scan: bool,
    has_rls: bool,
) -> *const c_char {
    if !agg_scope {
        c"sift.agg_scope is off".as_ptr()
    } else if !enable_agg {
        c"sift.enable_agg is off".as_ptr()
    } else if !has_scan && has_rls {
        c"no SiftAgg scan is planned: row-level security is enabled on a relation of the statement"
            .as_ptr()
    } else {
        ptr::null()
    }
}
