use super::*;
use crate::plan::scope::pg as scope_pg;
pub fn candidate_cost(p: *const CScopePlan) -> Result<f64, SiftError> {
    let pl = unsafe { &*p };
    let (_, price_tot) = read_price(pl)?;
    let src = if !pl.summary_index.is_null() {
        p2u(pl.summary_index)
    } else {
        p2u(pl.index)
    };
    let (mut rows, mut has_rows) = (0u64, false);
    if pl.spec.has_member_rel
        && !pl.spec.has_member_subset
        && pl.spec.key_given
        && !pl.spec.key_array
        && !pl.key_expr.is_null()
        && tag(p2u(pl.key_expr))? == 2
    {
        let kc = scope_pg::constant(p2u(pl.key_expr), 0)?;
        if kc[0] == 0 {
            let mut stack = [0i64; 4];
            let (nk, keys) = route_keys_eval(kc[1] as u32, kc[2], &mut stack)?;
            if nk == 1 {
                let kr = exec(
                    5,
                    0,
                    5,
                    0,
                    &[
                        u64::from(pl.spec.relid),
                        u64::from(pl.spec.summary_oid),
                        pl.spec.ord as u64,
                        p2u(keys),
                        1,
                        p2u(pl.scope),
                    ],
                )?;
                if kr[0] != 0 {
                    has_rows = true;
                    rows = kr[1];
                }
            }
            if !keys.is_null() && keys != stack.as_mut_ptr() {
                pg_free(p2u(keys))?;
            }
        }
    }
    let pages = if src != 0 {
        (scope_pg::plan_fields(src, 0, 0)?[2] >> 40) as f64
    } else if !pl.leaf.is_null() {
        scope_pg::relation(p2u(pl.leaf), 4)?[1] as f64
    } else {
        scope_pg::relation(p2u(pl.fact), 4)?[1] as f64
    };
    Ok(candidate_cost_total(price_tot, pages, has_rows, rows))
}
pub fn out_price_delta_for(p: &CScopePlan, rows: f64) -> Result<(f64, f64), SiftError> {
    unsafe {
        let mut dim_sum = 0.0f64;
        if !p.spec.topk {
            for k in 0..p.ndim_rels.max(0) as usize {
                let dr = p2u((*p.dim_rels.add(k)).rel);
                let ch = scope_pg::relation(dr, 3)?[3];
                dim_sum += f64::from_bits(scope_pg::plan_fields(ch, 0, 2)?[1]);
            }
        }
        let path_total_opt = |path: *const c_void| -> Result<f64, SiftError> {
            Ok(if path.is_null() {
                0.0
            } else {
                f64::from_bits(scope_pg::plan_fields(p2u(path), 0, 2)?[1])
            })
        };
        let lookup_cost = if p.nlookup_rels > 0 && !p.spec.topk {
            sift_agg_scope_lookup_cost(p, rows)
        } else {
            0.0
        };
        let key_cost = path_total_opt(p.key_path)?;
        let mc_cost = path_total_opt(p.member_cover_path)?;
        let pairs_rows = if !p.pairs.is_null() {
            f64::from_bits(scope_pg::relation(p2u(p.pairs), 4)?[0])
                .max(1.0)
                .round()
        } else {
            10.0
        };
        let (cpu_op, cpu_tup, cpu_ix, seq_pg, _, _) = cost_snapshot()?;
        Ok(out_price_delta(
            rows,
            cpu_tup,
            dim_sum,
            lookup_cost,
            key_cost,
            mc_cost,
            p.member_cover_path.is_null() && p.spec.has_cover_probe,
            pairs_rows,
            seq_pg,
            cpu_ix,
            cpu_op,
        ))
    }
}
pub fn take_child(out: *mut c_void, limit: f64) -> Result<*mut c_void, SiftError> {
    let h = PgScopeHost::new(&path_ext);
    Ok(u2p(run_take_child(&h, p2u(out), limit)?))
}
pub extern "C" fn sift_agg_scope_restore_skip_preagg(prev_skip_out: *const c_void) {
    DETACHED_SKIP_PREAGG_OUT.with(|cell| cell.set(p2u(prev_skip_out)));
}
pub unsafe extern "C" fn sift_agg_scope_out_has_summary_path(out: *const c_void) -> bool {
    unsafe {
        scope_pg_call(false, || {
            let cur = DETACHED_SKIP_PREAGG_OUT.with(Cell::get);
            if cur != p2u(out) {
                let pl = scope_pg::relation(p2u(out), 5)?[1];
                let mut has_scope = false;
                for i in 0..list_len(pl)? {
                    if (scope_pg::plan_fields(list_nth(pl, i)?, 0, 2)?[3] & 4) != 0 {
                        has_scope = true;
                        break;
                    }
                }
                if !has_scope {
                    return Ok(false);
                }
            }
            let h = PgScopeHost::new(&path_ext);
            run_out_has_summary_path(&h, p2u(out))
        })
    }
}
pub unsafe extern "C" fn sift_agg_scope_detach_summary_paths(
    out: *mut c_void,
    prev_skip_out: *mut *const c_void,
) -> *mut c_void {
    unsafe {
        scope_pg_call(ptr::null_mut(), || {
            let h = PgScopeHost::new(&path_ext);
            let (det, prev) = run_detach_summary_paths(&h, p2u(out))?;
            *prev_skip_out = u2p(prev);
            Ok(u2p(det))
        })
    }
}
pub unsafe extern "C" fn sift_agg_scope_reattach_summary_paths(
    root: *mut sift_abi::HostPlannerInfo,
    out: *mut c_void,
    detached: *mut c_void,
    prev_skip_out: *const c_void,
) {
    unsafe {
        scope_pg_call((), || {
            let h = PgScopeHost::new(&path_ext);
            run_reattach_summary_paths(&h, p2u(root), p2u(out), p2u(detached), p2u(prev_skip_out))
        })
    }
}
pub fn summary_groups(p: &CScopePlan) -> Result<f64, SiftError> {
    unsafe {
        let ak = if p.spec.by_key && p.spec.key_array {
            cat(5, p2u(p.key_expr), 6, 3, &[])?[0] as u32
        } else {
            0
        };
        let mut keys = if p.spec.by_key && p.spec.key_array {
            if ak > 0 { f64::from(ak) } else { 10.0 }
        } else {
            1.0
        };
        let (mut dim, mut others) = (1.0f64, 0u64);
        let r6 = scope_pg::relation(p2u(p.root), 6)?;
        let tlist = scope_pg::query_fields(r6[0], 0)?[3];
        let frows = scope_pg::relation(p2u(p.fact), 4)?[0];
        let prows = if !p.pairs.is_null() {
            scope_pg::relation(p2u(p.pairs), 4)?[0]
        } else {
            1.0f64.to_bits()
        };
        for i in 0..list_len(r6[2])? {
            let expr = cat(2, list_nth(r6[2], i)?, tlist, 0, &[0, 0, 0, 0, 0, 0, 0, 5])?[0];
            if key_var(p, u2p(expr))? {
                if p.spec.by_key && !p.spec.key_given {
                    keys =
                        f64::from_bits(cat(5, p2u(p.root), 15, 3, &[list_make1(expr)?, prows])?[0]);
                }
                continue;
            }
            let mut is_dim = false;
            for j in 0..p.spec.ngroup_key_dims.max(0) as usize {
                let de = (*p.spec.dim_groups.add(j)).expr;
                if expr_eq(expr, p2u(de))? {
                    let est = f64::from_bits(
                        cat(
                            5,
                            p2u(p.root),
                            16,
                            3,
                            &[p2u(p.fact), p2u(p.index), list_make1(expr)?, frows],
                        )?[0],
                    );
                    dim = (dim * est).min(4096.0);
                    is_dim = true;
                    break;
                }
            }
            if !is_dim && p.nlookup_rels > 0 {
                is_dim = sift_agg_scope_lookup_group_rows(p, u2p(expr), &mut dim);
            }
            if !is_dim {
                others = lappend(others, expr)?;
            }
        }
        if others != 0
            && (p.spec.by_month || p.spec.ngroup_key_dims > 0 || p.spec.nkey_rel_key_groups > 0)
        {
            let mult = if p.spec.nkey_rel_key_groups > 0 && !p.spec.by_month {
                f64::from_bits(cat(5, p2u(p.root), 15, 3, &[others, prows])?[0])
            } else {
                f64::from_bits(
                    cat(
                        5,
                        p2u(p.root),
                        16,
                        3,
                        &[p2u(p.fact), p2u(p.index), others, frows],
                    )?[0],
                )
            };
            keys *= mult;
        }
        Ok((keys * dim * f64::from(p.spec.nperiods.max(1)))
            .max(1.0)
            .round())
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_parts_kept(
    cs: *const c_void,
    ps: *mut c_void,
    eflags: c_int,
) -> *mut c_void {
    unsafe {
        scope_pg_call(ptr::null_mut(), || {
            let priv_l = scope_pg::plan_fields(p2u(cs), 0, 6)?[3];
            let n = if priv_l != 0 {
                list_len(list_nth(priv_l, 0)?)?
            } else {
                0
            };
            if n > 1 {
                let last = list_nth(priv_l, list_len(priv_l)? - 1)?;
                let pr = cat(5, 0, 3, 5, &[3, last, n as u64, p2u(ps), eflags as u64])?;
                if pr[0] != 0 {
                    return Ok(u2p(pr[1]));
                }
            }
            Ok(u2p(bms_add_range(0, n - 1)?))
        })
    }
}
pub fn add_path_parts(
    parts: u64,
    input_rel: *mut sift_abi::HostRelOptInfo,
    out_rel: *mut c_void,
    extra: *mut sift_abi::PgGroupPathExtra,
) -> Result<(), SiftError> {
    unsafe {
        let p_ptr = u2p::<CScopePlan>(list_nth(parts, 0)?);
        let p = &*p_ptr;
        let root = p2u(p.root);
        let nparts = list_len(parts)?;
        let mut prune: CSiftAggSpec = MaybeUninit::zeroed().assume_init();
        prune.nparts = nparts;
        let gexprs = if p.spec.scan && p.scan_spec.nkeys > 0 {
            cat(5, root, 10, 4, &[])?[0]
        } else {
            0
        };
        let in_rows = scope_pg::relation(p2u(input_rel), 4)?[0];
        let groups = if p.spec.scan {
            if gexprs == 0 {
                1.0
            } else {
                f64::from_bits(cat(5, root, 15, 3, &[gexprs, in_rows])?[0])
                    .max(1.0)
                    .round()
            }
        } else {
            summary_groups(p)?
        };
        let hv = scope_pg::plan_fields(p2u(extra), 2, 9)?[0];
        let hv_sel = if hv == 0 {
            1.0
        } else {
            f64::from_bits(cat(5, root, 17, 3, &[hv])?[0])
        };
        let cp = cat(
            1,
            p2u(out_rel),
            6,
            1,
            &[
                0.0f64.to_bits(),
                0.0f64.to_bits(),
                (groups * hv_sel).to_bits(),
                0,
                0,
                0,
                0,
            ],
        )?[0];
        let fb_tlist = if p.spec.scan {
            p2u(p.fact_tlist)
        } else {
            p2u(p.scan_tlist)
        };
        let fb_pt = cat(1, fb_tlist, 1, 1, &[])?[0];
        let mut fb = cat(
            1,
            root,
            7,
            1,
            &[p2u(input_rel), p2u(out_rel), fb_pt, hv, groups.to_bits()],
        )?[0];
        let mut cp_pks = 0u64;
        let keys_bound = p.spec.key_given || p.spec.key_rel;
        let keys_listed = p.spec.key_given && p.spec.key_array;
        let gpks = scope_pg::relation(root, 7)?[2];
        if !p.spec.scan
            && !p.spec.has_dim_usage
            && p.spec.nperiods == 0
            && p.spec.by_month
            && !p.spec.by_key
            && p.spec.nkey_rel_groups == 0
            && p.spec.nlookups == 0
            && keys_bound
            && !keys_listed
            && list_len(gpks)? == 1
        {
            let pk = scope_pg::node_fields(list_nth(gpks, 0)?, 0, 27)?;
            let def_opf = scope_pg::expression(u64::from(p.spec.month_type), 0, 24)?[0];
            let mems = scope_pg::equivalence(pk[0], 1)?[1];
            if (pk[2] & 3) == 0
                && pk[1] == def_opf
                && run_pathkey_is_month_asc(&pg_only_host(), p2u(p.month_expr), mems)?
            {
                cp_pks = gpks;
                if scope_pg::expression(cp_pks, scope_pg::plan_fields(fb, 0, 3)?[1], 48)?[0] == 0 {
                    fb = cat(1, root, 5, 1, &[p2u(out_rel), fb, cp_pks])?[0];
                }
            }
        }
        let mut cpaths = list_make1(fb)?;
        if p.ndim_rels > 0 {
            cpaths = list_concat(cpaths, p2u(sift_agg_scope_dim_join_paths(p_ptr)))?;
        }
        if !p.key_path.is_null() {
            cpaths = lappend(cpaths, p2u(p.key_path))?;
        }
        if !p.member_cover_path.is_null() {
            cpaths = lappend(cpaths, p2u(p.member_cover_path))?;
        }
        if p.nlookup_rels > 0 {
            cpaths = list_concat(cpaths, p2u(sift_agg_scope_lookup_paths(p_ptr)))?;
        }
        let mut leaves = 0u64;
        if !p.leaf.is_null() {
            for i in 0..nparts {
                let part = &*u2p::<CScopePlan>(list_nth(parts, i)?);
                leaves = lappend(leaves, p2u(part.leaf))?;
            }
            let _ = cat(5, p2u(&mut prune), 3, 5, &[0, root, p2u(p.fact), leaves])?;
        }
        let (mut scopes, mut scans, mut prices) = (0u64, 0u64, 0u64);
        let (mut st_cost, mut tot_cost) = (0.0f64, 0.0f64);
        for i in 0..nparts {
            let part_ptr = u2p::<CScopePlan>(list_nth(parts, i)?);
            let part = &mut *part_ptr;
            part.spec.once = part.once;
            scopes = lappend(scopes, cat(5, p2u(&part.spec), 7, 3, &[])?[0])?;
            if p.spec.scan {
                let is_tab = part.index.is_null();
                let memb = if is_tab {
                    part.layout.member_col as i16
                } else {
                    fact_attno(part, part.layout.member_col)?
                };
                let frows = f64::from_bits(scope_pg::relation(p2u(part.fact), 4)?[0]).max(1.0);
                let js = (f64::from_bits(in_rows) / frows).min(1.0);
                let lead = exec(
                    5,
                    p2u(part.ops),
                    12,
                    1,
                    &[u64::from(part.spec.relid), u64::from(is_tab)],
                )?[0] as i64 as i16;
                let kept = if lead == memb {
                    js
                } else {
                    route_share_summary(
                        part.ops,
                        part.spec.relid,
                        is_tab,
                        part.spec.summary_oid,
                        part.spec.ord,
                        part.key_expr,
                        part.layout.member_col,
                        js,
                    )?
                };
                let (ps, pt, sp) = scan_price(
                    part_ptr,
                    kept,
                    p2u(input_rel),
                    groups,
                    part_ptr == p_ptr,
                    fb,
                )?;
                st_cost += ps;
                tot_cost += pt;
                scans = lappend(scans, cat(5, p2u(&part.scan_spec), 13, 4, &[])?[0])?;
                prices = lappend(prices, sp)?;
            } else {
                let (ps, pt) = read_price(part)?;
                st_cost += ps;
                tot_cost += pt;
            }
        }
        let share = f64::from_bits(cat(5, p2u(&mut prune), 3, 5, &[1, root, nparts as u64])?[0]);
        let sexprs = scope_exprs(p)?;
        let cp_exprs = scope_pg::plan_fields(scope_pg::plan_fields(cp, 0, 3)?[0], 1, 9)?[0];
        let r8 = scope_pg::relation(root, 8)?;
        let f3 = scope_pg::relation(p2u(p.fact), 3)?;
        let scan_serial_ok = !p.spec.scan || cat(5, p2u(p), 2, 5, &[0, 0])?[3] != 0;
        let mut psafe = ((r8[0] >> 32) & 1) != 0
            && (f3[0] & 8) != 0
            && scope_pg::expression(root, cp_exprs, 47)?[0] != 0
            && scope_pg::expression(root, hv, 47)?[0] != 0
            && scope_pg::expression(root, sexprs, 47)?[0] != 0
            && scope_pg::expression(cp_exprs, 0, 18)?[0] == 0
            && scope_pg::expression(hv, 0, 18)?[0] == 0
            && scope_pg::expression(sexprs, 0, 18)?[0] == 0
            && scan_serial_ok;
        st_cost *= share;
        tot_cost *= share;
        if !p.spec.scan {
            let (ost, otot) = out_price_delta_for(p, groups)?;
            st_cost += ost;
            tot_cost += otot;
        }
        let mut cpriv = lappend(
            lappend(lappend(list_make1(scopes)?, fb_tlist)?, hv)?,
            sexprs,
        )?;
        if p.spec.scan {
            cpriv = lappend(lappend(cpriv, scans)?, prices)?;
        }
        cpriv = lappend(cpriv, cat(5, p2u(&mut prune), 3, 5, &[2])?[0])?;
        for i in 0..list_len(cpaths)? {
            let ch2 = scope_pg::plan_fields(list_nth(cpaths, i)?, 0, 2)?[3];
            psafe &= (ch2 & 1) != 0 && (ch2 & 2) != 0;
        }
        let _ = cat(
            1,
            cp,
            24,
            1,
            &[st_cost.to_bits(), tot_cost.to_bits(), u64::from(psafe)],
        )?;
        let _ = cat(1, cp, 25, 1, &[cp_pks, cpaths, cpriv, 0])?;
        let _ = cat(5, cp, 3, 4, &[])?;
        let final_tot = scope_pg::plan_fields(cp, 0, 2)?[1];
        let norm = cat(5, p2u(out_rel), 12, 3, &[])?[0];
        if p.spec.summary_oid != 0 {
            let scope_am = cat(3, 0, 100, 4, &[])?[0];
            let _ = cat(
                5,
                u64::from(p.spec.summary_oid),
                5,
                4,
                &[scope_am, 0, final_tot, norm],
            )?;
        }
        let _ = cat(5, p2u(c"scope".as_ptr()), 4, 4, &[final_tot, norm])?;
        let _ = cat(1, p2u(out_rel), 22, 1, &[cp])?;
        Ok(())
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_plan_path(
    root: *mut sift_abi::HostPlannerInfo,
    _rel: *mut c_void,
    best: *mut c_void,
    tlist: *mut sift_abi::PgList,
    _clauses: *mut c_void,
    custom_plans: *mut sift_abi::PgList,
    out_plan: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let bp4 = scope_pg::plan_fields(p2u(best), 0, 4)?;
            let bp2 = scope_pg::plan_fields(p2u(best), 0, 2)?;
            let scopes = list_nth(bp4[1], 0)?;
            let sp_ptr = cat(5, list_nth(scopes, 0)?, 8, 3, &[])?[0];
            let spec = &*u2p::<CScopeSpec>(sp_ptr);
            let tl_out = if spec.scan {
                cat(5, p2u(tlist), 11, 4, &[])?[0]
            } else {
                p2u(tlist)
            };
            let cpriv = list_concat(list_make1(scopes)?, list_copy_tail(bp4[1], 4)?)?;
            let scan_tlist = list_nth(bp4[1], 1)?;
            let qual_raw = list_nth(bp4[1], 2)?;
            let qual = if spec.scan {
                cat(5, qual_raw, 12, 4, &[])?[0]
            } else {
                qual_raw
            };
            let exprs = list_nth(bp4[1], 3)?;
            let mut lay = CSiftScopeInputLayout::default();
            input_layout(
                u2p(sp_ptr),
                list_len(p2u(custom_plans))?,
                list_len(exprs)?,
                &mut lay,
            )?;
            let methods = if spec.scan {
                p2u(&raw const sift_agg_scope_scan_methods)
            } else {
                let ops = cat(5, u64::from(spec.relid), 15, 4, &[u64::from(spec.is_table)])?[0];
                exec(5, ops, 5, 1, &[])?[0]
            };
            let plan = cat(
                1,
                bp4[2],
                9,
                1,
                &[
                    tl_out,
                    p2u(custom_plans),
                    cpriv,
                    scan_tlist,
                    qual,
                    exprs,
                    0,
                    methods,
                    u64::from((bp2[3] & 1) != 0),
                ],
            )?[0];
            for i in 0..list_len(scopes)? {
                let ints = list_nth(list_nth(scopes, i)?, 0)?;
                let r0 = list_nth_int(ints, 0)? as u32;
                let fidx = list_nth_int(ints, 32)? as u32;
                let sum = list_nth_int(ints, 34)? as u32;
                let _ = cat(1, p2u(root), 23, 1, &[u64::from(r0)])?;
                if sum != 0 {
                    let _ = cat(1, p2u(root), 23, 1, &[u64::from(sum)])?;
                }
                if fidx != 0 {
                    let _ = cat(1, p2u(root), 23, 1, &[u64::from(fidx)])?;
                }
            }
            let tds = spec.topk_dims.cast::<CScopeTopkDim>();
            for k in 0..spec.ntopk_dims.max(0) as usize {
                let pk_ix = (*tds.add(k)).pk_index;
                if pk_ix != 0 {
                    let _ = cat(1, p2u(root), 23, 1, &[u64::from(pk_ix)])?;
                    let tab = cat(3, u64::from(pk_ix), 9, 1, &[])?[0];
                    let _ = cat(1, p2u(root), 23, 1, &[tab])?;
                }
            }
            if spec.has_cover_probe && spec.cover_scope_ix != 0 {
                let _ = cat(1, p2u(root), 23, 1, &[u64::from(spec.cover_scope_ix)])?;
            }
            *out_plan = u2p(plan);
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
#[allow(unused)]
pub fn _unused_refs() {
    let _ = &raw const sift_agg_scope_path_methods;
    let _ = lappend_oid;
}
