use super::ext::pairs::pair_expr;
use crate::plan::abi::{join::CSiftAggJoinShape, rewrite::CAggPlan, unnest::CSiftAggExistsSplit};
use crate::plan::host::join;
use crate::plan::join::pg::{INDEX_VAR, OID_BOOL, SIFT_AGG_XFLAG_VATT, list_append, p_u64, u64_p};
use sift_abi::PgNode;
use sift_col_api::agg_join::host::star_preserves_dim;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::{
    borrow::{PgListRef, PgRef, PgSet},
    exprs, planner,
};
use sift_pg_sys::pg as sys;

type Node<'a> = PgRef<'a, sys::Node>;
type List<'a> = PgListRef<'a, sys::Node>;
type Found = Result<bool, SiftError>;

fn append(p: &mut CAggPlan, expr: Node<'_>, dim: Option<usize>) -> Found {
    let Some(pair) = pair_expr(p, expr)? else { return Ok(false) };
    let x = p.seed_mut()?;
    let target = match dim {
        Some(i) => &mut x.on[i],
        None => &mut x.resid,
    };
    *target = p_u64(list_append(u64_p(*target), u64_p(pair.as_ptr()))?);
    Ok(true)
}

fn conditions(p: &mut CAggPlan, infos: List<'_>, dim: Option<usize>) -> Found {
    if infos.is_empty() {
        return Ok(true);
    }
    for (_, clause) in crate::plan::unnest::plan::quals_in_order_inner(p.inputs().planner, infos)? {
        if planner::is_volatile(Some(clause))? || !append(p, clause, dim)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn split(p: &mut CAggPlan, sx: &CSiftAggExistsSplit) -> Found {
    // SAFETY: split construction stores its subplan, CASE and values in this planner context.
    unsafe {
        let cx = join::complex::build_expr_copy(PgRef::from_raw(sx.cx.cast()), 0)?.as_ptr().cast::<PgNode>();
        let case = planner::live::<sys::CaseExpr, _>(cx)?;
        let flag = |value| {
            let i = crate::plan::unnest::exists::plan::unnest_split_flag_impl(p, PgRef::from_raw(sx.sp), value)?;
            if i < 0 {
                return Ok::<_, SiftError>(None);
            }
            Ok(Some(
                join::complex::make_var(
                    INDEX_VAR.into(),
                    (i32::from(SIFT_AGG_XFLAG_VATT) + i) as u64,
                    OID_BOOL.into(),
                    u32::MAX.into(),
                    0,
                )?[0],
            ))
        };
        for arm in case.args().of::<sys::CaseWhen>() {
            let Some(var) = flag(arm.result())? else { return Ok(false) };
            join::update_expression(
                crate::pg::opt_abi(Some(arm)),
                { PgRef::from_raw(crate::pg::node_ptr(var).cast()) },
                0,
            )?;
        }
        let default = crate::ile::exists_split::split_else_impl(sx)?;
        let Some(var) = flag(default)? else { return Ok(false) };
        let result = join::complex::build_expr_copy(PgRef::from_raw(cx), var)?.as_ptr().cast::<PgNode>();
        append(p, planner::live(result)?, None)
    }
}

pub(crate) fn join_seed_resid(p: &mut CAggPlan, sh: &CSiftAggJoinShape) -> Found {
    let dims = &sh.dim[..sh.nd as usize];
    // SAFETY: the join shape owns lists of restrictions, relation IDs and split records for this call.
    unsafe {
        let resid = PgListRef::<sys::Node>::from_raw(sh.resid.cast());
        if dims.iter().any(|d| star_preserves_dim(d.mode)) {
            if !conditions(p, resid, None)? {
                return Ok(false);
            }
        } else if !resid.is_empty() {
            let element = PgRef::<sys::RelOptInfo>::from_raw(sh.elem.cast());
            let nest = PgSet::from_raw(sh.elem_nest.cast());
            let mut buckets = vec![Vec::new(); dims.len() + 2];
            for ri in resid.of::<sys::RestrictInfo>() {
                let rels = ri.clause_relids();
                let level = if element.is_some_and(|e| rels.contains(e.relid()) || rels.overlaps(nest)) {
                    dims.len() + 1
                } else {
                    dims.iter().rposition(|d| rels.overlaps(PgSet::from_raw(d.rels.cast()))).map_or(0, |i| i + 1)
                };
                buckets[level].push(ri.node());
            }
            for bucket in buckets.iter().filter(|b| !b.is_empty()) {
                if !conditions(p, exprs::list_of(bucket)?, None)? {
                    return Ok(false);
                }
            }
        }
        for sx in sift_pg_base::pg::ast::list_iter_ptr::<CSiftAggExistsSplit>(sh.splits.cast()) {
            if !split(p, &*sx)? {
                return Ok(false);
            }
        }
        let count = if sh.test_dims.is_null() { sh.nd } else { sh.nmain };
        for (i, d) in dims.iter().take(count as usize).enumerate() {
            if !conditions(p, PgListRef::from_raw(d.on.cast()), Some(i))? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}
