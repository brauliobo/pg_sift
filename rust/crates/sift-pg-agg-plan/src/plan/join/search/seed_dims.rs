use super::{dense, ext::pairs, values};
use crate::pg::opt_abi;
use crate::plan::host::client;
use crate::plan::{
    abi::{
        join::{CSiftAggExistsTestDim, CSiftAggJoinShape as Shape},
        rewrite::CAggPlan,
    },
    host::{join, pg},
    join::pg::{list_append, p_u64, u64_p},
    unnest::{exists::plan as tests, jsonb_seed, test_dim_plan},
};
use sift_col_api::agg_join::{
    common::native_key_class,
    host::{
        CLS_NONE, JM_INNER_EQUI, JM_LEFT_EQUI, JM_RANGE_LEFT, JM_RANGE_SMALL, SERIES_DIM, SRC_DIM, star_filters,
        star_keeps_fact, star_period,
    },
};
use sift_host::SiftError;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_base::pg::{borrow::PgRef, exprs, planner};
use sift_pg_sys::pg as sys;
use std::ptr;
type Node<'a> = PgRef<'a, sys::Node>;
type Var<'a> = PgRef<'a, sys::Var>;
type Found = Result<bool, SiftError>;

fn key_type_ok(typid: u32) -> Found {
    Ok(native_key_class(crate::plan::host::inlines::sift_agg_class(typid.into()) as u32)
        || super::pg::image_key_type(typid)?)
}
fn initialize(p: &mut CAggPlan, sh: &Shape, extra: Option<Node<'_>>, allow: bool) -> Found {
    let extra = opt_abi(extra);
    // SAFETY: the shape and plan borrow live planner nodes. Successful seed calls initialize xseed.
    unsafe {
        let elem = PgRef::from_raw(sh.elem.cast());
        let splits = PgRef::from_raw(sh.splits.cast());
        if let Some(series) = PgRef::from_raw(sh.series) {
            if !seed_series(p, sh, series)? {
                return Ok(false);
            }
        } else if elem.is_some() {
            if !jsonb_seed::unnest_seed_inner(p, elem, &sh.rte, sh.elem_left)? {
                return Ok(false);
            }
            p.test_dims = sh.test_dims.cast();
            if allow {
                let output = PgRef::from_raw(p.out.cast());
                tests::unnest_tests_beside_inner(p, &sh.rte, output, extra, splits)?;
            }
            p.seed_mut()?.elem.semi = sh.semi;
        } else if allow && splits.is_some() {
            if !tests::unnest_tests_seed_inner(p, extra, splits)? {
                return Ok(false);
            }
        } else {
            p.test_dims = sh.test_dims.cast();
            if allow {
                tests::unnest_exists_seed_inner(p, extra)?;
            }
            if p.xseed.is_null() {
                if !sh.test_dims.is_null() {
                    return Ok(false);
                }
                p.xseed = crate::ile::host_spec::ext_new_impl()?.as_ptr().cast();
            }
        }
        p.use_seed();
        let x = p.seed_mut()?;
        x.nmain = if sh.semi || !sh.test_dims.is_null() { sh.nmain } else { sh.nd };
        x.td_after = if sh.td_split { sh.td_after } else { x.nmain };
        x.td_empty_none = if sh.td_split { sh.td_empty_none } else { 0 };
        x.td_empty_any_row = if sh.td_split { sh.td_empty_any_row } else { 0 };
    }
    Ok(true)
}
fn payload(sh: &Shape, src: i32, current: usize) -> bool {
    src == SERIES_DIM
        || ((src as usize) < current
            && matches!(sh.dim[src as usize].mode, JM_INNER_EQUI | JM_LEFT_EQUI | JM_RANGE_SMALL | JM_RANGE_LEFT))
}
fn column(p: &mut CAggPlan, sh: &Shape, d: i32, v: Var<'_>) -> Result<Option<CSiftAggCol>, SiftError> {
    let id = v.varno() as u32;
    if p.inputs().base.is_some_and(|r| r.relid() == id) {
        let mut col = CSiftAggCol::default();
        return Ok(crate::plan::cte::cols_api::plan_read_column_rs(
            crate::plan::join::pg::ref_as_node(p),
            opt_abi(Some(v)),
            false,
            &mut col,
        )?
        .then_some(col));
    }
    // SAFETY: the plan owns the element relation and test dimension list.
    unsafe {
        if p.inputs().element.is_some_and(|r| r.relid() == id) {
            return jsonb_seed::unnest_column_inner(p, PgRef::from_raw(v.as_ptr().cast()));
        }
        if !sh.test_dims.is_null() {
            for td in sift_pg_base::pg::ast::list_iter_ptr::<CSiftAggExistsTestDim>(p.test_dims.cast()) {
                let td = &*td;
                if (td.dim..td.dim + td.ndims).contains(&d)
                    && PgRef::<sys::RelOptInfo>::from_raw(td.elem_rel.cast()).is_some_and(|r| r.relid() == id)
                {
                    return test_dim_plan::unnest_test_elem_col_impl(p, d, v);
                }
            }
        }
    }
    crate::plan::star::columns::column(p, v.as_ptr().cast())
}
fn expression(p: &mut CAggPlan, sh: &Shape, d: usize, k: usize, probe: Node<'_>) -> Found {
    let saved = (p.elem_rel, p.elem_map, p.elem_stream);
    // SAFETY: test metadata borrows the current plan and the expression is copied into the planner context.
    let e = {
        if !sh.test_dims.is_null() && d as i32 >= sh.nmain {
            let Some(info) = tests::unnest_test_info_inner(p, d as i32, true)? else { return Ok(false) };
            p.elem_rel = info.elem_rel.cast();
            p.elem_map = info.elem_map.cast();
            p.elem_stream = info.stream;
        }
        let result = pairs::pair_expr(p, probe);
        (p.elem_rel, p.elem_map, p.elem_stream) = saved;
        let Some(e) = result? else { return Ok(false) };
        e
    };
    let x = p.seed_mut()?;
    for v in planner::vars(e)?.of::<sys::Var>() {
        let col = &x.rcol[(v.varattno() - 1) as usize];
        if col.src == SRC_DIM {
            if !payload(sh, col.dim, d) {
                return Ok(false);
            }
        } else if crate::plan::host::inlines::sift_agg_class(col.typid.into()) as u32 == CLS_NONE {
            return Ok(false);
        }
    }
    x.kexpr = p_u64(list_append(u64_p(x.kexpr), u64_p(e.as_ptr()))?);
    x.dim[d].kx[k] = client::list_length(x.kexpr.cast()) as i32;
    x.dim[d].ftype[k] = exprs::type_of(Some(probe))?;
    let mut q = ptr::null_mut();
    if let Some(qual) = p.inputs().planner.and_then(|r| r.parse()).and_then(|q| q.jointree()).and_then(|t| t.quals()) {
        q = pg::copy_list(join::ands_implicit(qual.as_ptr().cast())?)?;
    }
    let fact = crate::plan::join::pg::shape_fact(sh).ok_or_else(|| SiftError::invariant("missing fact relation"))?;
    if !fact.baserestrictinfo().is_empty() {
        let clauses = join::actual_clauses(opt_abi(fact.baserestrictinfo().node()))?;
        q = pg::concat(q, p_u64(clauses))?;
    }
    let quals = if q.is_null() { ptr::null_mut() } else { pg::ast_ands_explicit(q)? };
    p.kexpr_raises |= crate::ile::safety::planned_expr_may_raise_after_impl(
        crate::pg::required_node(&p.root.cast())?,
        Some(probe),
        crate::pg::planner_node(&quals),
    )?;
    Ok(true)
}
fn probe_key(p: &mut CAggPlan, sh: &Shape, d: usize, k: usize, probe: Node<'_>) -> Found {
    let Some(v) = probe.cast::<sys::Var>() else { return expression(p, sh, d, k, probe) };
    let Some(col) = column(p, sh, d as i32, v)? else { return Ok(false) };
    if (col.src == SRC_DIM && !payload(sh, col.dim, d)) || !key_type_ok(col.typid)? {
        return Ok(false);
    }
    let xd = &mut p.seed_mut()?.dim[d];
    xd.fatt[k] = col.attno;
    xd.ftype[k] = col.typid;
    xd.fsrc[k] = col.src;
    xd.fdim[k] = col.dim;
    xd.fslot[k] = col.slot;
    Ok(true)
}
pub(crate) fn join_seed_dims(p: &mut CAggPlan, sh: &Shape, extra: Option<Node<'_>>, allow: bool) -> Found {
    unsafe {
        if !initialize(p, sh, extra, allow)? {
            return Ok(false);
        }
        // SAFETY: the plan and join shape share one planner context.
        let root = planner::live::<sys::PlannerInfo, _>(p.root)?;
        let budget = join::ext::budgets(sh.nd as u64)?[2];
        let mut no_fanout = true;
        let mut keeps = false;
        for (d, dim) in sh.dim.iter().take(sh.nd as usize).enumerate() {
            let (rel, ids) = (crate::plan::join::pg::dim_rel(dim)?, crate::plan::join::pg::dim_rels(dim));
            let mut iter = ids.iter();
            let single = iter.next().filter(|_| iter.next().is_none());
            let unique = dim.key_relid != 0 && crate::plan::join::plan::unique_on_keys(root.node(), dim)?;
            let one = if dim.lateral { !dim.ranked } else { unique };
            no_fanout &= star_filters(dim.mode)
                || (matches!(dim.mode, JM_INNER_EQUI | JM_LEFT_EQUI) && one && (dim.lateral || single.is_some()))
                || match single {
                    Some(id) => values::unique(root, dim, id)?,
                    None => false,
                };
            keeps |= !dim.on.is_null() && star_keeps_fact(dim.mode);
            let mut mask = 0;
            let mut estimate = (0., false);
            for k in 0..dim.nkeys as usize {
                // SAFETY: shape construction fills exactly nkeys keys and probes.
                let (key, probe) =
                    (planner::live::<sys::Var, _>(dim.key[k].cast_mut())?, planner::live(dim.probe[k].cast_mut())?);
                if (!star_period(dim.mode) && !key_type_ok(key.vartype())?)
                    || (dim.kexpr[k].is_null() && !dense::in_target(rel, key))
                    || !probe_key(p, sh, d, k, probe)?
                {
                    return Ok(false);
                }
                let xd = &mut p.seed_mut()?.dim[d];
                xd.ktype[k] = key.vartype();
                xd.kres[k] = if dim.kexpr[k].is_null() { 0 } else { dim.kpos[k] };
                xd.kcol[k] = key.varattno();
                xd.kvarno[k] = if single.is_some() { 0 } else { key.varno() as u32 };
                mask |= u32::from(dim.null_safe[k]) << k;
                if k == 0 {
                    estimate = dense::estimate(root, rel, dim, key, xd.ftype[0], budget)?
                }
            }
            let x = p.seed_mut()?;
            let xd = &mut x.dim[d];
            xd.mode = dim.mode;
            xd.nkeys = dim.nkeys;
            xd.first_row = dim.lateral && !dim.probed;
            xd.probed = dim.probed;
            xd.at_most_one = dim.mode == JM_LEFT_EQUI && one;
            xd.sparse = estimate.1;
            xd.null_safe = mask;
            xd.span = estimate.0;
            xd.plan_rows = rel.rows();
            x.ndims = d as i32 + 1;
            p.dim_rels = p_u64(list_append(u64_p(p.dim_rels), u64_p(rel.as_ptr()))?);
        }
        p.ext_no_fanout = no_fanout;
        p.ext_on_keeps_fact |= keeps;
        let mask = super::reads::mask(root, p.inputs().output, sh)?;
        // SAFETY: test dimensions and the seed remain live during compilation.
        {
            p.seed_mut()?.dim_null_skips_fact = mask;
            Ok(p.test_dims.is_null()
                || test_dim_plan::unnest_seed_test_dims_impl(p, PgRef::from_raw(ptr::from_ref(sh).cast_mut()))?)
        }
    }
}

fn seed_series(p: &mut CAggPlan, sh: &Shape, series: PgRef<'_, sys::FuncExpr>) -> Found {
    let args = series.args();
    let step = if args.len() == 3 { exprs::integer(args.get(2)).unwrap_or(0) } else { 1 };
    if p.xseed.is_null() {
        p.xseed = crate::ile::host_spec::ext_new_impl()?.as_ptr().cast();
    }
    p.series_rel = sh.elem.cast();
    let x = p.seed_mut()?;
    x.series.r#type = series.funcresulttype();
    x.series.left = sh.elem_left;
    x.series.step = step;
    if step == 0 {
        return Ok(false);
    }
    for (side, bound) in args.iter().flatten().take(2).enumerate() {
        let Some(e) = pairs::pair_expr(p, bound)? else { return Ok(false) };
        let x = p.seed_mut()?;
        for v in planner::vars(e)?.of::<sys::Var>() {
            let col = &x.rcol[(v.varattno() - 1) as usize];
            if crate::plan::host::inlines::sift_agg_class(col.typid.into()) == 0 {
                return Ok(false);
            }
        }
        x.kexpr = p_u64(list_append(u64_p(x.kexpr), u64_p(e.as_ptr()))?);
        let slot = client::list_length(x.kexpr.cast()) as i32;
        if side == 0 {
            x.series.lo = slot
        } else {
            x.series.hi = slot
        }
        p.kexpr_raises |= match p.inputs().planner {
            Some(root) => crate::ile::safety::planned_expression_raises(root, Some(bound))?,
            None => crate::ile::safety::node_may_raise_impl(Some(e))?,
        };
    }
    Ok(true)
}
