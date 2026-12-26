//! Submodule `plan` split from `scope_route_host_rt`.

use super::*;

/* ---- Route plan (`agg_plan_scope_route_plan.c`) ---- */

pub(crate) fn rescan_param(n: u64) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    if tag(n)? == 9 && pg(7, n, 0, 20)?[0] != 0 {
        return Ok(true);
    }
    let kids = cat(2, n, 0, 0, &[0, 0, 0, 0, 0, 0, 0, 2])?[0];
    for i in 0..list_len(kids)? {
        if rescan_param(list_nth(kids, i)?)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn card_route_share_pg(
    relid: u32,
    is_table: bool,
    member_col: i32,
    row_share: f64,
) -> Result<f64, SiftError> {
    let vr = cat(
        5,
        u64::from(relid),
        u64::from(is_table),
        2,
        &[member_col.max(0) as u64, 0],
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

#[allow(clippy::too_many_arguments)]
pub(crate) fn route_exact_share_memo(
    ops: u64,
    relid: u32,
    is_table: bool,
    summary_oid: u32,
    ord: i32,
    k: &[i64],
) -> Result<f64, SiftError> {
    let cat_info = cat(3, 0, 100, 4, &[])?;
    let inval = cat_info[2];
    let cid = cat_info[3] as u32;
    let memo = cat(5, 0, 3, 2, &[])?;
    let mut use_cache = false;
    let mut cache_epoch = 0u64;
    let mut max_entries = 0usize;
    if memo[0] != 0 {
        cache_epoch = memo[2];
        max_entries = guc_snapshot()?.3;
        use_cache = true;
        if let Some(ex) = route_exact_cache_get_rs(
            cache_epoch,
            max_entries,
            inval,
            cid,
            relid,
            summary_oid,
            ord,
            k,
        ) {
            return Ok(ex);
        }
    }
    let rel = cat(3, u64::from(relid), 5, 0, &[u64::from(is_table)])?[0];
    let summary = cat(3, u64::from(summary_oid), 1, 0, &[PG_LOCK_ACCESS_SHARE])?[0];
    let cur_cx = exec(1, 0, 0, 1, &[])?[0];
    let rcx = exec(1, cur_cx, 2, 1, &[p2u(c"sift route share".as_ptr())])?[0];
    let snap = cat(3, 0, 101, 4, &[])?[0];
    let r = exec(
        5,
        ops,
        0,
        0,
        &[
            rel,
            summary,
            ord as u64,
            snap,
            p2u(k.as_ptr()),
            k.len() as u64,
            rcx,
        ],
    )?[0];
    let mut exact = 1.0f64;
    if r != 0 {
        let cnts = exec(5, ops, 3, 0, &[r])?;
        let (kept, total) = (cnts[0] as i64, cnts[1] as i64);
        if total > 0 && kept < total {
            exact = kept as f64 / total as f64;
        }
    }
    let _ = exec(1, rcx, 3, 1, &[])?;
    let _ = cat(3, summary, 7, 0, &[PG_LOCK_ACCESS_SHARE])?;
    let _ = cat(3, rel, 9, 0, &[u64::from(is_table), PG_LOCK_ACCESS_SHARE])?;
    if use_cache {
        route_exact_cache_put_rs(
            cache_epoch,
            max_entries,
            inval,
            cid,
            relid,
            summary_oid,
            ord,
            k,
            exact,
        );
    }
    Ok(exact)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn route_share_summary(
    ops: *const c_void,
    relid: u32,
    is_table: bool,
    summary_oid: u32,
    ord: i32,
    keys: *const c_void,
    member_col: i32,
    join_share: f64,
) -> Result<f64, SiftError> {
    ROUTE_WHY.with(|c| c.set(0));
    ROUTE_USED_JOIN_SHARE.with(|c| c.set(false));
    let fl = if ops.is_null() {
        0
    } else {
        exec(5, p2u(ops), 100, 0, &[])?[0]
    };
    if (fl & (1 | 2 | 8)) != (1 | 2 | 8) || relid == 0 {
        ROUTE_WHY.with(|c| c.set(route_why_ptr(1) as usize));
        return Ok(1.0);
    }
    let (ek_t, ek) = strip_relabel(p2u(keys))?;
    let mut stack = [0i64; 64];
    let (n, kptr) = if ek_t == 2 && pg(5, ek, 0, 0)?[0] == 0 {
        let kc = pg(5, ek, 0, 0)?;
        route_keys_eval(kc[1] as u32, kc[2], &mut stack)?
    } else {
        (-1, ptr::null_mut())
    };
    let cat_info = cat(3, 0, 100, 4, &[])?;
    let inval = cat_info[2];
    let cid = cat_info[3] as u32;
    let active_snap = ((cat_info[3] >> 32) & 1) != 0;
    let jsbp = if join_share > 0.0 {
        (join_share.min(1.0) * 10000.0 + 0.5) as i32
    } else {
        -1
    };
    let mut use_cache = false;
    let mut cache_epoch = 0u64;
    let mut max_entries = 0usize;
    let k_slice = if n >= 0 {
        unsafe { crate::guard::opt_slice(kptr, n as usize) }
    } else {
        &[]
    };
    if n >= 0 {
        let memo = cat(5, 0, 3, 2, &[])?;
        if memo[0] != 0 {
            cache_epoch = memo[2];
            max_entries = guc_snapshot()?.3;
            use_cache = true;
            if let Some((cs, cw, cj)) = route_share_cache_get_rs(
                cache_epoch,
                max_entries,
                inval,
                cid,
                relid,
                summary_oid,
                ord,
                member_col,
                k_slice,
                jsbp,
            ) {
                if !kptr.is_null() && kptr != stack.as_mut_ptr() {
                    pg_free(p2u(kptr))?;
                }
                ROUTE_WHY.with(|c| c.set(route_why_ptr(cw) as usize));
                ROUTE_USED_JOIN_SHARE.with(|c| c.set(cj));
                return Ok(cs);
            }
        }
    }
    if n >= 0 {
        let vr = cat(5, u64::from(relid), u64::from(is_table), 2, &[0, 0])?;
        let has_v = vr[0] != 0;
        let n_scope = (vr[1] >> 32) as u32;
        let live_rows = vr[2];
        let mut share = 1.0f64;
        let mut key_share = -1.0f64;
        let mut used_join = false;
        if n > 0 && ord == 0 && has_v && n_scope > 0 && live_rows > 0 {
            let sr = f64::from_bits(cat(5, vr[0], 2, 2, &[p2u(kptr), n as u64])?[0]);
            key_share = (sr / live_rows as f64).clamp(0.0, 1.0);
            share = card_route_share_pg(relid, is_table, member_col, key_share)?;
        } else if n > 0 && summary_oid != 0 && has_v && live_rows > 0 {
            let kr = exec(
                5,
                p2u(ops),
                5,
                0,
                &[
                    u64::from(relid),
                    u64::from(summary_oid),
                    ord as u64,
                    p2u(kptr),
                    n as u64,
                    0,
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
            let er = exec(
                5,
                p2u(ops),
                6,
                0,
                &[u64::from(summary_oid), ord as u64, p2u(kptr), n as u64],
            )?;
            let exact = if er[0] != 0 {
                f64::from_bits(er[1])
            } else {
                route_exact_share_memo(p2u(ops), relid, is_table, summary_oid, ord, k_slice)?
            };
            if exact <= ROUTE_SHARE_MAX {
                share = exact;
                ROUTE_WHY.with(|c| c.set(0));
            }
        }
        if use_cache {
            let wc = route_why_code(ROUTE_WHY.with(Cell::get) as *const c_char);
            route_share_cache_put_rs(
                cache_epoch,
                max_entries,
                inval,
                cid,
                relid,
                summary_oid,
                ord,
                member_col,
                k_slice,
                jsbp,
                share,
                wc,
                used_join,
            );
        }
        if !kptr.is_null() && kptr != stack.as_mut_ptr() {
            pg_free(p2u(kptr))?;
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

/// Direct C-ABI export of `sift_agg_scope_plan_route_share` (called from `plan_emit.c`).
///
/// # Safety
/// `p` must be a valid `AggPlan*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_plan_route_share(p: *const c_void, join_share: f64) -> f64 {
    unsafe {
        scope_pg_call(1.0, || {
            let ap = pg(12, p2u(p), 0, 10)?;
            let r = u2p::<CSiftAggScopeRoute>(ap[0]);
            if r.is_null() {
                return Ok(1.0);
            }
            let r_mut = &mut *r;
            if r_mut.share < 0.0 {
                let relid = ap[2] as u32;
                let is_table = ((ap[2] >> 32) & 1) != 0;
                let mut shares = [1.0f64; SIFT_AGG_SCOPE_ROUTES_MAX + 1];
                let mut ns = 1usize;
                shares[0] = route_share_summary(
                    u2p(ap[1]),
                    relid,
                    is_table,
                    r_mut.summary_oid,
                    r_mut.ord,
                    r_mut.keys,
                    r_mut.member_col,
                    join_share,
                )?;
                let wc = route_why_code(ROUTE_WHY.with(Cell::get) as *const c_char);
                let mut cur = r_mut.next;
                while !cur.is_null() && ns <= SIFT_AGG_SCOPE_ROUTES_MAX {
                    let nr = &*cur;
                    shares[ns] = if nr.share >= 0.0 {
                        nr.share
                    } else {
                        route_share_summary(
                            u2p(ap[1]),
                            relid,
                            is_table,
                            nr.summary_oid,
                            nr.ord,
                            nr.keys,
                            nr.member_col,
                            -1.0,
                        )?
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

#[derive(Copy, Clone)]
pub(crate) struct RouteCand {
    route: CSiftAggScopeRoute,
    needs_join_share: bool,
}

pub(crate) fn append_route_node(
    tail: &mut *mut *mut CSiftAggScopeRoute,
    src: &CSiftAggScopeRoute,
) -> Result<(), SiftError> {
    let node = pg_alloc_typed::<CSiftAggScopeRoute>(1, true)?;
    // SAFETY: `node` is freshly allocated writable `CSiftAggScopeRoute`.
    unsafe {
        *node = *src;
        (*node).next = ptr::null_mut();
        **tail = node;
        *tail = &raw mut (*node).next;
    }
    Ok(())
}

/// Direct C-ABI export of `sift_agg_scope_route_attach`.
///
/// # Safety
/// `p` must be a valid `AggPlan*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_route_attach(p: *mut c_void) {
    unsafe {
        scope_pg_call((), || {
            let cands = core::cell::RefCell::new(Vec::<RouteCand>::with_capacity(
                SIFT_AGG_SCOPE_ROUTES_MAX,
            ));
            let h = PgScopeHost::new(|op, a, b, c, in_u64, in_i32, _| {
                let mut out = [0u64; 4];
                match op {
                    200 => out[0] = u64::from(member_equality(a, b as u32)?),
                    201 => {
                        let guc = guc_snapshot()?.0;
                        let ap0 = pg(12, a, 0, 10)?;
                        let ap1 = pg(12, a, 0, 11)?;
                        let ap2 = pg(12, a, 0, 12)?;
                        let is_tab = ((ap0[2] >> 32) & 1) != 0;
                        let nparts = (ap0[2] >> 33) as u32;
                        let fl = if ap0[1] != 0 {
                            exec(5, ap0[1], 100, 0, &[])?[0]
                        } else {
                            0
                        };
                        let (ndims, qf) = if ap2[0] != 0 {
                            let d3 = pg(12, a, 0, 13)?[3];
                            (d3 as u32, (d3 >> 32) != 0)
                        } else {
                            (0, false)
                        };
                        let ok = (guc & 1) != 0
                            && ap0[0] == 0
                            && ap2[0] != 0
                            && !qf
                            && (is_tab || ap1[1] != 0)
                            && nparts == 0
                            && (fl & 64) != 0;
                        out[0] = u64::from(ok);
                        out[1] = if ok { u64::from(ndims) } else { 0 };
                        out[2] = pg(10, ap1[0], 0, 0)?[0];
                        out[3] = ap0[3];
                    }
                    202 => {
                        let ap0 = pg(12, a, 0, 10)?;
                        let ap1 = pg(12, a, 0, 11)?;
                        let ap2 = pg(12, a, 0, 12)?;
                        let xd = pg(12, a, c as u64, 13)?;
                        if b == 0 {
                            let dim = list_nth(ap2[1], c)?;
                            let d3 = pg(10, dim, 0, 3)?;
                            out[0] = xd[0] & 0xFFFF;
                            out[1] = dim;
                            out[2] = u64::from((d3[0] & 1) != 0);
                            out[3] = d3[1];
                        } else {
                            let k = in_i32[0] as u64;
                            let xk = pg(12, a, ((c as u64) << 16) | k, 14)?;
                            let mode = ((xd[0] >> 32) & 0xFF) as u32;
                            let first_row = ((xd[0] >> 40) & 1) != 0;
                            let probed = ((xd[0] >> 41) & 1) != 0;
                            let fsrc = (xk[0] & 0xFFFF) as u32;
                            let fatt = ((xk[0] >> 16) & 0xFFFF) as u16 as i16;
                            let kcol = ((xk[0] >> 32) & 0xFFFF) as u16 as i16;
                            let kx = xk[1] as u32 as i32;
                            let kres = (xk[1] >> 32) as u32 as i32;
                            let is_tab = ((ap0[2] >> 32) & 1) != 0;
                            let ix_ncols = if ap1[1] != 0 {
                                ((pg(12, ap1[1], 0, 0)?[2] >> 24) & 0xFFFF) as i16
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
                                    pg(12, ap1[1], (fatt - 1) as u64, 1)?[0] as i16
                                };
                                out[1] = fa as u16 as u64;
                                out[2] = kcol as u16 as u64;
                            }
                        }
                    }
                    203 => {
                        let ap0 = pg(12, a, 0, 10)?;
                        let ap1 = pg(12, a, 0, 11)?;
                        let xd = pg(12, a, c as u64, 13)?;
                        let k = in_i32[0] as u64;
                        let xk = pg(12, a, ((c as u64) << 16) | k, 14)?;
                        let fatt = ((xk[0] >> 16) & 0xFFFF) as u16 as i16;
                        let rk = exec(
                            5,
                            ap0[1],
                            7,
                            0,
                            &[
                                ap0[3],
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
                            let keys = rk[2];
                            let summary = rk[3] as u32;
                            let has_rp = rescan_param(keys)?;
                            let _ = cat(
                                5,
                                a,
                                1,
                                6,
                                &[if has_rp {
                                    p2u(c"rescan_param".as_ptr())
                                } else {
                                    0
                                }],
                            )?;
                            if !has_rp {
                                let relid = ap0[2] as u32;
                                let is_tab = ((ap0[2] >> 32) & 1) != 0;
                                let share = route_share_summary(
                                    u2p(ap0[1]),
                                    relid,
                                    is_tab,
                                    summary,
                                    ord,
                                    u2p(keys),
                                    i32::from(fatt),
                                    -1.0,
                                )?;
                                let d0 = pg(10, b, 0, 0)?;
                                let d3 = pg(10, b, 0, 3)?;
                                let joined = (d3[0] & 1) == 0
                                    || (pg(9, rte_fetch(ap0[3], d0[0] as u32)?, 0, 0)?[0] & 0xF)
                                        != 5;
                                let mode = ((xd[0] >> 32) & 0xFF) as u32;
                                let cand = RouteCand {
                                    route: CSiftAggScopeRoute {
                                        summary_oid: summary,
                                        ord,
                                        keys: u2p(keys),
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
                                let nkeys_xd = (xd[0] & 0xFFFF) as i32;
                                let npay_xd = ((xd[0] >> 16) & 0xFFFF) as i32;
                                if nkeys_xd == 1 && npay_xd == 0 && xd[1] == 0 && xd[2] == 0 {
                                    let _ = cat(
                                        5,
                                        a,
                                        3,
                                        6,
                                        &[c as u64, u64::from(summary), ord as u64, keys],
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
                                        && expr_eq(p2u(item.route.keys), keys)?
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
                        let _ = cat(5, a, 1, 6, &[0])?;
                        let mut head: *mut CSiftAggScopeRoute = ptr::null_mut();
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
                        let _ = cat(5, a, 0, 6, &[p2u(head)])?;
                    }
                    205 => {
                        let ap0 = pg(12, a, 0, 10)?;
                        let ap1 = pg(12, a, 0, 11)?;
                        let ap2 = pg(12, a, 0, 12)?;
                        let fl = exec(5, ap0[1], 100, 0, &[])?[0];
                        if (fl & (128 | 4)) == (128 | 4) {
                            let is_tab = ((ap0[2] >> 32) & 1) != 0;
                            let ix_ncols = if ap1[1] != 0 {
                                ((pg(12, ap1[1], 0, 0)?[2] >> 24) & 0xFFFF) as i16
                            } else {
                                0
                            };
                            for d in 0..c {
                                let xd = pg(12, a, d as u64, 13)?;
                                if (xd[0] & 0xFFFF) == 0 {
                                    continue;
                                }
                                let xk = pg(12, a, (d as u64) << 16, 14)?;
                                let mode = ((xd[0] >> 32) & 0xFF) as u32;
                                let first_row = ((xd[0] >> 40) & 1) != 0;
                                let probed = ((xd[0] >> 41) & 1) != 0;
                                let fsrc = (xk[0] & 0xFFFF) as u32;
                                let fatt = ((xk[0] >> 16) & 0xFFFF) as u16 as i16;
                                let kx = xk[1] as u32 as i32;
                                let kres = (xk[1] >> 32) as u32 as i32;
                                let ftype = xk[2] as u32;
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
                                let dim = list_nth(ap2[1], d)?;
                                let fa = if is_tab {
                                    fatt
                                } else {
                                    pg(12, ap1[1], (fatt - 1) as u64, 1)?[0] as i16
                                };
                                let mut ords = [0i32; SIFT_AGG_SCOPE_ROUTES_MAX];
                                let mut sums = [0u32; SIFT_AGG_SCOPE_ROUTES_MAX];
                                // Extract `ops->scope` pointer via a tiny read — actually `route_members`
                                // passes `scope` to `CScopePlan`, so let's read `ops->scope` via `exec`!
                                let sc_ptr = exec(5, ap0[1], 6, 1, &[])?[0];
                                let nm = route_members(
                                    u2p(sc_ptr),
                                    u2p(ap0[3]),
                                    u2p(ap1[0]),
                                    u2p(dim),
                                    u2p(ap1[1]),
                                    fa,
                                    ords.as_mut_ptr(),
                                    sums.as_mut_ptr(),
                                    SIFT_AGG_SCOPE_ROUTES_MAX as i32,
                                )?;
                                if nm > 0 {
                                    let d0 = pg(10, dim, 0, 0)?;
                                    let d3 = pg(10, dim, 0, 3)?;
                                    let joined = (d3[0] & 1) == 0
                                        || (pg(9, rte_fetch(ap0[3], d0[0] as u32)?, 0, 0)?[0]
                                            & 0xF)
                                            != 5;
                                    let mut head: *mut CSiftAggScopeRoute = ptr::null_mut();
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
                                    let _ = cat(5, a, 0, 6, &[p2u(head)])?;
                                    out[0] = 1;
                                    break;
                                }
                            }
                        }
                    }
                    206 => {
                        let _ = cat(
                            5,
                            a,
                            6,
                            4,
                            &[b, in_i32[0] as i16 as u64, in_i32[1] as i16 as u64],
                        )?;
                    }
                    _ => {}
                }
                Ok(out)
            });
            run_route_attach(&h, p2u(p))
        })
    }
}

/// Direct C-ABI export of `sift_agg_scope_route_price`.
///
/// # Safety
/// `p` must be a valid `AggPlan*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_route_price(p: *mut c_void, input_rows: f64) {
    unsafe {
        scope_pg_call((), || {
            sift_agg_scope_route_attach(p);
            let ap0 = pg(12, p2u(p), 0, 10)?;
            if ap0[0] == 0 {
                return Ok(());
            }
            let ap1 = pg(12, p2u(p), 0, 11)?;
            let ap2 = pg(12, p2u(p), 0, 12)?;
            let rel_rows = f64::from_bits(pg(10, ap1[0], 0, 4)?[0]);
            let has_elem = ap1[3] != 0;
            let elem_tups = has_elem
                .then(|| Ok::<f64, SiftError>(f64::from_bits(pg(10, ap1[3], 0, 5)?[3])))
                .transpose()?;
            let js = route_price_join_share(input_rows, rel_rows, elem_tups);
            let rshare = sift_agg_scope_plan_route_share(p, js);
            let out_rel = ap1[2];
            let normal = if out_rel != 0 {
                f64::from_bits(cat(5, out_rel, 12, 3, &[])?[0])
            } else {
                -1.0
            };
            let mut has_scope = false;
            if out_rel != 0 {
                let pl = pg(10, out_rel, 0, 5)?[1];
                for i in 0..list_len(pl)? {
                    let p2 = pg(12, list_nth(pl, i)?, 0, 2)?;
                    if (p2[3] & 4) != 0 && (normal < 0.0 || f64::from_bits(p2[1]) < normal) {
                        has_scope = true;
                        break;
                    }
                }
            }
            let key_share = f64::from_bits(ap2[2]);
            let key_runs = f64::from_bits(ap2[3]);
            if key_runs == 0.0 && !has_scope && rshare < key_share {
                let _ = cat(5, p2u(p), 2, 6, &[rshare.to_bits(), 1.0f64.to_bits()])?;
            }
            Ok(())
        })
    }
}

pub(crate) fn route_pack_inner(r: *const CSiftAggScopeRoute) -> Result<u64, SiftError> {
    if r.is_null() {
        return Ok(0);
    }
    // SAFETY: `r` is valid readable `CSiftAggScopeRoute`.
    let rt = unsafe { &*r };
    let mut l = list_make1(cat(1, rt.ord as i64 as u64, 4, 0, &[])?[0])?;
    l = lappend(l, p2u(rt.keys))?;
    l = lappend(l, cat(1, u64::from(rt.once), 5, 0, &[])?[0])?;
    l = lappend(l, cat(1, rt.dim as i64 as u64, 4, 0, &[])?[0])?;
    l = lappend(l, cat(1, u64::from(rt.joined), 5, 0, &[])?[0])?;
    l = lappend(l, cat(1, u64::from(rt.summary_oid), 4, 0, &[])?[0])?;
    let sh_c = cat(
        1,
        u64::from(OID_FLOAT8),
        1,
        0,
        &[0, 8, rt.share.to_bits(), 0, 1, u64::MAX],
    )?[0];
    l = lappend(l, sh_c)?;
    if !rt.next.is_null() {
        l = lappend(l, route_pack_inner(rt.next)?)?;
    }
    Ok(l)
}

/// Direct C-ABI export of `sift_agg_scope_route_pack` (called from `agg/inset/spec_host.c`).
///
/// # Safety
/// `r` must be null or a valid `SiftAggScopeRoute*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_route_pack(r: *const CSiftAggScopeRoute) -> *mut c_void {
    unsafe { scope_pg_call(ptr::null_mut(), || Ok(u2p(route_pack_inner(r)?))) }
}

pub(crate) fn route_unpack_inner(l: u64) -> Result<*mut CSiftAggScopeRoute, SiftError> {
    if l == 0 {
        return Ok(ptr::null_mut());
    }
    let n = list_len(l)?;
    let r = pg_alloc_typed::<CSiftAggScopeRoute>(1, true)?;
    let ord = pg(7, list_nth(l, 0)?, 1, 30)?[0] as i64 as i32;
    let keys = list_nth(l, 1)?;
    let once = pg(7, list_nth(l, 2)?, 3, 30)?[0] != 0;
    let dim = pg(7, list_nth(l, 3)?, 1, 30)?[0] as i64 as i32;
    let joined = pg(7, list_nth(l, 4)?, 3, 30)?[0] != 0;
    let summary_oid = if n > 5 {
        pg(7, list_nth(l, 5)?, 1, 30)?[0] as u32
    } else {
        0
    };
    let share = if n > 6 {
        f64::from_bits(pg(5, list_nth(l, 6)?, 0, 0)?[2])
    } else {
        -1.0
    };
    let next = if n > 7 {
        route_unpack_inner(list_nth(l, 7)?)?
    } else {
        ptr::null_mut()
    };
    // SAFETY: `r` is freshly allocated writable `CSiftAggScopeRoute`.
    unsafe {
        (*r).ord = ord;
        (*r).keys = u2p(keys);
        (*r).once = once;
        (*r).dim = dim;
        (*r).joined = joined;
        (*r).summary_oid = summary_oid;
        (*r).share = share;
        (*r).next = next;
    }
    Ok(r)
}

/// Direct C-ABI export of `sift_agg_scope_route_unpack` (called from `agg/inset/spec_host.c`).
///
/// # Safety
/// `l` must be null or a valid PG `List*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_route_unpack(l: *const c_void) -> *mut CSiftAggScopeRoute {
    unsafe { scope_pg_call(ptr::null_mut(), || route_unpack_inner(p2u(l))) }
}
