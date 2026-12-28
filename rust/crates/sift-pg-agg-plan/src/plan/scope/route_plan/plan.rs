use super::*;
use crate::guard;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::cat;
use crate::plan::scope::pg::exec;
use crate::plan::scope::pg::nodes;
use core::ffi::c_void;
/* ---- Route plan (`agg_plan_scope_route_plan.c`) ---- */
pub fn rescan_param(n: u64) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    if tag(n)? == 9 && nodes::param_paramkind_fields(n as usize as *mut c_void)? != 0 {
        return Ok(true);
    }
    let kids = cat::walk_expr_children(n)?;
    for i in 0..list_len(kids)? {
        if rescan_param(list_nth(kids, i)?)? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub fn card_route_share_pg(
    relid: u32,
    is_table: bool,
    member_col: i32,
    row_share: f64,
) -> Result<f64, SiftError> {
    let vr = crate::plan::scope::pg::cat_ops::rel_card_view(
        u64::from(relid),
        is_table,
        member_col.max(0) as u64,
        false,
    )?;
    let has_cs = vr[0] != 0 && (vr[0] & 1) != 0;
    let total_granules = vr[1] as u32;
    let total_live_rows = vr[2];
    let zov = f64::from_bits(vr[3]);
    let (est, wc) = card_route_share(has_cs, total_granules, total_live_rows, zov, row_share);
    if wc != RouteWhyCode::None {
        ROUTE_WHY.with(|c| c.set(route_why_ptr(wc as u8) as usize));
    }
    Ok(est)
}
pub fn route_exact_share_memo(
    ops: *mut c_void,
    relid: u32,
    is_table: bool,
    summary_oid: u32,
    ord: i32,
    k: &[i64],
) -> Result<f64, SiftError> {
    let cat_info = cat::tail::catalog_state()?;
    let inval = cat_info.2;
    let cid = cat_info.3 as u32;
    let memo = cat::tail::plan_memo_state()?;
    let (mut use_cache, mut cache_epoch, mut max_entries) = (false, 0u64, 0usize);
    if memo.0 != 0 {
        cache_epoch = memo.2;
        max_entries = guc_snapshot()?.3;
        use_cache = true;
        if let Some(ex) =
            route_exact_cache_get_rs(crate::plan::scope::options::RouteExactCacheGetRsArgs {
                cache_epoch,
                max_entries,
                inval,
                cid,
                relid,
                summary_oid,
                ord,
                keys: k,
            })
        {
            return Ok(ex);
        }
    }
    let rel = cat::source_open(u64::from(relid), u64::from(is_table))?;
    let summary = cat::index_open(u64::from(summary_oid))?;
    let cur_cx = exec::current_context()?;
    let rcx = exec::create_context(
        cur_cx,
        c"sift route share".as_ptr().cast_mut().cast::<c_void>(),
    )?;
    let snap = cat::tail::watched_snapshot()?;
    let r = exec::host_operation(
        exec::HostOperation::Store,
        ops,
        0,
        [
            (rel) as usize as u64,
            (summary) as usize as u64,
            ord as u64,
            (snap) as usize as u64,
            (k.as_ptr().cast_mut().cast::<c_void>()) as usize as u64,
            k.len() as u64,
            rcx as usize as u64,
        ],
    )?[0];
    let mut exact = 1.0f64;
    if r != 0 {
        let cnts = exec::host_operation(exec::HostOperation::Store, ops, 3, [r])?;
        let (kept, total) = (cnts[0] as i64, cnts[1] as i64);
        if total > 0 && kept < total {
            exact = kept as f64 / total as f64;
        }
    }
    let _ = exec::delete_context(rcx)?;
    let _ = cat::index_close(summary, PG_LOCK_ACCESS_SHARE)?;
    let _ = cat::source_close(rel, u64::from(is_table))?;
    if use_cache {
        route_exact_cache_put_rs(crate::plan::scope::options::RouteExactCachePutRsArgs {
            cache_epoch,
            max_entries,
            inval,
            cid,
            relid,
            summary_oid,
            ord,
            keys: k,
            exact,
        });
    }
    Ok(exact)
}
#[derive(Debug)]
pub struct RouteShareSummaryArgs {
    pub ops: *const c_void,
    pub relid: u32,
    pub is_table: bool,
    pub summary_oid: u32,
    pub ord: i32,
    pub keys: *const c_void,
    pub member_col: i32,
    pub join_share: f64,
}
pub fn route_share_summary(
    RouteShareSummaryArgs {
        ops,
        relid,
        is_table,
        summary_oid,
        ord,
        keys,
        member_col,
        join_share,
    }: RouteShareSummaryArgs,
) -> Result<f64, SiftError> {
    ROUTE_WHY.with(|c| c.set(0));
    ROUTE_USED_JOIN_SHARE.with(|c| c.set(false));
    let fl = if ops.is_null() {
        0
    } else {
        exec::host_operation(exec::HostOperation::Store, ops.cast_mut(), 100, [])?[0]
    };
    if (fl & (1 | 2 | 8)) != (1 | 2 | 8) || relid == 0 {
        ROUTE_WHY.with(|c| c.set(route_why_ptr(1) as usize));
        return Ok(1.0);
    }
    let (ek_t, ek) = strip_relabel((keys.cast_mut()) as usize as u64)?;
    let mut stack = [0i64; 64];
    let (n, kptr) = if ek_t == 2 && scope_pg::constant(ek, 0)?[0] == 0 {
        let kc = scope_pg::constant(ek, 0)?;
        route_keys_eval(kc[1] as u32, kc[2], &mut stack)?
    } else {
        (-1, ptr::null_mut())
    };
    let cat_info = cat::tail::catalog_state()?;
    let inval = cat_info.2;
    let cid = cat_info.3 as u32;
    let active_snap = ((cat_info.3 >> 32) & 1) != 0;
    let jsbp = if join_share > 0.0 {
        (join_share.min(1.0) * 10000.0 + 0.5) as i32
    } else {
        -1
    };
    let (mut use_cache, mut cache_epoch, mut max_entries) = (false, 0u64, 0usize);
    let k_slice = if n >= 0 {
        unsafe { guard::opt_slice(kptr, n as usize) }
    } else {
        &[]
    };
    if n >= 0 {
        let memo = cat::tail::plan_memo_state()?;
        if memo.0 != 0 {
            cache_epoch = memo.2;
            max_entries = guc_snapshot()?.3;
            use_cache = true;
            if let Some((cs, cw, cj)) =
                route_share_cache_get_rs(crate::plan::scope::options::RouteShareCacheGetRsArgs {
                    cache_epoch,
                    max_entries,
                    inval,
                    cid,
                    relid,
                    summary_oid,
                    ord,
                    member_col,
                    keys: k_slice,
                    jsbp,
                })
            {
                if !kptr.is_null() && kptr != stack.as_mut_ptr() {
                    pg_free(kptr.cast())?;
                }
                ROUTE_WHY.with(|c| c.set(route_why_ptr(cw) as usize));
                ROUTE_USED_JOIN_SHARE.with(|c| c.set(cj));
                return Ok(cs);
            }
        }
    }
    if n >= 0 {
        let vr =
            crate::plan::scope::pg::cat_ops::rel_card_view(u64::from(relid), is_table, 0, false)?;
        let has_v = vr[0] != 0;
        let n_scope = (vr[1] >> 32) as u32;
        let live_rows = vr[2];
        let (mut share, mut key_share, mut used_join) = (1.0f64, -1.0f64, false);
        if n > 0 && ord == 0 && has_v && n_scope > 0 && live_rows > 0 {
            let sr = f64::from_bits(cat::tail::card_scope_rows(
                vr[0] as usize as *mut c_void,
                kptr.cast(),
                n as u64,
            )?);
            key_share = (sr / live_rows as f64).clamp(0.0, 1.0);
            share = card_route_share_pg(relid, is_table, member_col, key_share)?;
        } else if n > 0 && summary_oid != 0 && has_v && live_rows > 0 {
            let kr = exec::host_operation(
                exec::HostOperation::Store,
                ops.cast_mut(),
                5,
                [
                    u64::from(relid),
                    u64::from(summary_oid),
                    ord as u64,
                    (kptr.cast::<c_void>()) as usize as u64,
                    n as u64,
                ],
            )?;
            if kr[0] != 0 {
                key_share = (kr[1] as f64 / live_rows as f64).clamp(0.0, 1.0);
                share = card_route_share_pg(relid, is_table, member_col, key_share)?;
            } else if join_share > 0.0 {
                used_join = true;
                share = card_route_share_pg(relid, is_table, member_col, join_share)?;
            } else {
                used_join = true;
                ROUTE_WHY.with(|c| c.set(route_why_ptr(if ord != 0 { 6 } else { 2 }) as usize));
            }
        } else if n > 0 && join_share > 0.0 {
            used_join = true;
            share = card_route_share_pg(relid, is_table, member_col, join_share)?;
        } else {
            used_join = true;
            ROUTE_WHY.with(|c| {
                c.set(route_why_ptr(if n == 0 {
                    5
                } else if ord != 0 {
                    6
                } else {
                    2
                }) as usize)
            });
        }
        if share >= 1.0 && key_share <= ROUTE_SHARE_MAX && n > 0 && summary_oid != 0 && active_snap
        {
            let er = exec::host_operation(
                exec::HostOperation::Store,
                ops.cast_mut(),
                6,
                [
                    u64::from(summary_oid),
                    ord as u64,
                    (kptr.cast::<c_void>()) as usize as u64,
                    n as u64,
                ],
            )?;
            let exact = if er[0] != 0 {
                f64::from_bits(er[1])
            } else {
                route_exact_share_memo(ops.cast_mut(), relid, is_table, summary_oid, ord, k_slice)?
            };
            if exact <= ROUTE_SHARE_MAX {
                share = exact;
                ROUTE_WHY.with(|c| c.set(0));
            }
        }
        if use_cache {
            let wc = route_why_code(ROUTE_WHY.with(Cell::get) as *const c_char);
            route_share_cache_put_rs(crate::plan::scope::options::RouteShareCachePutRsArgs {
                cache_epoch,
                max_entries,
                inval,
                cid,
                relid,
                summary_oid,
                ord,
                member_col,
                keys: k_slice,
                jsbp,
                share,
                why_code: wc,
                used_join_share: used_join,
            });
        }
        if !kptr.is_null() && kptr != stack.as_mut_ptr() {
            pg_free(kptr.cast())?;
        }
        ROUTE_USED_JOIN_SHARE.with(|c| c.set(used_join));
        return Ok(share);
    }
    ROUTE_USED_JOIN_SHARE.with(|c| c.set(true));
    if join_share > 0.0 {
        card_route_share_pg(relid, is_table, member_col, join_share)
    } else {
        Ok(1.0)
    }
}
pub unsafe extern "C" fn sift_agg_scope_plan_route_share(p: *const c_void, join_share: f64) -> f64 {
    unsafe {
        scope_pg_call(1.0, || {
            let ap = nodes::aggplan_spec_route_fields((p.cast_mut()) as usize as u64)?;
            let r = u2p::<CSiftAggScopeRoute>(ap.0);
            if r.is_null() {
                return Ok(1.0);
            }
            let r_mut = &mut *r;
            if r_mut.share < 0.0 {
                let relid = ap.2 as u32;
                let is_table = ((ap.2 >> 32) & 1) != 0;
                let mut shares = [1.0f64; SIFT_AGG_SCOPE_ROUTES_MAX + 1];
                let mut ns = 1usize;
                shares[0] = route_share_summary(RouteShareSummaryArgs {
                    ops: u2p(ap.1),
                    relid,
                    is_table,
                    summary_oid: r_mut.summary_oid,
                    ord: r_mut.ord,
                    keys: r_mut.keys,
                    member_col: r_mut.member_col,
                    join_share,
                })?;
                let wc = route_why_code(ROUTE_WHY.with(Cell::get) as *const c_char);
                let mut cur = r_mut.next;
                while !cur.is_null() && ns <= SIFT_AGG_SCOPE_ROUTES_MAX {
                    let nr = &*cur;
                    shares[ns] = if nr.share >= 0.0 {
                        nr.share
                    } else {
                        route_share_summary(RouteShareSummaryArgs {
                            ops: u2p(ap.1),
                            relid,
                            is_table,
                            summary_oid: nr.summary_oid,
                            ord: nr.ord,
                            keys: nr.keys,
                            member_col: nr.member_col,
                            join_share: -1.0,
                        })?
                    };
                    ns += 1;
                    cur = nr.next;
                }
                let (comb, out_wc) = combine_route_chain_shares(shares[0], wc, &shares[1..ns]);
                r_mut.share = comb;
                r_mut.why = route_why_ptr(out_wc);
            }
            Ok(r_mut.share)
        })
    }
}
#[derive(Copy, Clone, Debug)]
pub struct RouteCand {
    route: CSiftAggScopeRoute,
    needs_join_share: bool,
}
pub fn append_route_node(
    tail: &mut *mut *mut CSiftAggScopeRoute,
    src: &CSiftAggScopeRoute,
) -> Result<(), SiftError> {
    let node = pg_alloc_typed::<CSiftAggScopeRoute>(1, true)?;
    unsafe {
        *node = *src;
        (*node).next = ptr::null_mut();
        **tail = node;
        *tail = &raw mut (*node).next;
    }
    Ok(())
}
pub unsafe extern "C" fn sift_agg_scope_route_attach(p: *mut c_void) {
    unsafe {
        scope_pg_call((), || {
            let cands = core::cell::RefCell::new(Vec::<RouteCand>::with_capacity(
                SIFT_AGG_SCOPE_ROUTES_MAX,
            ));
            let _ext = PgScopeHost::bind(|op, a, b, c, in_u64, in_i32, _| {
                let mut out = [0u64; 4];
                match op {
                    200 => out[0] = u64::from(member_equality(a, b as u32)?),
                    201 => {
                        let guc = guc_snapshot()?.0;
                        let ap0 = nodes::aggplan_spec_route_fields(a)?;
                        let ap1 = nodes::aggplan_rel_fields(a)?;
                        let ap2 = nodes::aggplan_spec_ext_fields(a)?;
                        let is_tab = ((ap0.2 >> 32) & 1) != 0;
                        let nparts = (ap0.2 >> 33) as u32;
                        let fl = if ap0.1 != 0 {
                            exec::host_operation(
                                exec::HostOperation::Store,
                                ap0.1 as usize as *mut c_void,
                                100,
                                [],
                            )?[0]
                        } else {
                            0
                        };
                        let (ndims, qf) = if ap2.0 != 0 {
                            let d3 = nodes::plan_spec_fields(a, 0)?.3;
                            (d3 as u32, (d3 >> 32) != 0)
                        } else {
                            (0, false)
                        };
                        let ok = (guc & 1) != 0
                            && ap0.0 == 0
                            && ap2.0 != 0
                            && !qf
                            && (is_tab || ap1[1] != 0)
                            && nparts == 0
                            && (fl & 64) != 0;
                        out[0] = u64::from(ok);
                        out[1] = if ok { u64::from(ndims) } else { 0 };
                        out[2] = scope_pg::relation_base(ap1[0] as usize as *mut c_void)?.0;
                        out[3] = ap0.3;
                    }
                    202 => {
                        let ap0 = nodes::aggplan_spec_route_fields(a)?;
                        let ap1 = nodes::aggplan_rel_fields(a)?;
                        let ap2 = nodes::aggplan_spec_ext_fields(a)?;
                        let xd = nodes::plan_spec_fields(a, c as u64)?;
                        if b == 0 {
                            let dim = list_nth(ap2.1, c)?;
                            let d3 = scope_pg::relation_shape(dim as usize as *mut c_void)?;
                            out[0] = xd.0 & 0xFFFF;
                            out[1] = dim;
                            out[2] = u64::from((d3.0 & 1) != 0);
                            out[3] = d3.1;
                        } else {
                            let k = in_i32[0] as u64;
                            let xk = nodes::plan_spec_ext_fields(a, ((c as u64) << 16) | k)?;
                            let mode = ((xd.0 >> 32) & 0xFF) as u32;
                            let first_row = ((xd.0 >> 40) & 1) != 0;
                            let probed = ((xd.0 >> 41) & 1) != 0;
                            let fsrc = (xk.0 & 0xFFFF) as u32;
                            let fatt = ((xk.0 >> 16) & 0xFFFF) as u16 as i16;
                            let kcol = ((xk.0 >> 32) & 0xFFFF) as u16 as i16;
                            let kx = xk.1 as u32 as i32;
                            let kres = (xk.1 >> 32) as u32 as i32;
                            let is_tab = ((ap0.2 >> 32) & 1) != 0;
                            let ix_ncols = if ap1[1] != 0 {
                                ((nodes::indexoptinfo_indexoid_fields(
                                    ap1[1] as usize as *mut c_void,
                                )?
                                .2 >> 24)
                                    & 0xFFFF) as i16
                            } else {
                                0
                            };
                            let ok = routing_key_ok(
                                mode == 1 || mode == 3,
                                fsrc == 0,
                                kx,
                                kres,
                                first_row,
                                probed,
                            ) && (ap1[1] == 0 || fatt <= ix_ncols);
                            out[0] = u64::from(ok);
                            if ok {
                                let fa = if is_tab {
                                    fatt
                                } else {
                                    nodes::indexoptinfo_indexkeys_fields(
                                        ap1[1] as usize as *mut c_void,
                                        (fatt - 1) as u64,
                                    )?
                                    .0 as i16
                                };
                                out[1] = fa as u16 as u64;
                                out[2] = kcol as u16 as u64;
                            }
                        }
                    }
                    203 => {
                        let ap0 = nodes::aggplan_spec_route_fields(a)?;
                        let ap1 = nodes::aggplan_rel_fields(a)?;
                        let xd = nodes::plan_spec_fields(a, c as u64)?;
                        let k = in_i32[0] as u64;
                        let xk = nodes::plan_spec_ext_fields(a, ((c as u64) << 16) | k)?;
                        let fatt = ((xk.0 >> 16) & 0xFFFF) as u16 as i16;
                        let rk = exec::host_operation(
                            exec::HostOperation::Store,
                            ap0.1 as usize as *mut c_void,
                            7,
                            [
                                ap0.3,
                                ap1[0],
                                in_u64[0],
                                ap1[1],
                                in_i32[1] as i16 as u64,
                                in_i32[2] as i16 as u64,
                            ],
                        )?;
                        let mut cv = cands.borrow_mut();
                        if rk[0] != 0 {
                            let ord = rk[1] as i64 as i32;
                            let keys = rk[2] as usize as *mut c_void;
                            let summary = rk[3] as u32;
                            let has_rp = rescan_param((keys) as usize as u64)?;
                            let _ = cat::tail::set_aggplan_route_why(
                                a,
                                if has_rp {
                                    c"rescan_param".as_ptr().cast_mut().cast::<c_void>()
                                } else {
                                    core::ptr::null_mut::<c_void>()
                                },
                            )?;
                            if !has_rp {
                                let relid = ap0.2 as u32;
                                let is_tab = ((ap0.2 >> 32) & 1) != 0;
                                let share = route_share_summary(RouteShareSummaryArgs {
                                    ops: u2p(ap0.1),
                                    relid,
                                    is_table: is_tab,
                                    summary_oid: summary,
                                    ord,
                                    keys,
                                    member_col: i32::from(fatt),
                                    join_share: -1.0,
                                })?;
                                let d0 = scope_pg::relation_base(b as usize as *mut c_void)?;
                                let d3 = scope_pg::relation_shape(b as usize as *mut c_void)?;
                                let joined = (d3.0 & 1) == 0
                                    || (scope_pg::range_entry(rte_fetch(
                                        ap0.3 as usize as *mut c_void,
                                        d0.0 as u32,
                                    )?)?
                                    .0 & 0xF)
                                        != 5;
                                let mode = ((xd.0 >> 32) & 0xFF) as u32;
                                let cand = RouteCand {
                                    route: CSiftAggScopeRoute {
                                        summary_oid: summary,
                                        ord,
                                        keys: keys,
                                        dim: c,
                                        joined,
                                        once: mode == 3,
                                        _pad0: [0; 2],
                                        member_col: i32::from(fatt),
                                        _pad1: 0,
                                        share,
                                        why: ROUTE_WHY.with(Cell::get) as *const c_char,
                                        router: ptr::null(),
                                        active_summary_oid: 0,
                                        active_ord: 0,
                                        kept: 0,
                                        total: 0,
                                        next: ptr::null_mut(),
                                    },
                                    needs_join_share: ROUTE_USED_JOIN_SHARE.with(Cell::get),
                                };
                                let nkeys_xd = (xd.0 & 0xFFFF) as i32;
                                let npay_xd = ((xd.0 >> 16) & 0xFFFF) as i32;
                                if nkeys_xd == 1 && npay_xd == 0 && xd.1 == 0 && xd.2 == 0 {
                                    let _ = cat::tail::set_plan_spec_fields(
                                        a as usize as *mut c_void,
                                        c as u64,
                                        u64::from(summary),
                                        ord as u64,
                                        keys,
                                    )?;
                                }
                                let mut sh = [0.0f64; SIFT_AGG_SCOPE_ROUTES_MAX];
                                let mut on = [false; SIFT_AGG_SCOPE_ROUTES_MAX];
                                let mut dup_idx = -1i32;
                                for (i, item) in cv.iter().enumerate() {
                                    sh[i] = item.route.share;
                                    on[i] = item.route.once;
                                    if dup_idx < 0
                                        && item.route.summary_oid == summary
                                        && item.route.ord == ord
                                        && expr_eq(item.route.keys, keys)?
                                    {
                                        dup_idx = i as i32;
                                    }
                                }
                                let cur_len = cv.len();
                                let (ins, slot, new_len) = route_cand_insert_slot(
                                    &sh[..cur_len],
                                    &on[..cur_len],
                                    dup_idx,
                                    cand.route.share,
                                    cand.route.once,
                                );
                                if ins != 0 {
                                    if slot < cur_len {
                                        cv[slot] = cand;
                                    } else {
                                        cv.push(cand);
                                    }
                                    cv.truncate(new_len);
                                }
                            }
                        }
                        out[0] = cv.len() as u64;
                    }
                    204 => {
                        let cv = cands.borrow();
                        let n = (c as usize).min(cv.len());
                        let mut sh = [0.0f64; SIFT_AGG_SCOPE_ROUTES_MAX];
                        let mut on = [false; SIFT_AGG_SCOPE_ROUTES_MAX];
                        let mut nj = [false; SIFT_AGG_SCOPE_ROUTES_MAX];
                        let mut order = [0i32; SIFT_AGG_SCOPE_ROUTES_MAX];
                        for i in 0..n {
                            sh[i] = cv[i].route.share;
                            on[i] = cv[i].route.once;
                            nj[i] = cv[i].needs_join_share;
                        }
                        let (comb, clear_why) =
                            rank_and_combine_routes(&sh[..n], &on[..n], &nj[..n], &mut order[..n]);
                        let _ = cat::tail::set_aggplan_route_why(a, core::ptr::null_mut())?;
                        let mut head = ptr::null_mut();
                        let mut tail: *mut *mut CSiftAggScopeRoute = &raw mut head;
                        for &idx in &order[..n] {
                            append_route_node(&mut tail, &cv[idx as usize].route)?;
                        }
                        if !head.is_null() {
                            (*head).share = comb;
                            (*head).why = if clear_why {
                                ptr::null()
                            } else {
                                cv[order[0] as usize].route.why
                            };
                        }
                        let _ = cat::tail::set_aggplan_spec_route(a, head.cast())?;
                    }
                    205 => {
                        let ap0 = nodes::aggplan_spec_route_fields(a)?;
                        let ap1 = nodes::aggplan_rel_fields(a)?;
                        let ap2 = nodes::aggplan_spec_ext_fields(a)?;
                        let fl = exec::host_operation(
                            exec::HostOperation::Store,
                            ap0.1 as usize as *mut c_void,
                            100,
                            [],
                        )?[0];
                        if (fl & (128 | 4)) == (128 | 4) {
                            let is_tab = ((ap0.2 >> 32) & 1) != 0;
                            let ix_ncols = if ap1[1] != 0 {
                                ((nodes::indexoptinfo_indexoid_fields(
                                    ap1[1] as usize as *mut c_void,
                                )?
                                .2 >> 24)
                                    & 0xFFFF) as i16
                            } else {
                                0
                            };
                            for d in 0..c {
                                let xd = nodes::plan_spec_fields(a, d as u64)?;
                                if (xd.0 & 0xFFFF) == 0 {
                                    continue;
                                }
                                let xk = nodes::plan_spec_ext_fields(a, (d as u64) << 16)?;
                                let mode = ((xd.0 >> 32) & 0xFF) as u32;
                                let first_row = ((xd.0 >> 40) & 1) != 0;
                                let probed = ((xd.0 >> 41) & 1) != 0;
                                let fsrc = (xk.0 & 0xFFFF) as u32;
                                let fatt = ((xk.0 >> 16) & 0xFFFF) as u16 as i16;
                                let kx = xk.1 as u32 as i32;
                                let kres = (xk.1 >> 32) as u32 as i32;
                                let ftype = xk.2 as u32;
                                if !routing_key_ok(
                                    mode == 1 || mode == 3,
                                    fsrc == 0,
                                    kx,
                                    kres,
                                    first_row,
                                    probed,
                                ) || (ap1[1] != 0 && fatt > ix_ncols)
                                    || !is_int_type(ftype)
                                {
                                    continue;
                                }
                                let dim = list_nth(ap2.1, d)? as usize as *mut c_void;
                                let fa = if is_tab {
                                    fatt
                                } else {
                                    nodes::indexoptinfo_indexkeys_fields(
                                        ap1[1] as usize as *mut c_void,
                                        (fatt - 1) as u64,
                                    )?
                                    .0 as i16
                                };
                                let mut ords = [0i32; SIFT_AGG_SCOPE_ROUTES_MAX];
                                let mut sums = [0u32; SIFT_AGG_SCOPE_ROUTES_MAX];
                                let sc_ptr = exec::host_operation(
                                    exec::HostOperation::Scope,
                                    ap0.1 as usize as *mut c_void,
                                    6,
                                    [],
                                )?[0] as usize
                                    as *mut c_void;
                                let nm = route_members(
                                    crate::plan::scope::keys_cube::keys::RouteMembersArgs {
                                        scope: sc_ptr,
                                        root: u2p(ap0.3),
                                        fact: u2p(ap1[0]),
                                        dim,
                                        ix: u2p(ap1[1]),
                                        fact_att: fa,
                                        ords: ords.as_mut_ptr(),
                                        summaries: sums.as_mut_ptr(),
                                        cap: SIFT_AGG_SCOPE_ROUTES_MAX as i32,
                                    },
                                )?;
                                if nm > 0 {
                                    let d0 = scope_pg::relation_base(dim)?;
                                    let d3 = scope_pg::relation_shape(dim)?;
                                    let joined = (d3.0 & 1) == 0
                                        || (scope_pg::range_entry(rte_fetch(
                                            ap0.3 as usize as *mut c_void,
                                            d0.0 as u32,
                                        )?)?
                                        .0 & 0xF)
                                            != 5;
                                    let mut head = ptr::null_mut();
                                    let mut tail: *mut *mut CSiftAggScopeRoute = &raw mut head;
                                    for i in 0..nm as usize {
                                        let tmp = CSiftAggScopeRoute {
                                            summary_oid: sums[i],
                                            ord: ords[i],
                                            keys: ptr::null_mut(),
                                            dim: d,
                                            joined,
                                            once: mode == 3,
                                            _pad0: [0; 2],
                                            member_col: i32::from(fatt),
                                            _pad1: 0,
                                            share: -1.0,
                                            why: ptr::null(),
                                            router: ptr::null(),
                                            active_summary_oid: 0,
                                            active_ord: 0,
                                            kept: 0,
                                            total: 0,
                                            next: ptr::null_mut(),
                                        };
                                        append_route_node(&mut tail, &tmp)?;
                                    }
                                    let _ = cat::tail::set_aggplan_spec_route(a, head.cast())?;
                                    out[0] = 1;
                                    break;
                                }
                            }
                        }
                    }
                    206 => {
                        let _ = crate::plan::host::scope::summary::scope_index_advice(
                            a as usize as *mut core::ffi::c_void,
                            b as usize as *mut core::ffi::c_void,
                            in_i32[0] as i16 as u64,
                            in_i32[1] as i16 as u64,
                        )?;
                    }
                    _ => {}
                }
                Ok(out)
            });
            let h = PgScopeHost::new(&_ext);
            run_route_attach(&h, p2u(p))
        })
    }
}
pub unsafe extern "C" fn sift_agg_scope_route_price(p: *mut c_void, input_rows: f64) {
    unsafe {
        scope_pg_call((), || {
            sift_agg_scope_route_attach(p);
            let ap0 = nodes::aggplan_spec_route_fields((p) as usize as u64)?;
            if ap0.0 == 0 {
                return Ok(());
            }
            let ap1 = nodes::aggplan_rel_fields((p) as usize as u64)?;
            let ap2 = nodes::aggplan_spec_ext_fields((p) as usize as u64)?;
            let rel_rows =
                f64::from_bits(scope_pg::relation_size(ap1[0] as usize as *mut c_void)?[0]);
            let has_elem = ap1[3] != 0;
            let elem_tups = has_elem
                .then(|| {
                    Ok::<f64, SiftError>(f64::from_bits(
                        scope_pg::relation_paths(ap1[3] as usize as *mut c_void)?.3,
                    ))
                })
                .transpose()?;
            let js = route_price_join_share(input_rows, rel_rows, elem_tups);
            let rshare = sift_agg_scope_plan_route_share(p, js);
            let out_rel = ap1[2] as usize as *mut c_void;
            let normal = if !out_rel.is_null() {
                f64::from_bits(crate::plan::host::scope::summary::normal_cost(out_rel)?)
            } else {
                -1.0
            };
            let mut has_scope = false;
            if !out_rel.is_null() {
                let pl = scope_pg::relation_paths(out_rel)?.1;
                for i in 0..list_len(pl)? {
                    let p2 = nodes::path_startup_cost_fields(list_nth(pl, i)?)?;
                    if (p2.3 & 4) != 0 && (normal < 0.0 || f64::from_bits(p2.1) < normal) {
                        has_scope = true;
                        break;
                    }
                }
            }
            let key_share = f64::from_bits(ap2.2);
            let key_runs = f64::from_bits(ap2.3);
            if key_runs == 0.0 && !has_scope && rshare < key_share {
                let _ = cat::tail::set_aggplan_spec_key_share_fields(
                    p,
                    rshare.to_bits(),
                    1.0f64.to_bits(),
                )?;
            }
            Ok(())
        })
    }
}
pub fn route_pack_inner(r: *const CSiftAggScopeRoute) -> Result<u64, SiftError> {
    if r.is_null() {
        return Ok(0);
    }
    let rt = unsafe { &*r };
    let mut l = list_make1(cat::make_integer(rt.ord as i64 as u64)?)?;
    l = lappend(l, (rt.keys) as usize as u64)?;
    l = lappend(l, cat::boolean_node(u64::from(rt.once))? as usize as u64)?;
    l = lappend(l, cat::make_integer(rt.dim as i64 as u64)?)?;
    l = lappend(l, cat::boolean_node(u64::from(rt.joined))? as usize as u64)?;
    l = lappend(l, cat::make_integer(u64::from(rt.summary_oid))?)?;
    let sh_c = cat::make_const(u64::from(OID_FLOAT8), 0, 8, rt.share.to_bits(), 1, u64::MAX)?;
    l = lappend(l, sh_c as usize as u64)?;
    if !rt.next.is_null() {
        l = lappend(l, route_pack_inner(rt.next)?)?;
    }
    Ok(l)
}
pub unsafe extern "C" fn sift_agg_scope_route_pack(r: *const CSiftAggScopeRoute) -> *mut c_void {
    unsafe { scope_pg_call(ptr::null_mut(), || Ok(u2p(route_pack_inner(r)?))) }
}
pub fn route_unpack_inner(l: u64) -> Result<*mut CSiftAggScopeRoute, SiftError> {
    if l == 0 {
        return Ok(ptr::null_mut());
    }
    let n = list_len(l)?;
    let r = pg_alloc_typed::<CSiftAggScopeRoute>(1, true)?;
    let ord = nodes::integer_value(list_nth(l, 0)?)? as i64 as i32;
    let keys = list_nth(l, 1)? as usize as *mut c_void;
    let once = nodes::boolean_value(list_nth(l, 2)?)? != 0;
    let dim = nodes::integer_value(list_nth(l, 3)?)? as i64 as i32;
    let joined = nodes::boolean_value(list_nth(l, 4)?)? != 0;
    let summary_oid = if n > 5 {
        nodes::integer_value(list_nth(l, 5)?)? as u32
    } else {
        0
    };
    let share = if n > 6 {
        f64::from_bits(scope_pg::constant(list_nth(l, 6)?, 0)?[2])
    } else {
        -1.0
    };
    let next = if n > 7 {
        route_unpack_inner(list_nth(l, 7)?)?
    } else {
        ptr::null_mut()
    };
    unsafe {
        (*r).ord = ord;
        (*r).keys = keys;
        (*r).once = once;
        (*r).dim = dim;
        (*r).joined = joined;
        (*r).summary_oid = summary_oid;
        (*r).share = share;
        (*r).next = next;
    }
    Ok(r)
}
pub unsafe extern "C" fn sift_agg_scope_route_unpack(l: *const c_void) -> *mut CSiftAggScopeRoute {
    unsafe {
        scope_pg_call(ptr::null_mut(), || {
            route_unpack_inner((l.cast_mut()) as usize as u64)
        })
    }
}
