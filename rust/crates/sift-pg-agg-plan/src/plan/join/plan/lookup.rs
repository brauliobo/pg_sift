use super::*;
use crate::plan::abi::join::{CSiftAggJoinDim, CSiftAggJoinShape, SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS};
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::consts::{AGG_REFUSE_JOIN, SAGG_J_INNER_EQUI};
use crate::plan::host::client::fd_get;
use crate::plan::host::fields::FD_PLANNERINFO_HASLATERALRTES;
use crate::plan::host::join as join_host;
use crate::plan::join::lookup_found::sift_agg_found_planned;
use crate::plan::join::pg::{
    bms_free, bms_is_member, bms_members, bms_num_members, list_append, list_len, pg_call, pg_expr_type, pg_node_tag,
    pg_plain_var, pg_pull_varnos, pg_var_info, u64_p,
};
use crate::plan::join::plan::join_role;
use crate::plan::join::push::push_small_side;
use crate::plan::join::search::exports::{
    date_ts_pair, join_collect_lateral, join_cut_rels, join_dim_rel_limited, join_dim_rel_ok, join_dim_rel_passes,
    join_fact_needs_elem, join_placeholder_in_quals, join_prep_test_dim, join_raise_order_ok, join_rows_quiet,
    join_seed_dims, join_seed_resid, note_try_fact,
};
use crate::plan::join::shape::{
    join_chain_dims, join_demotes_lateral_fact, join_dim_lookup_cost, join_elem_keys_late, join_elem_nest_ok,
    join_guessed_keys, join_make_dims, join_one_dim, join_outer_covered_ok, join_rows_shape_ok, join_skew_keys,
};
use crate::plan::pb::refuse;
use crate::plan::rewrites::partition::{FactPaths, fact_paths};
use crate::plan::star::payload::project_payload;
use crate::plan::unnest::exists::plan::unnest_exists_cost_inner;
use core::ptr;
use sift_cost::join_plan::{ROLE_FACT, join_int_key, join_key_prune_eligible, validate_join_shape};
use sift_cost::star::plan::star_allow_row_tests;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggExt;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgSet};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg as sys;
fn has_preagg(sh: &CSiftAggJoinShape) -> Result<bool, SiftError> {
    let am = join_host::ext::catalog()?[1] as u32;
    let indexes = join_host::structs::relation_subquery_ptrs(sh.fact.cast())[2];
    for ix in crate::plan::host::client::list_ptrs(indexes.cast()) {
        if am != 0 && join_host::structs::tail::index(ix)?[1] as u32 == am {
            return Ok(true);
        }
    }
    Ok(false)
}
/// One plain semi-join on a small table: its keys are pushed into the scan, which needs no lookup.
fn pushes_semi_keys(root_r: PgRef<'_, sys::Node>, sh: &CSiftAggJoinShape, rows: bool) -> Result<bool, SiftError> {
    let root: *mut sift_abi::PgNode = root_r.as_ptr().cast();
    let d = &sh.dim[0];
    let beside = [sh.elem.is_null(), sh.resid.is_null(), sh.splits.is_null(), sh.test_dims.is_null(), d.on.is_null()];
    if rows || sh.nd != 1 || d.mode != SAGG_J_SEMI_EQUI || d.nkeys != 1 || beside.contains(&false) {
        return Ok(false);
    }
    let probe = d.probe[0].cast_mut().cast();
    if d.lateral || d.null_safe[0] || !d.kexpr[0].is_null() || pg_node_tag(probe)? != 1 || bms_num_members(d.rels)? != 1
    {
        return Ok(false);
    }
    let typid = pg_expr_type(probe)?;
    let class = join_host::ext::aggregate_class(u64::from(typid), 0)?[0] as u32;
    let parse = join_host::structs::planner(root)?[0];
    let Some(dim_r) = (unsafe { PgRef::from_raw(d.rel.cast()) }) else {
        return Ok(false);
    };
    Ok(join_int_key(class, typid)
        && join_role(sh, probe)? == ROLE_FACT
        && !date_ts_pair(typid, pg_var_info(d.key[0].cast())?.2)
        && (join_host::structs::query_flags(parse)?[0] >> 8) & 1 != 0
        && join_host::structs::relation(d.rel.cast())?[0] & 0xff == 0
        && join_dim_rel_ok(u64_p(root), u64_p(d.rel), sh.nd)?
        && push_small_side(root_r, dim_r)?
        && !has_preagg(sh)?)
}
/// The lookup tables that went into another one, when the shape is one the scan can join.
fn shape_ok(
    root_r: PgRef<'_, sys::Node>,
    base_set: PgSet<'_>,
    output_rel: PgRef<'_, sys::Node>,
    extra: Option<PgRef<'_, sys::Node>>,
    sh: &mut CSiftAggJoinShape,
    rows: bool,
) -> Result<Option<Vec<CSiftAggJoinDim>>, SiftError> {
    let root: *mut sift_abi::PgNode = root_r.as_ptr().cast();
    let base = u64_p(base_set.as_ptr());
    if !dim_rels_ok(root_r, sh)?
        || !equivalence_keys(root_r, base_set, sh)?
        || (!sh.series.is_null() && !unsafe { join_host::ext::sift_agg_series_quals(ptr::from_mut(sh).cast())? })
    {
        return Ok(None);
    }
    let merged = join_chain_dims(root_r, sh, rows)?;
    if !join_clauses(root_r, base, sh)? {
        return Ok(None);
    }
    let planner = root_r.cast::<sys::PlannerInfo>().ok_or_else(|| SiftError::invariant("expected planner root"))?;
    if !rows {
        crate::ile::exists_split::exists_collect_filter_dims_impl(
            planner,
            output_rel.cast::<sys::RelOptInfo>().ok_or_else(|| SiftError::invariant("expected output relation"))?,
            extra,
            sh,
        )?;
    }
    let nd = sh.nd.max(0) as usize;
    for i in 0..nd {
        if !sh.dim[i].lateral
            && !join_dim_rel_passes(u64_p(root), u64_p(sh.dim[i].rel), sh.nd, sh.dim[i].mode, !sh.dim[i].on.is_null())?
        {
            if join_dim_rel_limited(u64_p(root), u64_p(sh.dim[i].rel))? {
                let rows = f64::from_bits(join_host::structs::relation_size(sh.dim[i].rel.cast())?[0]);
                let why = format!("a limited lookup table ({rows:.0} rows) passes its share of work_mem");
                refuse::arm_refused_rs("single", AGG_REFUSE_JOIN, Some(&why), false, 0.0)?;
            }
            return Ok(None);
        }
    }
    if !crate::ile::exists_split::exists_main_unique_impl(planner, sh)? || list_len(sh.resid)? > 64 {
        return Ok(None);
    }
    join_elem_keys_late(root_r, sh)?;
    let mut ir = shape_ir_basic(sh)?;
    ir.flags = u32::from(sh.semi)
        | (u32::from(!sh.sub_qual.is_null()) << 1)
        | (u32::from(!sh.resid.is_null()) << 2)
        | (u32::from(!sh.splits.is_null()) << 3)
        | (u32::from(!sh.test_dims.is_null()) << 4)
        | (u32::from(join_elem_nest_ok(sh)?) << 8)
        | (u32::from(join_outer_covered_ok(sh)?) << 9);
    for (d, flags) in sh.dim[..sh.nd.max(0) as usize].iter().zip(ir.dims.iter_mut().map(|d| &mut d.flags)) {
        *flags = u32::from(!d.on.is_null()) | (u32::from(d.closing) << 2);
    }
    let mut rvars = Vec::new();
    unsafe {
        let resid_iter = sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(sh.resid.cast());
        rvars.reserve(resid_iter.len());
        for ri in resid_iter {
            let cl = crate::pg::node_ptr(join_host::structs::restriction(ri, 0)?[0]);
            let vnos = crate::pg::node_ptr(pg_pull_varnos(root, cl)?);
            rvars.push(bms_relmask(PgSet::from_raw(vnos.cast())));
        }
    }
    let is_join = validate_join_shape(&ir, &rvars) && !pushes_semi_keys(root_r, sh, rows)?;
    Ok(is_join.then_some(merged))
}
fn shape_of(
    root: PgRef<'_, sys::Node>,
    input_rel: PgRef<'_, sys::Node>,
    output_rel: PgRef<'_, sys::Node>,
    extra: Option<PgRef<'_, sys::Node>>,
    base_set: PgSet<'_>,
    sh: &mut CSiftAggJoinShape,
    rows: bool,
) -> Result<Option<Vec<CSiftAggJoinDim>>, SiftError> {
    let nbase = bms_num_members(base_set.as_ptr().cast())?;
    if nbase == 1 || join_make_dims(root, base_set, sh)? {
        let merged = shape_ok(root, base_set, output_rel, extra, sh, rows)?;
        if merged.is_some() || nbase == 1 {
            return Ok(merged);
        }
    }
    let (fact, elem, rte, series) = (sh.fact, sh.elem, sh.rte, sh.series);
    *sh = FromZeros::new_zeroed();
    sh.fact = fact;
    sh.elem = elem;
    sh.rte = rte;
    sh.series = series;
    let in_relids = join_host::structs::relation(input_rel.as_ptr().cast())?[1];
    if join_one_dim(root, in_relids, sh)? { shape_ok(root, base_set, output_rel, extra, sh, rows) } else { Ok(None) }
}
fn plan_dims(root_r: PgRef<'_, sys::Node>, sh: &mut CSiftAggJoinShape) -> Result<(), SiftError> {
    let root: *mut sift_abi::PgNode = root_r.as_ptr().cast();
    let frelid = (join_host::structs::relation(sh.fact.cast())?[0] >> 32) as u32;
    let nd = sh.nd.max(0) as usize;
    for d in 0..nd {
        let jd = &mut sh.dim[d];
        let mut probe_attno = [0i16; SIFT_STAR_MAX_KEYS];
        let mut has_kexpr = false;
        for k in 0..jd.nkeys.max(0) as usize {
            let v = pg_plain_var(jd.probe[k].cast())?;
            if !v.is_null() && jd.kexpr[k].is_null() {
                let (vno, vatt, _, _, _, _, _) = pg_var_info(v)?;
                if vno == frelid {
                    probe_attno[k] = vatt;
                }
            }
            has_kexpr |= !jd.kexpr[k].is_null();
        }
        if bms_num_members(jd.rels)? == 1 && !jd.lateral {
            jd.path = unsafe {
                crate::ile::dim_keys::sift_agg_dim_path(
                    root.cast(),
                    sh.fact.cast(),
                    jd.rel,
                    jd.mode,
                    jd.nkeys,
                    probe_attno.as_ptr(),
                    jd.key.as_ptr(),
                )?
            }
            .cast();
        } else if jd.path.is_null() {
            jd.path = join_host::structs::relation_paths_ptrs(jd.rel.cast())[2].cast();
        }
        if has_kexpr {
            let cur_pt = crate::pg::node_ptr(join_host::structs::tail::path_keys(jd.path.cast())?[0]);
            let target = join_host::copy_target(cur_pt)?;
            for k in 0..jd.nkeys.max(0) as usize {
                if !jd.kexpr[k].is_null() {
                    let exprs = crate::pg::node_ptr(join_host::pathtarget_exprs(target)?);
                    jd.kpos[k] = (list_len(exprs.cast())? + 1) as i32;
                    join_host::add_column(target, jd.kexpr[k] as *mut sift_abi::PgNode)?;
                }
            }
            join_host::cost_target(root, target)?;
            jd.path = join_host::project_path(root, jd.rel.cast(), jd.path.cast(), target)?.cast();
        }
    }
    unsafe { join_host::ext::sift_agg_dim_keys_join(root.cast(), sh) }
}
#[derive(Copy, Clone)]
struct JoinStmt<'a> {
    input_rel: PgRef<'a, sys::Node>,
    extra: Option<PgRef<'a, sys::Node>>,
    group_exprs: Option<PgListRef<'a, sys::Node>>,
    topk: u32,
    cut: PgSet<'a>,
}
struct JoinFact<'a> {
    stmt: JoinStmt<'a>,
    sh: &'a CSiftAggJoinShape,
    lift_rows: f64,
    /// The lookup tables of `sh` that were joined into another one.
    merged: &'a [CSiftAggJoinDim],
    /// Whether `sh` joins only lookup tables: no unnested array, no split and no test with tables of its own.
    only_dims: bool,
}
fn has_join_conds(x: &CSiftAggExt) -> bool {
    if !x.resid.is_null() || !x.jexpr.is_null() || !x.kexpr.is_null() {
        return true;
    }
    for d in 0..x.ndims.max(0) as usize {
        if !x.on[d].is_null() {
            return true;
        }
    }
    false
}
fn joins_only_matches(d: &CSiftAggJoinDim) -> bool {
    matches!(d.mode, SAGG_J_INNER_EQUI | SAGG_J_SEMI_EQUI)
}
/// The column of the fact table that `probe` equals: itself, or the one that `through` looks up by the same column.
fn fact_column(
    probe: Option<PgRef<'_, sys::Node>>,
    fact: u32,
    through: Option<&CSiftAggJoinDim>,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let is_fact = |var: *mut sift_abi::PgNode| Ok::<_, SiftError>(!var.is_null() && pg_var_info(var)?.0 == fact);
    let Some(probe_r) = probe else {
        return Ok(ptr::null_mut());
    };
    let probe_p: *mut sift_abi::PgNode = probe_r.as_ptr().cast();
    if is_fact(probe_p)? {
        return Ok(probe_p);
    }
    let Some(d) = through else {
        return Ok(ptr::null_mut());
    };
    for k in (0..d.nkeys.max(0) as usize).filter(|&k| d.kexpr[k].is_null() && !d.key[k].is_null()) {
        let column = pg_plain_var(d.probe[k].cast())?;
        if pg_equal(d.key[k].cast(), probe_p.cast())? && is_fact(column)? {
            return Ok(column);
        }
    }
    Ok(ptr::null_mut())
}
/// Notes how few keys of the fact table `jd` leaves to read, directly or `through` the table it was joined into.
fn prune_keys(
    root: PgRef<'_, sys::Node>,
    p: &mut CAggPlan,
    sh: &CSiftAggJoinShape,
    jd: &CSiftAggJoinDim,
    fact: u32,
    through: Option<&CSiftAggJoinDim>,
) -> Result<(), SiftError> {
    if !join_key_prune_eligible(jd.lateral, jd.mode as u8, !sh.elem.is_null(), !jd.on.is_null()) {
        return Ok(());
    }
    for k in (0..jd.nkeys.max(0) as usize).filter(|&k| jd.kexpr[k].is_null() && !jd.key[k].is_null()) {
        let pv = pg_plain_var(jd.probe[k].cast())?;
        let column = fact_column(unsafe { PgRef::from_raw(pv.cast()) }, fact, through)?;
        if !column.is_null() && bms_is_member(jd.rels, pg_var_info(jd.key[k].cast())?.0)? {
            let own = join_host::structs::planner_relation(
                root.as_ptr().cast(),
                u64::from(pg_var_info(jd.key[k].cast())?.0),
            )?[0];
            let rels = [jd.rel.cast(), own];
            let is_joined = !own.is_null() && rels[0] != rels[1];
            let mut known: Option<(f64, f64)> = None;
            for &rel in &rels[..1 + usize::from(is_joined)] {
                let (share, keys) = join_host::complex::tail::base_lead_att(
                    p.root.cast(),
                    p.rel.cast(),
                    column,
                    rel,
                    u64::from(p.relid),
                    u64::from(p.is_table),
                    p.index.cast(),
                    jd.key[k].cast_mut().cast(),
                )?;
                let keys = f64::from_bits(keys);
                if known.is_none_or(|(_, best)| keys < best) {
                    known = Some((f64::from_bits(share), keys));
                }
            }
            if let Some((share, keys)) = known
                && share < p.spec.key_share
            {
                p.spec.key_share = share;
                p.spec.key_runs = f64::from(keys as i32);
            }
        }
    }
    Ok(())
}
impl JoinFact<'_> {
    fn compile_tests(&self, p: &mut CAggPlan, allow_tests: bool) -> Result<bool, SiftError> {
        unsafe {
            let js = &self.stmt;
            let sh = self.sh;
            let p3 = join_host::structs::tail::aggregate_flags(ptr::from_mut(p).cast())?;
            p.pg_input = js.input_rel.as_ptr().cast();
            p.check_path_avg = p3[0] & (1 << 5) != 0;
            p.sub_qual = sh.sub_qual;
            let p = ptr::from_mut(p).cast::<sift_abi::PgNode>();
            let extra_p: *mut sift_abi::PgNode = js.extra.map_or(ptr::null_mut(), |e| e.as_ptr().cast());
            if !join_seed_dims(u64_p(p), u64_p(ptr::from_ref(sh)), u64_p(extra_p), allow_tests)? {
                return Ok(false);
            }
            let compiled = if js.topk > 0 {
                join_rows_quiet(u64_p(p), u64_p(ptr::from_ref(sh)))?
                    && crate::plan::tail::topn_rows::rows_compile_impl(&mut *p.cast(), js.topk)?
            } else {
                let ge = js.group_exprs.unwrap_or_else(|| PgListRef::from_raw(ptr::null()));
                p.cast::<crate::plan::abi::rewrite::CAggPlan>()
                    .as_mut()
                    .map(|ap| join_host::ext::compile_on(ap, js.extra, ge))
                    .transpose()?
                    .unwrap_or(0)
                    != 0
            };
            if !compiled || !join_seed_resid(u64_p(p), u64_p(ptr::from_ref(sh)))? {
                return Ok(false);
            }
            let x_ptr = crate::pg::node_ptr(join_host::structs::tail::aggregate_plan(p)?[3]);
            let x = &*x_ptr.cast::<CSiftAggExt>();
            if has_join_conds(x)
                && !crate::plan::order::jsonb::json_cast_order_ok_impl(&*p.cast())?
                && u64::from(crate::plan::host::inlines::agg_refused_at(p, 12, core::ptr::null_mut())) == 0
            {
                return Ok(false);
            }
            if !join_raise_order_ok(u64_p(p), u64_p(ptr::from_ref(sh)), u64_p(js.cut.as_ptr()))? {
                return Ok(false);
            }
            Ok(!x.unnest || crate::plan::unnest::plan::unnest_ready_inner(&mut *p.cast())?)
        }
    }
}
impl FactPaths for JoinFact<'_> {
    /// A table reads the rows of its tests from the heap, so it tests rows only for what its columns cannot answer.
    fn compile(&self, p: &mut CAggPlan) -> Result<bool, SiftError> {
        let flags = join_host::structs::tail::aggregate_flags(ptr::from_mut(p).cast())?[0];
        let has = |bit: u32| (flags >> bit) & 1 != 0;
        let allow_tests = star_allow_row_tests(self.stmt.topk, p.is_table, has(3), has(4));
        if allow_tests && p.is_table && self.only_dims {
            let before = *p;
            if self.compile_tests(p, false)? {
                return Ok(true);
            }
            *p = before;
        }
        self.compile_tests(p, allow_tests)
    }
    fn add(&self, p: &mut CAggPlan) -> Result<(), SiftError> {
        unsafe {
            let js = &self.stmt;
            let sh = self.sh;
            let p = ptr::from_mut(p).cast::<sift_abi::PgNode>();
            let p0 = join_host::structs::tail::aggregate_plan(p)?;
            let root = crate::pg::node_ptr(p0[0]);
            let ap = p.cast::<CAggPlan>();
            let (mut xs, mut xt0) = (0.0, 0.0);
            let mut lookup = [(0.0f64, 0.0f64); SIFT_STAR_MAX_DIMS];
            let mut children = 0u64;
            let nd = sh.nd.max(0) as usize;
            let frelid = (join_host::structs::relation(sh.fact.cast())?[0] >> 32) as u32;
            (*ap).spec.key_share = 1.0;
            (*ap).spec.key_runs = 0.0;
            for d in 0..nd {
                let jd = &sh.dim[d];
                let child = project_payload(&mut *p.cast(), d, jd.rel.cast(), jd.path.cast())?;
                children = list_append(children, u64_p(child))?;
                let x = (*ap).spec.ext;
                let found = !(*ap).is_table
                    && match (
                        sift_pg_base::pg::borrow::PgRef::from_raw(root.cast()),
                        sift_pg_base::pg::borrow::PgRef::from_raw((*ap).ops),
                        x.as_ref(),
                        sift_pg_base::pg::borrow::PgRef::from_raw(child.cast()),
                    ) {
                        (Some(rr), Some(ops_r), Some(xr), Some(cr)) => {
                            sift_agg_found_planned(rr, ops_r, (*ap).relid, xr, d as i32, cr)?
                        }
                        _ => false,
                    };
                let dense = !x.is_null() && (&(*x).dim)[d].span > 0.0;
                if let Some(root_r) = PgRef::from_raw(root.cast()) {
                    lookup[d] = join_dim_lookup_cost(root_r, sh, js.input_rel, d, found, dense)?;
                    xt0 += lookup[d].0;
                    xs += lookup[d].1;
                    prune_keys(root_r, &mut *ap, sh, jd, frelid, None)?;
                }
            }
            if let Some(root_r) = PgRef::from_raw(root.cast()) {
                for jd in self.merged {
                    for d in sh.dim[..nd].iter().filter(|d| joins_only_matches(d)) {
                        if bms_is_subset(u64_p(jd.rels), u64_p(d.rels))? {
                            prune_keys(root_r, &mut *ap, sh, jd, frelid, Some(d))?;
                        }
                    }
                }
            }
            let in_rows = f64::from_bits(join_host::structs::relation_size(js.input_rel.as_ptr().cast())?[0]);
            if js.topk == 0 {
                crate::plan::scope::route_plan::plan::route_price_impl(p, in_rows)?;
            } else {
                crate::plan::scope::route_plan::plan::route_attach_impl(p)?;
            }
            let elem_cost = if !sh.elem.is_null() {
                if !sh.series.is_null() {
                    f64::from_bits(join_host::ext::series_cost(in_rows.to_bits())?)
                } else {
                    crate::plan::unnest::plan_cost::unnest_pairs_cost_inner(&mut *ap, js.input_rel.as_ptr().cast())?
                }
            } else {
                0.0
            };
            let sp_ext = (*ap).spec.ext;
            if !sp_ext.is_null() && (*sp_ext).row_tests {
                xt0 += unnest_exists_cost_inner(&mut *ap)? * (*ap).spec.key_share;
            }
            let dead_dim_idx = if !sp_ext.is_null() && (&*sp_ext).unnest {
                crate::plan::unnest::cells::two_dead::two_dead_left_dim_impl(Some(&*sp_ext))?
            } else {
                -1
            };
            let (dead_tot, dead_start) = lookup[..nd].get(dead_dim_idx as usize).copied().unwrap_or_default();
            let plan = &mut *ap;
            plan.lift_rows = self.lift_rows;
            plan.dead_dim_idx = dead_dim_idx;
            plan.dead_dim_startup = dead_start;
            plan.dead_dim_total = dead_tot;
            let total = xt0 + elem_cost;
            let children = PgListRef::from_raw(crate::pg::u64_ptr(children));
            if js.topk > 0 {
                let scan = crate::plan::ir::emit_cost::plan_rows_scan_price(plan, in_rows)?;
                crate::plan::tail::topn_cost::rows_add_impl(plan, js.topk, in_rows, in_rows, scan, children, xs, total)
            } else {
                let having = js.extra.and_then(|extra| {
                    PgRef::from_raw(
                        crate::plan::host::client::fd_ptr(
                            extra.as_ptr().cast(),
                            crate::plan::host::fields::FD_GROUPPATHEXTRADATA_HAVINGQUAL,
                        )
                        .cast(),
                    )
                });
                crate::plan::rewrites::plan_paths::add_join_path_impl(
                    plan,
                    js.group_exprs.unwrap_or(PgListRef::NIL),
                    having,
                    children,
                    xs,
                    total,
                    in_rows,
                )
            }
        }
    }
}
fn try_fact(
    root_r: PgRef<'_, sys::Node>,
    output_rel_r: PgRef<'_, sys::Node>,
    fact_r: PgRef<'_, sys::Node>,
    elem_r: Option<PgRef<'_, sys::Node>>,
    base_set: PgSet<'_>,
    js: &JoinStmt<'_>,
    charge: Option<&mut [f64]>,
) -> Result<(), SiftError> {
    let root: *mut sift_abi::PgNode = root_r.as_ptr().cast();
    let output_rel: *mut sift_abi::PgNode = output_rel_r.as_ptr().cast();
    let fact: *mut sift_abi::PgNode = fact_r.as_ptr().cast();
    let elem: *mut sift_abi::PgNode = elem_r.map_or(ptr::null_mut(), |e| e.as_ptr().cast());
    let mut sh: CSiftAggJoinShape = FromZeros::new_zeroed();
    sh.fact = fact.cast();
    sh.elem = elem.cast();
    note_try_fact();
    if let Some(elem_r) = elem_r {
        let ok_un = crate::plan::unnest::jsonb::unnest_rte_joined_inner(root_r, fact_r, elem_r, &mut sh.rte)?;
        if !ok_un {
            let Some(series) = join_host::ext::series_rte(root_r, fact_r, elem_r)? else { return Ok(()) };
            sh.series = series.as_ptr();
        }
    }
    let Some(mut merged) = shape_of(root_r, js.input_rel, output_rel_r, js.extra, base_set, &mut sh, js.topk > 0)?
    else {
        return Ok(());
    };
    if js.topk > 0 && !join_rows_shape_ok(root_r, &sh)? {
        return Ok(());
    }
    if js.topk == 0 {
        let (ok, need_split) = join_prep_test_dim(
            u64_p(root),
            u64_p(output_rel),
            u64_p(js.input_rel.as_ptr()),
            u64_p((&raw mut sh).cast::<sift_abi::PgNode>()),
        )?;
        if !ok && need_split {
            let (rte, series) = (sh.rte, sh.series);
            sh = FromZeros::new_zeroed();
            sh.fact = fact.cast();
            sh.elem = elem.cast();
            sh.rte = rte;
            sh.series = series;
            sh.split_semi = true;
            let Some(now) = shape_of(root_r, js.input_rel, output_rel_r, js.extra, base_set, &mut sh, false)? else {
                return Ok(());
            };
            merged = now;
            let _ = join_prep_test_dim(
                u64_p(root),
                u64_p(output_rel),
                u64_p(js.input_rel.as_ptr()),
                u64_p((&raw mut sh).cast::<sift_abi::PgNode>()),
            )?;
        }
    }
    plan_dims(root_r, &mut sh)?;
    let in_rows = f64::from_bits(join_host::structs::relation_size(js.input_rel.as_ptr().cast())?[0]);
    let guess = join_guessed_keys(root_r, &sh, in_rows)?;
    let skew = join_skew_keys(root_r, &sh, in_rows)?;
    if let Some(charge) = charge {
        let id = (join_host::structs::relation(fact)?[0] >> 32) as usize;
        let slot = charge.get_mut(id).ok_or_else(|| SiftError::invariant("fact relation outside probe costs"))?;
        crate::plan::join::push::charge_probes(fact_r, guess.max(skew), slot, output_rel_r)?;
    }
    let join = JoinFact {
        stmt: *js,
        sh: &sh,
        merged: &merged,
        lift_rows: if guess > 1.0 { in_rows * guess } else { 0.0 },
        only_dims: sh.elem.is_null() && sh.splits.is_null() && sh.test_dims.is_null(),
    };
    unsafe {
        fact_paths(
            PgRef::from_raw(root.cast()),
            PgRef::from_raw(fact.cast()),
            PgRef::from_raw(output_rel.cast()),
            &join,
        )
    }
}
fn try_facts(
    root_r: PgRef<'_, sys::Node>,
    output_rel_r: PgRef<'_, sys::Node>,
    js: &JoinStmt<'_>,
    mut charge: Option<&mut [f64]>,
) -> Result<(), SiftError> {
    let root: *mut sift_abi::PgNode = root_r.as_ptr().cast();
    let base = crate::plan::join::pg::u64_p(crate::plan::pb::core::plan_base_relids_rs(
        root.cast(),
        js.input_rel.as_ptr().cast(),
    )?);
    let nrels = bms_num_members(crate::pg::u64_ptr::<sift_abi::PgBitmapset>(base))?;
    if nrels < 1 || nrels > 2 + SIFT_STAR_MAX_DIMS || join_placeholder_in_quals(u64_p(root), base)? {
        return Ok(());
    }
    let (lat_fns, lat_non_subq) = join_collect_lateral(u64_p(root), base, js.topk > 0)?;
    let lat_fn_ids = bms_members(crate::pg::node_ptr(lat_fns))?;
    let res = (|| -> Result<(), SiftError> {
        unsafe {
            let base_set = PgSet::from_raw(crate::pg::node_ptr(base).cast());
            for f in base_set.iter() {
                let fact = join_host::structs::planner_relation(root, u64::from(f))?[0];
                let Some(fact_r) = PgRef::from_raw(fact.cast()) else {
                    continue;
                };
                if nrels == 1 && (js.topk > 0 || !join_host::ext::exists_in_stmt(fact_r, Some(output_rel_r), js.extra)?)
                {
                    continue;
                }
                let plan_ok = crate::plan::pb::core::plan_fact_ok_rs(root.cast(), fact.cast())?;
                if (!plan_ok
                    && !crate::plan::rewrites::partition::partitioned_rel_ok_impl(
                        PgRef::from_raw(root.cast()),
                        PgRef::from_raw(fact.cast()),
                    )?)
                    || join_demotes_lateral_fact(root_r, base_set, fact_r)?
                {
                    continue;
                }
                if !join_fact_needs_elem(u64_p(root), lat_non_subq, f as i32)? {
                    try_fact(root_r, output_rel_r, fact_r, None, base_set, js, charge.as_deref_mut())?;
                }
                if plan_ok {
                    for &e in &lat_fn_ids {
                        if e == f {
                            continue;
                        }
                        let erel = join_host::structs::planner_relation(root, u64::from(e))?[0];
                        let Some(erel_r) = PgRef::from_raw(erel.cast()) else {
                            continue;
                        };
                        let lrels = bms_members(join_host::structs::relation_subquery_ptrs(erel)[1])?;
                        if lrels.len() == 1 && lrels[0] == f {
                            try_fact(root_r, output_rel_r, fact_r, Some(erel_r), base_set, js, charge.as_deref_mut())?;
                        }
                    }
                }
            }
        }
        Ok(())
    })();
    bms_free(lat_fns)?;
    bms_free(lat_non_subq)?;
    res
}
pub(crate) fn join_rows_paths(
    root: PgRef<'_, sys::Node>,
    input_rel: PgRef<'_, sys::Node>,
    output_rel: PgRef<'_, sys::Node>,
    k: u32,
    cut: PgSet<'_>,
) -> Result<(), SiftError> {
    let stmt = JoinStmt { input_rel, extra: None, group_exprs: None, topk: k, cut };
    try_facts(root, output_rel, &stmt, None)
}
pub(crate) fn lookup_paths_impl(
    root: PgRef<'_, sys::PlannerInfo>,
    input_rel: PgRef<'_, sys::RelOptInfo>,
    output_rel: PgRef<'_, sys::RelOptInfo>,
    extra: Option<PgRef<'_, sys::Node>>,
    group_exprs: PgListRef<'_, sys::Node>,
) -> Result<(), SiftError> {
    let r: *mut sift_abi::PgNode = root.as_ptr().cast();
    let in_r: *mut sift_abi::PgNode = input_rel.as_ptr().cast();
    let out_r: *mut sift_abi::PgNode = output_rel.as_ptr().cast();
    let is_jrel = (join_host::structs::relation(in_r)?[0] & 0xff) == 1;
    if !is_jrel && !join_host::ext::exists_in_stmt(input_rel.node(), Some(output_rel.node()), extra)? {
        return Ok(());
    }
    let sz = join_host::structs::planner(r)?[2] as usize;
    let need = sz.max(1);
    let mut stack_charge = [1.0f64; 64];
    let mut heap_charge = if need > 64 { vec![1.0f64; need] } else { Vec::new() };
    let charge = if need > 64 { &mut heap_charge[..] } else { &mut stack_charge[..need] };
    let cut_u = join_cut_rels(u64_p(r), u64_p(out_r))?;
    if crate::plan::pb::core::plan_query_ok_rs(r.cast(), out_r.cast())? {
        let base = crate::plan::join::pg::u64_p(crate::plan::pb::core::plan_base_relids_rs(r.cast(), in_r.cast())?);
        let tables = bms_num_members(crate::pg::u64_ptr::<sift_abi::PgBitmapset>(base))? as usize;
        let lateral = usize::from(fd_get(r, FD_PLANNERINFO_HASLATERALRTES) != 0);
        if tables > 1 + SIFT_STAR_MAX_DIMS + lateral {
            let why = format!("{tables} tables, the fact table and up to {SIFT_STAR_MAX_DIMS} it looks up");
            refuse::arm_refused_rs("single", AGG_REFUSE_JOIN, Some(&why), false, 0.0)?;
        }
        let (rr, ir, or, cut_set) = unsafe {
            (
                PgRef::from_raw(r.cast()),
                PgRef::from_raw(in_r.cast()),
                PgRef::from_raw(out_r.cast()),
                PgSet::from_raw(crate::pg::node_ptr(cut_u).cast()),
            )
        };
        if let (Some(rr), Some(ir), Some(or)) = (rr, ir, or) {
            let stmt = JoinStmt { input_rel: ir, extra, group_exprs: Some(group_exprs), topk: 0, cut: cut_set };
            try_facts(rr, or, &stmt, Some(charge))?;
        }
    }
    Ok(())
}
pub fn sift_agg_lookup_paths(
    root: PgRef<'_, sys::PlannerInfo>,
    input_rel: PgRef<'_, sys::RelOptInfo>,
    output_rel: PgRef<'_, sys::RelOptInfo>,
    extra: Option<PgRef<'_, sys::Node>>,
    group_exprs: PgListRef<'_, sys::Node>,
) {
    pg_call(|| lookup_paths_impl(root, input_rel, output_rel, extra, group_exprs));
}
