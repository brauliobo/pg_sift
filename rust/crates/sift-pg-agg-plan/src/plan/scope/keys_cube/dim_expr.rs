//! Expressions that need only dimensions of a summary.

use crate::plan::abi::scope::ScopePlan;
use crate::plan::scope::dim_compose::scalar_dim;
use crate::plan::scope::pg::{cat, nodes};
use crate::plan::scope::pg_leaf::p2u;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::exprs::{self, ValueType};
use sift_pg_base::pg::planner::is_volatile;
use sift_pg_base::pg::tree::any_child;
use sift_pg_sys::Node;
use sift_pg_sys::pg::{AlternativeSubPlan, NodeTag, Param, ParamKind, SubPlan};

type Expr<'a> = PgRef<'a, Node>;

/// What a derived expression reads.
#[derive(Clone, Copy, Debug)]
pub struct DerivedDims {
    pub first: i32,
    pub mask: u32,
}

struct DimRef {
    dim: i32,
    value: ValueType,
}

fn dim_ref(plan: &ScopePlan<'_>, expr: Expr<'_>) -> Result<Option<DimRef>, SiftError> {
    if !matches!(expr.tag(), NodeTag::T_Var | NodeTag::T_OpExpr | NodeTag::T_FuncExpr) {
        return Ok(None);
    }
    let dim = scalar_dim(plan, expr.as_ptr().cast(), &mut 0)?;
    if dim < 0 {
        return Ok(None);
    }
    let value = exprs::value_type(expr)?;
    Ok(exprs::is_deterministic(value.collation)?.then_some(DimRef { dim, value }))
}

fn is_usable(plan: &ScopePlan<'_>, subplan: Expr<'_>) -> Result<bool, SiftError> {
    Ok(nodes::lookup_subplan_ok(p2u(plan.root.as_ptr()), p2u(subplan.as_ptr()))? != 0)
}

fn usable_subplan<'a>(
    plan: &ScopePlan<'_>,
    alternatives: PgRef<'a, AlternativeSubPlan>,
) -> Result<Option<Expr<'a>>, SiftError> {
    for subplan in alternatives.subplans().iter().flatten() {
        if is_usable(plan, subplan)? {
            return Ok(Some(subplan));
        }
    }
    Ok(None)
}

#[derive(Default)]
struct DimWalk {
    refs: Vec<DimRef>,
    params: Vec<i32>,
}

impl DimWalk {
    fn record(&mut self, found: DimRef) -> bool {
        match self.refs.iter().find(|known| known.dim == found.dim) {
            Some(known) => known.value == found.value,
            None => {
                self.refs.push(found);
                self.refs.last().is_some_and(|added| added.dim < 32)
            }
        }
    }

    fn only_dims(&mut self, plan: &ScopePlan<'_>, expr: Expr<'_>) -> Result<bool, SiftError> {
        exprs::check_stack()?;
        if !exprs::is_deterministic_node(expr)? {
            return Ok(false);
        }
        if let Some(found) = dim_ref(plan, expr)? {
            return Ok(self.record(found));
        }
        if let Some(param) = expr.cast::<Param>() {
            let kind = param.paramkind();
            return Ok(kind == ParamKind::PARAM_EXTERN
                || kind == ParamKind::PARAM_EXEC && self.params.contains(&param.paramid()));
        }
        if let Some(subplan) = expr.cast::<SubPlan>() {
            let outer = self.params.len();
            self.params.extend(subplan.param_ids().iter());
            let ok = is_usable(plan, expr)? && self.parts_only_dims(plan, expr)?;
            self.params.truncate(outer);
            return Ok(ok);
        }
        if let Some(alternatives) = expr.cast::<AlternativeSubPlan>() {
            return usable_subplan(plan, alternatives)?.map_or(Ok(false), |subplan| self.only_dims(plan, subplan));
        }
        let reads_rows = matches!(
            expr.tag(),
            NodeTag::T_Var
                | NodeTag::T_Aggref
                | NodeTag::T_WindowFunc
                | NodeTag::T_GroupingFunc
                | NodeTag::T_PlaceHolderVar
                | NodeTag::T_SubLink
                | NodeTag::T_CurrentOfExpr
                | NodeTag::T_NextValueExpr
                | NodeTag::T_Query
        );
        Ok(!reads_rows && self.parts_only_dims(plan, expr)?)
    }

    fn parts_only_dims(&mut self, plan: &ScopePlan<'_>, expr: Expr<'_>) -> Result<bool, SiftError> {
        Ok(!any_child(expr, |part| Ok(!self.only_dims(plan, part)?))?)
    }
}

/// The dimensions of an expression that needs nothing else of a row; `None` for another expression.
pub fn derived_dims(plan: &ScopePlan<'_>, expr: Expr<'_>) -> Result<Option<DerivedDims>, SiftError> {
    if exprs::returns_set(expr)?
        || is_volatile(Some(expr))?
        || nodes::planned_raises(plan.root.as_ptr().cast(), expr.as_ptr().cast())? != 0
    {
        return Ok(None);
    }
    let mut walk = DimWalk::default();
    if !walk.only_dims(plan, expr)? {
        return Ok(None);
    }
    let mask = walk.refs.iter().fold(0, |mask, found| mask | (1 << found.dim));
    Ok(walk.refs.first().map(|found| DerivedDims { first: found.dim, mask }))
}

/// Collects what replaces the parts of `expr`; false when a part has no replacement.
fn collect<'a>(
    plan: &ScopePlan<'_>,
    expr: Expr<'a>,
    replaced: &mut Vec<(Expr<'a>, Expr<'a>)>,
) -> Result<bool, SiftError> {
    if let Some(alternatives) = expr.cast::<AlternativeSubPlan>() {
        let Some(subplan) = usable_subplan(plan, alternatives)? else { return Ok(false) };
        let Some(subplan) = over_scan_columns(plan, subplan)? else { return Ok(false) };
        replaced.push((expr, subplan));
        return Ok(true);
    }
    if let Some(found) = dim_ref(plan, expr)? {
        replaced.push((expr, exprs::scan_column((found.dim + 1) as i16, found.value)?));
        return Ok(true);
    }
    Ok(!any_child(expr, |part| Ok(!collect(plan, part, replaced)?))?)
}

fn over_scan_columns<'a>(plan: &ScopePlan<'_>, expr: Expr<'a>) -> Result<Option<Expr<'a>>, SiftError> {
    let copy = exprs::copy(expr)?;
    let mut replaced = Vec::new();
    if !collect(plan, copy, &mut replaced)? {
        return Ok(None);
    }
    let (parts, values): (Vec<_>, Vec<_>) =
        replaced.iter().map(|(part, value)| (part.as_ptr().cast(), value.as_ptr().cast())).unzip();
    let changed = cat::rewrite_expr_pairs(copy.as_ptr().cast(), &parts, &values)?;
    // SAFETY: the call gives a live expression in the memory of the copy.
    Ok(unsafe { PgRef::from_raw(changed.cast()) })
}

/// A copy of `expr` that reads its dimensions from the columns of the scan.
pub fn derived_over_scan<'a>(plan: &ScopePlan<'_>, expr: Expr<'a>) -> Result<Option<Expr<'a>>, SiftError> {
    let changed = over_scan_columns(plan, expr)?;
    if let Some(changed) = changed {
        nodes::fix_ops(p2u(changed.as_ptr()))?;
    }
    Ok(changed)
}
