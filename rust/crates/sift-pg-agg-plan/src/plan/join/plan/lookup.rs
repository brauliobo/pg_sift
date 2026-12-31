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
    JoinAddResultArgs, date_ts_pair, join_add_result, join_charge_and_lift, join_collect_lateral, join_cut_rels,
    join_dim_rel_limited, join_dim_rel_ok, join_dim_rel_passes, join_fact_needs_elem, join_key_prune_one,
    join_placeholder_in_quals, join_prep_test_dim, join_raise_order_ok, join_rows_quiet, join_seed_dims,
    join_seed_resid, note_try_fact,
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
use sift_pg_base::zero::FromZeros;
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
fn pushes_semi_keys(root: *mut sift_abi::PgNode, sh: &CSiftAggJoinShape, rows: bool) -> Result<bool, SiftError> {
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
    Ok(join_int_key(class, typid)
        && join_role(sh, probe)? == ROLE_FACT
        && !date_ts_pair(typid, pg_var_info(d.key[0].cast())?.2)
        && (join_host::structs::query_flags(parse)?[0] >> 8) & 1 != 0
        && join_host::structs::relation(d.rel.cast())?[0] & 0xff == 0
        && join_dim_rel_ok(u64_p(root), u64_p(d.rel), sh.nd)?
        && push_small_side(root, d.rel.cast())?
        && !has_preagg(sh)?)
}
/// The lookup tables that went into another one, when the shape is one the scan can join.
fn shape_ok(
    root: *mut sift_abi::PgNode,
    base: u64,
    output_rel: *mut sift_abi::PgNode,
    extra: *mut sift_abi::PgNode,
    sh: &mut CSiftAggJoinShape,
    rows: bool,
) -> Result<Option<Vec<CSiftAggJoinDim>>, SiftError> {
    if !dim_rels_ok(root, sh)?
        || !equivalence_keys(root, crate::pg::node_ptr(base), sh)?
        || (!sh.series.is_null() && join_host::ext::series_quals(ptr::from_mut(sh).cast())? == 0)
    {
        return Ok(None);
    }
    let merged = join_chain_dims(root, sh, rows)?;
    if !join_clauses(root, base, sh)? {
        return Ok(None);
    }
    if !rows {
        join_host::ext::tail::exists_collect_filter_dims(root, output_rel, extra, ptr::from_mut(sh).cast())?;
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
    if join_host::ext::exists_main_unique(root, ptr::from_mut(sh).cast())? == 0 || list_len(sh.resid)? > 64 {
        return Ok(None);
    }
    join_elem_keys_late(root, sh)?;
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
    let resid_iter = unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(sh.resid.cast()) };
    let mut rvars = Vec::with_capacity(resid_iter.len());
    for ri in resid_iter {
        let cl = crate::pg::node_ptr(join_host::structs::restriction(ri, 0)?[0]);
        rvars.push(bms_relmask(crate::pg::node_ptr(pg_pull_varnos(root, cl)?))?);
    }
    let is_join = validate_join_shape(&ir, &rvars) && !pushes_semi_keys(root, sh, rows)?;
    Ok(is_join.then_some(merged))
}
fn shape_of(
    root: *mut sift_abi::PgNode,
    input_rel: *mut sift_abi::PgNode,
    output_rel: *mut sift_abi::PgNode,
    extra: *mut sift_abi::PgNode,
    base: u64,
    sh: &mut CSiftAggJoinShape,
    rows: bool,
) -> Result<Option<Vec<CSiftAggJoinDim>>, SiftError> {
    let nbase = bms_num_members(crate::pg::u64_ptr::<sift_abi::PgBitmapset>(base))?;
    if nbase == 1 || join_make_dims(root, crate::pg::node_ptr(base), sh)? {
        let merged = shape_ok(root, base, output_rel, extra, sh, rows)?;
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
    let in_relids = join_host::structs::relation(input_rel)?[1];
    if join_one_dim(root, in_relids, sh)? { shape_ok(root, base, output_rel, extra, sh, rows) } else { Ok(None) }
}
fn plan_dims(root: *mut sift_abi::PgNode, sh: &mut CSiftAggJoinShape) -> Result<(), SiftError> {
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
            jd.path = join_host::ext::dim_path(
                root,
                sh.fact.cast(),
                jd.rel.cast(),
                u64::from(jd.mode),
                jd.nkeys as u64,
                probe_attno.as_ptr() as *mut sift_abi::PgNode,
                jd.key.as_ptr() as *mut sift_abi::PgNode,
            )?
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
    join_host::ext::tail::dim_keys_join(root, ptr::from_mut(sh).cast())?;
    Ok(())
}
#[derive(Copy, Clone)]
struct JoinStmt<'a> {
    input_rel: *mut sift_abi::PgNode,
    extra: *mut sift_abi::PgNode,
    group_exprs: *mut sift_abi::PgNode,
    sh: *const CSiftAggJoinShape,
    topk: u32,
    charge: *mut f64,
    lift_rows: f64,
    cut: *mut sift_abi::PgNode,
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
    probe: *mut sift_abi::PgNode,
    fact: u32,
    through: Option<&CSiftAggJoinDim>,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let is_fact = |var: *mut sift_abi::PgNode| Ok::<_, SiftError>(!var.is_null() && pg_var_info(var)?.0 == fact);
    if is_fact(probe)? {
        return Ok(probe);
    }
    let Some(d) = through.filter(|_| !probe.is_null()) else {
        return Ok(ptr::null_mut());
    };
    for k in (0..d.nkeys.max(0) as usize).filter(|&k| d.kexpr[k].is_null() && !d.key[k].is_null()) {
        let column = pg_plain_var(d.probe[k].cast())?;
        if pg_equal(d.key[k].cast(), probe.cast())? && is_fact(column)? {
            return Ok(column);
        }
    }
    Ok(ptr::null_mut())
}
/// Notes how few keys of the fact table `jd` leaves to read, directly or `through` the table it was joined into.
fn prune_keys(
    root: *mut sift_abi::PgNode,
    p: *mut sift_abi::PgNode,
    sh: &CSiftAggJoinShape,
    jd: &CSiftAggJoinDim,
    fact: u32,
    through: Option<&CSiftAggJoinDim>,
) -> Result<(), SiftError> {
    if !join_key_prune_eligible(jd.lateral, jd.mode as u8, !sh.elem.is_null(), !jd.on.is_null()) {
        return Ok(());
    }
    for k in (0..jd.nkeys.max(0) as usize).filter(|&k| jd.kexpr[k].is_null() && !jd.key[k].is_null()) {
        let column = fact_column(pg_plain_var(jd.probe[k].cast())?, fact, through)?;
        if !column.is_null() && bms_is_member(jd.rels, pg_var_info(jd.key[k].cast())?.0)? {
            let own = join_host::structs::planner_relation(root, u64::from(pg_var_info(jd.key[k].cast())?.0))?[0];
            let rels = [u64_p(jd.rel), u64_p(own)];
            let is_joined = !own.is_null() && rels[0] != rels[1];
            join_key_prune_one(u64_p(p), u64_p(column), &rels[..1 + usize::from(is_joined)], u64_p(jd.key[k]))?;
        }
    }
    Ok(())
}
impl JoinStmt<'_> {
    fn compile_tests(&self, p: &mut CAggPlan, allow_tests: bool) -> Result<bool, SiftError> {
        unsafe {
            let js = self;
            let sh = &*js.sh;
            let p = ptr::from_mut(p).cast::<sift_abi::PgNode>();
            let p3 = join_host::structs::tail::aggregate_flags(p)?;
            join_host::ext::tail::set_plan_input(
                p,
                js.input_rel,
                (p3[0] >> 5) & 1,
                sh.sub_qual as *mut sift_abi::PgNode,
            )?;
            if !join_seed_dims(u64_p(p), u64_p(ptr::from_ref(sh)), u64_p(js.extra), allow_tests)? {
                return Ok(false);
            }
            let compiled = if js.topk > 0 {
                join_rows_quiet(u64_p(p), u64_p(ptr::from_ref(sh)))?
                    && join_host::ext::rows_compile(&mut *p.cast(), u64::from(js.topk))? != 0
            } else {
                p.cast::<crate::plan::abi::rewrite::CAggPlan>()
                    .as_mut()
                    .map(|ap| {
                        join_host::ext::compile_on(
                            ap,
                            sift_pg_base::pg::borrow::PgRef::from_raw(js.extra.cast()),
                            sift_pg_base::pg::borrow::PgListRef::from_raw(js.group_exprs.cast()),
                        )
                    })
                    .transpose()?
                    .unwrap_or(0)
                    != 0
            };
            if !compiled || !join_seed_resid(u64_p(p), u64_p(ptr::from_ref(sh)))? {
                return Ok(false);
            }
            let x_ptr = crate::pg::node_ptr(join_host::structs::tail::aggregate_plan(p)?[3]);
            let x = &*x_ptr.cast::<CSiftAggExt>();
            if has_join_conds(x) && join_host::ext::json_cast_order_ok(p)? == 0 && join_host::ext::refused_at(p)? == 0 {
                return Ok(false);
            }
            if !join_raise_order_ok(u64_p(p), u64_p(ptr::from_ref(sh)), u64_p(js.cut))? {
                return Ok(false);
            }
            Ok(!x.unnest || join_host::ext::unnest_ready(p)? != 0)
        }
    }
}
impl FactPaths for JoinStmt<'_> {
    /// A table reads the rows of its tests from the heap, so it tests rows only for what its columns cannot answer.
    fn compile(&self, p: &mut CAggPlan) -> Result<bool, SiftError> {
        let flags = join_host::structs::tail::aggregate_flags(ptr::from_mut(p).cast())?[0];
        let has = |bit: u32| (flags >> bit) & 1 != 0;
        let allow_tests = star_allow_row_tests(self.topk, p.is_table, has(3), has(4));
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
            let js = self;
            let sh = &*js.sh;
            let p = ptr::from_mut(p).cast::<sift_abi::PgNode>();
            let p0 = join_host::structs::tail::aggregate_plan(p)?;
            let root = crate::pg::node_ptr(p0[0]);
            let ap = p.cast::<CAggPlan>();
            let (mut xs, mut xt0) = (0.0, 0.0);
            let mut lookup = [(0.0f64, 0.0f64); SIFT_STAR_MAX_DIMS];
            let mut children = 0u64;
            let nd = sh.nd.max(0) as usize;
            let frelid = (join_host::structs::relation(sh.fact.cast())?[0] >> 32) as u32;
            join_host::ext::tail::set_plan_key_share(p, 1.0f64.to_bits(), 0)?;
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
                lookup[d] = join_dim_lookup_cost(root, sh, js.input_rel, d, found, dense)?;
                xt0 += lookup[d].0;
                xs += lookup[d].1;
                prune_keys(root, p, sh, jd, frelid, None)?;
            }
            for jd in js.merged {
                for d in sh.dim[..nd].iter().filter(|d| joins_only_matches(d)) {
                    if bms_is_subset(u64_p(jd.rels), u64_p(d.rels))? {
                        prune_keys(root, p, sh, jd, frelid, Some(d))?;
                    }
                }
            }
            let in_rows = f64::from_bits(join_host::structs::relation_size(js.input_rel)?[0]);
            if js.topk == 0 {
                join_host::ext::tail::scope_route_price(p, in_rows.to_bits())?;
            } else {
                join_host::ext::tail::scope_route_attach(p)?;
            }
            let elem_cost = if !sh.elem.is_null() {
                if !sh.series.is_null() {
                    f64::from_bits(join_host::ext::series_cost(in_rows.to_bits())?)
                } else {
                    f64::from_bits(join_host::ext::unnest_pairs_cost(p, js.input_rel)?)
                }
            } else {
                0.0
            };
            let sp_ext = (*ap).spec.ext;
            if !sp_ext.is_null() && (*sp_ext).row_tests {
                xt0 += unnest_exists_cost_inner(&mut *ap)? * (*ap).spec.key_share;
            }
            let dead_dim_idx = if !sp_ext.is_null() && (&*sp_ext).unnest {
                join_host::ext::two_dead_left_dim(sp_ext.cast())? as i64 as i32
            } else {
                -1
            };
            let (dead_tot, dead_start) = lookup[..nd].get(dead_dim_idx as usize).copied().unwrap_or_default();
            join_host::ext::tail::set_plan_dead_dimension(
                p,
                js.lift_rows.to_bits(),
                i64::from(dead_dim_idx) as u64,
                dead_start.to_bits(),
                dead_tot.to_bits(),
            )?;
            join_add_result(JoinAddResultArgs {
                p: &mut *ap,
                topk: js.topk,
                extra: u64_p(js.extra),
                group_exprs: u64_p(js.group_exprs),
                children,
                startup: xs,
                total: xt0 + elem_cost,
                input_rows: in_rows,
            })
        }
    }
}
fn try_fact(
    root: *mut sift_abi::PgNode,
    output_rel: *mut sift_abi::PgNode,
    fact: *mut sift_abi::PgNode,
    elem: *mut sift_abi::PgNode,
    stmt: &JoinStmt<'_>,
) -> Result<(), SiftError> {
    let mut sh: CSiftAggJoinShape = FromZeros::new_zeroed();
    sh.fact = fact.cast();
    sh.elem = elem.cast();
    let mut js = *stmt;
    let base = join_host::ext::plan_base_relids(root, js.input_rel)?;
    note_try_fact();
    if !elem.is_null() {
        let ok_un =
            crate::plan::unnest::jsonb::unnest_rte_joined_inner(root.cast(), fact.cast(), elem.cast(), &mut sh.rte)?;
        let ok_ser = !ok_un && join_host::ext::series_rte(root, fact, elem, (&raw mut sh.series).cast())? != 0;
        if !ok_un && !ok_ser {
            return Ok(());
        }
    }
    let Some(mut merged) = shape_of(root, js.input_rel, output_rel, js.extra, base, &mut sh, js.topk > 0)? else {
        return Ok(());
    };
    if js.topk > 0 && !join_rows_shape_ok(root, &sh)? {
        return Ok(());
    }
    if js.topk == 0 {
        let (ok, need_split) = join_prep_test_dim(
            u64_p(root),
            u64_p(output_rel),
            u64_p(js.input_rel),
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
            let Some(now) = shape_of(root, js.input_rel, output_rel, js.extra, base, &mut sh, false)? else {
                return Ok(());
            };
            merged = now;
            let _ = join_prep_test_dim(
                u64_p(root),
                u64_p(output_rel),
                u64_p(js.input_rel),
                u64_p((&raw mut sh).cast::<sift_abi::PgNode>()),
            )?;
        }
    }
    plan_dims(root, &mut sh)?;
    let in_rows = f64::from_bits(join_host::structs::relation_size(js.input_rel)?[0]);
    let guess = join_guessed_keys(root, &sh, in_rows)?;
    let skew = join_skew_keys(root, &sh, in_rows)?;
    js.lift_rows = join_charge_and_lift(u64_p(fact), u64_p(output_rel), guess, skew, in_rows, js.charge)?;
    js.sh = &raw const sh;
    js.merged = &merged;
    js.only_dims = sh.elem.is_null() && sh.splits.is_null() && sh.test_dims.is_null();
    fact_paths(root.cast(), fact, output_rel, &js)
}
fn try_facts(
    root: *mut sift_abi::PgNode,
    output_rel: *mut sift_abi::PgNode,
    js: &JoinStmt<'_>,
) -> Result<(), SiftError> {
    let base = join_host::ext::plan_base_relids(root, js.input_rel)?;
    let nrels = bms_num_members(crate::pg::u64_ptr::<sift_abi::PgBitmapset>(base))?;
    if nrels < 1 || nrels > 2 + SIFT_STAR_MAX_DIMS || join_placeholder_in_quals(u64_p(root), base)? {
        return Ok(());
    }
    let (lat_fns, lat_non_subq) = join_collect_lateral(u64_p(root), base, js.topk > 0)?;
    let lat_fn_ids = bms_members(crate::pg::node_ptr(lat_fns))?;
    let res = (|| -> Result<(), SiftError> {
        for f in bms_members(crate::pg::node_ptr(base))? {
            let fact = join_host::structs::planner_relation(root, u64::from(f))?[0];
            if fact.is_null()
                || (nrels == 1 && (js.topk > 0 || join_host::ext::exists_in_stmt(fact, output_rel, js.extra)? == 0))
            {
                continue;
            }
            let plan_ok = join_host::ext::plan_fact_ok(root, fact)? != 0;
            if (!plan_ok && join_host::ext::partitioned_rel_ok(root, fact)? == 0)
                || join_demotes_lateral_fact(root, crate::pg::node_ptr(base), fact)?
            {
                continue;
            }
            if !join_fact_needs_elem(u64_p(root), lat_non_subq, f as i32)? {
                try_fact(root, output_rel, fact, ptr::null_mut(), js)?;
            }
            if plan_ok {
                for &e in &lat_fn_ids {
                    if e == f {
                        continue;
                    }
                    let erel = join_host::structs::planner_relation(root, u64::from(e))?[0];
                    if erel.is_null() {
                        continue;
                    }
                    let lrels = bms_members(join_host::structs::relation_subquery_ptrs(erel)[1])?;
                    if lrels.len() == 1 && lrels[0] == f {
                        try_fact(root, output_rel, fact, erel, js)?;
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
    root: *mut sift_abi::PgNode,
    input_rel: *mut sift_abi::PgNode,
    output_rel: *mut sift_abi::PgNode,
    k: u32,
    cut: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let stmt = JoinStmt {
        input_rel,
        extra: ptr::null_mut(),
        group_exprs: ptr::null_mut(),
        sh: ptr::null(),
        topk: k,
        charge: ptr::null_mut(),
        lift_rows: 0.0,
        cut,
        merged: &[],
        only_dims: false,
    };
    try_facts(root, output_rel, &stmt)
}
pub(crate) fn lookup_paths_impl(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    extra: *mut sift_abi::PgNode,
    group_exprs: *mut sift_abi::PgList,
) -> Result<(), SiftError> {
    let r = root.cast::<sift_abi::PgNode>();
    let in_r = input_rel.cast::<sift_abi::PgNode>();
    let out_r = output_rel.cast::<sift_abi::PgNode>();
    let ex = extra;
    let ge = group_exprs.cast::<sift_abi::PgNode>();
    let is_jrel = (join_host::structs::relation(in_r)?[0] & 0xff) == 1;
    if !is_jrel && join_host::ext::exists_in_stmt(in_r, out_r, ex)? == 0 {
        return Ok(());
    }
    let sz = join_host::structs::planner(r)?[2] as usize;
    let need = sz.max(1);
    let mut stack_charge = [1.0f64; 64];
    let mut heap_charge = if need > 64 { vec![1.0f64; need] } else { Vec::new() };
    let charge_ptr = if need > 64 { heap_charge.as_mut_ptr() } else { stack_charge.as_mut_ptr() };
    let cut = crate::pg::node_ptr(join_cut_rels(u64_p(r), u64_p(out_r))?);
    if join_host::ext::plan_query_ok(r, out_r)? != 0 {
        let base = join_host::ext::plan_base_relids(r, in_r)?;
        let tables = bms_num_members(crate::pg::u64_ptr::<sift_abi::PgBitmapset>(base))? as usize;
        let lateral = usize::from(fd_get(r, FD_PLANNERINFO_HASLATERALRTES) != 0);
        if tables > 1 + SIFT_STAR_MAX_DIMS + lateral {
            let why = format!("{tables} tables, the fact table and up to {SIFT_STAR_MAX_DIMS} it looks up");
            refuse::arm_refused_rs("single", AGG_REFUSE_JOIN, Some(&why), false, 0.0)?;
        }
        let stmt = JoinStmt {
            input_rel: in_r,
            extra: ex,
            group_exprs: ge,
            sh: ptr::null(),
            topk: 0,
            charge: charge_ptr,
            lift_rows: 0.0,
            cut,
            merged: &[],
            only_dims: false,
        };
        try_facts(r, out_r, &stmt)?;
    }
    Ok(())
}
pub fn sift_agg_lookup_paths(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    extra: *mut sift_abi::PgNode,
    group_exprs: *mut sift_abi::PgList,
) {
    pg_call(|| lookup_paths_impl(root, input_rel, output_rel, extra, group_exprs));
}
