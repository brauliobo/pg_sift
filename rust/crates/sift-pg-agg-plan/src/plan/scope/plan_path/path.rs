use super::*;
use crate::pg::NodeOpt;
use crate::plan::host::scope::summary;
use crate::plan::scope::costs::{SourcePrice, cold_share};
use crate::plan::scope::facts::compile_facts;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::{cat, exec, nodes};
use crate::plan::scope::pg_leaf::raw;
use sift_f2_wire::store_abi_types::ScopeKeyStats;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_sys::pg::{Param, ParamKind};
/* ---- Path engine (`agg_plan_scope_path.c`) ---- */
pub fn scan_price(
    pl: &mut ScopePlan<'_>,
    kept: f64,
    input_rel: NodeOpt<'_>,
    groups: f64,
    first: bool,
    fallback: u64,
) -> Result<(f64, f64, u64), SiftError> {
    let rel = pl.table();
    let ix = pl.leaf_index;
    let in_ch = scope_pg::relation_shape(input_rel.as_ptr())?.3;
    let in_rows = f64::from_bits(scope_pg::relation_size(input_rel.as_ptr())?[0]);
    let SourcePrice { open: base_open, scan: base_scan, fold: fold_cost, parts } =
        pl.source_price(groups, in_rows, first)?;
    let opened = if ix.is_none() { 0.0 } else { (if pl.spec.by_key { parts } else { parts * kept }).max(1.0) };
    let parts_open_cost = pl.open_price(opened)?;
    let cold_share = match ix {
        Some(index) => cold_share(index_pages(index) as f64)?,
        None => 0.0,
    };
    let (psafe, pw) = pl.parallel()?;
    let fid = scope_pg::relation_base(pl.fact.as_ptr().cast())?.0;
    let input = unsafe { PgRef::<sys::Path>::from_raw(u2p(in_ch)) };
    let fallback = unsafe { PgRef::<sys::Path>::from_raw(u2p(fallback)) };
    let join_c = f64::from_bits(summary::scope_join_cost(crate::pg::node_ptr(in_ch), fid)?)
        + fallback.map_or(0.0, |p| p.total_cost())
        - input.map_or(0.0, |p| p.total_cost());
    let cached = match ix {
        Some(index) if pl.summary_index.is_some() && pl.ops.is_some() => {
            exec::host_operation(exec::HostOperation::Scope, pl.store_node().cast(), 11, [index.indexoid().into()])?[0]
                != 0
        }
        _ => false,
    };
    let key_array_exec_param = pl.spec.key_array
        && pl
            .key_expr
            .and_then(|key| key.cast::<Param>())
            .is_some_and(|param| param.paramkind() == ParamKind::PARAM_EXEC);
    let key_array_len = if pl.spec.by_key {
        (crate::plan::pb::card_prune::export_const_array_len(raw(pl.key_expr))? as u32) as i64 as u64 as u32
    } else {
        0
    };
    let (cpu_op, cpu_tup, _, _, rand_pg, _) = cost_snapshot()?;
    let rel_rows = f64::from_bits(scope_pg::relation_size(rel.as_ptr().cast())?[0]);
    let r = scan_price_compute(ScanPriceIn {
        has_index: ix.is_some(),
        has_leaf: pl.leaf.is_some(),
        cached,
        by_key: pl.spec.by_key,
        key_array_exec_param,
        first,
        kept,
        parts,
        parts_open_cost,
        cold_share,
        rel_rows,
        base_open,
        base_scan,
        groups,
        fold_cost,
        key_array_len,
        cpu_operator_cost: cpu_op,
        cpu_tuple_cost: cpu_tup,
        random_page_cost: rand_pg,
    });
    let is_nest = input.is_some_and(|p| p.node().cast::<sys::NestPath>().is_some());
    let pairs_est =
        if is_nest { f64::from_bits(scope_pg::relation_size(raw(pl.pairs))?[0]).max(1.0).round() } else { 0.0 };
    let mk_fstr = |v: f64| -> Result<u64, SiftError> {
        let cs = cstr_to_pg(&format!("{v:.17}"))?;
        Ok(cat::make_string(cs.cast())?)
    };
    let mut prices = list_make1(mk_fstr(r.unit_open)?)?;
    for v in [r.scan, r.out_cost, pairs_est, join_c, parts, r.unit_part_cost] {
        prices = lappend(prices, mk_fstr(v)?)?;
    }
    prices = lappend(prices, cat::make_integer(u64::from(psafe))?)?;
    prices = lappend(prices, cat::make_integer(pw as i64 as u64)?)?;
    Ok((r.startup_cost, r.total_cost, prices))
}
pub fn scope_alike(a: &ScopePlan<'_>, b: &ScopePlan<'_>) -> Result<bool, SiftError> {
    unsafe {
        let (pa, pb) = (a, b);
        let (mut x, mut y) = (pa.spec, pb.spec);
        x.relid = 0;
        y.relid = 0;
        x.summary_oid = 0;
        y.summary_oid = 0;
        x.is_table = false;
        y.is_table = false;
        x.summary_gen = 0;
        y.summary_gen = 0;
        x.ord = 0;
        y.ord = 0;
        x.excl_col = 0;
        y.excl_col = 0;
        x.member_col = 0;
        y.member_col = 0;
        x.bin_band_meas = 0;
        y.bin_band_meas = 0;
        let mut xa: Vec<CSiftAggCall> = pa.spec.aggs().to_vec();
        let mut ya: Vec<CSiftAggCall> = pb.spec.aggs().to_vec();
        for a in &mut xa {
            a.arg.attno = 0;
        }
        for a in &mut ya {
            a.arg.attno = 0;
        }
        x.agg = xa.as_mut_ptr();
        y.agg = ya.as_mut_ptr();
        let sx = crate::pg::node_ptr(summary::scope_spec_pack((&raw const x).cast())? as usize as u64);
        let sy = crate::pg::node_ptr(summary::scope_spec_pack((&raw const y).cast())? as usize as u64);
        if !expr_eq(sx, sy)?
            || pa.once != pb.once
            || !bms_equal((pa.f8_aggs) as usize as u64, (pb.f8_aggs).cast())?
            || !expr_eq(crate::pg::node_ptr(scope_exprs(pa)?), crate::pg::node_ptr(scope_exprs(pb)?))?
        {
            return Ok(false);
        }
        if !x.scan {
            return expr_eq(pa.scan_tlist.cast(), pb.scan_tlist.cast());
        }
        let mut sa: Box<MaybeUninit<CSiftAggSpec>> = Box::new(MaybeUninit::uninit());
        let mut sb: Box<MaybeUninit<CSiftAggSpec>> = Box::new(MaybeUninit::uninit());
        sift_pg_base::guard::copy_opt(&pa.scan_top, sa.as_mut_ptr(), 1);
        sift_pg_base::guard::copy_opt(&pb.scan_top, sb.as_mut_ptr(), 1);
        let _ = exec::clear_spec_relation(PgRef::from_raw(sa.as_mut_ptr().cast()))?;
        let _ = exec::clear_spec_relation(PgRef::from_raw(sb.as_mut_ptr().cast()))?;
        Ok(expr_eq(pa.fact_tlist.cast(), pb.fact_tlist.cast())?
            && expr_eq(
                crate::pg::node_ptr(crate::ile::host_spec::spec_pack_impl(sa.as_ptr().cast())? as usize as u64),
                crate::pg::node_ptr(crate::ile::host_spec::spec_pack_impl(sb.as_ptr().cast())? as usize as u64),
            )?)
    }
}
pub fn compile_scan_fact(
    pl: &mut ScopePlan<'_>,
    extra: *mut sift_abi::PgGroupPathExtra,
    out_rel: NodeOpt<'_>,
) -> Result<bool, SiftError> {
    let fbr = scope_pg::relation_base(pl.fact.as_ptr().cast())?.1;
    if nodes::rinfos_may_raise(fbr)? != 0 {
        return Ok(false);
    }
    let root = pl.root.as_ptr().cast::<sift_abi::HostPlannerInfo>();
    let parse = scope_pg::planner_query(root.cast())?.0;
    let saved_tlist = scope_pg::query_shape(parse)?[3];
    let saved_target = crate::pg::node_ptr(scope_pg::relation_paths(out_rel.as_ptr())?.0);
    let saved_upper = scope_pg::upper_targets(root.cast())?.0;
    let saved_having = nodes::grouppathextradata_havingqual(extra.cast())?;
    let masked = pl.scan_key_var.filter(|_| pl.spec.by_key);
    if let Some(key) = masked {
        let typid = u64::from(key.vartype());
        let typmod = i64::from(key.vartypmod()) as u64;
        let dummy = cat::make_const(typid, u64::from(key.varcollid()), nodes::type_len(typid)?, 0, 1, typmod)?;
        let mask = cat::Rewrite::Column {
            relation: key.varno() as u32,
            attribute: key.varattno(),
            value: unsafe { sift_pg_base::pg::planner::live(dummy)? },
        };
        let mut_mask = |node: u64| -> Result<u64, SiftError> {
            let expr = unsafe { PgRef::from_raw(u2p(node)) };
            Ok(expr.map(|expr| mask.apply(expr)).transpose()?.map_or(0, |expr| p2u(expr.as_ptr())))
        };
        let _ = cat::tail::planner_parse(root.cast(), mut_mask(saved_tlist)?)?;
        let mt = cat::copy_target(saved_target)?;
        let mt_exprs = mut_mask(nodes::pathtarget_exprs(saved_target as usize as u64)?)?;
        let _ = cat::tail::set_pathtarget_exprs(mt, mt_exprs)?;
        let _ = cat::tail::set_reloptinfo_reltarget(out_rel, mt)?;
        if !saved_upper.is_null() {
            let um = cat::copy_target(saved_upper)?;
            let um_exprs = mut_mask(nodes::pathtarget_exprs(saved_upper as usize as u64)?)?;
            let _ = cat::tail::set_pathtarget_exprs(um, um_exprs)?;
            let _ = cat::tail::set_plannerinfo_upper_targets_upperrel_group_agg(root.cast(), um)?;
        }
        let _ = cat::tail::set_grouppathextradata_havingqual(extra.cast(), mut_mask(saved_having)?)?;
    }
    let ok = compile_facts(pl, extra.cast(), out_rel)?;
    if masked.is_some() {
        let _ = cat::tail::planner_parse(root.cast(), saved_tlist)?;
        let _ = cat::tail::set_reloptinfo_reltarget(out_rel, saved_target)?;
        let _ = cat::tail::set_plannerinfo_upper_targets_upperrel_group_agg(root.cast(), saved_upper)?;
        let _ = cat::tail::set_grouppathextradata_havingqual(extra.cast(), saved_having)?;
    }
    if !ok {
        return Ok(false);
    }
    if let Some(key) = masked {
        let _ = cat::tail::target_list_add((&raw mut pl.fact_tlist).cast(), copy_obj(p2u(key.as_ptr()))?)?;
    }
    Ok(true)
}
pub fn scope_exprs(p: &ScopePlan<'_>) -> Result<u64, SiftError> {
    let mut l = if let Some(key) = p.key_expr { list_make1(p2u(key.as_ptr()))? } else { 0 };
    l = list_concat(l, (p.lo_exprs) as usize as u64)?;
    l = list_concat(l, (p.hi_exprs) as usize as u64)?;
    l = list_concat(l, (p.dim_set_exprs) as usize as u64)?;
    if !p.spec.topk && !p.spec.scan {
        l = list_concat(l, (p.dim_null_exprs) as usize as u64)?;
        l = list_concat(l, (p.dim_flt_null_exprs) as usize as u64)?;
        l = list_concat(l, (p.lookup_null_exprs) as usize as u64)?;
    }
    if p.spec.topk {
        let q3 = scope_pg::query_limits(scope_pg::planner_query(p.root.as_ptr().cast())?.0)?;
        if p.spec.limit == 0 {
            l = lappend(l, q3.0)?;
        }
        if p.spec.offset < 0 {
            l = lappend(l, q3.1)?;
        }
    }
    if p.spec.has_member_cover && !p.member_cover_expr.is_null() {
        l = lappend(l, (p.member_cover_expr) as usize as u64)?;
    }
    if p.spec.scan {
        crate::plan::rewrites::path_build::spec_collect_params_impl(&p.scan_spec, &mut |param| {
            l = lappend(l, param.as_ptr() as u64)?;
            Ok(())
        })?;
    }
    Ok(l)
}
pub fn input_layout(sp: *const CScopeSpec, n_ps: i32, n_exprs: i32) -> Result<CSiftScopeInputLayout, SiftError> {
    unsafe {
        let (s, mut n_sets) = (&*sp, 0i32);
        for df in s.dim_filters() {
            if df.op == 7 {
                n_sets += 1;
            }
        }
        let (mut n_dn, mut n_dfn, mut n_lkn) = (0i32, 0i32, 0i32);
        if !s.topk && !s.scan {
            let dim_joins = s.dim_joins();
            let lookups = s.lookups();
            for dg in s.dim_groups() {
                if dg.join >= 0 && dim_joins.get(dg.join as usize).is_some_and(|dj| dj.left) {
                    n_dn += 1;
                }
            }
            for rf in sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(s.join_filter_refs.cast()) {
                let dj_idx = list_nth_int(rf as usize as u64, 0)? as usize;
                if let Some(dj) = dim_joins.get(dj_idx)
                    && dj.left
                    && dj.nfilters > 0
                {
                    n_dfn += 1;
                }
            }
            for lg in s.lookup_groups() {
                if lookups.get(lg.lookup as usize).is_some_and(|lk| lk.left) {
                    n_lkn += if lg.has_map_key { s.nmap_active } else { 1 };
                }
            }
        }
        match compute_input_layout(InputLayoutParams {
            nperiods: s.nperiods,
            ndim_joins: s.ndim_joins,
            key_rel: s.key_rel,
            has_member_rel: s.has_member_rel,
            nlookups: s.nlookups,
            key_given: s.key_given,
            nlo: s.nlo,
            nhi: s.nhi,
            n_sets,
            n_dim_nulls: n_dn,
            n_dim_flt_nulls: n_dfn,
            n_lookup_nulls: n_lkn,
            topk: s.topk,
            limit: s.limit,
            offset: s.offset,
            has_member_cover: s.has_member_cover,
            scan: s.scan,
            n_ps,
            n_exprs,
        }) {
            Ok(l) => Ok(CSiftScopeInputLayout {
                ps_dim_joins: [l.ps_dim_joins.0, l.ps_dim_joins.1],
                ps_key_rel: l.ps_key_rel,
                ps_member_rel: l.ps_member_rel,
                ps_lookups: [l.ps_lookups.0, l.ps_lookups.1],
                expr_key: l.expr_key,
                expr_lo: [l.expr_lo.0, l.expr_lo.1],
                expr_hi: [l.expr_hi.0, l.expr_hi.1],
                expr_dim_sets: [l.expr_dim_sets.0, l.expr_dim_sets.1],
                expr_dim_nulls: [l.expr_dim_nulls.0, l.expr_dim_nulls.1],
                expr_dim_flt_nulls: [l.expr_dim_flt_nulls.0, l.expr_dim_flt_nulls.1],
                expr_lookup_nulls: [l.expr_lookup_nulls.0, l.expr_lookup_nulls.1],
                expr_limit: l.expr_limit,
                expr_offset: l.expr_offset,
                expr_member_cover: l.expr_member_cover,
                expr_scan_params: [l.expr_scan_params.0, l.expr_scan_params.1],
                n_exprs: l.n_exprs,
            }),
            Err(InputLayoutError::PsMismatch { actual, expected }) => {
                Err(SiftError::invariant(format!("scope custom_ps count {actual} does not match layout {expected}")))
            }
            Err(InputLayoutError::ScanExprTooSmall { actual, prefix }) => Err(SiftError::invariant(format!(
                "scope scan custom_exprs count {actual} is smaller than layout prefix {prefix}"
            ))),
            Err(InputLayoutError::ExprMismatch { actual, expected }) => {
                Err(SiftError::invariant(format!("scope custom_exprs count {actual} does not match layout {expected}")))
            }
        }
    }
}
pub unsafe extern "C" fn sift_agg_scope_input_layout(
    sp: *const CScopeSpec,
    n_ps: c_int,
    n_exprs: c_int,
    out: *mut CSiftScopeInputLayout,
) {
    unsafe {
        scope_pg_call((), || {
            *out = input_layout(sp, n_ps, n_exprs)?;
            Ok(())
        })
    }
}
fn fact_ndv(p: &ScopePlan<'_>, col: i32) -> Result<f64, SiftError> {
    let att = if col <= 0 {
        return Ok(1.0);
    } else if p.index.is_some() {
        fact_attno(p, col)?
    } else {
        col as i16
    };
    if att <= 0 {
        return Ok(1.0);
    }
    let fid = scope_pg::relation_base(p.fact.as_ptr().cast())?.0 as u32;
    let oid = scope_pg::range_relation(rte_fetch(p.root.as_ptr().cast(), fid)?)?.0;
    let ty = cat::tail::attribute_type(oid, att as u64)?[0];
    let var = cat::make_var(u64::from(fid), ty, u64::MAX, 0, att as u64)?;
    let rows = scope_pg::relation_size(p.fact.as_ptr().cast())?[0];
    Ok(f64::from_bits(cat::tail::estimate_groups(p.root.as_ptr().cast(), list_make1(p2u(var))?, rows)?)
        .max(1.0)
        .round())
}
pub fn read_price(p: &ScopePlan<'_>) -> Result<(f64, f64), SiftError> {
    price_with_stats(p, emit::key_stats(p)?)
}
pub(super) fn price_with_stats(p: &ScopePlan<'_>, stats: Option<ScopeKeyStats>) -> Result<(f64, f64), SiftError> {
    let index = p.summary_index.or(p.index);
    let src_pages = u64::from(index.map_or(0, index_pages));
    let view_nscope = if let Some(src) = index.filter(|src| p.summary_index.is_none() && !src.hypothetical()) {
        let src_oid = u64::from(src.indexoid());
        let vr = crate::plan::scope::pg::cat_ops::rel_card_view(src_oid, false, 0, false)?;
        if vr[0] != 0 { (vr[1] >> 32) as u32 } else { 0 }
    } else {
        0
    };
    let leaf_pages = if p.leaf.is_some() { scope_pg::relation_size(raw(p.leaf))?[1] } else { 0 };
    let fact_pages = scope_pg::relation_size(p.fact.as_ptr().cast())?[1];
    let sum_pages = (if index.is_some() {
        src_pages as f64
    } else if p.leaf.is_some() {
        leaf_pages as f64
    } else {
        1.0
    })
    .max(1.0);
    let nkeys = if !p.spec.by_key && !p.spec.key_array {
        1.0
    } else if p.spec.key_array {
        let al = (crate::plan::pb::card_prune::export_const_array_len(raw(p.key_expr))? as u32) as i64 as u64 as u32;
        if al > 0 { f64::from(al) } else { 10.0 }
    } else if view_nscope > 0 {
        f64::from(view_nscope)
    } else if p.pairs.is_some() {
        f64::from_bits(scope_pg::relation_size(raw(p.pairs))?[0]).max(1.0)
    } else {
        1.0
    };
    let (mut published, mut dirty_members, mut dirty_lookup_pages, mut member_ndv) = (true, 0i32, 0.0f64, 200.0f64);
    let force = (guc_snapshot()?.0 & 8) != 0;
    let has_ks = !force
        && p.summary_index.is_some()
        && p.spec.key_given
        && key_state(p, &mut published, &mut dirty_members, &mut dirty_lookup_pages)?;
    if has_ks && dirty_members > 0 {
        member_ndv = fact_ndv(p, p.layout.member_col)?;
    }
    let cold_pgs = if index.is_some() {
        src_pages
    } else if p.leaf.is_some() {
        leaf_pages
    } else {
        fact_pages
    };
    let cold = cold_share(cold_pgs as f64)?;
    let parts = if p.spec.excl_col != 0
        && !p.spec.topk
        && let Some(index) = index
    {
        unsafe { crate::plan::pb::exports::card::sift_agg_index_parts(PgRef::from_raw(index.as_ptr().cast()))? }
    } else {
        0.0
    };
    let has_member_distinct =
        p.spec.aggs().iter().any(|a| a.kind == sift_abi::agg::SAGG_COUNT_DISTINCT && a.fclause != 1024);
    let months = if has_member_distinct && p.spec.ranged {
        unsafe { crate::plan::scope::window::scope_month_reads(p) }
    } else {
        Default::default()
    };
    let want_dist_days = has_member_distinct && months.partial > 0;
    let map_slots = if p.spec.map_each { p.spec.nmap_active.max(1) } else { 1 };
    let mask_granules = if p.spec.list_cube { 0 } else { stats.map_or(0, |s| s.granules) };
    let rows = f64::from_bits(scope_pg::relation_paths(p.fact.as_ptr().cast())?.3).max(1.0);
    let share = stats.map_or(1.0, |s| (s.rows as f64 / rows).min(1.0));
    let dist_day_members = if let Some(s) = stats.filter(|s| s.members > 0) {
        s.members as f64
    } else if mask_granules > 0 {
        (fact_ndv(p, p.layout.member_col)? * share).ceil()
    } else if !want_dist_days {
        0.0
    } else if p.pairs.is_some() {
        f64::from_bits(scope_pg::relation_size(raw(p.pairs))?[0]).max(1.0) / nkeys.max(1.0)
    } else {
        fact_ndv(p, p.layout.member_col)?
    };
    let direct_key = !p.spec.has_member_rel && p.pairs_member_att == 0;
    let whole = p.layout.has_entity_month && months.whole > 0 && months.partial == 0;
    let scalar = p.spec.dim_mask == 0 && (whole || (direct_key && want_dist_days && p.layout.has_em_day_masks));
    let mut dimension_bins = 0.0;
    if mask_granules > 0 && !scalar {
        // Each fact contributes at most one value per dimension in its member-month.
        let occupancy = stats
            .filter(|_| whole)
            .map_or(f64::INFINITY, |s| (s.rows as f64 / (dist_day_members.max(1.0) * months.whole as f64)).ceil());
        for dim in p.layout.dims.iter().take(p.layout.ndims.max(0) as usize) {
            dimension_bins += fact_ndv(p, dim.col)?.min(occupancy);
        }
    }
    let section_pages =
        if p.spec.map_each && has_member_distinct { f64::from(p.layout.entity_month_pages) * share } else { 0.0 };
    let reads_slices = want_dist_days && p.spec.dim_mask != 0 && !p.spec.list_cube && direct_key;
    let (cpu_op, cpu_tup, _, _, rand_pg, _) = cost_snapshot()?;
    Ok(read_price_compute(ReadPriceIn {
        cold,
        parts,
        sum_pages,
        fact_pages: fact_pages as f64,
        nkeys,
        nperiods: p.spec.nperiods,
        cpu_operator_cost: cpu_op,
        cpu_tuple_cost: cpu_tup,
        random_page_cost: rand_pg,
        has_key_state: has_ks,
        published,
        dirty_members,
        dirty_lookup_pages,
        member_ndv,
        topk: p.spec.topk,
        want_dist_days,
        dist_day_members,
        dist_day_periods: months.partial as i32,
        slice_rows: if reads_slices { stats.map_or(0, |s| s.rows) } else { 0 },
        map_slots,
        mask_granules,
        mask_measures: p.layout.nmeas,
        bin_measures: p.layout.bin_meas.popcount(),
        shared_day_mask: p.layout.has_em_day_masks,
        monthly_groups: p.spec.by_month,
        dimension_bins,
        section_pages,
        whole_months: months.whole as i32,
    }))
}
