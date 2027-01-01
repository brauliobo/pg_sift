use super::*;
use crate::guard;
use crate::hooks::{
    sift_agg_part_prune_pack, sift_agg_part_prune_packed, sift_agg_part_prune_plan, sift_agg_part_prune_start_share,
};
use crate::plan::host::scope::summary;
use crate::plan::scope::keys_cube::given_keys::{is_key, is_runtime_stable};
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::cat::tail;
use crate::plan::scope::pg::{cat, exec, nodes};
use crate::plan::scope::pg_leaf::raw;
use crate::plan::scope::scan::exec::sift_agg_scope_scan_methods;
use core::ffi::c_void;
use sift_abi::{PgList, PgNode};
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::{exprs, pg_try_call};
use sift_pg_sys::Node;
use sift_pg_sys::pg::Const;
use sift_pg_sys::pg::{CustomScan, PlanState};
use sift_vec::scope_plan::path_engine::OutPriceDeltaArgs;
pub fn candidate_cost(pl: &ScopePlan<'_>) -> Result<f64, SiftError> {
    let (_, price_tot) = read_price(pl)?;
    let (mut rows, mut has_rows) = (0u64, false);
    if pl.spec.has_member_rel
        && !pl.spec.has_member_subset
        && pl.spec.key_given
        && !pl.spec.key_array
        && let Some(key) = pl.key_expr.and_then(|key| key.cast::<Const>())
    {
        let keys = exprs::integer_keys(key)?;
        if keys.len() == 1 {
            let kr = exec::host_operation(
                exec::HostOperation::Store,
                core::ptr::null_mut(),
                5,
                [
                    u64::from(pl.spec.relid),
                    u64::from(pl.spec.summary_oid),
                    pl.spec.ord as u64,
                    p2u(keys.as_ptr()),
                    1,
                    p2u(ptr::from_ref(pl.scope)),
                ],
            )?;
            if kr[0] != 0 {
                has_rows = true;
                rows = kr[1];
            }
        }
    }
    let pages = if let Some(index) = pl.summary_index.or(pl.index) {
        f64::from(index_pages(index))
    } else if pl.leaf.is_some() {
        scope_pg::relation_size(raw(pl.leaf))?[1] as f64
    } else {
        scope_pg::relation_size(pl.fact.as_ptr().cast())?[1] as f64
    };
    Ok(candidate_cost_total(price_tot, pages, has_rows, rows))
}
pub fn out_price_delta_for(p: &ScopePlan<'_>, rows: f64) -> Result<(f64, f64), SiftError> {
    unsafe {
        let mut dim_sum = 0.0f64;
        if !p.spec.topk {
            for dr_ref in p.dim_rels() {
                let dr = dr_ref.rel;
                let ch = scope_pg::relation_shape(dr.cast())?.3;
                if let Some(path) = PgRef::<sys::Path>::from_raw(u2p(ch)) {
                    dim_sum += path.total_cost();
                }
            }
        }
        let lookup_cost = if p.nlookup_rels > 0 && !p.spec.topk { sift_agg_scope_lookup_cost(p, rows) } else { 0.0 };
        let key_cost = PgRef::<sys::Path>::from_raw(p.key_path.cast()).map_or(0.0, |p| p.total_cost());
        let mc_cost = PgRef::<sys::Path>::from_raw(p.member_cover_path.cast()).map_or(0.0, |p| p.total_cost());
        let pairs_rows = if p.pairs.is_some() {
            f64::from_bits(scope_pg::relation_size(raw(p.pairs))?[0]).max(1.0).round()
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
fn unpack_summary_path(path: *mut sift_abi::PgNode, check_skip: bool) -> Result<(bool, bool), SiftError> {
    let cpriv = nodes::custompath_custom_paths_fields(path)?.1;
    if cpriv == 0 {
        return Ok((false, false));
    }
    let scopes = list_first(cpriv)?;
    if scopes == 0 {
        return Ok((false, false));
    }
    let sp_ptr =
        crate::plan::pb::range_win::scope_spec_unpack_rs(crate::pg::node_ptr(list_first(scopes)?).cast_const().cast())?
            .cast::<PgNode>();
    // SAFETY: `scope_spec_unpack` returns a live `CScopeSpec`.
    let sp = unsafe { &*sp_ptr.cast::<CScopeSpec>() };
    if sp.scan {
        return Ok((false, false));
    }
    let skip_ok = if check_skip {
        let keys_bound = sp.key_given || sp.key_rel;
        let sexprs = crate::pg::node_ptr(list_nth(cpriv, 3)?);
        let has_p = nodes::has_param(sexprs.cast())? != 0;
        !sp.has_member_subset && keys_bound && !has_p
    } else {
        false
    };
    Ok((true, skip_ok))
}

fn scope_sift_fallback(out_rel: *mut PgNode, scope_cp: *mut PgNode, max_cost: f64) -> Result<*mut PgNode, SiftError> {
    let plist = scope_pg::relation_paths(out_rel)?.1;
    let rt = crate::pg::node_ptr(scope_pg::relation_paths(out_rel)?.0);
    let spk = nodes::path_pathtarget_fields(p2u(scope_cp))?.1;
    let mut best: *mut PgNode = ptr::null_mut();
    let mut best_cost = 0.0f64;
    let paths = unsafe { PgListRef::<sys::Path>::from_raw(crate::pg::node_ptr(plist).cast()) };
    for path in paths.iter().flatten() {
        let cand_ptr = path.as_ptr().cast::<PgNode>();
        let cand = p2u(cand_ptr);
        let tag = tag(cand)?;
        if tag != 35 && tag != 36 {
            continue;
        }
        let p3 = nodes::path_pathtarget_fields(cand)?;
        let total = path.total_cost();
        let has_custom = crate::plan::join::search::exports::join_has_custom_path(path.node())?;
        if path.param_info().is_some() || p3.0 != rt || nodes::is_scope_path(path) || !has_custom || total >= max_cost {
            continue;
        }
        let mut pk_ok = spk.is_null() || nodes::pathkeys_contained(spk, p3.1)? != 0;
        if !pk_ok {
            let pk0_ec = nodes::descending(list_first(spk as usize as u64)?)?.0;
            let mems = scope_pg::equivalence(pk0_ec, 1)?[1];
            let cexprs = nodes::pathtarget_exprs(scope_pg::relation_paths(p3.2)?.0)?;
            for item in crate::plan::scope::pg_leaf::list_ptrs(mems) {
                let em_ex = scope_pg::equivalence(item, 2)?[0];
                if list_member(cexprs, em_ex)? {
                    pk_ok = true;
                    break;
                }
            }
        }
        if !pk_ok {
            continue;
        }
        if best.is_null() || total < best_cost {
            best = cand_ptr;
            best_cost = total;
        }
    }
    if best.is_null() {
        return Ok(ptr::null_mut());
    }
    cat::copy_path(unsafe { PgRef::from_raw(best) })
}

pub(in crate::plan::scope) fn relation_paths(out: PgRef<'_, sys::RelOptInfo>) -> PgListRef<'_, sys::Path> {
    // SAFETY: every pathlist entry starts with Path.
    unsafe { PgListRef::from_raw(out.pathlist().as_ptr()) }
}

fn list_delete_ptr(rel: PgRef<'_, sys::RelOptInfo>, path: PgRef<'_, sys::Path>) -> Result<(), SiftError> {
    let remaining = crate::plan::host::pg::delete_ptr(rel.pathlist().as_ptr().cast(), path.as_ptr().cast())?;
    crate::plan::host::client::fd_set_ptr(
        rel.as_ptr().cast(),
        crate::plan::host::fields::FD_RELOPTINFO_PATHLIST,
        remaining,
    );
    Ok(())
}

pub(super) fn take_child(
    out: PgRef<'_, sys::RelOptInfo>,
    limit: f64,
) -> Result<Option<PgRef<'_, sys::Path>>, SiftError> {
    let paths = relation_paths(out);
    let mut best = None;
    let mut best_cost = 0.0;
    for path in paths.iter().flatten() {
        if nodes::is_scope_path(path) {
            continue;
        }
        let cost = limit_cost(path.startup_cost(), path.total_cost(), path.rows(), limit);
        if best.is_none() || cost < best_cost {
            best = Some(path);
            best_cost = cost;
        }
    }
    if let Some(path) = best {
        list_delete_ptr(out, path)?;
    }
    Ok(best)
}
pub(crate) fn out_has_summary_path_impl(
    rel: Option<PgRef<'_, sys::RelOptInfo>>,
    max_total: f64,
) -> Result<bool, SiftError> {
    let Some(rel) = rel else { return Ok(false) };
    let (cur, cur_cost) = DETACHED_SKIP_PREAGG.with(Cell::get);
    if ptr::eq(cur, rel.as_ptr()) {
        return Ok(cur_cost < max_total);
    }
    let normal =
        f64::from_bits(crate::plan::pb::rules_cte::export_normal_cost(rel.as_ptr().cast(), -1.0f64)?.to_bits());
    for path in relation_paths(rel).iter().flatten() {
        let total = path.total_cost();
        if !nodes::is_scope_path(path) || total >= max_total || (normal >= 0.0 && total >= normal) {
            continue;
        }
        if unpack_summary_path(path.as_ptr().cast(), false)?.0 {
            return Ok(true);
        }
    }
    Ok(false)
}
pub(crate) fn with_summary_paths_detached(
    planner: PgRef<'_, sys::PlannerInfo>,
    rel: PgRef<'_, sys::RelOptInfo>,
    plan_others: impl FnOnce() -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let out = rel.as_ptr().cast::<sift_abi::PgNode>();
    let normal = f64::from_bits(crate::plan::pb::rules_cte::export_normal_cost(out.cast(), -1.0f64)?.to_bits());
    let mut to_detach = Vec::new();
    let mut best_skip_cost = f64::INFINITY;
    for path in relation_paths(rel).iter().flatten() {
        if !nodes::is_scope_path(path) {
            continue;
        }
        let total = path.total_cost();
        let (is_summary, skip_ok) = unpack_summary_path(path.as_ptr().cast(), true)?;
        if is_summary {
            if skip_ok && (normal < 0.0 || total < normal) {
                best_skip_cost = best_skip_cost.min(total);
            }
            to_detach.push(path);
        }
    }
    for path in &to_detach {
        list_delete_ptr(rel, *path)?;
    }
    let current = if best_skip_cost.is_finite() { rel.as_ptr().cast_const() } else { ptr::null() };
    let previous = DETACHED_SKIP_PREAGG.with(|cell| cell.replace((current, best_skip_cost)));
    let result = plan_others();
    DETACHED_SKIP_PREAGG.with(|cell| cell.set(previous));
    result?;
    let root = planner.as_ptr().cast();
    let nan_float_sum = !to_detach.is_empty() && summary::scope_out_float_sum_has_nan(root, out)? != 0;
    for path in to_detach {
        let cp_ptr = path.as_ptr().cast();
        let cp = p2u(cp_ptr);
        let cpaths = nodes::custompath_custom_paths_fields(cp_ptr)?.0;
        let children = unsafe { PgListRef::<sys::Path>::from_raw(u2p(cpaths)) };
        let mut alt = match children.get(0) {
            Some(old) if !nan_float_sum => scope_sift_fallback(out, cp_ptr, old.total_cost())?,
            _ => ptr::null_mut(),
        };
        if !alt.is_null() {
            let cpk = nodes::path_pathtarget_fields(cp)?.1;
            let apk = nodes::path_pathtarget_fields(p2u(alt))?.1;
            if !cpk.is_null() && nodes::pathkeys_contained(cpk, apk)? == 0 {
                alt = cat::sort_path(root, out, p2u(alt), cpk)?;
            }
            let cp4 = nodes::custompath_custom_paths_fields(cp_ptr)?;
            linitial_set(cp4.0, p2u(alt))?;
            let replacement = unsafe { sift_pg_base::pg::planner::live::<sys::Path, _>(alt)? };
            let psafe = path.parallel_safe() && replacement.parallel_safe() && replacement.param_info().is_none();
            cat::set_path_startup_cost_fields(
                cp_ptr,
                path.startup_cost().to_bits(),
                path.total_cost().to_bits(),
                u64::from(psafe),
            )?;
            let scopes = list_first(cp4.1)?;
            let mut ns = 0u64;
            for item in crate::plan::scope::pg_leaf::list_ptrs(scopes) {
                let sp_ptr =
                    crate::plan::pb::range_win::scope_spec_unpack_rs(crate::pg::node_ptr(item).cast_const().cast())?
                        .cast::<PgNode>();
                // SAFETY: `scope_spec_unpack` returns a live `CScopeSpec`.
                unsafe { (*sp_ptr.cast::<CScopeSpec>()).fallback_final = true };
                ns = lappend(ns, summary::scope_spec_pack(sp_ptr)? as usize as u64)?;
            }
            linitial_set(cp4.1, ns)?;
        }
        let _ = cat::add_path(out, cp_ptr)?;
    }
    Ok(())
}
pub fn summary_groups(p: &ScopePlan<'_>) -> Result<f64, SiftError> {
    unsafe {
        let ak = if p.spec.by_key && p.spec.key_array {
            (crate::plan::pb::card_prune::export_const_array_len(raw(p.key_expr))? as u32) as i64 as u64 as u32
        } else {
            0
        };
        let mut keys = if p.spec.by_key && p.spec.key_array { if ak > 0 { f64::from(ak) } else { 10.0 } } else { 1.0 };
        let (mut dim, mut others) = (1.0f64, 0u64);
        let mut month_counted = false;
        let r6 = scope_pg::planner_query(p.root.as_ptr().cast())?;
        let tlist = scope_pg::query_shape(r6.0)?[3];
        let frows = scope_pg::relation_size(p.fact.as_ptr().cast())?[0];
        let prows = if p.pairs.is_some() { scope_pg::relation_size(raw(p.pairs))?[0] } else { 1.0f64.to_bits() };
        for sgc in sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(r6.2.cast()) {
            let expr = cat::sort_expression(sgc as usize as u64, tlist)?;
            if PgRef::from_raw(expr.cast()).is_some_and(|expr| is_key(p, expr)) {
                if p.spec.by_key && !p.spec.key_given {
                    keys = f64::from_bits(tail::estimate_groups(
                        p.root.as_ptr().cast(),
                        list_make1(expr as usize as u64)?,
                        prows,
                    )?);
                }
                continue;
            }
            if p.month_expr.is_some() && expr_eq(expr, raw(p.month_expr))? {
                if let Some(buckets) = crate::plan::scope::periods::window::window_grain_buckets(p) {
                    keys *= buckets;
                    month_counted = true;
                    continue;
                }
            }
            if period_slot(p, expr)?.is_some() || PgRef::from_raw(expr.cast()).map_or(Ok(true), is_runtime_stable)? {
                continue;
            }
            let mut is_dim = false;
            for dg in p.spec.dim_key_groups() {
                if expr_eq(expr, dg.expr.cast())? {
                    let est = f64::from_bits(summary::card_group_estimate(
                        PgRef::from_raw(p.root.as_ptr().cast()),
                        PgRef::from_raw(p.fact.as_ptr().cast()),
                        PgRef::from_raw(raw(p.index)),
                        PgRef::from_raw(crate::pg::node_ptr(list_make1(expr as usize as u64)?)),
                        frows,
                    )?);
                    dim = (dim * est).min(4096.0);
                    is_dim = true;
                    break;
                }
            }
            if !is_dim && p.nlookup_rels > 0 {
                is_dim = sift_agg_scope_lookup_group_rows(p, PgRef::from_raw(expr), &mut dim);
            }
            if !is_dim {
                others = lappend(others, expr as usize as u64)?;
            }
        }
        if p.spec.list_cube {
            if p.spec.by_month
                && !month_counted
                && let Some(buckets) = crate::plan::scope::periods::window::window_grain_buckets(p)
            {
                keys *= buckets;
            }
        } else if others != 0 && (p.spec.by_month || p.spec.ngroup_key_dims > 0 || p.spec.nkey_rel_key_groups > 0) {
            let mult = if p.spec.nkey_rel_key_groups > 0 && !p.spec.by_month {
                f64::from_bits(tail::estimate_groups(p.root.as_ptr().cast(), others, prows)?)
            } else {
                f64::from_bits(summary::card_group_estimate(
                    PgRef::from_raw(p.root.as_ptr().cast()),
                    PgRef::from_raw(p.fact.as_ptr().cast()),
                    PgRef::from_raw(raw(p.index)),
                    PgRef::from_raw(crate::pg::node_ptr(others)),
                    frows,
                )?)
            };
            keys *= mult;
        }
        Ok((keys * dim * f64::from(p.spec.nperiods.max(1))).max(1.0).round())
    }
}
/// The partitions of the plan that a scan has to read, after the values of the parameters are known.
pub(crate) unsafe fn parts_kept(
    plan: &CustomScan,
    state: Option<PgRef<'_, PlanState>>,
    flags: c_int,
) -> Result<*mut sift_abi::PgBitmapset, SiftError> {
    let private = unsafe { PgListRef::<Node>::from_raw(plan.custom_private) };
    let count =
        private.get(0).map_or(0, |scopes| unsafe { PgListRef::<Node>::from_raw(scopes.as_ptr().cast()).len() as i32 });
    if count > 1 {
        let packed = private.get(private.len() - 1).map_or(ptr::null_mut(), |item| item.as_ptr().cast());
        let packed = unsafe { PgListRef::from_raw(packed) };
        if let Some(kept) = sift_agg_part_prune_packed(packed, count, state, flags)? {
            return Ok(kept.as_ptr().cast());
        }
    }
    Ok(bms_add_range(0, count - 1)?.cast())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_parts_kept(
    cs: *const CustomScan,
    ps: *mut PlanState,
    eflags: c_int,
) -> *mut sift_abi::PgBitmapset {
    unsafe { scope_pg_call(ptr::null_mut(), || parts_kept(&*cs, PgRef::from_raw(ps), eflags)) }
}
pub fn add_path_parts(
    parts: &mut [ScopePlan<'_>],
    input_rel: *mut sift_abi::HostRelOptInfo,
    out_rel: *mut PgNode,
    extra: *mut sift_abi::PgGroupPathExtra,
) -> Result<(), SiftError> {
    unsafe {
        let p = &parts[0];
        let root = p.root.as_ptr().cast::<sift_abi::HostPlannerInfo>();
        let nparts = parts.len() as i32;
        let mut prune: CSiftAggSpec = sift_pg_base::zero::FromZeros::new_zeroed();
        let gexprs = if p.spec.scan && p.scan_spec.keys.count() > 0 {
            summary::group_exprs_of(PgRef::from_raw(root.cast()))? as usize as u64
        } else {
            0
        };
        let in_rows = scope_pg::relation_size(input_rel.cast())?[0];
        let groups = if p.spec.scan {
            if gexprs == 0 {
                1.0
            } else {
                f64::from_bits(tail::estimate_groups(root.cast(), gexprs, in_rows)?).max(1.0).round()
            }
        } else {
            summary_groups(p)?
        };
        let hv = nodes::grouppathextradata_havingqual(extra.cast())?;
        let hv_sel = if hv == 0 {
            1.0
        } else {
            f64::from_bits(summary::quals_sel(PgRef::from_raw(root.cast()), PgRef::from_raw(crate::pg::node_ptr(hv)))?)
        };
        let custom = crate::plan::rewrites::path_build::make_path_impl(
            PgRef::from_raw(out_rel.cast()),
            cat::scope_methods(),
            0.0,
            0.0,
            groups * hv_sel,
            PgListRef::NIL,
            PgListRef::NIL,
            PgListRef::NIL,
        )?;
        let fb_tlist = if p.spec.scan { p.fact_tlist } else { p.scan_tlist.cast() };
        let fb_pt = cat::target_from_list(PgRef::from_raw(fb_tlist.cast()))?;
        let mut fb = (cat::postgres_path(
            PgRef::from_raw(root.cast()),
            PgRef::from_raw(input_rel.cast()),
            PgRef::from_raw(out_rel),
            PgRef::from_raw(fb_pt),
            PgRef::from_raw(crate::pg::node_ptr(hv)),
            groups.to_bits(),
        )?) as usize as u64;
        let mut cp_pks = core::ptr::null_mut::<PgNode>();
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
            let pk = nodes::descending(list_first(gpks as usize as u64)?)?;
            let def_opf = nodes::btree_family(u64::from(p.spec.month_type))?;
            let mems = scope_pg::equivalence(pk.0, 1)?[1];
            let mut month_asc = false;
            if (pk.2 & 3) == 0 && pk.1 == def_opf {
                let target = p.month_expr.and_then(exprs::unrelabeled);
                for em in crate::plan::scope::pg_leaf::list_ptrs(mems) {
                    let em_expr =
                        PgRef::<Node>::from_raw(u2p(scope_pg::equivalence(em, 2)?[0])).and_then(exprs::unrelabeled);
                    if exprs::equal(em_expr, target)? {
                        month_asc = true;
                        break;
                    }
                }
            }
            if month_asc {
                cp_pks = gpks.cast();
                if nodes::pathkeys_contained(cp_pks.cast(), nodes::path_pathtarget_fields(fb)?.1)? == 0 {
                    fb = cat::sort_path(root.cast(), out_rel, fb, cp_pks.cast())? as usize as u64;
                }
            }
        }
        let mut cpaths = list_make1(fb)?;
        if p.ndim_rels > 0 {
            cpaths = list_concat(cpaths, (sift_agg_scope_dim_join_paths(p)) as usize as u64)?;
        }
        if !p.key_path.is_null() {
            cpaths = lappend(cpaths, (p.key_path) as usize as u64)?;
        }
        if !p.member_cover_path.is_null() {
            cpaths = lappend(cpaths, (p.member_cover_path) as usize as u64)?;
        }
        if p.nlookup_rels > 0 {
            cpaths = list_concat(cpaths, (sift_agg_scope_lookup_paths(p)) as usize as u64)?;
        }
        let mut leaves = 0u64;
        if p.leaf.is_some() {
            for part in &*parts {
                leaves = lappend(leaves, p2u(raw::<_, PgNode>(part.leaf)))?;
            }
            sift_agg_part_prune_plan(p.root, p.fact, PgListRef::from_raw(u2p(leaves)), &mut prune)?;
        }
        let (mut scopes, mut scans, mut prices) = (0u64, 0u64, 0u64);
        let (mut st_cost, mut tot_cost) = (0.0f64, 0.0f64);
        let scan = p.spec.scan;
        for (i, part) in parts.iter_mut().enumerate() {
            part.spec.once = part.once;
            scopes = lappend(scopes, summary::scope_spec_pack((&raw const part.spec).cast())? as usize as u64)?;
            if scan {
                let is_tab = part.index.is_none();
                let memb =
                    if is_tab { part.layout.member_col as i16 } else { fact_attno(part, part.layout.member_col)? };
                let frows = f64::from_bits(scope_pg::relation_size(part.fact.as_ptr().cast())?[0]).max(1.0);
                let js = (f64::from_bits(in_rows) / frows).min(1.0);
                let lead = exec::host_operation(
                    exec::HostOperation::Scope,
                    part.store_node(),
                    12,
                    [u64::from(part.spec.relid), u64::from(is_tab)],
                )?[0] as i64 as i16;
                let kept = if lead == memb {
                    js
                } else {
                    route_share_summary(
                        part.store_node(),
                        part.spec.relid,
                        is_tab,
                        part.spec.summary_oid,
                        part.spec.ord,
                        raw::<_, PgNode>(part.key_expr).cast_const(),
                        part.layout.member_col,
                        js,
                    )?
                };
                let (ps, pt, sp) = scan_price(part, kept, PgRef::from_raw(input_rel.cast()), groups, i == 0, fb)?;
                st_cost += ps;
                tot_cost += pt;
                scans = lappend(
                    scans,
                    crate::ile::host_spec::spec_pack_impl((&raw const part.scan_spec).cast())? as usize as u64,
                )?;
                prices = lappend(prices, sp)?;
            } else {
                let (ps, pt) = read_price(part)?;
                st_cost += ps;
                tot_cost += pt;
            }
        }
        let p = &parts[0];
        let share = pg_try_call(|| sift_agg_part_prune_start_share(root, &prune, nparts))?;
        let sexprs = scope_exprs(p)?;
        let cp_exprs = custom.path().pathtarget().map_or(0, |t| p2u(t.exprs().as_ptr()));
        let r8 = scope_pg::planner_limits(root.cast())?;
        let f3 = scope_pg::relation_shape(p.fact.as_ptr().cast())?;
        let scan_serial_ok = !p.spec.scan || p.scan_moves()?;
        let mut psafe = ((r8.0 >> 32) & 1) != 0
            && (f3.0 & 8) != 0
            && nodes::parallel_safe(PgRef::from_raw(root.cast()), cp_exprs)? != 0
            && nodes::parallel_safe(PgRef::from_raw(root.cast()), hv)? != 0
            && nodes::parallel_safe(PgRef::from_raw(root.cast()), sexprs)? != 0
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
        let mut cpriv = lappend(lappend(lappend(list_make1(scopes)?, (fb_tlist) as usize as u64)?, hv)?, sexprs)?;
        if p.spec.scan {
            cpriv = lappend(lappend(cpriv, scans)?, prices)?;
        }
        cpriv = lappend(cpriv, p2u(pg_try_call(|| sift_agg_part_prune_pack(&prune))?))?;
        psafe &= PgListRef::<sys::Path>::from_raw(u2p(cpaths))
            .iter()
            .flatten()
            .all(|path| path.parallel_safe() && path.param_info().is_none());
        let cp = custom.as_ptr().cast();
        let _ = cat::set_path_startup_cost_fields(cp, st_cost.to_bits(), tot_cost.to_bits(), u64::from(psafe))?;
        let _ = cat::set_path_pathkeys_fields(PgRef::from_raw(cp), cp_pks as usize as u64, cpaths, cpriv)?;
        let _ = summary::force_price(cp)?;
        let final_tot = custom.path().total_cost().to_bits();
        let norm = crate::plan::pb::rules_cte::export_normal_cost(out_rel.cast(), -1.0f64)?.to_bits();
        if p.spec.summary_oid != 0 {
            let scope_am = tail::catalog_state()?.0;
            let _ = tail::report_candidate(u64::from(p.spec.summary_oid), scope_am, 0, final_tot, norm)?;
        }
        let _ = summary::arm_priced(PgRef::from_raw(c"scope".as_ptr() as *mut PgNode), final_tot, norm)?;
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
            let path = sift_pg_base::pg::planner::live::<sys::Path, _>(best)?;
            let scopes = list_first(bp4.1)?;
            let sp_ptr = crate::plan::pb::range_win::scope_spec_unpack_rs(
                crate::pg::node_ptr(list_first(scopes)?).cast_const().cast(),
            )?
            .cast::<PgNode>();
            let spec = &*sp_ptr.cast::<CScopeSpec>();
            let tl_out =
                if spec.scan { summary::vn_rewrite_tlist_opts(PgRef::from_raw(tlist.cast()))? } else { tlist.cast() };
            let cpriv =
                list_concat(list_make1(scopes)?, (list_copy_tail(crate::pg::node_ptr(bp4.1), 4)?) as usize as u64)?;
            let scan_tlist = list_nth(bp4.1, 1)?;
            let qual_raw = list_nth(bp4.1, 2)?;
            let qual = if spec.scan {
                summary::vn_rewrite_aggs_opts(PgRef::from_raw(crate::pg::node_ptr(qual_raw)))? as usize as u64
            } else {
                qual_raw
            };
            let exprs = list_nth(bp4.1, 3)?;
            input_layout(sp_ptr.cast(), list_len((custom_plans) as usize as u64)?, list_len(exprs)?)?;
            let methods = if spec.scan {
                sift_agg_scope_scan_methods.as_ptr().cast_mut().cast::<PgNode>()
            } else {
                let ops = crate::plan::host::pg::store_ops(u64::from(spec.relid), spec.is_table)?;
                crate::pg::node_ptr(exec::host_operation(exec::HostOperation::Scope, ops, 5, [])?[0]).cast()
            };
            let plan = cat::set_plan_targetlist_fields(
                bp4.2,
                PgRef::from_raw(tl_out),
                PgRef::from_raw(custom_plans.cast()),
                cpriv,
                scan_tlist,
                qual,
                exprs,
                0,
                PgRef::from_raw(methods.cast()),
                u64::from(path.parallel_safe()),
            )?;
            for item in crate::plan::scope::pg_leaf::list_ptrs(scopes) {
                let ints = list_first(item)?;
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
            for td in spec.topk_dims() {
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
