#[cfg(feature = "host-pg")]
pub mod plan;
use crate::plan::abi::scope::CSiftScopeLeg;
use crate::plan::consts::OID_FLOAT8;
use crate::plan::scope::keys_cube::keys::route_members;
use crate::plan::scope::matching::pairs::member_equality;
use crate::plan::scope::options::{
    route_exact_cache_get_rs, route_exact_cache_put_rs, route_share_cache_get_rs,
    route_share_cache_put_rs,
};
use crate::plan::scope::periods::is_int_type;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::cat;
use crate::plan::scope::pg::cat::tail;
use crate::plan::scope::pg::exec;
use crate::plan::scope::pg::nodes;
use crate::plan::scope::pg_leaf::{
    PG_LOCK_ACCESS_SHARE, PG_LOCK_NO_LOCK, PgScopeHost, bms_next, cstr_to_pg, expr_eq,
    guc_snapshot, lappend, list_append_unique_oid, list_len, list_make1, list_member_oid, list_nth,
    list_nth_oid, p2u, pg_alloc_typed, pg_free, rte_fetch, scope_pg_call, strip_relabel, tag, u2p,
};
use crate::plan::scope::route_cache::{
    CSiftAggScopeRoute, ScopeRouteCachePutArgs, scope_route_cache_clear_cx, scope_route_cache_get,
    scope_route_cache_put, scope_route_clear_star_list, scope_route_placed_msg,
    scope_route_unread_msg,
};
use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_host::SiftError;
use sift_scope_plan::route_plan::{
    ROUTE_SHARE_MAX, RouteWhyCode, card_route_share, rank_and_combine_routes,
};
use sift_scope_plan::scan_routing::sort_dedup_i64;
use sift_vec::scope_plan::rewrite_keyrels::{run_scope_placed, run_stmt_has};
use sift_vec::scope_plan::route_engine::{
    combine_route_chain_shares, route_cand_insert_slot, route_price_join_share, route_why_str,
    route_why_to_code, routing_key_ok, run_route_attach,
};
use sift_vec::scope_plan::route_share::run_route_same;
const SIFT_AGG_SCOPE_ROUTES_MAX: usize = 8;
use crate::abi::consts::EXEC_FLAG_EXPLAIN_ONLY;
sift_pg_base::pg_backend_local! {
    static ROUTE_WHY: Cell<usize> = const { Cell::new(0) };
    static ROUTE_USED_JOIN_SHARE: Cell<bool> = const { Cell::new(false) };
}
fn route_why_ptr(code: u8) -> *const c_char {
    route_why_str(code).map_or(ptr::null(), |s| s.as_ptr().cast::<c_char>())
}
fn route_why_code(ptr: *const c_char) -> u8 {
    if ptr.is_null() {
        return 0;
    }
    let s = unsafe { crate::guard::cstr_or_empty(ptr) };
    route_why_to_code(Some(s))
}
/* ---- Route keys & runtime (`agg_plan_scope_host.c`) ---- */
pub fn route_keys_eval(
    typid: u32,
    value: u64,
    stack: &mut [i64],
) -> Result<(i32, *mut i64), SiftError> {
    let elem = nodes::type_element(u64::from(typid))? as u32;
    let base = if elem != 0 { elem } else { typid };
    if !is_int_type(base) {
        return Ok((-1, ptr::null_mut()));
    }
    if elem == 0 {
        stack[0] = tail::integer_key(u64::from(typid), value)? as i64;
        return Ok((1, stack.as_mut_ptr()));
    }
    let r = tail::array_sort_keys(
        u64::from(elem),
        value,
        stack.as_mut_ptr().cast(),
        stack.len() as u64,
    )?;
    let n = r.0 as i32;
    let keys = u2p::<i64>(r.1);
    if n <= 0 || keys.is_null() {
        return Ok((0, keys));
    }
    let dedup = sort_dedup_i64(unsafe { crate::guard::opt_slice_mut(keys, n as usize) }) as i32;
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
struct RouteBuildOneArgs {
    ops: *mut sift_abi::PgNode,
    index: *mut sift_abi::PgNode,
    summary_oid: u32,
    ord: i32,
    by_member: bool,
    keys: *const i64,
    n: i32,
    snap: *mut sift_abi::PgNode,
    cx: *mut sift_abi::PgNode,
}
fn route_build_one(
    RouteBuildOneArgs {
        ops,
        index,
        summary_oid,
        ord,
        by_member,
        keys,
        n,
        snap,
        cx,
    }: RouteBuildOneArgs,
) -> Result<u64, SiftError> {
    let summary = if summary_oid != 0 {
        cat::rel_misc_try_index_open(u64::from(summary_oid))?
    } else {
        index
    };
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
                (keys.cast_mut().cast::<c_void>()) as usize as u64,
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
pub unsafe extern "C" fn sift_agg_scope_route_build(
    ops: *const c_void,
    index: *mut sift_abi::HostRel,
    summary_oid: u32,
    ord: c_int,
    keys: *mut c_void,
    econtext: *mut sift_abi::PgExprContext,
    snap: *mut sift_abi::HostSnap,
    cx: *mut c_void,
) -> *const c_void {
    unsafe {
        scope_pg_call(ptr::null(), || {
            let ev = exec::eval_switch(keys.cast(), econtext.cast())?;
            if ev.1 != 0 {
                return Ok(ptr::null());
            }
            let mut stack = [0i64; 64];
            let (n, k) = route_keys_eval(ev.2 as u32, ev.0, &mut stack)?;
            if n < 0 {
                return Ok(ptr::null());
            }
            let r = route_build_one(RouteBuildOneArgs {
                ops: ops.cast_mut().cast(),
                index: index.cast(),
                summary_oid,
                ord,
                by_member: false,
                keys: k,
                n,
                snap: snap.cast(),
                cx: cx.cast(),
            })? as usize as *mut sift_abi::PgNode;
            if !k.is_null() && k != stack.as_mut_ptr() {
                pg_free(k.cast())?;
            }
            Ok(r.cast_const().cast())
        })
    }
}
pub extern "C" fn sift_rs_scope_route_cx_gone(cx: *mut c_void) {
    scope_route_cache_clear_cx(cx as usize);
}
struct SharedRouteLookupArgs<'a0> {
    ops: *mut sift_abi::PgNode,
    index: *mut sift_abi::PgNode,
    r: &'a0 CSiftAggScopeRoute,
    by_member: bool,
    k: *const i64,
    n: i32,
    snap: *mut sift_abi::PgNode,
    cx: *mut sift_abi::PgNode,
}
fn shared_route_lookup(
    SharedRouteLookupArgs {
        ops,
        index,
        r,
        by_member,
        k,
        n,
        snap,
        cx,
    }: SharedRouteLookupArgs<'_>,
) -> Result<u64, SiftError> {
    let idx_oid = tail::relation_info(index)?[0] as u32;
    let ks = unsafe { crate::guard::opt_slice(k, n.max(0) as usize) };
    if let Some(hit) = scope_route_cache_get(
        (cx as usize as u64) as usize,
        idx_oid,
        r.summary_oid,
        r.ord,
        by_member,
        (snap as usize as u64) as usize,
        ks,
    ) {
        return Ok(hit as u64);
    }
    let router = route_build_one(RouteBuildOneArgs {
        ops,
        index,
        summary_oid: r.summary_oid,
        ord: r.ord,
        by_member,
        keys: k,
        n,
        snap,
        cx,
    })?;
    if scope_route_cache_put(ScopeRouteCachePutArgs {
        cx: (cx as usize as u64) as usize,
        index: idx_oid,
        summary_oid: r.summary_oid,
        ord: r.ord,
        by_member,
        snap: (snap as usize as u64) as usize,
        keys: ks,
        router: router as usize,
    }) {
        let _ = exec::route_callback(cx)?;
    }
    Ok(router)
}
fn route_combine_step(
    ops: *mut sift_abi::PgNode,
    r: &mut CSiftAggScopeRoute,
    router: *mut sift_abi::PgNode,
    cx: *mut sift_abi::PgNode,
    combined: &mut *mut sift_abi::PgNode,
    winner: Option<&mut *const CSiftAggScopeRoute>,
) -> Result<(), SiftError> {
    r.router = router.cast_const().cast();
    if (*combined).is_null() {
        *combined = router;
        if let Some(w) = winner {
            *w = r;
        }
    } else if (exec::host_operation(exec::HostOperation::Store, ops, 100, [])?[0] & 16) != 0 {
        *combined = exec::host_operation(
            exec::HostOperation::Store,
            ops,
            2,
            [
                (*combined) as usize as u64,
                (router) as usize as u64,
                (cx) as usize as u64,
            ],
        )?[0] as usize as *mut sift_abi::PgNode;
    }
    Ok(())
}
pub unsafe extern "C" fn sift_agg_scope_route_begin(
    spec: *mut c_void,
    ps: *mut c_void,
    eflags: c_int,
) {
    unsafe {
        scope_pg_call((), || {
            let sp = tail::spec_route_fields(spec.cast())?;
            let head = u2p::<CSiftAggScopeRoute>(sp.0);
            if head.is_null() || (*head).keys.is_null() || (eflags & EXEC_FLAG_EXPLAIN_ONLY) != 0 {
                return Ok(());
            }
            let relid = sp.2 as u32;
            let is_table = (sp.2 >> 32) != 0;
            let ops = crate::plan::host::scope::summary::store_ops_require(
                u64::from(relid),
                u64::from(is_table),
            )?;
            let index = cat::source_open(u64::from(relid), u64::from(is_table))?;
            let ps0 = exec::planstate_ps_exprcontext_fields(ps.cast())?;
            let (mut combined, mut cur) = (core::ptr::null_mut::<sift_abi::PgNode>(), head);
            while !cur.is_null() {
                let r = &mut *cur;
                if !r.keys.is_null() {
                    let es = exec::init_expr(r.keys.cast(), ps.cast())?;
                    let ev = exec::eval_switch(es, ps0.0)?;
                    if ev.1 == 0 {
                        let mut stack = [0i64; 64];
                        let (n, k) = route_keys_eval(ev.2 as u32, ev.0, &mut stack)?;
                        if n >= 0 {
                            let router = shared_route_lookup(SharedRouteLookupArgs {
                                ops,
                                index,
                                r,
                                by_member: false,
                                k,
                                n,
                                snap: ps0.1,
                                cx: ps0.2,
                            })? as usize
                                as *mut sift_abi::PgNode;
                            if !k.is_null() && k != stack.as_mut_ptr() {
                                pg_free(k.cast())?;
                            }
                            if !router.is_null() {
                                route_combine_step(
                                    ops,
                                    r,
                                    router,
                                    ps0.2,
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
                let cnts = exec::host_operation(
                    exec::HostOperation::Store,
                    ops,
                    3,
                    [(combined) as usize as u64],
                )?;
                (*head).kept = cnts[0] as i64;
                (*head).total = cnts[1] as i64;
            }
            let _ = cat::source_close(index, u64::from(is_table))?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_agg_scope_route_clear_star(
    spec: *mut c_void,
    sources: *mut c_void,
    nsources: c_int,
) {
    unsafe {
        scope_pg_call((), || {
            if spec.is_null() {
                return Ok(());
            }
            let sp = tail::spec_route_fields(spec.cast())?;
            if !scope_route_clear_star_list(u2p(sp.0)) {
                return Ok(());
            }
            let rt = scope_router_inner(spec.cast_const().cast())?;
            for k in 0..nsources {
                let _ = tail::scan_source_router(sources.cast(), 1, k as u64, rt)?;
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
            let sp = tail::spec_route_fields(spec.cast())?;
            let head = u2p::<CSiftAggScopeRoute>(sp.0);
            if head.is_null() || !(*head).keys.is_null() {
                return Ok(());
            }
            sift_agg_scope_route_clear_star(spec, sources, nsources);
            if star.is_null() || nsources != 1 {
                return Ok(());
            }
            let s0 = tail::scan_source_router(sources.cast(), 0, 0, core::ptr::null_mut())?;
            let (index, ops) = (s0.1, s0.2);
            if index.is_null() || ops.is_null() {
                return Ok(());
            }
            let fl = exec::host_operation(exec::HostOperation::Store, ops, 100, [])?[0];
            if (fl & (1 | 4 | 8)) != (1 | 4 | 8) {
                return Ok(());
            }
            let (mut combined, mut winner) = (
                core::ptr::null_mut::<sift_abi::PgNode>(),
                ptr::null::<CSiftAggScopeRoute>(),
            );
            let mut cur = head;
            while !cur.is_null() {
                let r = &mut *cur;
                if r.keys.is_null() {
                    let dr = tail::star_dimension(star.cast(), r.dim as u64)?;
                    if dr.0 != 0 {
                        let router = shared_route_lookup(SharedRouteLookupArgs {
                            ops,
                            index,
                            r,
                            by_member: true,
                            k: u2p(dr.1),
                            n: dr.2 as i32,
                            snap: snap.cast(),
                            cx: cx.cast(),
                        })? as usize as *mut sift_abi::PgNode;
                        if !router.is_null() {
                            route_combine_step(
                                ops,
                                r,
                                router,
                                cx.cast(),
                                &mut *(&raw mut combined).cast(),
                                Some(&mut winner),
                            )?;
                        }
                    }
                }
                cur = r.next;
            }
            if !combined.is_null() {
                (*head).router = combined.cast_const().cast();
                if !winner.is_null() && winner != head {
                    (*head).active_summary_oid = (*winner).summary_oid;
                    (*head).active_ord = (*winner).ord;
                }
                let cnts = exec::host_operation(
                    exec::HostOperation::Store,
                    ops,
                    3,
                    [(combined) as usize as u64],
                )?;
                (*head).kept = cnts[0] as i64;
                (*head).total = cnts[1] as i64;
                let rt = scope_router_inner(spec.cast_const().cast())?;
                let _ = tail::scan_source_router(sources.cast(), 1, 0, rt)?;
            }
            Ok(())
        })
    }
}
pub unsafe fn sift_agg_scope_routers_equal(
    a: *const sift_abi::PgNode,
    b: *const sift_abi::PgNode,
) -> bool {
    unsafe {
        scope_pg_call(false, || {
            let sa = tail::scan_source_router(a.cast_mut(), 0, 0, core::ptr::null_mut())?;
            let sb = tail::scan_source_router(b.cast_mut(), 0, 0, core::ptr::null_mut())?;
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
fn scope_router_inner(spec: *const sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let sp = tail::spec_route_fields(spec.cast_mut())?;
    if sp.1 != 0 {
        return Ok(sp.1 as usize as *mut sift_abi::PgNode);
    }
    if sp.0 != 0 {
        return Ok(unsafe { (*u2p::<CSiftAggScopeRoute>(sp.0)).router.cast_mut().cast() });
    }
    Ok(core::ptr::null_mut())
}
pub unsafe extern "C" fn sift_agg_scope_router(spec: *const c_void) -> *const c_void {
    unsafe {
        scope_pg_call(ptr::null(), || {
            Ok(scope_router_inner(spec.cast())?.cast_const().cast())
        })
    }
}
pub unsafe extern "C" fn sift_agg_scope_route_explain(
    r: *const CSiftAggScopeRoute,
    indexoid: u32,
    es: *mut sift_abi::PgExplainState,
) {
    unsafe {
        scope_pg_call((), || {
            if r.is_null() {
                return Ok(());
            }
            let rt = &*r;
            let analyze = exec::explainstate_analyze(es.cast())? != 0;
            if rt.keys.is_null() && (!analyze || rt.router.is_null()) {
                return Ok(());
            }
            let soid = if rt.active_summary_oid != 0 {
                rt.active_summary_oid
            } else {
                rt.summary_oid
            };
            let ord = if rt.active_summary_oid != 0 {
                rt.active_ord
            } else {
                rt.ord
            };
            let open_oid = if soid != 0 { soid } else { indexoid };
            let index = cat::index_open(u64::from(open_oid))?;
            let rname =
                crate::guard::cstr_or_empty(u2p::<c_char>(tail::open_relation_name(index)?));
            let kname = crate::guard::cstr_or_empty(u2p::<c_char>(
                crate::plan::host::scope::summary::spec_key_name(index, ord as u64)?,
            ));
            let label = cstr_to_pg(&format!("{rname} ({kname})"))?;
            let _ = exec::explain_text(
                es.cast(),
                c"Scope Route".as_ptr().cast_mut().cast(),
                label.cast(),
            )?;
            let _ = cat::index_close(index, PG_LOCK_ACCESS_SHARE)?;
            let match_str = if rt.once {
                c"Once per member".as_ptr()
            } else {
                c"Once per matching key and member".as_ptr()
            };
            let _ = exec::explain_text(
                es.cast(),
                c"Scope Row Matching".as_ptr().cast_mut().cast(),
                match_str.cast_mut().cast(),
            )?;
            if analyze && !rt.router.is_null() {
                let _ = exec::explain_integer(
                    es.cast(),
                    c"Scope Granules Kept".as_ptr().cast_mut().cast(),
                    rt.kept as u64,
                )?;
                let _ = exec::explain_integer(
                    es.cast(),
                    c"Scope Granules Total".as_ptr().cast_mut().cast(),
                    rt.total as u64,
                )?;
            }
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_extra_children(p: *const c_void) -> *mut c_void {
    unsafe {
        scope_pg_call(ptr::null_mut(), || {
            Ok(u2p(nodes::plan_lefttree_fields(p.cast_mut().cast())?.2))
        })
    }
}
fn reads_scope_cscan(cs: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    let cs7 = nodes::scan_flags(cs)?;
    let is_push = (cs7.3 & 1) != 0;
    let has_spec = (cs7.3 & 2) != 0;
    let is_sc = (cs7.3 & 4) != 0;
    if is_push || has_spec {
        let priv_l = nodes::plan_initplan_fields(cs)?.3;
        let src = if is_push {
            list_nth(priv_l, 0)?
        } else {
            priv_l
        };
        let spec = crate::plan::host::scope::summary::spec_unpack(
            src as usize as *mut sift_abi::PgNode,
            core::ptr::null_mut(),
        )?;
        let sp = tail::spec_route_fields(spec)?;
        let ok = sp.0 != 0 && !unsafe { (*u2p::<CSiftAggScopeRoute>(sp.0)).keys }.is_null();
        let _ = crate::plan::host::scope::summary::free_spec(spec)?;
        return Ok(ok || is_sc);
    }
    Ok(is_sc)
}
fn collect_index_scope_rels(
    index: *mut sift_abi::PgNode,
    mut rels: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let nspecs = crate::plan::host::scope::summary::spec_count(index)? as i32;
    let mut legs: [CSiftScopeLeg; 2] = unsafe { MaybeUninit::zeroed().assume_init() };
    for ord in 0..nspecs {
        let n = crate::plan::host::scope::summary::scope_legs(
            index,
            ord as u64,
            legs.as_mut_ptr().cast(),
        )? as i32;
        for leg in legs.iter().take(n.max(0) as usize) {
            rels = list_append_unique_oid(rels, leg.rel)?;
            if leg.via_rel != 0 {
                rels = list_append_unique_oid(rels, leg.via_rel)?;
            }
        }
    }
    Ok(rels)
}
fn host_ext(
    op: u32,
    a: u64,
    b: u64,
    c: i32,
    in_u64: &[u64],
    _: &[i32],
    _: &mut [u8],
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    match op {
        300 if c == 0 => {
            let ps = nodes::plannedstmt_plantree_fields(a)?;
            out[0] = ps.0;
            out[1] = ps.1;
        }
        300 | 303 => {
            let p5 = nodes::plan_lefttree_fields(a as usize as *mut sift_abi::PgNode)?;
            let t = tag(a)?;
            let mut kids = p5.2;
            if kids == 0 && t == 50 {
                kids = list_make1(p5.3)?;
            }
            out[1] = p5.0;
            out[2] = p5.1;
            out[3] = kids;
            if op == 303 {
                let p6 = nodes::plan_initplan_fields(a as usize as *mut sift_abi::PgNode)?;
                let mut found = -1i64;
                for list in [p6.0, p5.3, p6.1, p6.2] {
                    if list != 0 {
                        let r = cat::cat_ap_sublink_id_cb(
                            list as usize as *mut sift_abi::PgNode,
                            c as u64,
                        )? as i64;
                        if r >= 0 {
                            found = r;
                            break;
                        }
                    }
                }
                out[0] = found as u64;
            } else if (1..=3).contains(&c) && t == 65 {
                out[0] = match c {
                    1 => u64::from(reads_scope_cscan(a as usize as *mut sift_abi::PgNode)?),
                    2 => u64::from(
                        (nodes::scan_flags(a as usize as *mut sift_abi::PgNode)?.3 & 4) != 0,
                    ),
                    _ => u64::from(
                        (nodes::scan_flags(a as usize as *mut sift_abi::PgNode)?.3 & 8) != 0,
                    ),
                };
            } else if c == 10 {
                let rtab = nodes::plannedstmt_plantree_fields(b)?.2;
                let rels = in_u64[0];
                let rti = nodes::scan_scanrelid(a)? as i32;
                if rti > 0 {
                    let roid = scope_pg::range_relation(
                        list_nth(rtab, rti - 1)? as usize as *mut sift_abi::PgNode
                    )?
                    .0 as u32;
                    if list_member_oid(rels, roid)? {
                        out[0] = 1;
                    }
                }
                if out[0] == 0
                    && t == 65
                    && (nodes::scan_flags(a as usize as *mut sift_abi::PgNode)?.3 & 2) != 0
                {
                    let spec = crate::plan::host::scope::summary::spec_unpack(
                        (nodes::plan_initplan_fields(a as usize as *mut sift_abi::PgNode)?.3)
                            as usize as *mut sift_abi::PgNode,
                        core::ptr::null_mut(),
                    )?;
                    let sp = tail::spec_route_fields(spec)?;
                    let is_tab = (sp.2 >> 32) != 0;
                    let target_oid = if is_tab {
                        sp.2 as u32
                    } else {
                        tail::index_relation(sp.2 as u32 as u64)? as u32
                    };
                    if list_member_oid(rels, target_oid)? {
                        out[0] = 1;
                    }
                    let _ = crate::plan::host::scope::summary::free_spec(spec)?;
                }
                if out[0] == 0 && t == 65 {
                    let crelids = nodes::scan_flags(a as usize as *mut sift_abi::PgNode)?.2;
                    let mut r = bms_next(crelids, -1)?;
                    while r >= 0 {
                        let roid = scope_pg::range_relation(
                            list_nth(rtab, r - 1)? as usize as *mut sift_abi::PgNode
                        )?
                        .0 as u32;
                        if list_member_oid(rels, roid)? {
                            out[0] = 1;
                            break;
                        }
                        r = bms_next(crelids, r)?;
                    }
                }
            } else if c == 11 && t == 50 {
                let rti = nodes::scan_scanrelid(a)? as i32;
                let rtab = nodes::plannedstmt_plantree_fields(b)?.2;
                if rti > 0
                    && (scope_pg::range_entry(
                        list_nth(rtab, rti - 1)? as usize as *mut sift_abi::PgNode
                    )?
                    .0 & 16)
                        != 0
                {
                    out[0] = p5.3;
                }
            }
        }
        301 => {
            let rtab = nodes::plannedstmt_plantree_fields(a)?.2;
            let mut rels = core::ptr::null_mut::<sift_abi::PgNode>();
            for i in 0..list_len(rtab)? {
                let rte = list_nth(rtab, i)? as usize as *mut sift_abi::PgNode;
                let r0 = scope_pg::range_entry(rte)?;
                let r1 = scope_pg::range_relation(rte)?;
                if (r0.0 & 0xF) != 5 || (r1.1 as u8) != b'r' {
                    continue;
                }
                let oid = tail::relation_must_exist(r1.0)?;
                let heap = cat::relation_open(oid)?;
                let ixs =
                    crate::plan::host::scope::summary::scope_read_indexes(heap)? as usize as u64;
                for j in 0..list_len(ixs)? {
                    let ix = cat::index_open(u64::from(list_nth_oid(ixs, j)?))?;
                    rels = collect_index_scope_rels(ix, rels.cast())?.cast();
                    let _ = cat::index_close(ix, PG_LOCK_ACCESS_SHARE)?;
                }
                let _ = cat::relation_close(heap)?;
            }
            out[0] = (rels) as usize as u64;
        }
        306 => {
            let r = unsafe { &*u2p::<CSiftAggScopeRoute>(a) };
            out[0] = u64::from(r.summary_oid)
                | ((r.ord as u32 as u64) << 32)
                | (u64::from(r.once) << 63);
            out[1] = (r.keys) as usize as u64;
            out[2] = (r.next.cast::<c_void>()) as usize as u64;
        }
        _ => {}
    }
    Ok(out)
}
pub unsafe extern "C" fn sift_agg_scope_route_same(
    a: *const CSiftAggScopeRoute,
    b: *const CSiftAggScopeRoute,
) -> bool {
    unsafe {
        scope_pg_call(false, || {
            let h = PgScopeHost::new(&host_ext);
            run_route_same(&h, p2u(a), p2u(b))
        })
    }
}
pub unsafe extern "C" fn sift_agg_scope_planned(ps: *const c_void) -> bool {
    unsafe {
        scope_pg_call(false, || {
            let h = PgScopeHost::new(&host_ext);
            run_stmt_has(&h, p2u(ps), 0)
        })
    }
}
pub unsafe extern "C" fn sift_agg_scope_scan_planned(ps: *const c_void) -> bool {
    unsafe {
        scope_pg_call(false, || {
            let h = PgScopeHost::new(&host_ext);
            run_stmt_has(&h, p2u(ps), 1)
        })
    }
}
pub unsafe extern "C" fn sift_agg_scope_placed(ps: *const c_void) -> *const c_char {
    unsafe {
        scope_pg_call(ptr::null(), || {
            let col_am = tail::catalog_state()?.1 as u32;
            if col_am == 0 {
                return Ok(ptr::null());
            }
            let h = PgScopeHost::new(&host_ext);
            let r = run_scope_placed(&h, p2u(ps))?;
            Ok(match r {
                1 => c"a lateral (correlated) sub-select reads the scope relation".as_ptr(),
                2 | 3 => scope_route_placed_msg(r == 2),
                _ => ptr::null(),
            })
        })
    }
}
fn unread_plain_rel_oid(rte: *mut sift_abi::PgNode) -> Result<Option<u64>, SiftError> {
    let r0 = scope_pg::range_entry(rte)?;
    let r1 = scope_pg::range_relation(rte)?;
    if (r0.0 & 0xF) != 5 || (r1.1 as u8) != b'r' {
        return Ok(None);
    }
    Ok(Some(r1.0))
}
pub unsafe extern "C" fn sift_agg_scope_unread(ps: *const c_void) -> *const c_char {
    unsafe {
        scope_pg_call(ptr::null(), || {
            let col_am = tail::catalog_state()?.1 as u32;
            if col_am == 0 || sift_agg_scope_planned(ps) {
                return Ok(ptr::null());
            }
            let rtab = nodes::plannedstmt_plantree_fields((ps.cast_mut()) as usize as u64)?.2;
            let nr = list_len(rtab)?;
            let guc = guc_snapshot()?.0;
            for i in 0..nr {
                let Some(rel_oid) =
                    unread_plain_rel_oid(list_nth(rtab, i)? as usize as *mut sift_abi::PgNode)?
                else {
                    continue;
                };
                let oid = tail::relation_must_exist(rel_oid)?;
                let heap = cat::relation_open(oid)?;
                let ixs =
                    crate::plan::host::scope::summary::scope_read_indexes(heap)? as usize as u64;
                let mut why: *const c_char = ptr::null();
                for j in 0..list_len(ixs)? {
                    if !why.is_null() {
                        continue;
                    }
                    let ixoid = list_nth_oid(ixs, j)?;
                    let index = cat::index_open(u64::from(ixoid))?;
                    let ixrels = collect_index_scope_rels(index, core::ptr::null_mut())?;
                    let mut holds = false;
                    for k in 0..nr {
                        let rr = list_nth(rtab, k)? as usize as *mut sift_abi::PgNode;
                        let rr0 = scope_pg::range_entry(rr)?;
                        let rr1 = scope_pg::range_relation(rr)?;
                        if (rr0.0 & 0xF) == 5
                            && rr1.0 != rel_oid
                            && list_member_oid((ixrels) as usize as u64, rr1.0 as u32)?
                        {
                            holds = true;
                        }
                    }
                    if holds {
                        let h = PgScopeHost::new(&host_ext);
                        let hs = run_stmt_has(&h, p2u(ps), 2)?;
                        let mut rls = false;
                        if !hs {
                            for k in 0..nr {
                                let rr = list_nth(rtab, k)? as usize as *mut sift_abi::PgNode;
                                if (scope_pg::range_entry(rr)?.0 & 0xF) == 5
                                    && nodes::relid_has_rls(scope_pg::range_relation(rr)?.0)? != 0
                                {
                                    rls = true;
                                }
                            }
                        }
                        why = scope_route_unread_msg((guc & 1) != 0, (guc & 2) != 0, hs, rls);
                        if why.is_null() {
                            let rn = crate::guard::cstr_or_empty(
                                tail::relation_name_of(rel_oid)?.cast::<c_char>(),
                            );
                            let msg = if !hs {
                                format!(
                                    "no SiftAgg scan of \"{rn}\" is planned, so its join to the scope relation runs as written (the arms index and single say why the scan is not planned)"
                                )
                            } else {
                                let iname = crate::guard::cstr_or_empty(
                                    tail::relation_name_of(u64::from(ixoid))?.cast::<c_char>(),
                                );
                                format!(
                                    "the SiftAgg scan of \"{rn}\" does not take its join to the scope relation of index {iname} as a scope read"
                                )
                            };
                            why = cstr_to_pg(&msg)?;
                        }
                    }
                    let _ = cat::index_close(index, PG_LOCK_ACCESS_SHARE)?;
                }
                let _ = cat::relation_close(heap)?;
                if !why.is_null() {
                    return Ok(why);
                }
            }
            Ok(ptr::null())
        })
    }
}
