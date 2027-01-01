use crate::pg::NodeOpt;
use crate::plan::host::invoke;
use sift_abi::PgNode;
use sift_pg_agg_exec::abi::win_topn::{CSiftAggScanSrc, CSiftStoreOps};
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::explain::Explain;
use sift_pg_base::pg::exprs;
use sift_pg_base::pg::{IndexRel, OpenRel};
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
use crate::plan::scope::pg::{exec, nodes, store};
use crate::plan::scope::pg_leaf::{
    PG_LOCK_ACCESS_SHARE, expr_eq, guc_snapshot, lappend, list_first, list_len, list_make1, list_nth, p2u,
    scope_pg_call, strip_relabel, u2p,
};
use crate::plan::scope::route_cache::{
    CSiftAggScopeRoute, scope_route_cache_clear_cx, scope_route_cache_get, scope_route_cache_put,
    scope_route_clear_star_list, scope_route_placed_msg, scope_route_unread_msg,
};
use core::cell::Cell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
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
fn route_keys_eval(typid: u32, value: u64) -> Result<Option<sift_host::StackVec<i64, 64>>, SiftError> {
    let elem = nodes::type_element(u64::from(typid))? as u32;
    if !is_int_type(if elem == 0 { typid } else { elem }) {
        return Ok(None);
    }
    if elem == 0 {
        let key = tail::integer_key(u64::from(typid), value)? as i64;
        return Ok(Some(sift_host::StackVec::from_slice(&[key])));
    }
    tail::array_sort_keys(u64::from(elem), value).map(Some)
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
            if is_int_type(typid) && (capacity <= 0 || stack.is_null()) {
                return Err(SiftError::invariant("no space for a routing key"));
            }
            let Some(keys) = route_keys_eval(typid, value)? else {
                sift_pg_base::guard::write_opt(out, ptr::null_mut());
                return Ok(-1);
            };
            let dst = if keys.len() <= capacity.max(0) as usize && !stack.is_null() {
                stack
            } else if keys.is_empty() {
                ptr::null_mut()
            } else {
                sift_pg_base::pg::mem::alloc_typed(keys.len(), false)?
            };
            sift_pg_base::guard::copy_opt(keys.as_ptr(), dst, keys.len());
            sift_pg_base::guard::write_opt(out, dst);
            Ok(keys.len() as i32)
        })
    }
}
fn route_build_one<'cx>(
    ops: Option<&CSiftStoreOps>,
    index: Option<&sift_abi::HostRel>,
    summary_oid: u32,
    ord: i32,
    by_member: bool,
    keys: &[i64],
    snap: Option<&sift_abi::HostSnap>,
    cx: sift_pg_base::pg::McxtRef<'cx>,
) -> Result<store::Router<'cx>, SiftError> {
    let opened = if summary_oid == 0 {
        None
    } else {
        let Some(rel) = OpenRel::<IndexRel>::existing(summary_oid, PG_LOCK_ACCESS_SHARE)? else { return Ok(None) };
        Some(rel.locked_to_commit())
    };
    let Some(summary) = opened.as_ref().map(|r| &***r).or(index) else { return Ok(None) };
    let router = store::build_router(ops, by_member, index, summary, ord, snap, keys, cx)?;
    if !index.is_some_and(|i| ptr::eq(i, summary)) && router.is_some() {
        crate::plan::host::inlines::pgstat_count_index_scan(summary.as_ptr().cast())?;
    }
    Ok(router)
}
pub(crate) fn build_route<'cx>(
    ops: &CSiftStoreOps,
    index: Option<&sift_abi::HostRel>,
    summary_oid: u32,
    ord: i32,
    keys: PgRef<'_, sift_pg_sys::pg::ExprState>,
    econtext: Option<PgRef<'_, sift_abi::PgExprContext>>,
    snap: Option<&sift_abi::HostSnap>,
    cx: sift_pg_base::pg::McxtRef<'cx>,
) -> Result<Option<PgRef<'cx, sift_abi::handles::SiftScopeRouter>>, SiftError> {
    let ev = exec::eval_switch(crate::pg::opt_abi(Some(keys)), crate::pg::opt_abi(econtext))?;
    if ev.1 != 0 {
        return Ok(None);
    }
    let Some(keys) = route_keys_eval(ev.2 as u32, ev.0)? else { return Ok(None) };
    route_build_one(Some(ops), index, summary_oid, ord, false, &keys, snap, cx)
}
pub extern "C" fn sift_rs_scope_route_cx_gone(cx: *mut c_void) {
    scope_route_cache_clear_cx(cx as usize);
}
fn shared_route_lookup(
    ops: Option<&CSiftStoreOps>,
    index: NodeOpt<'_>,
    r: &CSiftAggScopeRoute,
    by_member: bool,
    ks: &[i64],
    snap: NodeOpt<'_>,
    cx: NodeOpt<'_>,
) -> Result<u64, SiftError> {
    use sift_pg_base::pg::{McxtOps, RelFields};
    let index = unsafe { index.as_ptr().cast::<sift_abi::HostRel>().as_ref() }
        .ok_or_else(|| SiftError::invariant("missing scope relation"))?;
    let idx_oid = index.oid();
    if let Some(hit) = scope_route_cache_get(
        cx.as_ptr() as usize,
        idx_oid,
        r.summary_oid,
        r.ord,
        by_member,
        snap.as_ptr() as usize,
        ks,
    ) {
        return Ok(hit as u64);
    }
    let snapshot = unsafe { snap.as_ptr().cast::<sift_abi::HostSnap>().as_ref() };
    let memory = unsafe { sift_pg_base::pg::McxtRef::from_raw(cx.as_ptr().cast()) };
    let router =
        p2u(route_build_one(ops, Some(index), r.summary_oid, r.ord, by_member, ks, snapshot, memory)?.as_ptr());
    if scope_route_cache_put(
        cx.as_ptr() as usize,
        idx_oid,
        r.summary_oid,
        r.ord,
        by_member,
        snap.as_ptr() as usize,
        ks,
        router as usize,
    ) {
        exec::route_callback(cx)?;
    }
    Ok(router)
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
            let ops = crate::plan::host::pg::store_ops(u64::from(relid), is_table)?.cast::<CSiftStoreOps>().as_ref();
            let index: *mut PgNode =
                invoke::caught!(crate::ile::keys_src::sift_agg_source_open, relid, is_table, 1, ptr::null_mut())?
                    .cast();
            let state = PgRef::<sift_pg_sys::pg::PlanState>::from_raw(ps.cast());
            let context = crate::pg::opt_abi(state.and_then(|p| p.ps_expr_context()));
            let estate = state.and_then(|p| p.state());
            let snap = estate.and_then(|e| PgRef::from_raw(e.es_snapshot().cast()));
            let memory = estate.and_then(|e| PgRef::from_raw(e.es_query_cxt().cast()));
            let (mut combined, mut cur) = (None, head);
            while !cur.is_null() {
                let r = &mut *cur;
                if !r.keys.is_null() {
                    let es = exec::init_expr(r.keys.cast(), ps.cast())?;
                    let ev = exec::eval_switch(PgRef::from_raw(es), context)?;
                    if ev.1 == 0
                        && let Some(keys) = route_keys_eval(ev.2 as u32, ev.0)?
                    {
                        let router = crate::pg::node_ptr(shared_route_lookup(
                            ops,
                            PgRef::from_raw(index),
                            r,
                            false,
                            &keys,
                            snap,
                            memory,
                        )?);
                        if !router.is_null() {
                            r.router = router.cast();
                            combined = store::intersect(ops, combined, PgRef::from_raw(router.cast()), memory)?;
                        }
                    }
                }
                cur = r.next;
            }
            (*head).router = combined.as_ptr().cast();
            if let Some(combined) = combined {
                let counts = store::router_counts(ops, &*combined.as_ptr())?;
                let route = &mut *head;
                route.kept = counts.kept;
                route.total = counts.total;
            }
            invoke::caught!(crate::ile::keys_src::sift_agg_source_close, index.cast(), is_table, 0)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_agg_scope_route_clear_star(
    spec: *mut c_void,
    sources: *mut CSiftAggScanSrc,
    nsources: c_int,
) {
    unsafe {
        scope_pg_call((), || {
            if spec.is_null() {
                return Ok(());
            }
            let sp = tail::spec_route_fields(PgRef::from_raw(spec.cast()))?;
            if !scope_route_clear_star_list(u2p::<CSiftAggScopeRoute>(sp.0).as_mut()) {
                return Ok(());
            }
            let rt = scope_router_inner(PgRef::from_raw(spec.cast_const().cast()))?;
            for source in crate::guard::opt_slice_mut(sources, nsources.max(0) as usize) {
                source.router = rt.as_ptr();
            }
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_agg_scope_route_bind_star(
    spec: *mut c_void,
    sources: *mut CSiftAggScanSrc,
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
            let Some(source) = sources.as_mut() else { return Ok(()) };
            let index = source.index.cast::<PgNode>();
            let ops = source.ops.as_ref();
            if index.is_null() || ops.is_none() {
                return Ok(());
            }
            let fl = store::capabilities(ops);
            if (fl & (1 | 4 | 8)) != (1 | 4 | 8) {
                return Ok(());
            }
            let mut combined = None;
            let mut winner = None;
            let mut cur = head;
            while !cur.is_null() {
                let r = &mut *cur;
                if r.keys.is_null() {
                    let dr = tail::star_dimension(PgRef::from_raw(star.cast()), r.dim as i32);
                    if dr.0 {
                        let router = crate::pg::node_ptr(shared_route_lookup(
                            ops,
                            PgRef::from_raw(index),
                            r,
                            true,
                            crate::guard::opt_slice(u2p(dr.1), dr.2 as usize),
                            PgRef::from_raw(snap.cast()),
                            PgRef::from_raw(cx.cast()),
                        )?);
                        if !router.is_null() {
                            if combined.is_none() && cur != head {
                                winner = Some((r.summary_oid, r.ord));
                            }
                            r.router = router.cast();
                            combined = store::intersect(
                                ops,
                                combined,
                                PgRef::from_raw(router.cast()),
                                PgRef::from_raw(cx.cast()),
                            )?;
                        }
                    }
                }
                cur = r.next;
            }
            if let Some(combined) = combined {
                let route = &mut *head;
                route.router = combined.as_ptr().cast();
                if let Some((oid, ord)) = winner {
                    route.active_summary_oid = oid;
                    route.active_ord = ord;
                }
                let counts = store::router_counts(ops, &*combined.as_ptr())?;
                let route = &mut *head;
                route.kept = counts.kept;
                route.total = counts.total;
                let rt = scope_router_inner(PgRef::from_raw(spec.cast_const().cast()))?;
                source.router = rt.as_ptr();
            }
            Ok(())
        })
    }
}
pub unsafe fn sift_agg_scope_routers_equal(a: NodeOpt<'_>, b: NodeOpt<'_>) -> bool {
    unsafe {
        scope_pg_call(false, || {
            store::routers_equal(
                a.as_ptr().cast::<CSiftAggScanSrc>().as_ref(),
                b.as_ptr().cast::<CSiftAggScanSrc>().as_ref(),
            )
        })
    }
}
fn scope_router_inner(spec: NodeOpt<'_>) -> Result<store::Router<'_>, SiftError> {
    let sp = tail::spec_route_fields(spec)?;
    unsafe {
        let marker = PgRef::from_raw(crate::pg::node_ptr(sp.1).cast());
        Ok(marker.or_else(|| {
            let route = u2p::<CSiftAggScopeRoute>(sp.0).as_ref()?;
            PgRef::from_raw(route.router.cast_mut().cast())
        }))
    }
}
pub unsafe extern "C" fn sift_agg_scope_router(spec: *const c_void) -> *const c_void {
    unsafe {
        scope_pg_call(ptr::null(), || {
            Ok(scope_router_inner(PgRef::from_raw(spec.cast()))?.as_ptr().cast_const().cast())
        })
    }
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
    let index = OpenRel::<IndexRel>::open(open_oid, PG_LOCK_ACCESS_SHARE)?;
    // SAFETY: the names of the open index and of its scope end with a zero byte.
    let (rname, kname) = unsafe {
        (
            crate::guard::cstr_or_empty(u2p::<c_char>(tail::open_relation_name(&index)?)),
            crate::guard::cstr_or_empty(crate::plan::host::scope::summary::spec_key_name(
                index.as_ptr().cast(),
                ord as u64,
            )?),
        )
    };
    let label = CString::new(format!("{rname} ({kname})"));
    out.text(c"Scope Route", &label.map_err(|_| SiftError::invariant("a scope name holds a zero byte"))?)?;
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
        let spec = crate::ile::host_spec::unpack_spec(
            unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(src.cast()) },
            None,
        )?
        .as_ptr()
        .cast();
        let sp = tail::spec_route_fields(unsafe { PgRef::from_raw(spec) })?;
        let ok = sp.0 != 0 && !unsafe { (*u2p::<CSiftAggScopeRoute>(sp.0)).keys }.is_null();
        let _ = crate::plan::host::scope::summary::free_spec(spec)?;
        return Ok(ok || is_sc);
    }
    Ok(is_sc)
}
fn collect_index_scope_rels(index: &IndexRel, rels: &mut Vec<u32>) -> Result<(), SiftError> {
    let index = index.as_ptr().cast();
    let nspecs = crate::plan::host::scope::summary::spec_count(index)? as i32;
    let mut legs: [CSiftScopeLeg; 2] = sift_pg_base::zero::FromZeros::new_zeroed();
    for ord in 0..nspecs {
        let n = crate::plan::host::scope::summary::scope_legs(index, ord as u64, legs.as_mut_ptr().cast())? as i32;
        for leg in legs.iter().take(n.max(0) as usize) {
            if !rels.contains(&leg.rel) {
                rels.push(leg.rel);
            }
            if leg.via_rel != 0 && !rels.contains(&leg.via_rel) {
                rels.push(leg.via_rel);
            }
        }
    }
    Ok(())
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
    unsafe { PgListRef::from_raw(crate::plan::fields::bitmap_plans(plan).as_ptr().cast()) }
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
                let spec = crate::ile::host_spec::unpack_spec(
                    cs.custom_private().and_then(|n| n.list()).unwrap_or_default(),
                    None,
                )?
                .as_ptr()
                .cast();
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
    let mut rels = Vec::new();
    for rte in statement.rtable().of::<RangeTblEntry>() {
        if rte.rtekind() != RTEKind::RTE_RELATION || rte.relkind() != b'r' as c_char {
            continue;
        }
        let oid = tail::relation_must_exist(u64::from(rte.relid()))?;
        let heap = OpenRel::<sift_abi::HostRel>::open(oid as u32, PG_LOCK_ACCESS_SHARE)?;
        for j_item in crate::plan::pb::range_win::scope_read_indexes_rs(&heap)? {
            let ix = OpenRel::<IndexRel>::open(j_item, PG_LOCK_ACCESS_SHARE)?;
            collect_index_scope_rels(&ix, &mut rels)?;
        }
    }
    Ok(rels)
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
/// Whether `index` holds a scope of another table of the statement than `table`.
fn joins_scope_of(index: u32, table: u64, relations: &[u64]) -> Result<bool, SiftError> {
    let open = OpenRel::<IndexRel>::open(index, PG_LOCK_ACCESS_SHARE)?;
    let mut scoped = Vec::new();
    collect_index_scope_rels(&open, &mut scoped)?;
    for &other in relations {
        if other != table && scoped.contains(&(other as u32)) {
            return Ok(true);
        }
    }
    Ok(false)
}
/// The first index of `heap` that holds a scope of another table of the statement.
fn index_with_scope_of(heap: &sift_abi::HostRel, table: u64, relations: &[u64]) -> Result<Option<u32>, SiftError> {
    for index in crate::plan::pb::range_win::scope_read_indexes_rs(heap)? {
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
) -> Result<String, SiftError> {
    let settings = guc_snapshot()?.0;
    let scanned = statement_has(statement, 2)?;
    let mut secured = false;
    for &relation in relations.iter().filter(|_| !scanned) {
        secured |= nodes::relid_has_rls(relation)? != 0;
    }
    let why = scope_route_unread_msg((settings & 1) != 0, (settings & 2) != 0, scanned, secured);
    if let Some(why) = why {
        return Ok(why.to_owned());
    }
    let table = tail::relation_name_of(table)?;
    let text = if scanned {
        let index = tail::relation_name_of(u64::from(index))?;
        format!(
            "the SiftAgg scan of \"{table}\" does not take its join to the scope relation of index {index} as a scope read"
        )
    } else {
        format!(
            "no SiftAgg scan of \"{table}\" is planned, so its join to the scope relation runs as written (the arms index and single say why the scan is not planned)"
        )
    };
    Ok(text)
}
pub fn scope_unread(statement: PgRef<'_, PlannedStmt>) -> Result<Option<String>, SiftError> {
    if tail::catalog_state()?.1 as u32 == 0 || scope_planned(statement)? {
        return Ok(None);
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
        let heap = OpenRel::<sift_abi::HostRel>::open(tail::relation_must_exist(table)? as u32, PG_LOCK_ACCESS_SHARE)?;
        let index = index_with_scope_of(&heap, table, &relations)?;
        let why = index.map(|index| unread_why(statement, table, index, &relations)).transpose()?;
        if why.is_some() {
            return Ok(why);
        }
    }
    Ok(None)
}
