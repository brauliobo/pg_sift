use super::*;
use crate::guard;
use crate::hooks::{
    sift_agg_part_prune_pack, sift_agg_part_prune_packed, sift_agg_part_prune_plan, sift_agg_part_prune_start_share,
};
use sift_pg_base::pg::pg_try_call;
use sift_pg_sys::pg::{CustomScan, PlanState};
use crate::plan::host::scope::summary;
use crate::plan::scope::keys_cube::given_keys::is_key;
use crate::plan::scope::keys_cube::given_keys::is_runtime_stable;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::cat;
use crate::plan::scope::pg::cat::tail;
use crate::plan::scope::pg::{exec, nodes};
use crate::plan::scope::pg_leaf::raw;
use crate::plan::scope::scan::exec::sift_agg_scope_scan_methods;
use core::ffi::c_void;
use sift_abi::PgList;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::exprs;
use sift_pg_sys::Node;
use sift_pg_sys::pg::Const;
use sift_vec::scope_plan::path_engine::OutPriceDeltaArgs;
pub fn candidate_cost(pl: &ScopePlan<'_>) -> Result<f64, SiftError> {
    let (_, price_tot) = read_price(pl)?;
    let src: *mut sift_abi::PgNode = raw(pl.summary_index.or(pl.index));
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
    let pages = if !src.is_null() {
        (nodes::indexoptinfo_indexoid_fields(src.cast())?.2 >> 40) as f64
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
                dim_sum += f64::from_bits(nodes::path_startup_cost_fields(ch)?.1);
            }
        }
        let path_total_opt = |path: *const sift_abi::PgNode| -> Result<f64, SiftError> {
            Ok(if path.is_null() {
                0.0
            } else {
                f64::from_bits(nodes::path_startup_cost_fields((path.cast_mut()) as usize as u64)?.1)
            })
        };
        let lookup_cost = if p.nlookup_rels > 0 && !p.spec.topk { sift_agg_scope_lookup_cost(p, rows) } else { 0.0 };
        let key_cost = path_total_opt(p.key_path.cast_const().cast())?;
        let mc_cost = path_total_opt(p.member_cover_path.cast_const().cast())?;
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
    let sp_ptr = summary::scope_spec_unpack(crate::pg::node_ptr(list_first(scopes)?))?;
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

fn scope_sift_fallback(
    out_rel: *mut sift_abi::PgNode,
    scope_cp: *mut sift_abi::PgNode,
    max_cost: f64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let plist = scope_pg::relation_paths(out_rel)?.1;
    let rt = crate::pg::node_ptr(scope_pg::relation_paths(out_rel)?.0);
    let spk = nodes::path_pathtarget_fields(p2u(scope_cp))?.1;
    let mut best: *mut sift_abi::PgNode = ptr::null_mut();
    let mut best_cost = 0.0f64;
    let paths = unsafe { PgListRef::<Node>::from_raw(crate::pg::node_ptr(plist).cast()) };
    for path in paths.iter().flatten() {
        let cand_ptr = path.as_ptr().cast::<sift_abi::PgNode>();
        let cand = p2u(cand_ptr);
        let tag = tag(cand)?;
        if tag != 35 && tag != 36 {
            continue;
        }
        let p2 = nodes::path_startup_cost_fields(cand)?;
        let p3 = nodes::path_pathtarget_fields(cand)?;
        let total = f64::from_bits(p2.1);
        let has_custom = crate::plan::join::search::exports::join_has_custom_path(path)?;
        if (p2.3 & 2) == 0 || p3.0 != rt || (p2.3 & 4) != 0 || !has_custom || total >= max_cost {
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
    cat::copy_path(best)
}

pub fn take_child(out: *mut sift_abi::PgNode, limit: f64) -> Result<*mut sift_abi::PgNode, SiftError> {
    let plist = scope_pg::relation_paths(out)?.1;
    let mut best: *mut sift_abi::PgNode = ptr::null_mut();
    let mut best_c = 0.0f64;
    for p in crate::plan::scope::pg_leaf::list_ptrs(plist) {
        let p2 = nodes::path_startup_cost_fields(p)?;
        if (p2.3 & 4) != 0 {
            continue;
        }
        let c = limit_cost(f64::from_bits(p2.0), f64::from_bits(p2.1), f64::from_bits(p2.2), limit);
        if best.is_null() || c < best_c {
            best = crate::pg::node_ptr(p);
            best_c = c;
        }
    }
    if !best.is_null() {
        let pl = list_delete_ptr(crate::pg::node_ptr(scope_pg::relation_paths(out)?.1), best)?;
        let _ = cat::set_reloptinfo_pathlist(out, pl)?;
    }
    Ok(best)
}
pub(crate) fn restore_skip_preagg_impl(prev_skip: (*const sift_abi::PgNode, f64)) {
    DETACHED_SKIP_PREAGG.with(|cell| cell.set((prev_skip.0 as usize as u64, prev_skip.1)));
}
pub(crate) fn out_has_summary_path_impl(out: *const sift_abi::PgNode, max_total: f64) -> Result<bool, SiftError> {
    if out.is_null() {
        return Ok(false);
    }
    let (cur, cur_cost) = DETACHED_SKIP_PREAGG.with(Cell::get);
    if crate::pg::node_ptr(cur) == out.cast_mut() {
        return Ok(cur_cost < max_total);
    }
    let normal = f64::from_bits(summary::normal_cost(out.cast_mut())?);
    let plist = scope_pg::relation_paths(out.cast_mut())?.1;
    for path in crate::plan::scope::pg_leaf::list_ptrs(plist) {
        let p2 = nodes::path_startup_cost_fields(path)?;
        let total = f64::from_bits(p2.1);
        if (p2.3 & 4) == 0 || total >= max_total || (normal >= 0.0 && total >= normal) {
            continue;
        }
        if unpack_summary_path(crate::pg::node_ptr(path), false)?.0 {
            return Ok(true);
        }
    }
    Ok(false)
}
pub(crate) fn detach_summary_paths_impl(
    out: *mut sift_abi::PgNode,
) -> Result<(*mut sift_abi::PgNode, (*const sift_abi::PgNode, f64)), SiftError> {
    let (prev_cur, prev_cost) = DETACHED_SKIP_PREAGG.with(Cell::get);
    let normal = if !out.is_null() { f64::from_bits(summary::normal_cost(out)?) } else { -1.0 };
    let plist = scope_pg::relation_paths(out)?.1;
    let mut to_detach = Vec::new();
    let mut best_skip_cost = f64::INFINITY;
    for path in crate::plan::scope::pg_leaf::list_ptrs(plist) {
        let p2 = nodes::path_startup_cost_fields(path)?;
        if (p2.3 & 4) == 0 {
            continue;
        }
        let total = f64::from_bits(p2.1);
        let (is_summary, skip_ok) = unpack_summary_path(crate::pg::node_ptr(path), true)?;
        if is_summary {
            if skip_ok && (normal < 0.0 || total < normal) {
                best_skip_cost = best_skip_cost.min(total);
            }
            to_detach.push(path);
        }
    }
    let mut detached = 0u64;
    for path in to_detach {
        let pl = list_delete_ptr(crate::pg::node_ptr(scope_pg::relation_paths(out)?.1), crate::pg::node_ptr(path))?;
        let _ = cat::set_reloptinfo_pathlist(out, pl)?;
        detached = lappend(detached, path)?;
    }
    DETACHED_SKIP_PREAGG.with(|cell| cell.set((if best_skip_cost.is_finite() { p2u(out) } else { 0 }, best_skip_cost)));
    Ok((u2p(detached), (u2p::<sift_abi::PgNode>(prev_cur).cast_const(), prev_cost)))
}
pub(crate) fn reattach_summary_paths_impl(
    root: *mut sift_abi::PgNode,
    out: *mut sift_abi::PgNode,
    detached: *mut sift_abi::PgNode,
    prev_skip: (*const sift_abi::PgNode, f64),
) -> Result<(), SiftError> {
    let nan_float_sum = !detached.is_null() && summary::scope_out_float_sum_has_nan(root, out)? != 0;
    DETACHED_SKIP_PREAGG.with(|cell| cell.set((p2u(prev_skip.0), prev_skip.1)));
    for cp in crate::plan::scope::pg_leaf::list_ptrs(p2u(detached)) {
        let cp_ptr = crate::pg::node_ptr(cp);
        let cpaths = nodes::custompath_custom_paths_fields(cp_ptr)?.0;
        let old_fb = if cpaths != 0 { list_first(cpaths)? } else { 0 };
        let old_cost = if old_fb != 0 { f64::from_bits(nodes::path_startup_cost_fields(old_fb)?.1) } else { 0.0 };
        let mut alt = if old_fb != 0 && !nan_float_sum { scope_sift_fallback(out, cp_ptr, old_cost)? } else { ptr::null_mut() };
        if !alt.is_null() {
            let cpk = nodes::path_pathtarget_fields(cp)?.1;
            let apk = nodes::path_pathtarget_fields(p2u(alt))?.1;
            if !cpk.is_null() && nodes::pathkeys_contained(cpk, apk)? == 0 {
                alt = cat::sort_path(root, out, p2u(alt), cpk)?;
            }
            let cp4 = nodes::custompath_custom_paths_fields(cp_ptr)?;
            linitial_set(cp4.0, p2u(alt))?;
            let cp2 = nodes::path_startup_cost_fields(cp)?;
            let a2 = nodes::path_startup_cost_fields(p2u(alt))?;
            let psafe = ((cp2.3 & 1) != 0) && ((a2.3 & 1) != 0) && ((a2.3 & 2) != 0);
            let _ = cat::set_path_startup_cost_fields(cp_ptr, cp2.0, cp2.1, u64::from(psafe))?;
            let scopes = list_first(cp4.1)?;
            let mut ns = 0u64;
            for item in crate::plan::scope::pg_leaf::list_ptrs(scopes) {
                let sp_ptr = summary::scope_spec_unpack(crate::pg::node_ptr(item))?;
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
        let ak = if p.spec.by_key && p.spec.key_array { summary::const_array_len(raw(p.key_expr))? as u32 } else { 0 };
        let mut keys = if p.spec.by_key && p.spec.key_array { if ak > 0 { f64::from(ak) } else { 10.0 } } else { 1.0 };
        let (mut dim, mut others) = (1.0f64, 0u64);
        let mut month_counted = false;
        let r6 = scope_pg::planner_query(p.root.as_ptr().cast())?;
        let tlist = scope_pg::query_shape(r6.0)?[3];
        let frows = scope_pg::relation_size(p.fact.as_ptr().cast())?[0];
        let prows = if p.pairs.is_some() { scope_pg::relation_size(raw(p.pairs))?[0] } else { 1.0f64.to_bits() };
        for sgc in sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(r6.2.cast()) {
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
                        p.root.as_ptr().cast(),
                        p.fact.as_ptr().cast(),
                        raw(p.index),
                        crate::pg::node_ptr(list_make1(expr as usize as u64)?),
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
                    p.root.as_ptr().cast(),
                    p.fact.as_ptr().cast(),
                    raw(p.index),
                    crate::pg::node_ptr(others),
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
    state: *mut PlanState,
    flags: c_int,
) -> Result<*mut sift_abi::PgBitmapset, SiftError> {
    let private = unsafe { PgListRef::<Node>::from_raw(plan.custom_private) };
    let count = private.get(0).map_or(0, |scopes| unsafe {
        PgListRef::<Node>::from_raw(scopes.as_ptr().cast()).len() as i32
    });
    if count > 1 {
        let packed = private.get(private.len() - 1).map_or(ptr::null_mut(), |item| item.as_ptr().cast());
        let mut kept = ptr::null_mut();
        if unsafe { pg_try_call(|| sift_agg_part_prune_packed(packed, count, state, flags, &mut kept)) }? {
            return Ok(kept);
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
    unsafe { scope_pg_call(ptr::null_mut(), || parts_kept(&*cs, ps, eflags)) }
}
pub fn add_path_parts(
    parts: &mut [ScopePlan<'_>],
    input_rel: *mut sift_abi::HostRelOptInfo,
    out_rel: *mut sift_abi::PgNode,
    extra: *mut sift_abi::PgGroupPathExtra,
) -> Result<(), SiftError> {
    unsafe {
        let p = &parts[0];
        let root = p.root.as_ptr().cast::<sift_abi::HostPlannerInfo>();
        let nparts = parts.len() as i32;
        let mut prune: CSiftAggSpec = sift_pg_base::zero::FromZeros::new_zeroed();
        let gexprs = if p.spec.scan && p.scan_spec.keys.count() > 0 {
            summary::group_exprs_of(root.cast())? as usize as u64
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
        let hv_sel =
            if hv == 0 { 1.0 } else { f64::from_bits(summary::quals_sel(root.cast(), crate::pg::node_ptr(hv))?) };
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
        let fb_tlist = if p.spec.scan { p.fact_tlist } else { p.scan_tlist.cast() };
        let fb_pt = cat::target_from_list(fb_tlist.cast())?;
        let mut fb = (cat::postgres_path(
            root.cast(),
            input_rel.cast(),
            out_rel,
            fb_pt,
            crate::pg::node_ptr(hv),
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
            let pk = nodes::descending(list_first(gpks as usize as u64)?)?;
            let def_opf = nodes::btree_family(u64::from(p.spec.month_type))?;
            let mems = scope_pg::equivalence(pk.0, 1)?[1];
            let mut month_asc = false;
            if (pk.2 & 3) == 0 && pk.1 == def_opf {
                let target = p.month_expr.and_then(exprs::unrelabeled);
                for em in crate::plan::scope::pg_leaf::list_ptrs(mems) {
                    let em_expr = PgRef::<Node>::from_raw(u2p(scope_pg::equivalence(em, 2)?[0])).and_then(exprs::unrelabeled);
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
                leaves = lappend(leaves, p2u(raw::<_, sift_abi::PgNode>(part.leaf)))?;
            }
            pg_try_call(|| {
                sift_agg_part_prune_plan(root, p.fact.as_ptr().cast(), u2p(leaves), &mut prune)
            })?;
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
                        raw::<_, sift_abi::PgNode>(part.key_expr).cast_const(),
                        part.layout.member_col,
                        js,
                    )?
                };
                let (ps, pt, sp) = scan_price(part, kept, input_rel.cast(), groups, i == 0, fb)?;
                st_cost += ps;
                tot_cost += pt;
                scans = lappend(scans, summary::spec_pack((&raw const part.scan_spec).cast())? as usize as u64)?;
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
        let cp_exprs = nodes::pathtarget_exprs(nodes::path_pathtarget_fields((cp) as usize as u64)?.0 as usize as u64)?;
        let r8 = scope_pg::planner_limits(root.cast())?;
        let f3 = scope_pg::relation_shape(p.fact.as_ptr().cast())?;
        let scan_serial_ok = !p.spec.scan || p.scan_moves()?;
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
        let mut cpriv = lappend(lappend(lappend(list_make1(scopes)?, (fb_tlist) as usize as u64)?, hv)?, sexprs)?;
        if p.spec.scan {
            cpriv = lappend(lappend(cpriv, scans)?, prices)?;
        }
        cpriv = lappend(cpriv, p2u(pg_try_call(|| sift_agg_part_prune_pack(&prune))?))?;
        for item in crate::plan::scope::pg_leaf::list_ptrs(cpaths) {
            let ch2 = nodes::path_startup_cost_fields(item)?.3;
            psafe &= (ch2 & 1) != 0 && (ch2 & 2) != 0;
        }
        let _ = cat::set_path_startup_cost_fields(cp, st_cost.to_bits(), tot_cost.to_bits(), u64::from(psafe))?;
        let _ = cat::set_path_pathkeys_fields(cp, cp_pks as usize as u64, cpaths, cpriv)?;
        let _ = summary::force_price(cp)?;
        let final_tot = nodes::path_startup_cost_fields((cp) as usize as u64)?.1;
        let norm = summary::normal_cost(out_rel)?;
        if p.spec.summary_oid != 0 {
            let scope_am = tail::catalog_state()?.0;
            let _ = tail::report_candidate(u64::from(p.spec.summary_oid), scope_am, 0, final_tot, norm)?;
        }
        let _ = summary::arm_priced(c"scope".as_ptr() as *mut sift_abi::PgNode, final_tot, norm)?;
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
            let scopes = list_first(bp4.1)?;
            let sp_ptr = summary::scope_spec_unpack(crate::pg::node_ptr(list_first(scopes)?))?;
            let spec = &*sp_ptr.cast::<CScopeSpec>();
            let tl_out = if spec.scan { summary::vn_rewrite_tlist_opts(tlist.cast())? } else { tlist.cast() };
            let cpriv =
                list_concat(list_make1(scopes)?, (list_copy_tail(crate::pg::node_ptr(bp4.1), 4)?) as usize as u64)?;
            let scan_tlist = list_nth(bp4.1, 1)?;
            let qual_raw = list_nth(bp4.1, 2)?;
            let qual = if spec.scan {
                summary::vn_rewrite_aggs_opts(crate::pg::node_ptr(qual_raw))? as usize as u64
            } else {
                qual_raw
            };
            let exprs = list_nth(bp4.1, 3)?;
            input_layout(sp_ptr.cast(), list_len((custom_plans) as usize as u64)?, list_len(exprs)?)?;
            let methods = if spec.scan {
                sift_agg_scope_scan_methods.as_ptr().cast_mut().cast::<sift_abi::PgNode>()
            } else {
                let ops = summary::store_ops_require(u64::from(spec.relid), u64::from(spec.is_table))?;
                crate::pg::node_ptr(exec::host_operation(exec::HostOperation::Scope, ops, 5, [])?[0]).cast()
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
