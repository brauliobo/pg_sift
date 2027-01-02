use super::*;
use crate::guard;
use crate::hooks::{
    sift_agg_part_prune_pack, sift_agg_part_prune_packed, sift_agg_part_prune_plan, sift_agg_part_prune_start_share,
};
use crate::pg::{node_ptr, opt_abi, planner_list, planner_node};
use crate::plan::host::client::list_replace;
use crate::plan::host::pg::PathCandidate;
use crate::plan::host::pg::RelationPaths;
use crate::plan::host::scope::summary;
use crate::plan::scope::keys_cube::given_keys::{is_key, is_runtime_stable};
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::cat::tail;
use crate::plan::scope::pg::format::{SummaryKeys, key_rows};
use crate::plan::scope::pg::{cat, nodes, store};
use crate::plan::scope::scan::exec::sift_agg_scope_scan_methods;
use core::ffi::c_void;
use sift_abi::{PgList, PgNode};
use sift_f2_wire::store_abi_types::ScopeKeyStats;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::{exprs, pg_try_call};
use sift_pg_sys::Node;
use sift_pg_sys::pg::{CustomScan, PlanState};
use sift_vec::scope_plan::path_engine::OutPriceDeltaArgs;
pub(super) fn key_stats(p: &ScopePlan<'_>) -> Result<Option<ScopeKeyStats>, SiftError> {
    if p.summary_index.is_none()
        || !p.spec.key_given
        || !(p.spec.has_member_rel || p.spec.map_each || p.pairs_member_att != 0)
    {
        return Ok(None);
    }
    let Some(key) = p.key_expr.and_then(|k| k.cast::<sift_pg_sys::pg::Const>()) else { return Ok(None) };
    let keys = exprs::integer_keys(key)?;
    if keys.is_empty() {
        return Ok(None);
    }
    let (relid, summary_oid, ord) = (p.spec.relid, p.spec.summary_oid, p.spec.ord);
    key_rows(p.scope, SummaryKeys { relid, summary_oid, ord, keys: &keys })
}
pub fn candidate_cost(pl: &ScopePlan<'_>) -> Result<f64, SiftError> {
    let stats = key_stats(pl)?;
    let (_, price_tot) = path::price_with_stats(pl, stats)?;
    let pages = if let Some(index) = pl.summary_index.or(pl.index) {
        f64::from(index_pages(index))
    } else if pl.leaf.is_some() {
        scope_pg::relation_size(pl.leaf)[1] as f64
    } else {
        scope_pg::relation_size(Some(pl.fact))[1] as f64
    };
    Ok(candidate_cost_total(
        price_tot,
        pages,
        pl.spec.has_member_rel && !pl.spec.has_member_subset && stats.is_some(),
        stats.map_or(0, |s| s.rows),
    ))
}
pub fn out_price_delta_for(p: &ScopePlan<'_>, rows: f64) -> Result<(f64, f64), SiftError> {
    let mut dim_sum = 0.0f64;
    if !p.spec.topk {
        for dr_ref in &p.dim_rels {
            if let Some(path) = dr_ref.rel.cheapest_total_path() {
                dim_sum += path.total_cost();
            }
        }
    }
    let lookup_cost = if !p.lookup_rels.is_empty() && !p.spec.topk { sift_agg_scope_lookup_cost(p, rows) } else { 0.0 };
    let key_cost = p.key_path.map_or(0.0, |p| p.total_cost());
    let mc_cost = p.member_cover_path.map_or(0.0, |p| p.total_cost());
    let pairs_rows =
        if p.pairs.is_some() { f64::from_bits(scope_pg::relation_size(p.pairs)[0]).max(1.0).round() } else { 10.0 };
    let (cpu_op, cpu_tup, cpu_ix, seq_pg, _, _) = cost_snapshot()?;
    Ok(out_price_delta(OutPriceDeltaArgs {
        rows,
        cpu_tuple_cost: cpu_tup,
        dim_cost_sum: dim_sum,
        lookup_cost,
        key_path_cost: key_cost,
        member_cover_cost: mc_cost,
        has_cover_probe: p.member_cover_path.is_none() && p.spec.has_cover_probe,
        has_cover_scope_ix: p.spec.cover_scope_ix != 0,
        probe_members: pairs_rows,
        seq_page_cost: seq_pg,
        cpu_index_tuple_cost: cpu_ix,
        cpu_operator_cost: cpu_op,
    }))
}
fn scope_specs(path: PgRef<'_, sys::CustomPath>) -> PgListRef<'_, sys::Node> {
    path.custom_private().and_then(|n| n.list()).and_then(|list| list.get(0)).and_then(|n| n.list()).unwrap_or_default()
}

fn scope_sift_fallback<'a>(
    rel: PgRef<'a, sys::RelOptInfo>,
    scope: PgRef<'_, sys::Path>,
    max_cost: f64,
) -> Result<Option<PgRef<'a, sys::Path>>, SiftError> {
    let rt = rel.reltarget().as_ptr();
    let spk = scope.pathkeys().as_ptr().cast::<PgNode>();
    let mut best = None;
    let mut best_cost = 0.0;
    let paths = RelationPaths::new(rel);
    for path in paths.paths().of::<sys::Path>() {
        let cand = p2u(path.as_ptr());
        let tag = tag(cand)?;
        if tag != 35 && tag != 36 {
            continue;
        }
        let total = path.total_cost();
        let has_custom = crate::plan::join::search::exports::join_has_custom_path(path.node())?;
        if path.param_info().is_some()
            || path.pathtarget().as_ptr() != rt
            || nodes::is_scope_path(path)
            || !has_custom
            || total >= max_cost
        {
            continue;
        }
        let mut pk_ok = spk.is_null() || nodes::pathkeys_contained(spk, path.pathkeys().as_ptr().cast())? != 0;
        if !pk_ok {
            let pk0_ec = nodes::descending(list_first(spk as usize as u64)?)?.0;
            let mems = scope_pg::equivalence(pk0_ec, 1)?[1];
            let cexprs = path.parent().and_then(|p| p.reltarget()).map_or(0, |t| p2u(t.exprs().as_ptr()));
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
        if best.is_none() || total < best_cost {
            best = Some(path);
            best_cost = total;
        }
    }
    let Some(best) = best else { return Ok(None) };
    let copy = cat::copy_path(opt_abi(Some(best)))?;
    Ok(unsafe { PgRef::from_raw(copy.cast()) })
}

pub(super) fn take_child<'p>(
    lists: &mut RelationPaths<'p>,
    limit: f64,
) -> Result<Option<PathCandidate<'p>>, SiftError> {
    let paths = lists.paths();
    let mut best = None;
    let mut best_cost = 0.0;
    for (index, path) in paths.indexed::<sys::Path>() {
        if nodes::is_scope_path(path) {
            continue;
        }
        let cost = limit_cost(path.startup_cost(), path.total_cost(), path.rows(), limit);
        if best.is_none() || cost < best_cost {
            best = Some(index);
            best_cost = cost;
        }
    }
    best.map(|index| lists.detach(index)).transpose()
}
pub(crate) fn with_summary_paths_detached(
    planner: PgRef<'_, sys::PlannerInfo>,
    rel: PgRef<'_, sys::RelOptInfo>,
    plan_others: impl FnOnce() -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let out = rel.as_ptr().cast::<PgNode>();
    let mut to_detach = Vec::new();

    let mut lists = RelationPaths::new(rel);
    for (index, path) in lists.paths().indexed::<sys::Path>() {
        if !nodes::is_scope_path(path) {
            continue;
        }
        if let Some(custom) = path.node().cast::<sys::CustomPath>()
            && let Some(packed) = scope_specs(custom).get(0).and_then(|n| n.list())
            && !crate::plan::pb::range_win::scope_spec_unpack_rs(packed)?.scan
        {
            to_detach.push(index);
        }
    }
    let mut detached = to_detach.into_iter().rev().map(|index| lists.detach(index)).collect::<Result<Vec<_>, _>>()?;
    detached.reverse();
    plan_others()?;
    let root: *mut PgNode = planner.as_ptr().cast();
    let nan_float_sum = !detached.is_empty()
        && summary::scope_out_float_sum_has_nan(planner_node(&root.cast()), planner_node(&out.cast()))? != 0;
    for candidate in detached {
        let path = candidate.path();
        let custom = path.node().cast::<sys::CustomPath>().ok_or_else(|| SiftError::invariant("missing scope path"))?;
        let children = unsafe { PgListRef::<sys::Path>::from_raw(custom.custom_paths().as_ptr()) };
        let alt = match children.get(0) {
            Some(old) if !nan_float_sum => scope_sift_fallback(rel, path, old.total_cost())?,
            _ => None,
        };
        if let Some(candidate) = alt {
            let keys = path.pathkeys();
            let replacement = if !keys.is_empty()
                && nodes::pathkeys_contained(keys.as_ptr().cast(), candidate.pathkeys().as_ptr().cast())? == 0
            {
                cat::sort_path(planner, crate::pg::opt_abi(Some(rel)), Some(candidate), keys)?
            } else {
                candidate
            };
            crate::plan::host::client::list_replace(
                crate::pg::planner_list(&children.as_ptr().cast()),
                0,
                Some(replacement.node()),
            )?;
            let psafe = path.parallel_safe() && replacement.parallel_safe() && replacement.param_info().is_none();
            cat::set_path_costs(path, path.startup_cost(), path.total_cost(), psafe);
            let mut scopes = ptr::null_mut();
            for item in scope_specs(custom).iter().flatten() {
                let packed = item.list().ok_or_else(|| SiftError::invariant("missing scope spec"))?;
                let mut spec = crate::plan::pb::range_win::scope_spec_unpack_rs(packed)?;
                spec.fallback_final = true;
                scopes = crate::plan::host::pg::append(
                    scopes,
                    summary::scope_spec_pack(unsafe { sift_pg_base::pg::context(ptr::null_mut()) }, &spec)?
                        .as_ptr()
                        .cast(),
                )?;
            }
            list_replace(
                planner_list(&(custom.custom_private().as_ptr() as *mut PgNode)),
                0,
                planner_node(&(scopes as *mut PgNode)),
            )?;
        }
        candidate.publish(&mut lists)?;
    }
    Ok(())
}
pub fn summary_groups(p: &ScopePlan<'_>) -> Result<f64, SiftError> {
    unsafe {
        let ak =
            if p.spec.by_key && p.spec.key_array { crate::plan::pb::card::const_array_len_rs(p.key_expr)? } else { 0 };
        let mut keys = if p.spec.by_key && p.spec.key_array { if ak > 0 { f64::from(ak) } else { 10.0 } } else { 1.0 };
        let (mut dim, mut others) = (1.0f64, 0u64);
        let mut month_counted = false;
        let r6 = scope_pg::planner_query(Some(p.root));
        let frows = scope_pg::relation_size(Some(p.fact))[0];
        let prows = if p.pairs.is_some() { scope_pg::relation_size(p.pairs)[0] } else { 1.0f64.to_bits() };
        for sgc in sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(r6.2.as_ptr().cast()) {
            let node = cat::sort_expression(sgc as usize as u64, r6.0)?;
            let expr = node.as_ptr();
            if node.is_some_and(|expr| is_key(p, expr)) {
                if p.spec.by_key && !p.spec.key_given {
                    keys =
                        f64::from_bits(tail::estimate_groups(Some(p.root), list_make1(expr as usize as u64)?, prows)?);
                }
                continue;
            }
            if p.month_expr.is_some() && expr_eq(node, p.month_expr)? {
                if let Some(buckets) = crate::plan::scope::periods::window::window_grain_buckets(p) {
                    keys *= buckets;
                    month_counted = true;
                    continue;
                }
            }
            if period_slot(p, node)?.is_some() || node.map_or(Ok(true), is_runtime_stable)? {
                continue;
            }
            let mut is_dim = false;
            for dg in p.spec.dim_key_groups() {
                if expr_eq(node, PgRef::from_raw(dg.expr.cast()))? {
                    let est = f64::from_bits(summary::card_group_estimate(
                        PgRef::from_raw(p.root.as_ptr().cast()),
                        PgRef::from_raw(p.fact.as_ptr().cast()),
                        crate::pg::opt_abi(p.index),
                        PgRef::from_raw(node_ptr(list_make1(expr as usize as u64)?)),
                        frows,
                    )?);
                    dim = (dim * est).min(4096.0);
                    is_dim = true;
                    break;
                }
            }
            if !is_dim && !p.lookup_rels.is_empty() {
                is_dim = sift_agg_scope_lookup_group_rows(p, crate::pg::opt_abi(node), &mut dim)?;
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
                f64::from_bits(tail::estimate_groups(Some(p.root), others, prows)?)
            } else {
                f64::from_bits(summary::card_group_estimate(
                    PgRef::from_raw(p.root.as_ptr().cast()),
                    PgRef::from_raw(p.fact.as_ptr().cast()),
                    crate::pg::opt_abi(p.index),
                    PgRef::from_raw(node_ptr(others)),
                    frows,
                )?)
            };
            keys *= mult;
        }
        Ok((keys * dim * f64::from(p.spec.nperiods.max(1))).max(1.0).round())
    }
}
/// The partitions of the plan that a scan has to read, after the values of the parameters are known.
pub(crate) unsafe fn parts_kept<'a>(
    plan: &'a CustomScan,
    state: Option<PgRef<'a, PlanState>>,
    flags: c_int,
) -> Result<sift_pg_base::pg::borrow::PgSet<'a>, SiftError> {
    let private = unsafe { PgListRef::<Node>::from_raw(plan.custom_private) };
    let count =
        private.get(0).map_or(0, |scopes| unsafe { PgListRef::<Node>::from_raw(scopes.as_ptr().cast()).len() as i32 });
    if count > 1 {
        let packed = private.get(private.len() - 1).map_or(ptr::null_mut(), |item| item.as_ptr().cast());
        let packed = unsafe { PgListRef::from_raw(packed) };
        if let Some(kept) = sift_agg_part_prune_packed(packed, count, state, flags)? {
            return Ok(kept);
        }
    }
    let all = crate::plan::host::pg::bms_add_range(ptr::null_mut(), 0, i64::from(count - 1))?;
    Ok(unsafe { sift_pg_base::pg::borrow::PgSet::from_raw(all.cast()) })
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_scope_parts_kept(
    cs: Option<PgRef<'_, CustomScan>>,
    ps: Option<PgRef<'_, PlanState>>,
    eflags: c_int,
) -> Option<PgRef<'static, sift_abi::PgBitmapset>> {
    let cs = cs?;
    unsafe {
        PgRef::from_raw(scope_pg_call(ptr::null_mut(), || Ok(parts_kept(&*cs.as_ptr(), ps, eflags)?.as_ptr().cast())))
    }
}
pub fn add_path_parts(
    parts: &mut [ScopePlan<'_>],
    input_rel: PgRef<'_, sys::RelOptInfo>,
    out_rel: crate::pg::NodeOpt<'_>,
    extra: crate::plan::scope::pg_leaf::GroupExtra<'_>,
) -> Result<(), SiftError> {
    unsafe {
        let p = &parts[0];
        let root = p.root.as_ptr().cast::<sift_abi::HostPlannerInfo>();
        let nparts = parts.len() as i32;
        let mut prune: CSiftAggSpec = sift_pg_base::zero::FromZeros::new_zeroed();
        let gexprs = if p.spec.scan && p.scan_spec.keys.count() > 0 {
            crate::plan::pb::core::group_exprs_of_rs(crate::plan::pb::host_ref(Some(p.root)))?.as_ptr() as usize as u64
        } else {
            0
        };
        let in_rows = scope_pg::relation_size(Some(input_rel))[0];
        let groups = if p.spec.scan {
            if gexprs == 0 {
                1.0
            } else {
                f64::from_bits(tail::estimate_groups(planner_node(&root.cast()), gexprs, in_rows)?).max(1.0).round()
            }
        } else {
            summary_groups(p)?
        };
        let hv = nodes::grouppathextradata_havingqual(extra)?;
        let hv_sel = if hv == 0 {
            1.0
        } else {
            f64::from_bits(summary::quals_sel(PgRef::from_raw(root.cast()), PgRef::from_raw(node_ptr(hv)))?)
        };
        let custom = crate::plan::rewrites::path_build::make_path_impl(
            PgRef::from_raw(out_rel.as_ptr().cast()),
            cat::scope_methods(),
            0.0,
            0.0,
            groups * hv_sel,
            PgListRef::NIL,
            PgListRef::NIL,
            PgListRef::NIL,
        )?;
        let fb_tlist = if p.spec.scan { p.fact_tlist } else { p.scan_tlist }.as_ptr();
        let fb_pt = cat::target_from_list(PgRef::from_raw(fb_tlist.cast()))?;
        let mut fb =
            cat::postgres_path(p.root, input_rel, out_rel, opt_abi(fb_pt), PgRef::from_raw(node_ptr(hv)), groups)?;
        let mut cp_pks = core::ptr::null_mut::<PgNode>();
        let keys_bound = p.spec.key_given || p.spec.key_rel;
        let keys_listed = p.spec.key_given && p.spec.key_array;
        let gpks = p.root.group_pathkeys();
        if !p.spec.scan
            && !p.spec.has_dim_usage
            && p.spec.nperiods == 0
            && p.spec.by_month
            && !p.spec.by_key
            && p.spec.nkey_rel_groups == 0
            && p.spec.nlookups == 0
            && keys_bound
            && !keys_listed
            && gpks.len() == 1
        {
            let pk = nodes::descending(list_first(gpks.as_ptr() as u64)?)?;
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
                cp_pks = gpks.as_ptr().cast();
                if nodes::pathkeys_contained(
                    cp_pks.cast(),
                    fb.map_or(PgListRef::NIL, |p| p.pathkeys()).as_ptr().cast(),
                )? == 0
                {
                    fb = Some(cat::sort_path(p.root, out_rel, fb, gpks)?);
                }
            }
        }
        let fb = p2u(fb.as_ptr());
        let mut cpaths = list_make1(fb)?;
        for k in 0..p.dim_rels.len() {
            cpaths = lappend(cpaths, p2u(dim_build_join_path(p, k)?.as_ptr()))?;
        }
        for path in [p.key_path, p.member_cover_path].into_iter().flatten() {
            cpaths = lappend(cpaths, p2u(path.as_ptr()))?;
        }
        for k in 0..p.lookup_rels.len() {
            cpaths = lappend(cpaths, p2u(lookup_build_path(p, k)?.as_ptr()))?;
        }
        let mut leaves = 0u64;
        if p.leaf.is_some() {
            for part in &*parts {
                leaves = lappend(leaves, p2u(part.leaf.as_ptr()))?;
            }
            sift_agg_part_prune_plan(p.root, p.fact, PgListRef::from_raw(u2p(leaves)), &mut prune)?;
        }
        let (mut scopes, mut scans, mut prices) = (0u64, 0u64, 0u64);
        let (mut st_cost, mut tot_cost) = (0.0f64, 0.0f64);
        let scan = p.spec.scan;
        for (i, part) in parts.iter_mut().enumerate() {
            part.spec.once = part.once;
            scopes = lappend(
                scopes,
                summary::scope_spec_pack(sift_pg_base::pg::context(ptr::null_mut()), &part.spec)?.as_ptr() as usize
                    as u64,
            )?;
            if scan {
                let is_tab = part.index.is_none();
                let memb =
                    if is_tab { part.layout.member_col as i16 } else { fact_attno(part, part.layout.member_col)? };
                let frows = f64::from_bits(scope_pg::relation_size(Some(part.fact))[0]).max(1.0);
                let js = (f64::from_bits(in_rows) / frows).min(1.0);
                let lead = store::lead_att(part.ops, part.spec.relid.into(), is_tab)? as i64 as i16;
                let kept = if lead == memb {
                    js
                } else {
                    route_share_summary(
                        part.ops,
                        part.spec.relid,
                        is_tab,
                        part.spec.summary_oid,
                        part.spec.ord,
                        crate::pg::opt_abi(part.key_expr),
                        part.layout.member_col,
                        js,
                    )?
                };
                let (ps, pt, sp) = scan_price(part, kept, opt_abi(Some(input_rel)), groups, i == 0, fb)?;
                st_cost += ps;
                tot_cost += pt;
                scans = lappend(
                    scans,
                    crate::ile::host_spec::pack_spec(&*(&raw const part.scan_spec).cast())?.as_ptr().cast::<PgNode>()
                        as usize as u64,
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
        let r8 = scope_pg::planner_limits(planner_node(&root.cast()));
        let f3 = scope_pg::relation_shape(Some(p.fact));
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
        let cp = custom.path().as_ptr().cast();
        cat::set_path_costs(custom.path(), st_cost, tot_cost, psafe);
        let _ = cat::set_path_pathkeys_fields(PgRef::from_raw(cp), cp_pks as usize as u64, cpaths, cpriv)?;
        let _ = summary::force_price(planner_node(&cp.cast()))?;
        let final_tot = custom.path().total_cost().to_bits();
        let norm = crate::plan::pb::rules::normal_cost_rs(PgRef::from_raw(out_rel.as_ptr().cast()), -1.0).to_bits();
        if p.spec.summary_oid != 0 {
            let scope_am = tail::catalog_state()?.0;
            let _ = tail::report_candidate(u64::from(p.spec.summary_oid), scope_am, 0, final_tot, norm)?;
        }
        crate::plan::pb::refuse::arm_priced_spill(
            "scope",
            0.0,
            f64::from_bits(final_tot),
            f64::from_bits(norm),
            0.0,
            None,
        )?;
        let mut lists = RelationPaths::new(custom.owner());
        custom.publish(&mut lists)
    }
}
pub extern "C" fn sift_rs_scope_plan_path(
    root: Option<PgRef<'_, sift_abi::HostPlannerInfo>>,
    _rel: crate::pg::NodeOpt<'_>,
    best: crate::pg::NodeOpt<'_>,
    tlist: Option<PgRef<'_, PgList>>,
    _clauses: crate::pg::NodeOpt<'_>,
    custom_plans: Option<PgRef<'_, PgList>>,
    out_plan: Option<PgRef<'_, crate::pg::NodeOpt<'_>>>,
    err: Option<PgRef<'_, SiftErrBuf>>,
) -> SiftStatus {
    let (root, best, tlist) = (root.as_ptr(), best.as_ptr().cast::<c_void>(), tlist.as_ptr());
    let (custom_plans, out_plan, err) = (custom_plans.as_ptr(), out_plan.as_ptr().cast::<*mut c_void>(), err.as_ptr());
    unsafe {
        let _f = || {
            let path = sift_pg_base::pg::planner::live::<sys::Path, _>(best)?;
            let custom = sift_pg_base::pg::planner::live::<sys::CustomPath, _>(best)?;
            let planner = sift_pg_base::pg::planner::live::<sys::PlannerInfo, _>(root)?;
            let private = custom.custom_private().as_ptr() as u64;
            let scopes = list_first(private)?;
            let packed = scope_specs(custom)
                .get(0)
                .and_then(|n| n.list())
                .ok_or_else(|| SiftError::invariant("missing scope spec"))?;
            let spec = crate::plan::pb::range_win::scope_spec_unpack_rs(packed)?;
            let tl_out = if spec.scan {
                summary::vn_rewrite_tlist_opts(PgRef::from_raw(tlist.cast()))?.as_ptr().cast()
            } else {
                tlist.cast()
            };
            let cpriv = list_concat(list_make1(scopes)?, p2u(crate::plan::host::pg::copy_tail(node_ptr(private), 4)?))?;
            let scan_tlist = list_nth(private, 1)?;
            let qual_raw = list_nth(private, 2)?;
            let qual = if spec.scan {
                summary::vn_rewrite_aggs_opts(PgRef::from_raw(node_ptr(qual_raw)))?.as_ptr() as usize as u64
            } else {
                qual_raw
            };
            let exprs = list_nth(private, 3)?;
            input_layout(&spec, list_len((custom_plans) as usize as u64)?, list_len(exprs)?)?;
            let methods = if spec.scan {
                sift_agg_scope_scan_methods.as_ptr().cast_mut().cast::<PgNode>()
            } else {
                let ops = crate::plan::host::pg::store_ops(u64::from(spec.relid), spec.is_table)?;
                store::scope_ops(ops.cast::<sift_pg_agg_exec::abi::win_topn::CSiftStoreOps>().as_ref())?
                    .exec
                    .cast_mut()
                    .cast()
            };
            let plan = cat::set_plan_targetlist_fields(
                u64::from(custom.flags()),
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
                cat::append_oid(planner, u64::from(r0))?;
                if sum != 0 {
                    cat::append_oid(planner, u64::from(sum))?;
                }
                if fidx != 0 {
                    cat::append_oid(planner, u64::from(fidx))?;
                }
            }
            for td in spec.topk_dims() {
                let pk_ix = td.pk_index;
                if pk_ix != 0 {
                    cat::append_oid(planner, u64::from(pk_ix))?;
                    let tab = tail::index_relation(u64::from(pk_ix))?;
                    cat::append_oid(planner, tab)?;
                }
            }
            if spec.has_cover_probe && spec.cover_scope_ix != 0 {
                cat::append_oid(planner, u64::from(spec.cover_scope_ix))?;
            }
            *out_plan = plan.as_ptr().cast();
            Ok(())
        };
        guard::run_ffi(err, _f)
    }
}
