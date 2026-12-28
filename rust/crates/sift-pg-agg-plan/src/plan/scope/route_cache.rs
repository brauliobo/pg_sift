use crate::plan::bridge::support::host_free_ptr;
use core::cell::RefCell;
use core::ffi::c_char;
use core::ptr;
pub use sift_pg_agg_exec::shared::plan::scope_route_cache::CSiftAggScopeRoute;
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
sift_pg_base::pg_backend_local! {
    static SHARED_ROUTES: RefCell<Vec<SharedRouteEntry>> = const { RefCell::new(Vec::new()) };
}
pub unsafe extern "C" fn sift_agg_scope_route_free(mut r: *mut CSiftAggScopeRoute) {
    unsafe {
        while !r.is_null() {
            let next = (*r).next;
            host_free_ptr(r);
            r = next;
        }
    }
}
pub fn scope_route_cache_get(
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
#[derive(Debug)]
pub struct ScopeRouteCachePutArgs<'a0> {
    pub cx: usize,
    pub index: u32,
    pub summary_oid: u32,
    pub ord: i32,
    pub by_member: bool,
    pub snap: usize,
    pub keys: &'a0 [i64],
    pub router: usize,
}
pub fn scope_route_cache_put(
    ScopeRouteCachePutArgs {
        cx,
        index,
        summary_oid,
        ord,
        by_member,
        snap,
        keys,
        router,
    }: ScopeRouteCachePutArgs<'_>,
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
pub fn scope_route_cache_clear_cx(cx: usize) {
    SHARED_ROUTES.with(|routes| {
        routes.borrow_mut().retain(|e| e.cx != cx);
    });
}
pub unsafe fn scope_route_clear_star_list(head: *mut CSiftAggScopeRoute) -> bool {
    unsafe {
        if head.is_null() || !(*head).keys.is_null() {
            return false;
        }
        let mut cur = head;
        while !cur.is_null() {
            (*cur).router = ptr::null();
            (*cur).active_summary_oid = 0;
            (*cur).active_ord = 0;
            (*cur).kept = 0;
            (*cur).total = 0;
            cur = (*cur).next;
        }
        true
    }
}
pub fn scope_route_placed_msg(is_array_sublink: bool) -> *const c_char {
    if is_array_sublink {
        c"ARRAY(SELECT ..) over the scope relation is an InitPlan the planner runs before the scan, so this plan joins as written; the statement is also planned with IN (SELECT ..) in its place where the sub-select has no ORDER BY, LIMIT, DISTINCT or aggregate, and the cheaper plan runs (sift.explain_why of the IN form says why it is not read from the units)".as_ptr()
    } else {
        c"a sub-select over the scope relation is a plan of its own (NOT IN, OR, a scalar sub-select, a MATERIALIZED CTE, the select list): only a join, IN or EXISTS that PostgreSQL pulls up into the join is read from the units".as_ptr()
    }
}
pub fn scope_route_unread_msg(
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
