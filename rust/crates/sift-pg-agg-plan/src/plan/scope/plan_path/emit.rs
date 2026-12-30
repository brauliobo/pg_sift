use super::*;
use crate::guard;
use crate::plan::host::scope::summary;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::cat;
use crate::plan::scope::pg::cat::tail;
use crate::plan::scope::pg::{exec, nodes};
use crate::plan::views::{ScopePlanView, ScopeSpecView};
use core::ffi::c_void;
use sift_abi::PgList;
use sift_vec::scope_plan::path_engine::OutPriceDeltaArgs;
pub fn candidate_cost(p: *const CScopePlan) -> Result<f64, SiftError> {
    let pl = unsafe { &*p };
    let (_, price_tot) = read_price(pl)?;
    let src = if !pl.summary_index.is_null() {
        pl.summary_index.cast_mut()
    } else {
        pl.index.cast()
    };
    let (mut rows, mut has_rows) = (0u64, false);
    if pl.spec.has_member_rel
        && !pl.spec.has_member_subset
        && pl.spec.key_given
        && !pl.spec.key_array
        && !pl.key_expr.is_null()
        && tag((pl.key_expr) as usize as u64)? == 2
    {
        let kc = scope_pg::constant((pl.key_expr) as usize as u64, 0)?;
        if kc[0] == 0 {
            let mut stack = [0i64; 4];
            let (nk, keys) = route_keys_eval(kc[1] as u32, kc[2], &mut stack)?;
            if nk == 1 {
                let kr = exec::host_operation(
                    exec::HostOperation::Store,
                    core::ptr::null_mut(),
                    5,
                    [
                        u64::from(pl.spec.relid),
                        u64::from(pl.spec.summary_oid),
                        pl.spec.ord as u64,
                        keys as usize as u64,
                        1,
                        pl.scope as usize as u64,
                    ],
                )?;
                if kr[0] != 0 {
                    has_rows = true;
                    rows = kr[1];
                }
            }
            if !keys.is_null() && keys != stack.as_mut_ptr() {
                pg_free(keys.cast())?;
            }
        }
    }
    let pages = if !src.is_null() {
        (nodes::indexoptinfo_indexoid_fields(src.cast())?.2 >> 40) as f64
    } else if !pl.leaf.is_null() {
        scope_pg::relation_size(pl.leaf.cast())?[1] as f64
    } else {
        scope_pg::relation_size(pl.fact.cast())?[1] as f64
    };
    Ok(candidate_cost_total(price_tot, pages, has_rows, rows))
}
pub fn out_price_delta_for(p: &CScopePlan, rows: f64) -> Result<(f64, f64), SiftError> {
    unsafe {
        let mut dim_sum = 0.0f64;
        if !p.spec.topk {
            for dr_ref in ScopePlanView::new(p).dim_rels() {
                let dr = dr_ref.rel;
                let ch = scope_pg::relation_shape(dr.cast())?.3;
                dim_sum += f64::from_bits(nodes::path_startup_cost_fields(ch)?.1);
            }
        }
        let path_total_opt = |path: *const sift_abi::PgNode| -> Result<f64, SiftError> {
            Ok(if path.is_null() {
                0.0
            } else {
                f64::from_bits(
                    nodes::path_startup_cost_fields((path.cast_mut()) as usize as u64)?.1,
                )
            })
        };
        let lookup_cost = if p.nlookup_rels > 0 && !p.spec.topk {
            sift_agg_scope_lookup_cost(p, rows)
        } else {
            0.0
        };
        let key_cost = path_total_opt(p.key_path.cast_const().cast())?;
        let mc_cost = path_total_opt(p.member_cover_path.cast_const().cast())?;
        let pairs_rows = if !p.pairs.is_null() {
            f64::from_bits(scope_pg::relation_size(p.pairs.cast())?[0])
                .max(1.0)
                .round()
        } else {
            10.0
        };
        let (cpu_op, cpu_tup, cpu_ix, seq_pg, _, _) = cost_snapshot()?;
        Ok(out_price_delta(OutPriceDeltaArgs {
            rows,
            cpu_tuple_cost: cpu_tup,
            dim_cost_sum: dim_sum,
            lookup_cost,
            key_path_cost: key_cost,
            member_cover_cost: mc_cost,
            has_cover_probe: p.member_cover_path.is_null() && p.spec.has_cover_probe,
            has_cover_scope_ix: p.spec.cover_scope_ix != 0,
            probe_members: pairs_rows,
            seq_page_cost: seq_pg,
            cpu_index_tuple_cost: cpu_ix,
            cpu_operator_cost: cpu_op,
        }))
    }
}
pub fn take_child(
    out: *mut sift_abi::PgNode,
    limit: f64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let h = PgScopeHost::new(&path_ext);
    Ok(u2p(run_take_child(&h, (out) as usize as u64, limit)?))
}
pub(crate) fn restore_skip_preagg_impl(prev_skip: (*const sift_abi::PgNode, f64)) {
    DETACHED_SKIP_PREAGG.with(|cell| cell.set((prev_skip.0 as usize as u64, prev_skip.1)));
}
pub(crate) fn out_has_summary_path_impl(
    out: *const sift_abi::PgNode,
    max_total: f64,
) -> Result<bool, SiftError> {
    let (cur, cur_cost) = DETACHED_SKIP_PREAGG.with(Cell::get);
    if cur as usize as *mut sift_abi::PgNode == out.cast_mut() {
        return Ok(cur_cost < max_total);
    }
    let pl = scope_pg::relation_paths(out.cast_mut())?.1;
    let mut has_scope = false;
    for item in crate::plan::scope::pg_leaf::list_ptrs(pl) {
        if (nodes::path_startup_cost_fields(item)?.3 & 4) != 0 {
            has_scope = true;
            break;
        }
    }
    if !has_scope {
        return Ok(false);
    }
    let h = PgScopeHost::new(&path_ext);
    run_out_has_summary_path(&h, p2u(out), max_total)
}
pub(crate) fn detach_summary_paths_impl(
    out: *mut sift_abi::PgNode,
) -> Result<(*mut sift_abi::PgNode, (*const sift_abi::PgNode, f64)), SiftError> {
    let h = PgScopeHost::new(&path_ext);
    let (det, prev) = run_detach_summary_paths(&h, out as usize as u64)?;
    Ok((u2p(det), (u2p::<sift_abi::PgNode>(prev.0).cast_const(), prev.1)))
}
pub(crate) fn reattach_summary_paths_impl(
    root: *mut sift_abi::PgNode,
    out: *mut sift_abi::PgNode,
    detached: *mut sift_abi::PgNode,
    prev_skip: (*const sift_abi::PgNode, f64),
) -> Result<(), SiftError> {
    let h = PgScopeHost::new(&path_ext);
    run_reattach_summary_paths(
        &h,
        p2u(root),
        p2u(out),
        p2u(detached),
        (p2u(prev_skip.0), prev_skip.1),
    )
}
pub fn summary_groups(p: &CScopePlan) -> Result<f64, SiftError> {
    unsafe {
        let ak = if p.spec.by_key && p.spec.key_array {
            summary::const_array_len(p.key_expr.cast())? as u32
        } else {
            0
        };
        let mut keys = if p.spec.by_key && p.spec.key_array {
            if ak > 0 { f64::from(ak) } else { 10.0 }
        } else {
            1.0
        };
        let (mut dim, mut others) = (1.0f64, 0u64);
        let r6 = scope_pg::planner_query(p.root.cast())?;
        let tlist = scope_pg::query_shape(r6.0)?[3];
        let frows = scope_pg::relation_size(p.fact.cast())?[0];
        let prows = if !p.pairs.is_null() {
            scope_pg::relation_size(p.pairs.cast())?[0]
        } else {
            1.0f64.to_bits()
        };
        for sgc in sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(r6.2.cast()) {
            let expr = cat::sort_expression(sgc as usize as u64, tlist)?;
            if key_var(p, expr)? {
                if p.spec.by_key && !p.spec.key_given {
                    keys = f64::from_bits(tail::estimate_groups(
                        p.root.cast(),
                        list_make1(expr as usize as u64)?,
                        prows,
                    )?);
                }
                continue;
            }
            if !p.month_expr.is_null() && expr_eq(expr, p.month_expr.cast())? {
                if let Some(buckets) =
                    crate::plan::scope::periods::window::window_grain_buckets(p)?
                {
                    keys *= buckets;
                    continue;
                }
            }
            if period_col(core::ptr::from_ref(p).cast_mut(), expr)? != 0
                || crate::plan::scope::keys_cube::keys::runtime_stable_expr(expr)?
            {
                continue;
            }
            let mut is_dim = false;
            for dg in ScopePlanView::new(p).dim_key_groups() {
                if expr_eq(expr, dg.expr.cast())? {
                    let est = f64::from_bits(summary::card_group_estimate(
                        p.root.cast(),
                        p.fact.cast(),
                        p.index.cast(),
                        list_make1(expr as usize as u64)? as usize as *mut sift_abi::PgNode,
                        frows,
                    )?);
                    dim = (dim * est).min(4096.0);
                    is_dim = true;
                    break;
                }
            }
            if !is_dim && p.nlookup_rels > 0 {
                is_dim = sift_agg_scope_lookup_group_rows(p, expr, &mut dim);
            }
            if !is_dim {
                others = lappend(others, expr as usize as u64)?;
            }
        }
        if others != 0
            && (p.spec.by_month || p.spec.ngroup_key_dims > 0 || p.spec.nkey_rel_key_groups > 0)
        {
            let mult = if p.spec.nkey_rel_key_groups > 0 && !p.spec.by_month {
                f64::from_bits(tail::estimate_groups(p.root.cast(), others, prows)?)
            } else {
                f64::from_bits(summary::card_group_estimate(
                    p.root.cast(),
                    p.fact.cast(),
                    p.index.cast(),
                    others as usize as *mut sift_abi::PgNode as usize as *mut sift_abi::PgNode,
                    frows,
                )?)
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
            let priv_l = nodes::plan_initplan_fields(cs.cast())?.3;
            let n = if priv_l != 0 {
                list_len(list_nth(priv_l, 0)?)?
            } else {
                0
            };
            if n > 1 {
                let last =
                    list_nth(priv_l, list_len(priv_l)? - 1)? as usize as *mut sift_abi::PgNode;
                let pr = tail::plan_cost_op(
                    core::ptr::null_mut(),
                    3,
                    last,
                    n as u64,
                    (ps) as usize as u64,
                    eflags as u64,
                )?;
                if pr.0 != 0 {
                    return Ok(u2p(pr.1));
                }
            }
            Ok(bms_add_range(0, n - 1)?.cast())
        })
    }
}
pub fn add_path_parts(
    parts: u64,
    input_rel: *mut sift_abi::HostRelOptInfo,
    out_rel: *mut sift_abi::PgNode,
    extra: *mut sift_abi::PgGroupPathExtra,
) -> Result<(), SiftError> {
    unsafe {
        let p_ptr = u2p::<CScopePlan>(list_nth(parts, 0)?);
        let p = &*p_ptr;
        let root = p.root;
        let nparts = list_len(parts)?;
        let mut prune: CSiftAggSpec = sift_pg_base::zero::FromZeros::new_zeroed();
        prune.nparts = nparts;
        let gexprs = if p.spec.scan && p.scan_spec.nkeys > 0 {
            summary::group_exprs_of(root.cast())? as usize as u64
        } else {
            0
        };
        let in_rows = scope_pg::relation_size(input_rel.cast())?[0];
        let groups = if p.spec.scan {
            if gexprs == 0 {
                1.0
            } else {
                f64::from_bits(tail::estimate_groups(root.cast(), gexprs, in_rows)?)
                    .max(1.0)
                    .round()
            }
        } else {
            summary_groups(p)?
        };
        let hv = nodes::grouppathextradata_havingqual(extra.cast())?;
        let hv_sel = if hv == 0 {
            1.0
        } else {
            f64::from_bits(summary::quals_sel(
                root.cast(),
                hv as usize as *mut sift_abi::PgNode,
            )?)
        };
        let cp = cat::custom_path(
            out_rel,
            0.0f64.to_bits(),
            0.0f64.to_bits(),
            (groups * hv_sel).to_bits(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            0,
            core::ptr::null_mut(),
        )?;
        let fb_tlist = if p.spec.scan {
            p.fact_tlist
        } else {
            p.scan_tlist.cast()
        };
        let fb_pt = cat::target_from_list(fb_tlist.cast())?;
        let mut fb = (cat::postgres_path(
            root.cast(),
            input_rel.cast(),
            out_rel,
            fb_pt,
            hv as usize as *mut sift_abi::PgNode,
            groups.to_bits(),
        )?) as usize as u64;
        let mut cp_pks = core::ptr::null_mut::<sift_abi::PgNode>();
        let keys_bound = p.spec.key_given || p.spec.key_rel;
        let keys_listed = p.spec.key_given && p.spec.key_array;
        let gpks = scope_pg::upper_targets(root.cast())?.2;
        if !p.spec.scan
            && !p.spec.has_dim_usage
            && p.spec.nperiods == 0
            && p.spec.by_month
            && !p.spec.by_key
            && p.spec.nkey_rel_groups == 0
            && p.spec.nlookups == 0
            && keys_bound
            && !keys_listed
            && list_len(gpks as usize as u64)? == 1
        {
            let pk = nodes::descending(list_nth(gpks as usize as u64, 0)?)?;
            let def_opf = nodes::btree_family(u64::from(p.spec.month_type))?;
            let mems = scope_pg::equivalence(pk.0, 1)?[1];
            if (pk.2 & 3) == 0
                && pk.1 == def_opf
                && run_pathkey_is_month_asc(&pg_only_host(), p2u(p.month_expr), mems)?
            {
                cp_pks = gpks.cast();
                if nodes::pathkeys_contained(cp_pks.cast(), nodes::path_pathtarget_fields(fb)?.1)?
                    == 0
                {
                    fb = cat::sort_path(root.cast(), out_rel, fb, cp_pks.cast())? as usize as u64;
                }
            }
        }
        let mut cpaths = list_make1(fb)?;
        if p.ndim_rels > 0 {
            cpaths = list_concat(
                cpaths,
                (sift_agg_scope_dim_join_paths(p_ptr)) as usize as u64,
            )?;
        }
        if !p.key_path.is_null() {
            cpaths = lappend(cpaths, (p.key_path) as usize as u64)?;
        }
        if !p.member_cover_path.is_null() {
            cpaths = lappend(cpaths, (p.member_cover_path) as usize as u64)?;
        }
        if p.nlookup_rels > 0 {
            cpaths = list_concat(cpaths, (sift_agg_scope_lookup_paths(p_ptr)) as usize as u64)?;
        }
        let mut leaves = 0u64;
        if !p.leaf.is_null() {
            for part_u in crate::plan::scope::pg_leaf::list_ptrs(parts) {
                let part = &*u2p::<CScopePlan>(part_u);
                leaves = lappend(leaves, (part.leaf) as usize as u64)?;
            }
            let _ = tail::plan_cost_op(
                (&raw mut prune).cast(),
                0,
                root.cast(),
                (p.fact) as usize as u64,
                leaves,
                0,
            )?;
        }
        let (mut scopes, mut scans, mut prices) = (0u64, 0u64, 0u64);
        let (mut st_cost, mut tot_cost) = (0.0f64, 0.0f64);
        for part_u in crate::plan::scope::pg_leaf::list_ptrs(parts) {
            let part_ptr = u2p::<CScopePlan>(part_u);
            let part = &mut *part_ptr;
            part.spec.once = part.once;
            scopes = lappend(
                scopes,
                summary::scope_spec_pack((&raw const part.spec).cast_mut().cast())? as usize as u64,
            )?;
            if p.spec.scan {
                let is_tab = part.index.is_null();
                let memb = if is_tab {
                    part.layout.member_col as i16
                } else {
                    fact_attno(part, part.layout.member_col)?
                };
                let frows = f64::from_bits(scope_pg::relation_size(part.fact.cast())?[0]).max(1.0);
                let js = (f64::from_bits(in_rows) / frows).min(1.0);
                let lead = exec::host_operation(
                    exec::HostOperation::Scope,
                    part.ops.cast(),
                    12,
                    [u64::from(part.spec.relid), u64::from(is_tab)],
                )?[0] as i64 as i16;
                let kept = if lead == memb {
                    js
                } else {
                    route_share_summary(
                        part.ops.cast(),
                        part.spec.relid,
                        is_tab,
                        part.spec.summary_oid,
                        part.spec.ord,
                        part.key_expr.cast_const().cast(),
                        part.layout.member_col,
                        js,
                    )?
                };
                let (ps, pt, sp) = scan_price(
                    part_ptr,
                    kept,
                    input_rel.cast(),
                    groups,
                    part_ptr == p_ptr,
                    fb,
                )?;
                st_cost += ps;
                tot_cost += pt;
                scans = lappend(
                    scans,
                    summary::spec_pack((&raw const part.scan_spec).cast_mut().cast())? as usize
                        as u64,
                )?;
                prices = lappend(prices, sp)?;
            } else {
                let (ps, pt) = read_price(part)?;
                st_cost += ps;
                tot_cost += pt;
            }
        }
        let share = f64::from_bits(
            tail::plan_cost_op((&raw mut prune).cast(), 1, root.cast(), nparts as u64, 0, 0)?.0,
        );
        let sexprs = scope_exprs(p)?;
        let cp_exprs = nodes::pathtarget_exprs(
            nodes::path_pathtarget_fields((cp) as usize as u64)?.0 as usize as u64,
        )?;
        let r8 = scope_pg::planner_limits(root.cast())?;
        let f3 = scope_pg::relation_shape(p.fact.cast())?;
        let scan_serial_ok = !p.spec.scan
            || tail::plan_scan_cost(core::ptr::from_ref(p).cast_mut().cast(), 0, 0)?.3 != 0;
        let mut psafe = ((r8.0 >> 32) & 1) != 0
            && (f3.0 & 8) != 0
            && nodes::parallel_safe(root.cast(), cp_exprs)? != 0
            && nodes::parallel_safe(root.cast(), hv)? != 0
            && nodes::parallel_safe(root.cast(), sexprs)? != 0
            && nodes::exec_param(cp_exprs)? == 0
            && nodes::exec_param(hv)? == 0
            && nodes::exec_param(sexprs)? == 0
            && scan_serial_ok;
        st_cost *= share;
        tot_cost *= share;
        if !p.spec.scan {
            let (ost, otot) = out_price_delta_for(p, groups)?;
            st_cost += ost;
            tot_cost += otot;
        }
        let mut cpriv = lappend(
            lappend(
                lappend(list_make1(scopes)?, (fb_tlist) as usize as u64)?,
                hv,
            )?,
            sexprs,
        )?;
        if p.spec.scan {
            cpriv = lappend(lappend(cpriv, scans)?, prices)?;
        }
        cpriv = lappend(
            cpriv,
            tail::plan_cost_op((&raw mut prune).cast(), 2, core::ptr::null_mut(), 0, 0, 0)?.0,
        )?;
        for item in crate::plan::scope::pg_leaf::list_ptrs(cpaths) {
            let ch2 = nodes::path_startup_cost_fields(item)?.3;
            psafe &= (ch2 & 1) != 0 && (ch2 & 2) != 0;
        }
        let _ = cat::set_path_startup_cost_fields(
            cp,
            st_cost.to_bits(),
            tot_cost.to_bits(),
            u64::from(psafe),
        )?;
        let _ = cat::set_path_pathkeys_fields(cp, cp_pks as usize as u64, cpaths, cpriv)?;
        let _ = summary::force_price(cp)?;
        let final_tot = nodes::path_startup_cost_fields((cp) as usize as u64)?.1;
        let norm = summary::normal_cost(out_rel)?;
        if p.spec.summary_oid != 0 {
            let scope_am = tail::catalog_state()?.0;
            let _ = tail::report_candidate(
                u64::from(p.spec.summary_oid),
                scope_am,
                0,
                final_tot,
                norm,
            )?;
        }
        let _ = summary::arm_priced(c"scope".as_ptr().cast_mut().cast(), final_tot, norm)?;
        let _ = cat::add_path(out_rel, cp)?;
        Ok(())
    }
}
pub unsafe extern "C" fn sift_rs_scope_plan_path(
    root: *mut sift_abi::HostPlannerInfo,
    _rel: *mut c_void,
    best: *mut c_void,
    tlist: *mut PgList,
    _clauses: *mut c_void,
    custom_plans: *mut PgList,
    out_plan: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let bp4 = nodes::custompath_custom_paths_fields(best.cast())?;
            let bp2 = nodes::path_startup_cost_fields((best) as usize as u64)?;
            let scopes = list_nth(bp4.1, 0)?;
            let sp_ptr =
                summary::scope_spec_unpack(list_nth(scopes, 0)? as usize as *mut sift_abi::PgNode)?;
            let spec = &*sp_ptr.cast::<CScopeSpec>();
            let tl_out = if spec.scan {
                summary::vn_rewrite_tlist_opts(tlist.cast())?
            } else {
                tlist.cast()
            };
            let cpriv = list_concat(
                list_make1(scopes)?,
                (list_copy_tail(bp4.1 as usize as *mut sift_abi::PgNode, 4)?) as usize as u64,
            )?;
            let scan_tlist = list_nth(bp4.1, 1)?;
            let qual_raw = list_nth(bp4.1, 2)?;
            let qual = if spec.scan {
                summary::vn_rewrite_aggs_opts(qual_raw as usize as *mut sift_abi::PgNode)? as usize
                    as u64
            } else {
                qual_raw
            };
            let exprs = list_nth(bp4.1, 3)?;
            let mut lay = CSiftScopeInputLayout::default();
            input_layout(
                sp_ptr.cast(),
                list_len((custom_plans) as usize as u64)?,
                list_len(exprs)?,
                &mut lay,
            )?;
            let methods = if spec.scan {
                (&raw const sift_agg_scope_scan_methods).cast_mut()
            } else {
                let ops =
                    summary::store_ops_require(u64::from(spec.relid), u64::from(spec.is_table))?;
                (exec::host_operation(exec::HostOperation::Scope, ops, 5, [])?[0] as usize
                    as *mut sift_abi::PgNode)
                    .cast()
            };
            let plan = cat::set_plan_targetlist_fields(
                bp4.2,
                tl_out,
                custom_plans.cast(),
                cpriv,
                scan_tlist,
                qual,
                exprs,
                0,
                methods.cast(),
                u64::from((bp2.3 & 1) != 0),
            )?;
            for item in crate::plan::scope::pg_leaf::list_ptrs(scopes) {
                let ints = list_nth(item, 0)?;
                let r0 = list_nth_int(ints, 0)? as u32;
                let fidx = list_nth_int(ints, 32)? as u32;
                let sum = list_nth_int(ints, 34)? as u32;
                let _ = cat::append_oid(root.cast(), u64::from(r0))?;
                if sum != 0 {
                    let _ = cat::append_oid(root.cast(), u64::from(sum))?;
                }
                if fidx != 0 {
                    let _ = cat::append_oid(root.cast(), u64::from(fidx))?;
                }
            }
            for td in ScopeSpecView::new(spec).topk_dims::<CScopeTopkDim>() {
                let pk_ix = td.pk_index;
                if pk_ix != 0 {
                    let _ = cat::append_oid(root.cast(), u64::from(pk_ix))?;
                    let tab = tail::index_relation(u64::from(pk_ix))?;
                    let _ = cat::append_oid(root.cast(), tab)?;
                }
            }
            if spec.has_cover_probe && spec.cover_scope_ix != 0 {
                let _ = cat::append_oid(root.cast(), u64::from(spec.cover_scope_ix))?;
            }
            *out_plan = plan.cast();
            Ok(())
        };
        guard::run_ffi(err, _f)
    }
}
