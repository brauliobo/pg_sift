use super::{join_role, place_other};
use crate::ile::safety;
use crate::pg::{node_ptr, planner_list};
use crate::plan::abi::join::{CSiftAggJoinDim as Dim, CSiftAggJoinShape as Shape, SIFT_STAR_MAX_DIMS};
use crate::plan::bridge::ast_helpers::plain_var;
use crate::plan::host::{join as host, pg};
use crate::plan::join::pg::{list_free, u64_p};
use crate::plan::join::search::ext::rels::build_bounds_range_ast;
use core::ptr;
use sift_col_api::agg_join::period::{
    bound_strategy, clause_level_ok, equi_mode, period_mode, range_of, range_operand,
};
use sift_cost::join_plan::ROLE_FACT;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::{
    borrow::{PgListRef, PgRef, PgSet},
    exprs,
    nodes::OperatorKind,
    planner,
};
use sift_pg_sys::pg as sys;

type Root<'a> = PgRef<'a, sys::PlannerInfo>;
type Clause<'a> = PgRef<'a, sys::RestrictInfo>;
type Node<'a> = PgRef<'a, sys::Node>;
type Var<'a> = PgRef<'a, sys::Var>;
type Found = Result<bool, SiftError>;

#[derive(Clone, Copy)]
struct JoinPeriodBound<'a> {
    clause: Clause<'a>,
    column: Var<'a>,
    value: Node<'a>,
    inclusive: bool,
}
#[derive(Default, Clone, Copy)]
struct JoinPeriodClauses<'a> {
    range: Option<Clause<'a>>,
    bounds: [Option<JoinPeriodBound<'a>>; 2],
}
#[derive(Default)]
pub(super) struct DimensionPeriods<'a> {
    entries: [JoinPeriodClauses<'a>; SIFT_STAR_MAX_DIMS],
}
fn role(shape: &Shape, var: Var<'_>) -> Result<i32, SiftError> {
    join_role(shape, var.varno() as u32)
}
fn eligible(shape: &Shape, id: i32, ri: Clause<'_>) -> Option<usize> {
    let d = shape.dim.get(id as usize)?;
    (period_mode(d.mode) != 0 && d.nkeys == 0 && clause_level_ok(ri.is_pushed_down(), d.mode)).then_some(id as usize)
}
fn usable(node: Node<'_>) -> Found {
    crate::plan::expr::compile::pgexpr_plan_ok(None, unsafe {
        sift_pg_base::pg::borrow::PgRef::from_raw(node.as_ptr().cast())
    })
}
fn bound_dimension(root: Root<'_>, shape: &Shape, value: Node<'_>) -> Result<Option<i32>, SiftError> {
    if let Some(var) = plain_var(value) {
        return Ok(if var.varlevelsup() == 0 { Some(role(shape, var)?) } else { None });
    }
    if planner::is_volatile(Some(value))? || !usable(value)? {
        return Ok(None);
    }
    let mut dim = None;
    for var in planner::vars(value)?.of::<sys::Var>() {
        let id = role(shape, var)?;
        if var.varlevelsup() != 0 || id < 0 || dim.is_some_and(|d| d != id) {
            return Ok(None);
        }
        // SAFETY: the shape borrows the relation from this planner.
        if let Some(rel) = unsafe { PgRef::from_raw(shape.dim[id as usize].rel.cast()) }
            && !super::super::search::exports::join_in_target(rel, var)
        {
            return Ok(None);
        }
        dim = Some(id);
    }
    let Some(id) = dim else { return Ok(None) };
    // SAFETY: the dimension relation belongs to this planner.
    let rel = unsafe { PgRef::<sys::RelOptInfo>::from_raw(shape.dim[id as usize].rel.cast()) };
    let mut quals = ptr::null_mut();
    if let Some(r) = rel
        && r.reloptkind() == sys::RelOptKind::RELOPT_BASEREL
        && !safety::planned_clauses_raise(root, r.baserestrictinfo())?
    {
        quals = pg::ast_actual_clauses(r.baserestrictinfo().as_ptr().cast(), 0)?;
    }
    let raises = safety::planned_expr_may_raise_after_impl(root, Some(value), crate::pg::planner_node(&quals.cast()))?;
    if !quals.is_null() {
        list_free(u64_p(quals))?
    }
    Ok((!raises).then_some(id))
}
fn set_period(d: &mut Dim, column: Var<'_>, key: Node<'_>, expression: Option<Node<'_>>) {
    d.mode = period_mode(d.mode);
    d.probe[0] = column.as_ptr().cast();
    d.key[0] = key.as_ptr().cast();
    d.kexpr[0] = expression.map_or(ptr::null(), |n| n.as_ptr().cast_const().cast());
    d.nkeys = 1;
}
impl<'a> DimensionPeriods<'a> {
    pub(super) fn place(&mut self, root: Root<'_>, shape: &mut Shape, ri: Clause<'a>) -> Found {
        let Some((OperatorKind::Call, op)) = ri.clause().and_then(|n| n.operator()) else { return Ok(false) };
        let (Some(l), Some(r)) = (op.args().get(0), op.args().get(1)) else { return Ok(false) };
        let (lv, rv) = (plain_var(l), plain_var(r));
        if let Some(left_range) = range_operand(op.opno()) {
            let (Some(range), Some(col)) = (if left_range { (lv, rv) } else { (rv, lv) }) else { return Ok(false) };
            let Some(id) = eligible(shape, role(shape, range)?, ri) else { return Ok(false) };
            if role(shape, col)? != ROLE_FACT || range_of(col.vartype()).0 != range.vartype() {
                return Ok(false);
            }
            set_period(&mut shape.dim[id], col, range.node(), None);
            self.entries[id].range = Some(ri);
            return Ok(true);
        }
        if op.args().len() != 2 {
            return Ok(false);
        }
        let (column, value, commuted) = if let Some(col) = rv
            && role(shape, col)? == ROLE_FACT
        {
            (col, lv.map_or(l, |v| v.node()), true)
        } else if let Some(col) = lv
            && role(shape, col)? == ROLE_FACT
        {
            (col, rv.map_or(r, |v| v.node()), false)
        } else {
            return Ok(false);
        };
        if range_of(column.vartype()).0 == 0 || exprs::type_of(Some(value))? != column.vartype() {
            return Ok(false);
        }
        let Some(dim) = bound_dimension(root, shape, value)? else { return Ok(false) };
        let Some(id) = eligible(shape, dim, ri) else { return Ok(false) };
        let family = host::complex::type_cache(column.vartype().into())?.0;
        let strategy = pg::operator_strategy(op.opno().into(), family)? as i32;
        let Some((upper, inclusive)) = bound_strategy(strategy, commuted) else { return Ok(false) };
        let slot = &mut self.entries[id].bounds[usize::from(upper)];
        if slot.is_some() {
            return Ok(false);
        }
        *slot = Some(JoinPeriodBound { clause: ri, column, value, inclusive });
        Ok(true)
    }
    pub(super) fn finish(self, root: Root<'_>, shape: &mut Shape, seen: &[Clause<'a>]) -> Found {
        let mut reordered = false;
        let count = shape.nd.max(0) as usize;
        for (i, period) in self.entries.into_iter().take(count).enumerate() {
            let d = &mut shape.dim[i];
            let has_on = !d.on.is_null() || period.bounds.iter().flatten().any(|b| !b.clause.is_pushed_down());
            let range = period.range.filter(|_| has_on);
            let mut on = PgListRef::NIL;
            if range.is_some() {
                // SAFETY: this planner list contains ON restrictions of this dimension.
                on = unsafe { PgListRef::<sys::Node>::from_raw(d.on.cast()) };
                d.mode = equi_mode(d.mode);
                d.nkeys = 0;
                d.on = ptr::null_mut();
            }
            if range.is_none()
                && d.on.is_null()
                && d.nkeys == 0
                && let [Some(lo), Some(hi)] = period.bounds
                && pair(d, lo, hi)?
            {
                continue;
            }
            for clause in
                on.of::<sys::RestrictInfo>().chain(range).chain(period.bounds.into_iter().flatten().map(|b| b.clause))
            {
                if !place_other(root, shape, clause)? {
                    return Ok(false);
                }
                reordered = true;
            }
        }
        if reordered {
            shape.resid = reorder(planner_list(&shape.resid.cast()), seen)?.as_ptr().cast();
            for d in shape.dim.iter_mut().take(count) {
                d.on = reorder(planner_list(&d.on.cast()), seen)?.as_ptr().cast()
            }
        }
        Ok(true)
    }
}
fn pair(d: &mut Dim, lo: JoinPeriodBound<'_>, hi: JoinPeriodBound<'_>) -> Found {
    if !exprs::equal(Some(lo.column.node()), Some(hi.column.node()))? {
        return Ok(false);
    }
    let ty = lo.column.vartype();
    let (range, ctor) = range_of(ty);
    let expr = build_bounds_range_ast(lo.value, hi.value, ty, range, ctor, lo.inclusive, hi.inclusive)?;
    if !usable(expr)? {
        return Ok(false);
    }
    // SAFETY: the dimension owns its set of relation ids throughout planning.
    let first = unsafe { PgSet::from_raw(d.rels.cast()) }.iter().next().unwrap_or(0);
    let key = host::complex::make_var(first.into(), 0, exprs::type_of(Some(expr))?.into(), u32::MAX.into(), 0)?[0];
    // SAFETY: make_var allocated the new key in the same planner context.
    set_period(d, lo.column, unsafe { planner::live(node_ptr(key))? }, Some(expr));
    Ok(true)
}
fn reorder<'a>(old: PgListRef<'a, sys::Node>, seen: &[Clause<'_>]) -> Result<PgListRef<'a, sys::Node>, SiftError> {
    if old.len() >= 2 {
        let ordered: Vec<_> = seen
            .iter()
            .filter(|ri| old.of::<sys::RestrictInfo>().any(|n| n == **ri))
            .map(|ri| u64_p(ri.as_ptr()))
            .collect();
        let replacement = crate::plan::host::join::complex::make_list(&ordered)?.as_ptr().cast::<sift_abi::PgNode>();
        list_free(u64_p(old.as_ptr()))?;
        return Ok(unsafe { PgListRef::from_raw(replacement.cast()) });
    }
    Ok(old)
}
