use super::backend::query;
use super::core::{CardStatsExt, CardStatsView};
use super::cost::{card_leaf_rs, cte_root_rs};
use super::price::{clause_prune_rs, lead_heap_att_rs};
use super::{Expr, backend, opt_abi, pg_lappend_ref, sys_ref};
use crate::pg::{PlanIndexOpt, PlanRelOpt, PlanRootOpt};
use crate::plan::consts::{
    F_ELEM_CONTAINED_BY_RANGE_WORD as F_ELEM_CONTAINED_BY_RANGE, F_RANGE_CONTAINS_ELEM_WORD as F_RANGE_CONTAINS_ELEM,
};
use crate::plan::cost::model::{
    SiftCardZone, SiftRsInterval, sift_rs_range_join_merge_intervals, sift_rs_range_join_sample_share,
};
use crate::plan::host::pg;
use crate::plan::star::push::sift_star_coalesce_ranges;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_sys::pg::{self as sys, Node, NodeTag, RTEKind};
pub fn range_join_strip_var(mut node: Expr<'_>) -> Option<PgRef<'_, sys::Var>> {
    while let Some(relabel) = node.and_then(PgRef::cast::<sys::RelabelType>) {
        node = relabel.arg();
    }
    node.and_then(PgRef::cast::<sys::Var>).filter(|var| var.varlevelsup() == 0)
}
/// The function and the two arguments of a two argument `OpExpr`.
fn binary_op(node: Expr<'_>) -> Option<(u64, Expr<'_>, Expr<'_>)> {
    let op = node.filter(|n| n.tag() == NodeTag::T_OpExpr)?.cast::<sys::OpExpr>()?;
    let args = op.args();
    (args.len() == 2).then(|| (u64::from(op.opfuncid()), args.get(0), args.get(1)))
}
pub fn range_join_clause_vars(clause: Expr<'_>, relid: u32) -> Option<(PgRef<'_, sys::Var>, PgRef<'_, sys::Var>)> {
    let (function, first, second) = binary_op(clause)?;
    let (a, b) = match function {
        F_RANGE_CONTAINS_ELEM => (second, first),
        F_ELEM_CONTAINED_BY_RANGE => (first, second),
        _ => return None,
    };
    let (col, rng) = (range_join_strip_var(a)?, range_join_strip_var(b)?);
    (col.varno() as u32 == relid && rng.varno() as u32 != relid && rng.varattno() > 0).then_some((col, rng))
}
pub fn range_join_list_vals<'a>(
    root: PlanRootOpt<'a>,
    mut rte: Option<PgRef<'a, sys::RangeTblEntry>>,
    mut resno: i32,
    allow_null: bool,
) -> Result<Option<PgListRef<'a, Node>>, SiftError> {
    if rte.is_some_and(|rte| rte.rtekind() == RTEKind::RTE_CTE) {
        let Some(query) = sys_ref(cte_root_rs(root, rte)).and_then(|body| body.parse()) else {
            return Ok(None);
        };
        let shaped = query.has_aggs() || query.has_window_funcs() || query.has_target_srfs();
        let Some(from) =
            query.jointree().filter(|_| !shaped && query.set_operations().is_none() && query.limit_count().is_none())
        else {
            return Ok(None);
        };
        if from.quals().is_some() || from.fromlist().len() != 1 {
            return Ok(None);
        }
        let targets = query.target_list().of::<sys::TargetEntry>();
        let target = targets.filter(|te| i32::from(te.resno()) == resno && !te.resjunk()).last();
        let Some(var) = target.and_then(|te| te.expr()).and_then(PgRef::cast::<sys::Var>) else {
            return Ok(None);
        };
        let index = usize::try_from(var.varno() - 1).ok();
        rte = index.and_then(|i| query.rtable().get(i)).and_then(PgRef::cast);
        resno = var.varattno().into();
    }
    let Some(values) = rte.filter(|rte| rte.rtekind() == RTEKind::RTE_VALUES).map(|rte| rte.values_lists()) else {
        return Ok(None);
    };
    if values.is_empty() {
        return Ok(None);
    }
    let column = usize::try_from(resno - 1).ok();
    let mut out = PgListRef::NIL;
    for row in values {
        let value = row.and_then(PgRef::list).zip(column).and_then(|(row, column)| row.get(column));
        let Some(constant) = value.and_then(PgRef::cast::<sys::Const>) else {
            return Ok(None);
        };
        if constant.constisnull() {
            if !allow_null {
                return Ok(None);
            }
            continue;
        }
        out = pg_lappend_ref(out, value)?;
    }
    Ok(Some(out))
}
pub fn range_join_dim_range_consts<'a>(
    root: PlanRootOpt<'a>,
    rng: PgRef<'a, sys::Var>,
) -> Result<Option<PgListRef<'a, Node>>, SiftError> {
    let varno = rng.varno() as u32;
    let planner = sys_ref(root);
    let rte = planner.and_then(|p| p.rte(varno));
    if let Some(vals) = range_join_list_vals(root, rte, rng.varattno().into(), true)? {
        return Ok(Some(vals));
    }
    let node = opt_abi(Some(rng));
    let dim = planner.and_then(|p| p.rel(varno));
    let mut found = None;
    if dim.is_some() {
        found = backend::sift_range::range::range_dimension(opt_abi(dim), node)?;
    }
    if found.is_none() {
        found = backend::sift_range::range::range_var(crate::pg::opt_abi(root), node)?;
    }
    // SAFETY: the ranges are a new list of nodes in the planner context.
    Ok(found.map(|list| unsafe { PgListRef::from_raw(list.cast()) }))
}
pub fn range_join_rows_rs(root: PlanRootOpt<'_>, rel: PlanRelOpt<'_>) -> Result<(), SiftError> {
    let gf = query::guc_flags();
    if (gf.flags & 1) == 0 || (gf.flags & 2) != 0 {
        return Ok(());
    }
    for item in sys_ref(rel).map_or(PgListRef::NIL, |rel| rel.joininfo()) {
        backend::sift_range::range::range_clause_selec(
            crate::pg::opt_abi(root),
            crate::pg::opt_abi(rel),
            item.as_ptr().cast(),
        )?;
    }
    Ok(())
}
fn sample_intervals_share(
    sv: CardStatsView<'_>,
    leaf: u32,
    ivs: &[SiftRsInterval],
    granules: f64,
) -> Result<f64, SiftError> {
    let samples = sv.sample();
    let ns = samples.len();
    let mut zs = Vec::with_capacity(ns);
    let mut nrows = Vec::with_capacity(ns);
    for (g, samp) in samples.iter().enumerate() {
        let (nulls, flags, min, max) =
            backend::sift_range::range::range_stats(sv.as_ptr() as *mut PgNode, leaf as u64, g as u64)?;
        zs.push(SiftCardZone { min, max, nnull: nulls as u32, flags: flags as u32 });
        nrows.push(samp.nrows);
    }
    Ok(sift_rs_range_join_sample_share(&zs, &nrows, ns as u32, ivs, ivs.len() as u32, granules))
}
fn prune_ranges_share(
    root: PlanRootOpt<'_>,
    ix: PlanIndexOpt<'_>,
    view: Option<CardStatsView<'_>>,
    granules: f64,
    col: PgRef<'_, sys::Var>,
    ranges: PgListRef<'_, Node>,
) -> Result<f64, SiftError> {
    let ftype = col.vartype();
    let floor_share = 1.0 / granules.max(1.0);
    let mut raw: Vec<SiftRsInterval> = Vec::with_capacity(ranges.len().max(1));
    for item in ranges.iter().flatten() {
        let Some(bound) = backend::sift_range::range::range_bound(item.as_ptr().cast(), ftype.into())? else {
            return Ok(1.0);
        };
        if let Some((lo, hi)) = bound {
            raw.push(SiftRsInterval { lo, hi });
        }
    }
    if raw.is_empty() {
        return Ok(floor_share);
    }
    let gf = query::guc_flags();
    let max_ranges = (((gf.work_mem.max(64) as u64) * 1024 / 2) / 16).clamp(1, 256) as core::ffi::c_int;
    unsafe {
        let nr = sift_rs_range_join_merge_intervals(raw.as_mut_ptr(), raw.len() as u32) as usize;
        raw.truncate(nr);
        let nr2 =
            sift_star_coalesce_ranges(raw.as_mut_ptr().cast(), raw.len() as core::ffi::c_int, max_ranges) as usize;
        raw.truncate(nr2);
    }
    if ix.is_some()
        && let Some(sv) = view
        && sv.get().n_sample > 0
    {
        let ca = backend::sift_range::index_column(ix, col.varattno().into(), 0)?;
        if ca.column >= 0 {
            let leaf = card_leaf_rs(ix, ca.column as i32)?;
            if leaf >= 0 && (leaf as u32) < sv.get().ncols {
                return sample_intervals_share(sv, leaf as u32, &raw, granules);
            }
        }
    }
    let merged = backend::sift_range::range::merge_clause(
        root.as_ptr().cast(),
        col.as_ptr().cast(),
        raw.as_ptr() as *mut PgNode,
        raw.len(),
    )?;
    // SAFETY: the merged clause is a new list of nodes in the planner context.
    let merged = unsafe { PgListRef::<Node>::from_raw(merged.cast()) };
    if merged.is_empty() {
        return Ok(1.0);
    }
    let lead = if ix.is_some() { lead_heap_att_rs(ix)? } else { 0 };
    let share = clause_prune_rs(root, merged, lead)?;
    Ok(share.max(floor_share).min(1.0))
}
/// The column and the constant ranges of a clause, or of the arms of an OR over one column.
fn const_range_qual(q: Expr<'_>, relid: u32) -> Result<Option<(PgRef<'_, sys::Var>, PgListRef<'_, Node>)>, SiftError> {
    if let Some((function, first, second)) = binary_op(q) {
        let (a, b) = match function {
            F_RANGE_CONTAINS_ELEM => (second, first),
            F_ELEM_CONTAINED_BY_RANGE => (first, second),
            _ => return Ok(None),
        };
        let Some(var) = range_join_strip_var(a).filter(|v| v.varno() as u32 == relid && v.varattno() > 0) else {
            return Ok(None);
        };
        let Some(constant) = b.and_then(PgRef::cast::<sys::Const>) else {
            return Ok(None);
        };
        let ranges = if constant.constisnull() { PgListRef::NIL } else { pg_lappend_ref(PgListRef::NIL, b)? };
        return Ok(Some((var, ranges)));
    }
    let Some(or) = q.and_then(PgRef::cast::<sys::BoolExpr>).filter(|b| b.boolop() == sys::BoolExprType::OR_EXPR) else {
        return Ok(None);
    };
    let mut col: Option<PgRef<'_, sys::Var>> = None;
    let mut all: *mut PgNode = ptr::null_mut();
    for item in or.args() {
        let Some((var, ranges)) = const_range_qual(item, relid)? else {
            return Ok(None);
        };
        if col.is_some_and(|col| col.varattno() != var.varattno()) {
            return Ok(None);
        }
        col = Some(var);
        all = pg::concat(all, ranges.as_ptr().cast())?;
    }
    // SAFETY: the concatenation is a list of nodes in the planner context.
    Ok(col.map(|col| (col, unsafe { PgListRef::from_raw(all.cast()) })))
}
pub fn range_join_prune_rs(
    root: PlanRootOpt<'_>,
    rel: PlanRelOpt<'_>,
    ix: PlanIndexOpt<'_>,
    sp: &CSiftAggSpec,
    view_ref: Option<CardStatsView<'_>>,
    granules: f64,
) -> Result<f64, SiftError> {
    let (Some(_), Some(target)) = (root, sys_ref(rel)) else {
        return Ok(1.0);
    };
    let relid = target.relid();
    let mut share = 1.0f64;
    let ext = if sp.ext.is_null() { None } else { Some(unsafe { &*sp.ext }) };
    let ndims = ext.map_or(0, |e| e.ndims.max(0) as usize);
    for d in 0..ndims {
        let Some(ext_ref) = ext else {
            break;
        };
        let xd = &ext_ref.dim[d];
        if matches!(xd.mode, 6 | 7 | 10 | 11) {
            break; // sift_star_preserves_dim
        }
        if xd.mode == 1 || xd.mode == 3 {
            match backend::sift_range::range::range_index(
                root.as_ptr().cast(),
                rel.as_ptr().cast(),
                ix.as_ptr(),
                (xd as *const sift_pg_agg_abi::agg::CSiftAggXDim) as *mut PgNode,
                view_ref.map_or(ptr::null_mut(), |v| v.as_ptr().cast()),
                granules,
            )? {
                backend::sift_range::range::RangeIndexHit::Sample { leaf, lo, hi } => {
                    if let Some(sv) = view_ref {
                        share = share.min(sample_intervals_share(sv, leaf, &[SiftRsInterval { lo, hi }], granules)?);
                    }
                }
                backend::sift_range::range::RangeIndexHit::Share(v) => {
                    share = share.min(v);
                }
                backend::sift_range::range::RangeIndexHit::None => {}
            }
            continue;
        }
        if (xd.mode != 5 && xd.mode != 8) || xd.fsrc[0] != 0 || xd.kx[0] != 0 || xd.fatt[0] <= 0 {
            continue;
        }
        let att: i16 = match sys_ref(ix) {
            Some(index) => index.key_columns().get((xd.fatt[0] - 1) as usize).unwrap_or(0) as i16,
            None => xd.fatt[0] as i16,
        };
        if att <= 0 {
            continue;
        }
        for item in target.joininfo().of::<sys::RestrictInfo>() {
            if let Some((col, rng)) = range_join_clause_vars(item.clause(), relid) {
                if col.varattno() != att {
                    continue;
                }
                if let Some(ranges) = range_join_dim_range_consts(root, rng)? {
                    share = share.min(prune_ranges_share(root, ix, view_ref, granules, col, ranges)?);
                }
            }
        }
    }
    for item in target.baserestrictinfo().of::<sys::RestrictInfo>() {
        if let Some((col, ranges)) = const_range_qual(item.clause(), relid)? {
            let indexed = if ix.is_none() {
                true
            } else {
                backend::sift_range::index_column(ix, col.varattno().into(), 0)?.column >= 0
            };
            if indexed {
                share = share.min(prune_ranges_share(root, ix, view_ref, granules, col, ranges)?);
            }
        }
    }
    Ok(share)
}
