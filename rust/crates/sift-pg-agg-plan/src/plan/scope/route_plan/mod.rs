use crate::pg::NodeOpt;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::executor::Explain;
use sift_pg_base::pg::exprs;
use sift_pg_sys::Node;
use sift_pg_sys::pg::{
    Append, CustomScan, Join, MergeAppend, Plan, PlannedStmt, RTEKind, RangeTblEntry, Scan, SubPlan, SubqueryScan,
};
#[cfg(feature = "host-pg")]
pub mod plan;
use crate::plan::abi::scope::CSiftScopeLeg;
use crate::plan::consts::OID_FLOAT8;
use crate::plan::scope::keys_cube::keys::route_members;
use crate::plan::scope::matching::pairs::member_equality;
use crate::plan::scope::options::{
    route_exact_cache_get_rs, route_exact_cache_put_rs, route_share_cache_get_rs, route_share_cache_put_rs,
};
use crate::plan::scope::periods::is_int_type;
use crate::plan::scope::pg::cat::tail;
use crate::plan::scope::pg::{cat, exec, nodes};
use crate::plan::scope::pg_leaf::{
    PG_LOCK_ACCESS_SHARE, PG_LOCK_NO_LOCK, cstr_to_pg, expr_eq, guc_snapshot, lappend, list_append_unique_oid,
    list_first, list_len, list_make1, list_member_oid, list_nth, list_oids, p2u, pg_alloc_typed, pg_free,
    scope_pg_call, strip_relabel, u2p,
};
use crate::plan::scope::route_cache::{
    CSiftAggScopeRoute, scope_route_cache_clear_cx, scope_route_cache_get, scope_route_cache_put,
    scope_route_clear_star_list, scope_route_placed_msg, scope_route_unread_msg,
};
use core::cell::Cell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::sorted::sort_dedup;
use sift_host::SiftError;
use sift_scope_plan::route_plan::{ROUTE_SHARE_MAX, RouteWhyCode, card_route_share, rank_and_combine_routes};
use sift_vec::scope_plan::route_engine::{
    combine_route_chain_shares, route_cand_insert_slot, route_price_join_share, route_why_text, routing_key_ok,
};
use std::ffi::CString;
const SIFT_AGG_SCOPE_ROUTES_MAX: usize = 8;
use crate::abi::consts::EXEC_FLAG_EXPLAIN_ONLY;
sift_pg_base::pg_backend_local! {
    static ROUTE_WHY: Cell<u8> = const { Cell::new(0) };
    static ROUTE_USED_JOIN_SHARE: Cell<bool> = const { Cell::new(false) };
}
fn route_why_ptr(code: u8) -> *const c_char {
    route_why_text(code).map_or(ptr::null(), CStr::as_ptr)
}
/* ---- Route keys & runtime (`agg_plan_scope_host.c`) ---- */
pub fn route_keys_eval(typid: u32, value: u64, stack: &mut [i64]) -> Result<(i32, *mut i64), SiftError> {
    let elem = nodes::type_element(u64::from(typid))? as u32;
    let base = if elem != 0 { elem } else { typid };
    if !is_int_type(base) {
        return Ok((-1, ptr::null_mut()));
    }
    if elem == 0 {
        if stack.is_empty() {
            return Err(SiftError::invariant("no space for a routing key"));
        }
        stack[0] = tail::integer_key(u64::from(typid), value)? as i64;
        return Ok((1, stack.as_mut_ptr()));
    }
    let r = tail::array_sort_keys(u64::from(elem), value, stack.as_mut_ptr().cast(), stack.len() as u64)?;
    let n = r.0 as i32;
    let keys = u2p::<i64>(r.1);
    if n <= 0 || keys.is_null() {
        return Ok((0, keys));
    }
    let dedup = sort_dedup(unsafe { crate::guard::opt_slice_mut(keys, n.max(0) as usize) }) as i32;
    Ok((dedup, keys))
}
pub unsafe extern "C" fn sift_agg_route_keys(
    typid: u32,
    value: u64,
    stack: *mut i64,
    capacity: c_int,
    out: *mut *mut i64,
) -> c_int {
    unsafe {
        scope_pg_call(-1, || {
            let sl = crate::guard::opt_slice_mut(stack, capacity.max(0) as usize);
            let (n, ptr) = route_keys_eval(typid, value, sl)?;
            sift_pg_base::guard::write_opt(out, ptr);
            Ok(n)
        })
    }
}
fn route_build_one(
    ops: *mut PgNode,
    index: *mut PgNode,
    summary_oid: u32,
    ord: i32,
    by_member: bool,
    keys: *const i64,
    n: i32,
    snap: *mut PgNode,
    cx: *mut PgNode,
) -> Result<u64, SiftError> {
    let summary = if summary_oid != 0 { cat::rel_misc_try_index_open(u64::from(summary_oid))? } else { index };
    let router = if summary.is_null() {
        0
    } else {
        exec::host_operation(
            exec::HostOperation::Store,
            ops,
            u64::from(by_member),
            [
                (index) as usize as u64,
                (summary) as usize as u64,
                ord as u64,
                (snap) as usize as u64,
                keys as usize as u64,
                n as u64,
                (cx) as usize as u64,
            ],
        )?[0]
    };
    if !summary.is_null() && summary != index {
        if router != 0 {
            let _ = exec::pgstat_count_index_scan(summary)?;
        }
        let _ = cat::index_close(summary, PG_LOCK_NO_LOCK)?;
    }
    Ok(router)
}
pub(crate) fn build_route(
    ops: &sift_abi::handles::SiftStoreOps,
    index: Option<&sift_abi::HostRel>,
    summary_oid: u32,
    ord: i32,
    keys: PgRef<'_, sift_pg_sys::pg::ExprState>,
    econtext: Option<PgRef<'_, sift_abi::PgExprContext>>,
    snap: Option<PgRef<'_, sift_abi::HostSnap>>,
    cx: sift_pg_base::pg::McxtRef<'_>,
) -> Result<*const c_void, SiftError> {
    let ev =
        exec::eval_switch(crate::pg::opt_abi(Some(keys)), econtext.map_or(ptr::null_mut(), |v| v.as_ptr().cast()))?;
    if ev.1 != 0 {
        return Ok(ptr::null());
    }
    let mut stack = [0i64; 64];
    let (n, k) = route_keys_eval(ev.2 as u32, ev.0, &mut stack)?;
    if n < 0 {
        return Ok(ptr::null());
    }
    let r = crate::pg::node_ptr(route_build_one(
        ops.as_ptr().cast(),
        index.map_or(ptr::null_mut(), |v| v.as_ptr().cast()),
        summary_oid,
        ord,
        false,
        k,
        n,
        snap.map_or(ptr::null_mut(), |v| v.as_ptr().cast()),
        cx.as_ptr().cast(),
    )?);
    if !k.is_null() && k != stack.as_mut_ptr() {
        pg_free(k.cast())?;
    }
    Ok(r.cast_const().cast())
}
pub extern "C" fn sift_rs_scope_route_cx_gone(cx: *mut c_void) {
    scope_route_cache_clear_cx(cx as usize);
}
fn shared_route_lookup(
    ops: NodeOpt<'_>,
    index: NodeOpt<'_>,
    r: &CSiftAggScopeRoute,
    by_member: bool,
    k: *const i64,
    n: i32,
    snap: NodeOpt<'_>,
    cx: NodeOpt<'_>,
) -> Result<u64, SiftError> {
    let idx_oid = tail::relation_info(index.as_ptr())?[0] as u32;
    let ks = unsafe { crate::guard::opt_slice(k, n.max(0) as usize) };
    if let Some(hit) = scope_route_cache_get(
        (cx.as_ptr() as usize as u64) as usize,
        idx_oid,
        r.summary_oid,
        r.ord,
        by_member,
        (snap.as_ptr() as usize as u64) as usize,
        ks,
    ) {
        return Ok(hit as u64);
    }
    let router = route_build_one(
        ops.as_ptr(),
        index.as_ptr(),
        r.summary_oid,
        r.ord,
        by_member,
        k,
        n,
        snap.as_ptr(),
        cx.as_ptr(),
    )?;
    if scope_route_cache_put(
        (cx.as_ptr() as usize as u64) as usize,
        idx_oid,
        r.summary_oid,
        r.ord,
        by_member,
        (snap.as_ptr() as usize as u64) as usize,
        ks,
        router as usize,
    ) {
        let _ = exec::route_callback(cx.as_ptr())?;
    }
    Ok(router)
}
fn route_combine_step(
    ops: NodeOpt<'_>,
    r: &mut CSiftAggScopeRoute,
    router: NodeOpt<'_>,
    cx: NodeOpt<'_>,
    combined: &mut *mut PgNode,
    winner: Option<&mut *const CSiftAggScopeRoute>,
) -> Result<(), SiftError> {
    r.router = router.as_ptr().cast_const().cast();
    if (*combined).is_null() {
        *combined = router.as_ptr();
        if let Some(w) = winner {
            *w = r;
        }
    } else if (exec::host_operation(exec::HostOperation::Store, ops.as_ptr(), 100, [])?[0] & 16) != 0 {
        *combined = crate::pg::node_ptr(
            exec::host_operation(
                exec::HostOperation::Store,
                ops.as_ptr(),
                2,
                [(*combined) as usize as u64, (router.as_ptr()) as usize as u64, (cx.as_ptr()) as usize as u64],
            )?[0],
        );
    }
    Ok(())
}
pub unsafe extern "C" fn sift_agg_scope_route_begin(spec: *mut c_void, ps: *mut c_void, eflags: c_int) {
    unsafe {
        scope_pg_call((), || {
            let sp = tail::spec_route_fields(PgRef::from_raw(spec.cast()))?;
            let head = u2p::<CSiftAggScopeRoute>(sp.0);
            if head.as_ref().is_none_or(|r| r.keys.is_null()) || (eflags & EXEC_FLAG_EXPLAIN_ONLY) != 0 {
                return Ok(());
            }
            let relid = sp.2 as u32;
            let is_table = (sp.2 >> 32) != 0;
            let ops = crate::plan::host::scope::summary::store_ops_require(u64::from(relid), u64::from(is_table))?;
            let index = cat::source_open(u64::from(relid), u64::from(is_table))?;
            let ps0 = exec::planstate_ps_exprcontext_fields(PgRef::from_raw(ps.cast()))?;
            let (mut combined, mut cur) = (core::ptr::null_mut::<PgNode>(), head);
            while !cur.is_null() {
                let r = &mut *cur;
                if !r.keys.is_null() {
                    let es = exec::init_expr(r.keys.cast(), ps.cast())?;
                    let ev = exec::eval_switch(PgRef::from_raw(es), ps0.0)?;
                    if ev.1 == 0 {
                        let mut stack = [0i64; 64];
                        let (n, k) = route_keys_eval(ev.2 as u32, ev.0, &mut stack)?;
                        if n >= 0 {
                            let router = crate::pg::node_ptr(shared_route_lookup(
                                PgRef::from_raw(ops),
                                PgRef::from_raw(index),
                                r,
                                false,
                                k,
                                n,
                                PgRef::from_raw(ps0.1),
                                PgRef::from_raw(ps0.2),
                            )?);
                            if !k.is_null() && k != stack.as_mut_ptr() {
                                pg_free(k.cast())?;
                            }
                            if !router.is_null() {
                                route_combine_step(
                                    PgRef::from_raw(ops),
                                    r,
                                    PgRef::from_raw(router),
                                    PgRef::from_raw(ps0.2),
                                    &mut *(&raw mut combined).cast(),
                                    None,
                                )?;
                            }
                        }
                    }
                }
                cur = r.next;
            }
            (*head).router = combined.cast_const().cast();
            if !combined.is_null() {
                let cnts = exec::host_operation(exec::HostOperation::Store, ops, 3, [(combined) as usize as u64])?;
                let route = &mut *head;
                route.kept = cnts[0] as i64;
                route.total = cnts[1] as i64;
            }
            let _ = cat::source_close(index, u64::from(is_table))?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_agg_scope_route_clear_star(spec: *mut c_void, sources: *mut c_void, nsources: c_int) {
    unsafe {
        scope_pg_call((), || {
            if spec.is_null() {
                return Ok(());
            }
            let sp = tail::spec_route_fields(PgRef::from_raw(spec.cast()))?;
            if !scope_route_clear_star_list(u2p(sp.0)) {
                return Ok(());
            }
            let rt = scope_router_inner(PgRef::from_raw(spec.cast_const().cast()))?;
            for k in 0..nsources {
                let _ = tail::scan_source_router(PgRef::from_raw(sources.cast()), 1, k as u64, PgRef::from_raw(rt))?;
            }
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_agg_scope_route_bind_star(
    spec: *mut c_void,
    sources: *mut c_void,
    nsources: c_int,
    star: *mut c_void,
    snap: *mut sift_abi::HostSnap,
    cx: *mut c_void,
) {
    unsafe {
        scope_pg_call((), || {
            if spec.is_null() {
                return Ok(());
            }
            let sp = tail::spec_route_fields(PgRef::from_raw(spec.cast()))?;
            let head = u2p::<CSiftAggScopeRoute>(sp.0);
            if head.as_ref().is_none_or(|r| !r.keys.is_null()) {
                return Ok(());
            }
            sift_agg_scope_route_clear_star(spec, sources, nsources);
            if star.is_null() || nsources != 1 {
                return Ok(());
            }
            let s0 = tail::scan_source_router(PgRef::from_raw(sources.cast()), 0, 0, None)?;
            let (index, ops) = (s0.1, s0.2);
            if index.is_null() || ops.is_null() {
                return Ok(());
            }
            let fl = exec::host_operation(exec::HostOperation::Store, ops, 100, [])?[0];
            if (fl & (1 | 4 | 8)) != (1 | 4 | 8) {
                return Ok(());
            }
            let (mut combined, mut winner) = (core::ptr::null_mut::<PgNode>(), ptr::null::<CSiftAggScopeRoute>());
            let mut cur = head;
            while !cur.is_null() {
                let r = &mut *cur;
                if r.keys.is_null() {
                    let dr = tail::star_dimension(PgRef::from_raw(star.cast()), r.dim as i32);
                    if dr.0 {
                        let router = crate::pg::node_ptr(shared_route_lookup(
                            PgRef::from_raw(ops),
                            PgRef::from_raw(index),
                            r,
                            true,
                            u2p(dr.1),
                            dr.2 as i32,
                            PgRef::from_raw(snap.cast()),
                            PgRef::from_raw(cx.cast()),
                        )?);
                        if !router.is_null() {
                            route_combine_step(
                                PgRef::from_raw(ops),
                                r,
                                PgRef::from_raw(router),
                                PgRef::from_raw(cx.cast()),
                                &mut *(&raw mut combined).cast(),
                                Some(&mut winner),
                            )?;
                        }
                    }
                }
                cur = r.next;
            }
            if !combined.is_null() {
                let route = &mut *head;
                route.router = combined.cast_const().cast();
                if !winner.is_null() && winner != head {
                    let winner = &*winner;
                    route.active_summary_oid = winner.summary_oid;
                    route.active_ord = winner.ord;
                }
                let cnts = exec::host_operation(exec::HostOperation::Store, ops, 3, [(combined) as usize as u64])?;
                let route = &mut *head;
                route.kept = cnts[0] as i64;
                route.total = cnts[1] as i64;
                let rt = scope_router_inner(PgRef::from_raw(spec.cast_const().cast()))?;
                let _ = tail::scan_source_router(PgRef::from_raw(sources.cast()), 1, 0, PgRef::from_raw(rt))?;
            }
            Ok(())
        })
    }
}
pub unsafe fn sift_agg_scope_routers_equal(a: NodeOpt<'_>, b: NodeOpt<'_>) -> bool {
    unsafe {
        scope_pg_call(false, || {
            let sa = tail::scan_source_router(a, 0, 0, None)?;
            let sb = tail::scan_source_router(b, 0, 0, None)?;
            if sa.0 == sb.0 {
                return Ok(true);
            }
            if sa.0.is_null() || sb.0.is_null() || sa.2.is_null() {
                return Ok(false);
            }
            let fl = exec::host_operation(exec::HostOperation::Store, sa.2, 100, [])?[0];
            Ok((fl & 32) != 0
                && exec::host_operation(
                    exec::HostOperation::Store,
                    sa.2,
                    4,
                    [(sa.0) as usize as u64, (sb.0) as usize as u64],
                )?[0]
                    != 0)
        })
    }
}
fn scope_router_inner(spec: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    let sp = tail::spec_route_fields(spec)?;
    if sp.1 != 0 {
        return Ok(crate::pg::node_ptr(sp.1));
    }
    if sp.0 != 0 {
        return Ok(unsafe { (*u2p::<CSiftAggScopeRoute>(sp.0)).router as *mut PgNode });
    }
    Ok(core::ptr::null_mut())
}
pub unsafe extern "C" fn sift_agg_scope_router(spec: *const c_void) -> *const c_void {
    unsafe { scope_pg_call(ptr::null(), || Ok(scope_router_inner(PgRef::from_raw(spec.cast()))?.cast_const().cast())) }
}
/// Shows which scope the route `rt` of the relation `indexoid` reads.
pub fn explain_route(rt: &CSiftAggScopeRoute, indexoid: u32, out: &impl Explain) -> Result<(), SiftError> {
    let analyze = out.analyze();
    if rt.keys.is_null() && (!analyze || rt.router.is_null()) {
        return Ok(());
    }
    let soid = if rt.active_summary_oid != 0 { rt.active_summary_oid } else { rt.summary_oid };
    let ord = if rt.active_summary_oid != 0 { rt.active_ord } else { rt.ord };
    let open_oid = if soid != 0 { soid } else { indexoid };
    let index = cat::index_open(u64::from(open_oid))?;
    // SAFETY: the names of the open index and of its scope end with a zero byte.
    let (rname, kname) = unsafe {
        (
            crate::guard::cstr_or_empty(u2p::<c_char>(tail::open_relation_name(index)?)),
            crate::guard::cstr_or_empty(crate::plan::host::scope::summary::spec_key_name(index, ord as u64)?),
        )
    };
    let label = CString::new(format!("{rname} ({kname})"));
    out.text(c"Scope Route", &label.map_err(|_| SiftError::invariant("a scope name holds a zero byte"))?)?;
    let _ = cat::index_close(index, PG_LOCK_ACCESS_SHARE)?;
    out.text(c"Scope Row Matching", if rt.once { c"Once per member" } else { c"Once per matching key and member" })?;
    if analyze && !rt.router.is_null() {
        out.integer(c"Scope Granules Kept", rt.kept.into())?;
        out.integer(c"Scope Granules Total", rt.total.into())?;
    }
    Ok(())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_extra_children(p: *const c_void) -> *mut c_void {
    let plan = unsafe { PgRef::<Plan>::from_raw(p.cast()) };
    plan.map_or(ptr::null_mut(), |plan| extra_plans(plan).as_ptr().cast())
}

fn reads_scope_cscan(cs: PgRef<'_, CustomScan>) -> Result<bool, SiftError> {
    let flags = crate::plan::host::inspect::scan_flags(cs.as_ptr().cast());
    let is_push = flags & 32 != 0;
    let is_sc = flags & 8 != 0;
    if is_push || flags & 4 != 0 {
        let private = cs.custom_private().map_or(ptr::null_mut(), |p| p.as_ptr().cast());
        let src = if is_push { crate::pg::node_ptr(list_first(p2u(private))?) } else { private };
        let spec = crate::plan::host::scope::summary::spec_unpack(src, ptr::null_mut())?;
        let sp = tail::spec_route_fields(unsafe { PgRef::from_raw(spec) })?;
        let ok = sp.0 != 0 && !unsafe { (*u2p::<CSiftAggScopeRoute>(sp.0)).keys }.is_null();
        let _ = crate::plan::host::scope::summary::free_spec(spec)?;
        return Ok(ok || is_sc);
    }
    Ok(is_sc)
}
fn collect_index_scope_rels(index: *mut PgNode, mut rels: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    let nspecs = crate::plan::host::scope::summary::spec_count(index)? as i32;
    let mut legs: [CSiftScopeLeg; 2] = sift_pg_base::zero::FromZeros::new_zeroed();
    for ord in 0..nspecs {
        let n = crate::plan::host::scope::summary::scope_legs(index, ord as u64, legs.as_mut_ptr().cast())? as i32;
        for leg in legs.iter().take(n.max(0) as usize) {
            rels = list_append_unique_oid(rels, leg.rel)?;
            if leg.via_rel != 0 {
                rels = list_append_unique_oid(rels, leg.via_rel)?;
            }
        }
    }
    Ok(rels)
}
fn extra_plans(plan: PgRef<'_, Plan>) -> PgListRef<'_, Node> {
    let node = plan.node();
    if let Some(cs) = node.cast::<CustomScan>() {
        return cs.custom_plans();
    }
    if let Some(ap) = node.cast::<Append>() {
        return ap.appendplans();
    }
    if let Some(ma) = node.cast::<MergeAppend>() {
        return ma.mergeplans();
    }
    nodes::bitmap_plans(plan)
}

fn walk_plans<'a, T>(
    seeds: impl IntoIterator<Item = PgRef<'a, Plan>>,
    mut visit: impl FnMut(PgRef<'a, Plan>) -> Result<Option<T>, SiftError>,
) -> Result<Option<T>, SiftError> {
    let mut stack: Vec<PgRef<'a, Plan>> = seeds.into_iter().collect();
    while let Some(plan) = stack.pop() {
        if let Some(hit) = visit(plan)? {
            return Ok(Some(hit));
        }
        if let Some(right) = plan.righttree() {
            stack.push(right);
        }
        if let Some(left) = plan.lefttree() {
            stack.push(left);
        }
        if let Some(scan) = plan.node().cast::<SubqueryScan>() {
            stack.extend(scan.subplan());
        } else {
            stack.extend(extra_plans(plan).of::<Plan>());
        }
    }
    Ok(None)
}

fn plan_scans_scope(statement: PgRef<'_, PlannedStmt>, rels: &[u32], root: PgRef<'_, Plan>) -> Result<bool, SiftError> {
    let rtable = statement.rtable();
    let rte_oid = |rti: u32| -> Option<u32> {
        rtable.get(rti.checked_sub(1)? as usize)?.cast::<RangeTblEntry>().map(PgRef::<RangeTblEntry>::relid)
    };
    Ok(walk_plans([root], |plan| {
        let node = plan.node();
        if let Some(scan) = node.cast::<Scan>()
            && scan.scanrelid() > 0
            && rte_oid(scan.scanrelid()).is_some_and(|oid| rels.contains(&oid))
        {
            return Ok(Some(()));
        }
        if let Some(cs) = node.cast::<CustomScan>() {
            let flags = crate::plan::host::inspect::scan_flags(cs.as_ptr().cast());
            if flags & 4 != 0 {
                let spec = crate::plan::host::scope::summary::spec_unpack(
                    cs.custom_private().map_or(ptr::null_mut(), |p| p.as_ptr().cast()),
                    core::ptr::null_mut(),
                )?;
                let sp = tail::spec_route_fields(unsafe { PgRef::from_raw(spec) })?;
                let is_tab = (sp.2 >> 32) != 0;
                let target_oid = if is_tab { sp.2 as u32 } else { tail::index_relation(sp.2 as u32 as u64)? as u32 };
                let _ = crate::plan::host::scope::summary::free_spec(spec)?;
                if rels.contains(&target_oid) {
                    return Ok(Some(()));
                }
            }
            if cs.custom_relids().iter().any(|r| rte_oid(r as u32).is_some_and(|oid| rels.contains(&oid))) {
                return Ok(Some(()));
            }
        }
        Ok(None)
    })?
    .is_some())
}

fn plan_has_lateral_scope(
    statement: PgRef<'_, PlannedStmt>,
    rels: &[u32],
    root: PgRef<'_, Plan>,
) -> Result<bool, SiftError> {
    let rtable = statement.rtable();
    Ok(walk_plans([root], |plan| {
        let Some(sq) = plan.node().cast::<SubqueryScan>() else { return Ok(None) };
        let rti = sq.scan().scanrelid();
        let lateral = rti > 0
            && rtable.get((rti - 1) as usize).and_then(PgRef::cast::<RangeTblEntry>).is_some_and(PgRef::lateral);
        if lateral
            && let Some(sub) = sq.subplan()
            && plan_scans_scope(statement, rels, sub)?
        {
            return Ok(Some(()));
        }
        Ok(None)
    })?
    .is_some())
}

fn find_sublink_type(root: PgRef<'_, Plan>, plan_id: i32) -> Result<Option<i32>, SiftError> {
    walk_plans([root], |plan| {
        let join_quals = plan.node().cast::<Join>().and_then(|join| join.joinqual().node());
        for list in [plan.init_plan().node(), plan.targetlist().node(), plan.qual().node(), join_quals] {
            let mut found = None;
            sift_pg_base::pg::tree::finds(list, false, &mut |node| {
                if let Some(sub) = node.cast::<SubPlan>().filter(|sub| sub.plan_id() == plan_id) {
                    found = Some(sub.sub_link_type().0 as i32);
                    return Ok(Some(true));
                }
                Ok(None)
            })?;
            if found.is_some() {
                return Ok(found);
            }
        }
        Ok(None)
    })
}

fn collect_statement_scope_rels(statement: PgRef<'_, PlannedStmt>) -> Result<Vec<u32>, SiftError> {
    let mut rels = core::ptr::null_mut::<PgNode>();
    for rte in statement.rtable().of::<RangeTblEntry>() {
        if rte.rtekind() != RTEKind::RTE_RELATION || rte.relkind() != b'r' as c_char {
            continue;
        }
        let oid = tail::relation_must_exist(u64::from(rte.relid()))?;
        let heap = cat::relation_open(oid)?;
        let ixs = crate::plan::host::scope::summary::scope_read_indexes(heap)? as usize as u64;
        for j_item in crate::plan::host::client::list_oids(crate::pg::u64_const(ixs)) {
            let ix = cat::index_open(u64::from(j_item))?;
            rels = collect_index_scope_rels(ix, rels.cast())?.cast();
            let _ = cat::index_close(ix, PG_LOCK_ACCESS_SHARE)?;
        }
        let _ = cat::relation_close(heap)?;
    }
    Ok(list_oids(rels as usize as u64).collect())
}

pub unsafe extern "C" fn sift_agg_scope_route_same(a: *const CSiftAggScopeRoute, b: *const CSiftAggScopeRoute) -> bool {
    unsafe {
        scope_pg_call(false, || {
            let (mut a, mut b) = (a, b);
            while !a.is_null() && !b.is_null() {
                let (ra, rb) = (&*a, &*b);
                if ra.summary_oid != rb.summary_oid
                    || ra.ord != rb.ord
                    || ra.once != rb.once
                    || ra.keys.is_null() != rb.keys.is_null()
                {
                    return Ok(false);
                }
                if !ra.keys.is_null()
                    && !exprs::equal(PgRef::<Node>::from_raw(ra.keys.cast()), PgRef::<Node>::from_raw(rb.keys.cast()))?
                {
                    return Ok(false);
                }
                a = ra.next;
                b = rb.next;
            }
            Ok(a.is_null() && b.is_null())
        })
    }
}

fn statement_has(statement: PgRef<'_, PlannedStmt>, what: i32) -> Result<bool, SiftError> {
    let seeds = statement.plan_tree().into_iter().chain(statement.subplans().of::<Plan>());
    Ok(walk_plans(seeds, |plan| {
        let Some(cs) = plan.node().cast::<CustomScan>() else { return Ok(None) };
        let hit = match what {
            0 => reads_scope_cscan(cs)?,
            1 => crate::plan::host::inspect::scan_flags(cs.as_ptr().cast()) & 8 != 0,
            _ => crate::plan::host::inspect::scan_flags(cs.as_ptr().cast()) & 2 != 0,
        };
        Ok(hit.then_some(()))
    })?
    .is_some())
}
/// Whether the statement reads a scope.
pub fn scope_planned(statement: PgRef<'_, PlannedStmt>) -> Result<bool, SiftError> {
    statement_has(statement, 0)
}
/// Whether a scan of the statement answers from a scope alone.
pub fn scope_scan_planned(statement: PgRef<'_, PlannedStmt>) -> Result<bool, SiftError> {
    statement_has(statement, 1)
}
/// Why no scope can answer where the statement reads the scope relation.
pub fn scope_placed(statement: PgRef<'_, PlannedStmt>) -> Result<Option<&'static CStr>, SiftError> {
    if tail::catalog_state()?.1 as u32 == 0 || scope_planned(statement)? {
        return Ok(None);
    }
    let rels = collect_statement_scope_rels(statement)?;
    let Some(plan_tree) = statement.plan_tree() else { return Ok(None) };
    if rels.is_empty() {
        return Ok(None);
    }
    if plan_has_lateral_scope(statement, &rels, plan_tree)? {
        return Ok(Some(c"a lateral (correlated) sub-select reads the scope relation"));
    }
    if plan_scans_scope(statement, &rels, plan_tree)? {
        return Ok(None);
    }
    let subplans = statement.subplans();
    for (i, sub) in subplans.indexed::<Plan>() {
        let id = (i + 1) as i32;
        if !plan_scans_scope(statement, &rels, sub)? {
            continue;
        }
        let mut st = find_sublink_type(plan_tree, id)?;
        for item in subplans.of::<Plan>() {
            if st.is_some() {
                break;
            }
            st = find_sublink_type(item, id)?;
        }
        return Ok(Some(scope_route_placed_msg(st == Some(sift_abi::pg::ARRAY_SUBLINK as i32))));
    }
    Ok(None)
}
fn relation_label(oid: u64) -> Result<String, SiftError> {
    let name = tail::relation_name_of(oid)?.cast::<c_char>();
    // SAFETY: the name of a relation is null or ends with a zero byte.
    Ok(unsafe { crate::guard::cstr_or_empty(name) }.to_owned())
}
/// Whether `index` holds a scope of another table of the statement than `table`.
fn joins_scope_of(index: u32, table: u64, relations: &[u64]) -> Result<bool, SiftError> {
    let open = cat::index_open(u64::from(index))?;
    let scoped = collect_index_scope_rels(open, ptr::null_mut())? as usize as u64;
    let _ = cat::index_close(open, PG_LOCK_ACCESS_SHARE)?;
    for &other in relations {
        if other != table && list_member_oid(scoped, other as u32)? {
            return Ok(true);
        }
    }
    Ok(false)
}
/// The first index of `heap` that holds a scope of another table of the statement.
fn index_with_scope_of(heap: *mut PgNode, table: u64, relations: &[u64]) -> Result<Option<u32>, SiftError> {
    let indexes = crate::plan::host::scope::summary::scope_read_indexes(heap)? as usize as u64;
    for index in list_oids(indexes) {
        if joins_scope_of(index, table, relations)? {
            return Ok(Some(index));
        }
    }
    Ok(None)
}
fn unread_why(
    statement: PgRef<'_, PlannedStmt>,
    table: u64,
    index: u32,
    relations: &[u64],
) -> Result<*const c_char, SiftError> {
    let settings = guc_snapshot()?.0;
    let scanned = statement_has(statement, 2)?;
    let mut secured = false;
    for &relation in relations.iter().filter(|_| !scanned) {
        secured |= nodes::relid_has_rls(relation)? != 0;
    }
    let why = scope_route_unread_msg((settings & 1) != 0, (settings & 2) != 0, scanned, secured);
    if !why.is_null() {
        return Ok(why);
    }
    let table = relation_label(table)?;
    let text = if scanned {
        let index = relation_label(u64::from(index))?;
        format!(
            "the SiftAgg scan of \"{table}\" does not take its join to the scope relation of index {index} as a scope read"
        )
    } else {
        format!(
            "no SiftAgg scan of \"{table}\" is planned, so its join to the scope relation runs as written (the arms index and single say why the scan is not planned)"
        )
    };
    Ok(cstr_to_pg(&text)?.cast_const())
}
/// Why the statement does not read a scope that one of its indexes holds; null when there is nothing to say.
pub fn scope_unread(statement: PgRef<'_, PlannedStmt>) -> Result<*const c_char, SiftError> {
    if tail::catalog_state()?.1 as u32 == 0 || scope_planned(statement)? {
        return Ok(ptr::null());
    }
    let (mut relations, mut tables) = (Vec::new(), Vec::new());
    for entry in statement.rtable().of::<RangeTblEntry>() {
        if entry.rtekind() == RTEKind::RTE_RELATION {
            relations.push(u64::from(entry.relid()));
            if entry.relkind() as u8 == b'r' {
                tables.push(u64::from(entry.relid()));
            }
        }
    }
    for table in tables {
        let heap = cat::relation_open(tail::relation_must_exist(table)?)?;
        let index = index_with_scope_of(heap, table, &relations)?;
        let why = index.map(|index| unread_why(statement, table, index, &relations)).transpose()?;
        let _ = cat::relation_close(heap)?;
        if let Some(why) = why {
            return Ok(why);
        }
    }
    Ok(ptr::null())
}
