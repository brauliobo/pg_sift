//! Rust host implementations replacing `src/host_pg/agg_plan_scope_route_plan.c`
//! and `src/host_pg/agg_plan_scope_host.c`.
#![allow(dead_code)]

#[cfg(feature = "host-pg")]
pub mod plan;

use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use crate::plan::scope::options::{
    route_exact_cache_get_rs, route_exact_cache_put_rs, route_share_cache_get_rs,
    route_share_cache_put_rs,
};
use sift_host::SiftError;
use sift_scope_plan::route_plan::{
    ROUTE_SHARE_MAX, RouteWhyCode, card_route_share, rank_and_combine_routes,
};
use sift_scope_plan::scan_routing::sort_dedup_i64;
use sift_vec::scope_plan::rewrite_keyrels::run_scope_placed;
use sift_vec::scope_plan::rewrite_keyrels::run_stmt_has;
use sift_vec::scope_plan::route_engine::combine_route_chain_shares;
use sift_vec::scope_plan::route_engine::route_cand_insert_slot;
use sift_vec::scope_plan::route_engine::route_price_join_share;
use sift_vec::scope_plan::route_engine::route_why_str;
use sift_vec::scope_plan::route_engine::route_why_to_code;
use sift_vec::scope_plan::route_engine::routing_key_ok;
use sift_vec::scope_plan::route_engine::run_route_attach;
use sift_vec::scope_plan::route_share::run_route_same;

use crate::plan::abi::scope::CSiftScopeLeg;
use crate::plan::scope::keys_cube::keys::route_members;
use crate::plan::scope::matching::pairs::member_equality;
use crate::plan::scope::periods::is_int_type;
use crate::plan::scope::pg_leaf::{
    PG_LOCK_ACCESS_SHARE, PG_LOCK_NO_LOCK, PgScopeHost, bms_next, cat, cstr_to_pg, exec, expr_eq,
    guc_snapshot, lappend, list_append_unique_oid, list_len, list_make1, list_member_oid, list_nth,
    list_nth_oid, p2u, pg, pg_alloc_typed, pg_free, rte_fetch, scope_pg_call, strip_relabel, tag,
    u2p,
};
use crate::plan::scope::route_cache::{
    CSiftAggScopeRoute, scope_route_cache_clear_cx, scope_route_cache_get, scope_route_cache_put,
    scope_route_clear_star_list, scope_route_placed_msg, scope_route_unread_msg,
};

use crate::plan::consts::OID_FLOAT8;
const SIFT_AGG_SCOPE_ROUTES_MAX: usize = 8;
use crate::abi::consts::EXEC_FLAG_EXPLAIN_ONLY;

thread_local! {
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
    let elem = pg(6, u64::from(typid), 0, 21)?[0] as u32;
    let base = if elem != 0 { elem } else { typid };
    if !is_int_type(base) {
        return Ok((-1, ptr::null_mut()));
    }
    if elem == 0 {
        stack[0] = cat(4, u64::from(typid), 3, 0, &[value])?[0] as i64;
        return Ok((1, stack.as_mut_ptr()));
    }
    let r = cat(
        4,
        u64::from(elem),
        value,
        2,
        &[p2u(stack.as_mut_ptr()), stack.len() as u64],
    )?;
    let n = r[0] as i32;
    let keys = u2p::<i64>(r[1]);
    if n <= 0 || keys.is_null() {
        return Ok((0, keys));
    }
    // SAFETY: `keys` holds `n` writable `i64`s.
    let dedup = sort_dedup_i64(unsafe { crate::guard::opt_slice_mut(keys, n as usize) }) as i32;
    Ok((dedup, keys))
}

/// Direct C-ABI export of `sift_agg_route_keys` (called from `agg_plan_star_host.c`, `pg_core_bridge.c`).
///
/// # Safety
/// `stack` and `out` must be valid writable pointers.
#[unsafe(no_mangle)]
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

#[allow(clippy::too_many_arguments)]
fn route_build_one(
    ops: u64,
    index: u64,
    summary_oid: u32,
    ord: i32,
    by_member: bool,
    keys: *const i64,
    n: i32,
    snap: u64,
    cx: u64,
) -> Result<u64, SiftError> {
    let summary = if summary_oid != 0 {
        cat(3, u64::from(summary_oid), 2, 0, &[PG_LOCK_ACCESS_SHARE])?[0]
    } else {
        index
    };
    let router = if summary == 0 {
        0
    } else {
        exec(
            5,
            ops,
            u64::from(by_member),
            0,
            &[index, summary, ord as u64, snap, p2u(keys), n as u64, cx],
        )?[0]
    };
    if summary != 0 && summary != index {
        if router != 0 {
            let _ = exec(2, summary, 13, 2, &[])?;
        }
        let _ = cat(3, summary, 7, 0, &[PG_LOCK_NO_LOCK])?;
    }
    Ok(router)
}

/// Direct C-ABI export of `sift_agg_scope_route_build` (called from `agg_plan_join_push.c`).
///
/// # Safety
/// All PG pointers must be valid.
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
            let ev = exec(2, p2u(keys), p2u(econtext), 0, &[0, 0, 0, 0, 0, 0, 0, 6])?;
            if ev[1] != 0 {
                return Ok(ptr::null());
            }
            let mut stack = [0i64; 64];
            let (n, k) = route_keys_eval(ev[2] as u32, ev[0], &mut stack)?;
            if n < 0 {
                return Ok(ptr::null());
            }
            let r = route_build_one(
                p2u(ops),
                p2u(index),
                summary_oid,
                ord,
                false,
                k,
                n,
                p2u(snap),
                p2u(cx),
            )?;
            if !k.is_null() && k != stack.as_mut_ptr() {
                pg_free(p2u(k))?;
            }
            Ok(u2p(r))
        })
    }
}

/// Callback invoked from `agg_plan_pg_scope.c::shared_route_gone_cb`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_scope_route_cx_gone(cx: *mut c_void) {
    scope_route_cache_clear_cx(cx as usize);
}

#[allow(clippy::too_many_arguments)]
fn shared_route_lookup(
    ops: u64,
    index: u64,
    r: &CSiftAggScopeRoute,
    by_member: bool,
    k: *const i64,
    n: i32,
    snap: u64,
    cx: u64,
) -> Result<u64, SiftError> {
    let idx_oid = cat(3, index, 12, 1, &[])?[0] as u32;
    let ks = unsafe { crate::guard::opt_slice(k, n.max(0) as usize) };
    if let Some(hit) = scope_route_cache_get(
        cx as usize,
        idx_oid,
        r.summary_oid,
        r.ord,
        by_member,
        snap as usize,
        ks,
    ) {
        return Ok(hit as u64);
    }
    let router = route_build_one(ops, index, r.summary_oid, r.ord, by_member, k, n, snap, cx)?;
    if scope_route_cache_put(
        cx as usize,
        idx_oid,
        r.summary_oid,
        r.ord,
        by_member,
        snap as usize,
        ks,
        router as usize,
    ) {
        let _ = exec(1, cx, 6, 1, &[])?;
    }
    Ok(router)
}

fn route_combine_step(
    ops: u64,
    r: &mut CSiftAggScopeRoute,
    router: u64,
    cx: u64,
    combined: &mut u64,
    winner: Option<&mut *const CSiftAggScopeRoute>,
) -> Result<(), SiftError> {
    r.router = u2p(router);
    if *combined == 0 {
        *combined = router;
        if let Some(w) = winner {
            *w = r;
        }
    } else if (exec(5, ops, 100, 0, &[])?[0] & 16) != 0 {
        *combined = exec(5, ops, 2, 0, &[*combined, router, cx])?[0];
    }
    Ok(())
}

/// Direct C-ABI export of `sift_agg_scope_route_begin` (called from `agg/exec.c`).
///
/// # Safety
/// `spec` and `ps` must be valid PG pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_route_begin(
    spec: *mut c_void,
    ps: *mut c_void,
    eflags: c_int,
) {
    unsafe {
        scope_pg_call((), || {
            let sp = cat(5, p2u(spec), 4, 6, &[])?;
            let head = u2p::<CSiftAggScopeRoute>(sp[0]);
            if head.is_null() || (*head).keys.is_null() || (eflags & EXEC_FLAG_EXPLAIN_ONLY) != 0 {
                return Ok(());
            }
            let relid = sp[2] as u32;
            let is_table = (sp[2] >> 32) != 0;
            let ops = cat(5, u64::from(relid), 15, 4, &[u64::from(is_table)])?[0];
            let index = cat(3, u64::from(relid), 5, 0, &[u64::from(is_table)])?[0];
            let ps0 = exec(2, p2u(ps), 0, 1, &[])?;
            let mut combined = 0u64;
            let mut cur = head;
            while !cur.is_null() {
                let r = &mut *cur;
                if !r.keys.is_null() {
                    let es = exec(2, p2u(r.keys), p2u(ps), 0, &[0, 0, 0, 0, 0, 0, 0, 4])?[0];
                    let ev = exec(2, es, ps0[0], 0, &[0, 0, 0, 0, 0, 0, 0, 6])?;
                    if ev[1] == 0 {
                        let mut stack = [0i64; 64];
                        let (n, k) = route_keys_eval(ev[2] as u32, ev[0], &mut stack)?;
                        if n >= 0 {
                            let router =
                                shared_route_lookup(ops, index, r, false, k, n, ps0[1], ps0[2])?;
                            if !k.is_null() && k != stack.as_mut_ptr() {
                                pg_free(p2u(k))?;
                            }
                            if router != 0 {
                                route_combine_step(ops, r, router, ps0[2], &mut combined, None)?;
                            }
                        }
                    }
                }
                cur = r.next;
            }
            (*head).router = u2p(combined);
            if combined != 0 {
                let cnts = exec(5, ops, 3, 0, &[combined])?;
                (*head).kept = cnts[0] as i64;
                (*head).total = cnts[1] as i64;
            }
            let _ = cat(3, index, 9, 0, &[u64::from(is_table), PG_LOCK_NO_LOCK])?;
            Ok(())
        })
    }
}

/// Direct C-ABI export of `sift_agg_scope_route_clear_star`.
///
/// # Safety
/// `spec` and `sources` must be valid pointers.
#[unsafe(no_mangle)]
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
            let sp = cat(5, p2u(spec), 4, 6, &[])?;
            if !scope_route_clear_star_list(u2p(sp[0])) {
                return Ok(());
            }
            let rt = scope_router_inner(spec)?;
            for k in 0..nsources {
                let _ = cat(5, p2u(sources), 5, 6, &[1, k as u64, rt])?;
            }
            Ok(())
        })
    }
}

/// Direct C-ABI export of `sift_agg_scope_route_bind_star`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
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
            let sp = cat(5, p2u(spec), 4, 6, &[])?;
            let head = u2p::<CSiftAggScopeRoute>(sp[0]);
            if head.is_null() || !(*head).keys.is_null() {
                return Ok(());
            }
            sift_agg_scope_route_clear_star(spec, sources, nsources);
            if star.is_null() || nsources != 1 {
                return Ok(());
            }
            let s0 = cat(5, p2u(sources), 5, 6, &[0])?;
            let (index, ops) = (s0[1], s0[2]);
            if index == 0 || ops == 0 {
                return Ok(());
            }
            let fl = exec(5, ops, 100, 0, &[])?[0];
            if (fl & (1 | 4 | 8)) != (1 | 4 | 8) {
                return Ok(());
            }
            let mut combined = 0u64;
            let mut winner = ptr::null();
            let mut cur = head;
            while !cur.is_null() {
                let r = &mut *cur;
                if r.keys.is_null() {
                    let dr = cat(5, p2u(star), 6, 6, &[r.dim as u64])?;
                    if dr[0] != 0 {
                        let router = shared_route_lookup(
                            ops,
                            index,
                            r,
                            true,
                            u2p(dr[1]),
                            dr[2] as i32,
                            p2u(snap),
                            p2u(cx),
                        )?;
                        if router != 0 {
                            route_combine_step(
                                ops,
                                r,
                                router,
                                p2u(cx),
                                &mut combined,
                                Some(&mut winner),
                            )?;
                        }
                    }
                }
                cur = r.next;
            }
            if combined != 0 {
                (*head).router = u2p(combined);
                if !winner.is_null() && winner != head {
                    (*head).active_summary_oid = (*winner).summary_oid;
                    (*head).active_ord = (*winner).ord;
                }
                let cnts = exec(5, ops, 3, 0, &[combined])?;
                (*head).kept = cnts[0] as i64;
                (*head).total = cnts[1] as i64;
                let rt = scope_router_inner(spec)?;
                let _ = cat(5, p2u(sources), 5, 6, &[1, 0, rt])?;
            }
            Ok(())
        })
    }
}

/// Direct C-ABI export of `sift_agg_scope_routers_equal`.
///
/// # Safety
/// `a` and `b` must be valid `SiftAggScanSrc*`.
pub unsafe extern "C" fn sift_agg_scope_routers_equal(a: *const c_void, b: *const c_void) -> bool {
    unsafe {
        scope_pg_call(false, || {
            let sa = cat(5, p2u(a), 5, 6, &[0])?;
            let sb = cat(5, p2u(b), 5, 6, &[0])?;
            if sa[0] == sb[0] {
                return Ok(true);
            }
            if sa[0] == 0 || sb[0] == 0 || sa[2] == 0 {
                return Ok(false);
            }
            let fl = exec(5, sa[2], 100, 0, &[])?[0];
            Ok((fl & 32) != 0 && exec(5, sa[2], 4, 0, &[sa[0], sb[0]])?[0] != 0)
        })
    }
}

fn scope_router_inner(spec: *const c_void) -> Result<u64, SiftError> {
    let sp = cat(5, p2u(spec), 4, 6, &[])?;
    if sp[1] != 0 {
        return Ok(sp[1]);
    }
    if sp[0] != 0 {
        return Ok(unsafe { p2u((*u2p::<CSiftAggScopeRoute>(sp[0])).router) });
    }
    Ok(0)
}

/// Direct C-ABI export of `sift_agg_scope_router`.
///
/// # Safety
/// `spec` must be a valid `SiftAggSpec*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_router(spec: *const c_void) -> *const c_void {
    unsafe { scope_pg_call(ptr::null(), || Ok(u2p(scope_router_inner(spec)?))) }
}

/// Direct C-ABI export of `sift_agg_scope_route_explain`.
///
/// # Safety
/// `r` and `es` must be valid PG pointers.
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
            let analyze = exec(2, p2u(es), 10, 2, &[])?[0] != 0;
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
            let index = cat(3, u64::from(open_oid), 1, 0, &[PG_LOCK_ACCESS_SHARE])?[0];
            let rname = crate::guard::cstr_or_empty(u2p::<c_char>(cat(3, index, 6, 1, &[])?[0]));
            let kname =
                crate::guard::cstr_or_empty(u2p::<c_char>(cat(5, index, 20, 4, &[ord as u64])?[0]));
            let label = cstr_to_pg(&format!("{rname} ({kname})"))?;
            let _ = exec(
                2,
                p2u(es),
                11,
                2,
                &[p2u(c"Scope Route".as_ptr()), p2u(label)],
            )?;
            let _ = cat(3, index, 7, 0, &[PG_LOCK_ACCESS_SHARE])?;
            let match_str = if rt.once {
                c"Once per member".as_ptr()
            } else {
                c"Once per matching key and member".as_ptr()
            };
            let _ = exec(
                2,
                p2u(es),
                11,
                2,
                &[p2u(c"Scope Row Matching".as_ptr()), p2u(match_str)],
            )?;
            if analyze && !rt.router.is_null() {
                let _ = exec(
                    2,
                    p2u(es),
                    12,
                    2,
                    &[p2u(c"Scope Granules Kept".as_ptr()), rt.kept as u64],
                )?;
                let _ = exec(
                    2,
                    p2u(es),
                    12,
                    2,
                    &[p2u(c"Scope Granules Total".as_ptr()), rt.total as u64],
                )?;
            }
            Ok(())
        })
    }
}

/// Direct C-ABI export of `sift_plan_extra_children` (called from `compat_plan.h` on PG 17).
///
/// # Safety
/// `p` must be a valid PG `Plan*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_extra_children(p: *const c_void) -> *mut c_void {
    unsafe { scope_pg_call(ptr::null_mut(), || Ok(u2p(pg(12, p2u(p), 0, 5)?[2]))) }
}

fn reads_scope_cscan(cs: u64) -> Result<bool, SiftError> {
    let cs7 = pg(12, cs, 0, 7)?;
    let is_push = (cs7[3] & 1) != 0;
    let has_spec = (cs7[3] & 2) != 0;
    let is_sc = (cs7[3] & 4) != 0;
    if is_push || has_spec {
        let priv_l = pg(12, cs, 0, 6)?[3];
        let src = if is_push {
            list_nth(priv_l, 0)?
        } else {
            priv_l
        };
        let spec = cat(5, src, 14, 4, &[0])?[0];
        let sp = cat(5, spec, 4, 6, &[])?;
        let ok = sp[0] != 0 && !unsafe { (*u2p::<CSiftAggScopeRoute>(sp[0])).keys }.is_null();
        let _ = cat(5, spec, 7, 4, &[])?;
        return Ok(ok || is_sc);
    }
    Ok(is_sc)
}

fn collect_index_scope_rels(index: u64, mut rels: u64) -> Result<u64, SiftError> {
    let nspecs = cat(5, index, 19, 4, &[])?[0] as i32;
    let mut legs: [CSiftScopeLeg; 2] = unsafe { MaybeUninit::zeroed().assume_init() };
    for ord in 0..nspecs {
        let n = cat(5, index, 17, 4, &[ord as u64, p2u(legs.as_mut_ptr())])?[0] as i32;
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
            let ps = pg(12, a, 0, 8)?;
            out[0] = ps[0];
            out[1] = ps[1];
        }
        300 | 303 => {
            let p5 = pg(12, a, 0, 5)?;
            let t = tag(a)?;
            let mut kids = p5[2];
            if kids == 0 && t == 50 {
                kids = list_make1(p5[3])?;
            }
            out[1] = p5[0];
            out[2] = p5[1];
            out[3] = kids;
            if op == 303 {
                let p6 = pg(12, a, 0, 6)?;
                let mut found = -1i64;
                for list in [p6[0], p5[3], p6[1], p6[2]] {
                    if list != 0 {
                        let r = cat(2, list, c as u64, 0, &[0, 0, 0, 0, 0, 0, 0, 4])?[0] as i64;
                        if r >= 0 {
                            found = r;
                            break;
                        }
                    }
                }
                out[0] = found as u64;
            } else if (1..=3).contains(&c) && t == 65 {
                out[0] = match c {
                    1 => u64::from(reads_scope_cscan(a)?),
                    2 => u64::from((pg(12, a, 0, 7)?[3] & 4) != 0),
                    _ => u64::from((pg(12, a, 0, 7)?[3] & 8) != 0),
                };
            } else if c == 10 {
                let rtab = pg(12, b, 0, 8)?[2];
                let rels = in_u64[0];
                let rti = pg(12, a, 0, 9)?[0] as i32;
                if rti > 0 {
                    let roid = pg(9, list_nth(rtab, rti - 1)?, 0, 1)?[0] as u32;
                    if list_member_oid(rels, roid)? {
                        out[0] = 1;
                    }
                }
                if out[0] == 0 && t == 65 && (pg(12, a, 0, 7)?[3] & 2) != 0 {
                    let spec = cat(5, pg(12, a, 0, 6)?[3], 14, 4, &[0])?[0];
                    let sp = cat(5, spec, 4, 6, &[])?;
                    let is_tab = (sp[2] >> 32) != 0;
                    let target_oid = if is_tab {
                        sp[2] as u32
                    } else {
                        cat(3, sp[2] as u32 as u64, 9, 1, &[])?[0] as u32
                    };
                    if list_member_oid(rels, target_oid)? {
                        out[0] = 1;
                    }
                    let _ = cat(5, spec, 7, 4, &[])?;
                }
                if out[0] == 0 && t == 65 {
                    let crelids = pg(12, a, 0, 7)?[2];
                    let mut r = bms_next(crelids, -1)?;
                    while r >= 0 {
                        let roid = pg(9, list_nth(rtab, r - 1)?, 0, 1)?[0] as u32;
                        if list_member_oid(rels, roid)? {
                            out[0] = 1;
                            break;
                        }
                        r = bms_next(crelids, r)?;
                    }
                }
            } else if c == 11 && t == 50 {
                let rti = pg(12, a, 0, 9)?[0] as i32;
                let rtab = pg(12, b, 0, 8)?[2];
                if rti > 0 && (pg(9, list_nth(rtab, rti - 1)?, 0, 0)?[0] & 16) != 0 {
                    out[0] = p5[3];
                }
            }
        }
        301 => {
            let rtab = pg(12, a, 0, 8)?[2];
            let mut rels = 0u64;
            for i in 0..list_len(rtab)? {
                let rte = list_nth(rtab, i)?;
                let r0 = pg(9, rte, 0, 0)?;
                let r1 = pg(9, rte, 0, 1)?;
                if (r0[0] & 0xF) != 5 || (r1[1] as u8) != b'r' {
                    continue;
                }
                let oid = cat(3, r1[0], 11, 1, &[])?[0];
                let heap = cat(3, oid, 3, 0, &[PG_LOCK_ACCESS_SHARE])?[0];
                let ixs = cat(5, heap, 16, 4, &[])?[0];
                for j in 0..list_len(ixs)? {
                    let ix = cat(
                        3,
                        u64::from(list_nth_oid(ixs, j)?),
                        1,
                        0,
                        &[PG_LOCK_ACCESS_SHARE],
                    )?[0];
                    rels = collect_index_scope_rels(ix, rels)?;
                    let _ = cat(3, ix, 7, 0, &[PG_LOCK_ACCESS_SHARE])?;
                }
                let _ = cat(3, heap, 8, 0, &[PG_LOCK_ACCESS_SHARE])?;
            }
            out[0] = rels;
        }
        306 => {
            // SAFETY: `a` is valid `CSiftAggScopeRoute*`.
            let r = unsafe { &*u2p::<CSiftAggScopeRoute>(a) };
            out[0] = u64::from(r.summary_oid)
                | ((r.ord as u32 as u64) << 32)
                | (u64::from(r.once) << 63);
            out[1] = p2u(r.keys);
            out[2] = p2u(r.next);
        }
        _ => {}
    }
    Ok(out)
}

/// Direct C-ABI export of `sift_agg_scope_route_same`.
///
/// # Safety
/// `a` and `b` must be null or valid `SiftAggScopeRoute*`.
#[unsafe(no_mangle)]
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

/// Direct C-ABI export of `sift_agg_scope_planned`.
///
/// # Safety
/// `ps` must be a valid PG `PlannedStmt*`.
pub unsafe extern "C" fn sift_agg_scope_planned(ps: *const c_void) -> bool {
    unsafe {
        scope_pg_call(false, || {
            let h = PgScopeHost::new(&host_ext);
            run_stmt_has(&h, p2u(ps), 0)
        })
    }
}

/// Direct C-ABI export of `sift_agg_scope_scan_planned`.
///
/// # Safety
/// `ps` must be a valid PG `PlannedStmt*`.
pub unsafe extern "C" fn sift_agg_scope_scan_planned(ps: *const c_void) -> bool {
    unsafe {
        scope_pg_call(false, || {
            let h = PgScopeHost::new(&host_ext);
            run_stmt_has(&h, p2u(ps), 1)
        })
    }
}

/// Direct C-ABI export of `sift_agg_scope_placed`.
///
/// # Safety
/// `ps` must be a valid PG `PlannedStmt*`.
pub unsafe extern "C" fn sift_agg_scope_placed(ps: *const c_void) -> *const c_char {
    unsafe {
        scope_pg_call(ptr::null(), || {
            let col_am = cat(3, 0, 100, 4, &[])?[1] as u32;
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

/// Direct C-ABI export of `sift_agg_scope_unread`.
///
/// # Safety
/// `ps` must be a valid PG `PlannedStmt*`.
fn unread_plain_rel_oid(rte: u64) -> Result<Option<u64>, SiftError> {
    let r0 = pg(9, rte, 0, 0)?;
    let r1 = pg(9, rte, 0, 1)?;
    if (r0[0] & 0xF) != 5 || (r1[1] as u8) != b'r' {
        return Ok(None);
    }
    Ok(Some(r1[0]))
}

pub unsafe extern "C" fn sift_agg_scope_unread(ps: *const c_void) -> *const c_char {
    unsafe {
        scope_pg_call(ptr::null(), || {
            let col_am = cat(3, 0, 100, 4, &[])?[1] as u32;
            if col_am == 0 || sift_agg_scope_planned(ps) {
                return Ok(ptr::null());
            }
            let rtab = pg(12, p2u(ps), 0, 8)?[2];
            let nr = list_len(rtab)?;
            let guc = guc_snapshot()?.0;
            for i in 0..nr {
                let Some(rel_oid) = unread_plain_rel_oid(list_nth(rtab, i)?)? else {
                    continue;
                };
                let oid = cat(3, rel_oid, 11, 1, &[])?[0];
                let heap = cat(3, oid, 3, 0, &[PG_LOCK_ACCESS_SHARE])?[0];
                let ixs = cat(5, heap, 16, 4, &[])?[0];
                let mut why: *const c_char = ptr::null();
                for j in 0..list_len(ixs)? {
                    if !why.is_null() {
                        continue;
                    }
                    let ixoid = list_nth_oid(ixs, j)?;
                    let index = cat(3, u64::from(ixoid), 1, 0, &[PG_LOCK_ACCESS_SHARE])?[0];
                    let ixrels = collect_index_scope_rels(index, 0)?;
                    let mut holds = false;
                    for k in 0..nr {
                        let rr = list_nth(rtab, k)?;
                        let rr0 = pg(9, rr, 0, 0)?;
                        let rr1 = pg(9, rr, 0, 1)?;
                        if (rr0[0] & 0xF) == 5
                            && rr1[0] != rel_oid
                            && list_member_oid(ixrels, rr1[0] as u32)?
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
                                let rr = list_nth(rtab, k)?;
                                if (pg(9, rr, 0, 0)?[0] & 0xF) == 5
                                    && pg(6, pg(9, rr, 0, 1)?[0], 0, 39)?[0] != 0
                                {
                                    rls = true;
                                }
                            }
                        }
                        why = scope_route_unread_msg((guc & 1) != 0, (guc & 2) != 0, hs, rls);
                        if why.is_null() {
                            let rn = crate::guard::cstr_or_empty(u2p::<c_char>(
                                cat(3, rel_oid, 5, 1, &[])?[0],
                            ));
                            let msg = if !hs {
                                format!(
                                    "no SiftAgg scan of \"{rn}\" is planned, so its join to the scope relation runs as written (the arms index and single say why the scan is not planned)"
                                )
                            } else {
                                let iname = crate::guard::cstr_or_empty(u2p::<c_char>(
                                    cat(3, u64::from(ixoid), 5, 1, &[])?[0],
                                ));
                                format!(
                                    "the SiftAgg scan of \"{rn}\" does not take its join to the scope relation of index {iname} as a scope read"
                                )
                            };
                            why = cstr_to_pg(&msg)?;
                        }
                    }
                    let _ = cat(3, index, 7, 0, &[PG_LOCK_ACCESS_SHARE])?;
                }
                let _ = cat(3, heap, 8, 0, &[PG_LOCK_ACCESS_SHARE])?;
                if !why.is_null() {
                    return Ok(why);
                }
            }
            Ok(ptr::null())
        })
    }
}
