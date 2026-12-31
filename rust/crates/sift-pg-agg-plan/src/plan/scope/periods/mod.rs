//! The time windows of a scope summary query and the periods it lists.

pub mod cover;
mod key_rels;
mod rows;
mod search;
mod series;
pub mod window;

use crate::plan::abi::scope::CScopePlan;
use crate::plan::query_reader::{NodeReader, NodeRef};
use crate::plan::scope::compile::scope_col_slot;
use crate::plan::scope::keys_cube::KIND_PERIOD;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::{cat, nodes};
use crate::plan::scope::pg_leaf::{
    bms_is_member, expr_eq, expr_type_mod_coll, lappend, list_first, list_len, list_nth, list_ptrs, p2u, strip_relabel,
    tag, u2p,
};
use crate::plan::scope::plan_path::{fact_attno, opfamily};
use core::ffi::c_int;
use core::ptr;
pub use key_rels::try_key_rels;
pub use rows::{ConstRows, PlannedRel, constant, find_period_rel, walk_union_all_rtrefs};
pub use search::try_periods;
pub use series::period_groups;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{McxtOps, McxtRef};
pub use sift_pg_core::sys::root::col::abi::PgInterval;
use sift_pg_sys::pg::{BoolExpr, BoolExprType};
use sift_plan_ir::query::{Column, ExprId, Exprs, Interval};
use sift_scope_plan::periods::{Bound, Cmp, GroupShift, Period, PeriodQuery, PeriodRows, PlanHost, Scope};
use sift_scope_plan::window::BOUND_UTC_ONLY;

pub(crate) const PG_CATALOG_NS: u32 = 11;

/// Collects the time windows and period labels of one scope candidate and compiles them into its plan.
#[derive(Debug)]
pub struct Periods<'a> {
    exprs: Exprs,
    host: Catalog<'a>,
    scope: Scope,
    query: PeriodQuery,
    arms: *const PgNode,
}

/// The answers of PostgreSQL's catalog and expression evaluation.
#[derive(Debug)]
struct Catalog<'a> {
    reader: NodeReader<'a>,
    root: *mut sift_abi::HostPlannerInfo,
    time_family: u32,
}

impl PlanHost for Catalog<'_> {
    type Error = SiftError;

    fn comparison(&mut self, operator: u32, left: u32) -> Result<Option<Cmp>, SiftError> {
        let family = nodes::btree_family(u64::from(left))?;
        Ok(Cmp::from_strategy(nodes::operator_strategy(u64::from(operator), family)? as i32))
    }

    fn index_comparison(&mut self, operator: u32) -> Result<Option<Cmp>, SiftError> {
        let strategy = nodes::operator_strategy(u64::from(operator), u64::from(self.time_family))?;
        Ok(Cmp::from_strategy(strategy as i32))
    }

    fn commutator(&mut self, operator: u32) -> Result<Option<u32>, SiftError> {
        let commutator = nodes::operator_commutator(u64::from(operator))? as u32;
        Ok((commutator != 0).then_some(commutator))
    }

    fn may_raise(&mut self, exprs: &Exprs, expr: ExprId) -> Result<bool, SiftError> {
        let node = self.reader.node(exprs, expr)?;
        Ok(nodes::planned_raises(self.root.cast(), node.as_ptr().cast_mut().cast())? != 0)
    }

    fn fold(&mut self, exprs: &mut Exprs, expr: ExprId) -> Result<Option<ExprId>, SiftError> {
        Ok(self.reader.fold(exprs, expr)?)
    }

    fn jsonb_equal(&mut self, a: &[u8], b: &[u8]) -> Result<bool, SiftError> {
        Ok(self.reader.jsonb_equal(a, b)?)
    }
}

impl<'a> Periods<'a> {
    /// Reads nothing but the time column: a query without periods only has time windows.
    ///
    /// # Safety
    /// The plan belongs to a query that is being planned for `'a`, and the current memory context lives as long.
    pub unsafe fn new(plan: &CScopePlan) -> Result<Self, SiftError> {
        let rel = |rel: *mut sift_abi::HostRelOptInfo| scope_pg::relation_base(rel.cast()).map(|base| base.0 as u32);
        let time_col = plan.layout.time_col;
        let (att, time_family) =
            if time_col == 0 { (0, 0) } else { (fact_attno(plan, time_col)?, opfamily(plan, time_col)?) };
        let periods = if plan.period_rel.is_null() { None } else { Some(rel(plan.period_rel)?) };
        // SAFETY: the caller answers for the memory context.
        let reader = NodeReader::new(unsafe { McxtRef::from_raw(ptr::null_mut()) });
        Ok(Self {
            exprs: Exprs::default(),
            host: Catalog { reader, root: plan.root, time_family },
            scope: Scope { time: Column { rel: rel(plan.fact)?, att }, periods },
            query: PeriodQuery::default(),
            arms: ptr::null(),
        })
    }

    /// Takes the first `OR` on the summarized table as a list of periods.
    ///
    /// # Safety
    /// See [`Self::new`].
    pub unsafe fn with_arms(plan: &CScopePlan) -> Result<Self, SiftError> {
        // SAFETY: the caller answers for the plan and its nodes.
        let mut periods = unsafe { Self::new(plan) }?;
        for rinfo in list_ptrs(scope_pg::relation_base(plan.fact.cast())?.1) {
            let clause = periods.plan_node(nodes::restrict_info_fields(rinfo)?.0);
            let is_or = |clause: NodeRef<'_>| {
                clause.cast::<BoolExpr>().is_some_and(|expr| expr.boolop() == BoolExprType::OR_EXPR)
            };
            if clause.is_some_and(is_or) {
                periods.query.arms = Some(periods.read(clause)?);
                periods.arms = raw(clause);
                break;
            }
        }
        Ok(periods)
    }

    /// `clause` is the `OR` that lists the periods.
    pub fn is_arms(&self, clause: *const PgNode) -> bool {
        !clause.is_null() && clause == self.arms
    }

    /// Takes `clause` as a time window. False when it is not one.
    pub fn bound(&mut self, plan: &CScopePlan, clause: Option<NodeRef<'a>>) -> Result<bool, SiftError> {
        if plan.layout.time_col == 0 {
            return Ok(false);
        }
        let clause = self.read(clause)?;
        self.query.shared.add(&mut self.exprs, &mut self.host, &self.scope, clause)
    }

    /// Takes `group` as the truncated time the query groups by. False when it is not one or the plan has one.
    pub fn time_group(&mut self, plan: &mut CScopePlan, group: Option<NodeRef<'a>>) -> Result<bool, SiftError> {
        if plan.layout.time_col == 0 || !plan.month_expr.is_null() {
            return Ok(false);
        }
        let expr = self.read(group)?;
        let Some(found) = self.scope.time_group(&self.exprs, expr) else {
            return Ok(false);
        };
        let shift = match found.shift {
            GroupShift::Constant(shift) => shift,
            GroupShift::None => Interval::default(),
            GroupShift::Period(by) => {
                self.query.shift = Some(by);
                Interval::default()
            }
        };
        plan.month_expr = raw(group).cast();
        let spec = &mut plan.spec;
        spec.by_month = true;
        spec.time_type = found.time_type.oid();
        spec.month_type = self.exprs.ty(expr).oid;
        spec.month_utc = found.utc;
        spec.month_zoned = found.zoned;
        spec.month_grain = found.grain;
        spec.month_shifted = found.shift != GroupShift::None;
        spec.shift_months = shift.months;
        spec.shift_days = shift.days;
        spec.shift_time = shift.micros;
        Ok(true)
    }

    /// The output column of `expr` when it labels the periods.
    pub fn label(&mut self, plan: &mut CScopePlan, expr: Option<NodeRef<'a>>) -> Result<Option<c_int>, SiftError> {
        let id = self.read(expr)?;
        let labels = &mut self.query.labels;
        let position = match labels.iter().position(|&label| label == id) {
            Some(position) => position,
            None if self.scope.label(&self.exprs, &mut self.host, id)?.is_none() => return Ok(None),
            None => {
                plan.period_exprs = u2p(lappend(p2u(plan.period_exprs), p2u(raw(expr)))?);
                labels.push(id);
                labels.len() - 1
            }
        };
        Ok(Some(scope_col_slot(KIND_PERIOD, position as c_int)))
    }

    /// Writes the windows, labels and shifts of all periods into the plan. False when the summary cannot answer them.
    pub fn finish(mut self, plan: &mut CScopePlan) -> Result<bool, SiftError> {
        if !plan.period_rel.is_null() {
            self.query.listed = Some(self.listed(plan)?);
        }
        let has_periods = self.query.listed.is_some() || self.query.arms.is_some() || !self.query.labels.is_empty();
        if has_periods && (!plan.leaf.is_null() || plan.ndim_rels > 0 || plan.layout.time_col == 0) {
            return Ok(false);
        }
        let Some(mut found) = self.query.plan(&mut self.exprs, &mut self.host, &self.scope)? else {
            return Ok(false);
        };
        if let Some(time_type) = found.time_type.or(self.query.shared.time_type) {
            plan.spec.time_type = time_type.oid();
        }
        if found.periods.is_empty() {
            let shared = core::mem::take(&mut self.query.shared);
            found.periods.push(Period { lo: shared.lo, hi: shared.hi, ..Period::default() });
        } else {
            self.write_periods(plan, &found.periods)?;
        }
        self.write_bounds(plan, &found.periods)?;
        Ok(true)
    }

    fn listed(&mut self, plan: &CScopePlan) -> Result<PeriodRows, SiftError> {
        let mut listed = PeriodRows::default();
        let period_rel = PlannedRel { root: plan.root, rel: plan.period_rel.cast() };
        for row in period_rel.const_rows()?.unwrap_or_default() {
            let row = row.into_iter().map(|value| self.read(self.plan_node(value)));
            listed.rows.push(row.collect::<Result<_, _>>()?);
        }
        let period_rel = scope_pg::relation_base(period_rel.rel)?.0 as i32;
        for rinfo in list_ptrs(scope_pg::relation_shape(plan.fact.cast())?.2) {
            let (clause, _, required, _) = nodes::restrict_info_fields(rinfo)?;
            if bms_is_member(period_rel, required)? {
                listed.conditions.push(self.read(self.plan_node(clause))?);
            }
        }
        Ok(listed)
    }

    fn write_periods(&mut self, plan: &mut CScopePlan, periods: &[Period]) -> Result<(), SiftError> {
        let mut labels = 0;
        for period in periods {
            labels = lappend(labels, self.nodes(&period.labels)?)?;
        }
        let memory = self.host.reader.memory();
        let spec = &mut plan.spec;
        spec.period_labels = u2p(labels);
        spec.nperiods = periods.len() as c_int;
        spec.nlabels = self.query.labels.len() as c_int;
        spec.grouped_const = true;
        if self.query.shift.is_some() {
            let shifts = periods.iter().map(|period| period.shift.unwrap_or_default());
            let shifts = shifts.map(|shift| PgInterval { time: shift.micros, day: shift.days, month: shift.months });
            spec.period_shift = memory.alloc_slice(&shifts.collect::<Vec<_>>())?.as_mut_ptr();
            spec.has_period_shift = true;
            spec.month_shifted = true;
        }
        Ok(())
    }

    fn write_bounds(&mut self, plan: &mut CScopePlan, periods: &[Period]) -> Result<(), SiftError> {
        let values = |bounds: fn(&Period) -> &[Bound]| -> Vec<ExprId> {
            periods.iter().flat_map(bounds).map(|bound| bound.value).collect()
        };
        plan.lo_exprs = u2p(self.nodes(&values(|period| &period.lo))?);
        plan.hi_exprs = u2p(self.nodes(&values(|period| &period.hi))?);
        let Some(Period { lo, hi, .. }) = periods.first() else {
            return Ok(());
        };
        let spec = &mut plan.spec;
        spec.nlo = lo.len() as c_int;
        spec.nhi = hi.len() as c_int;
        spec.ranged = !lo.is_empty() || !hi.is_empty();
        if spec.ranged {
            let strategies = lo.iter().chain(hi);
            let strategies =
                strategies.map(|bound| bound.cmp.strategy() | if bound.utc_only { BOUND_UTC_ONLY } else { 0 });
            let strategies = strategies.collect::<Vec<_>>();
            spec.bound_strat = self.host.reader.memory().alloc_slice(&strategies)?.as_mut_ptr();
        }
        Ok(())
    }

    /// A PostgreSQL list of the nodes of `exprs`.
    fn nodes(&mut self, exprs: &[ExprId]) -> Result<u64, SiftError> {
        let mut list = 0;
        for &expr in exprs {
            list = lappend(list, p2u(self.host.reader.node(&self.exprs, expr)?.as_ptr()))?;
        }
        Ok(list)
    }

    /// A node that the plan or its query holds.
    fn plan_node(&self, node: u64) -> Option<NodeRef<'a>> {
        // SAFETY: the caller of `new` answers for the plan and its query.
        unsafe { PgRef::from_raw(u2p(node)) }
    }

    fn read(&mut self, node: Option<NodeRef<'a>>) -> Result<ExprId, SiftError> {
        let node = node.ok_or_else(|| SiftError::invariant("no expression"))?;
        Ok(self.host.reader.read(&mut self.exprs, node)?)
    }
}

fn raw(node: Option<NodeRef<'_>>) -> *mut PgNode {
    node.map_or(ptr::null_mut(), |node| node.as_ptr().cast_mut().cast())
}

/// The output column of a period label that `Periods` found.
pub fn period_slot(plan: &CScopePlan, expr: *mut PgNode) -> Result<Option<c_int>, SiftError> {
    for (position, label) in list_ptrs(p2u(plan.period_exprs)).enumerate() {
        if expr_eq(u2p(label), expr)? {
            return Ok(Some(scope_col_slot(KIND_PERIOD, position as c_int)));
        }
    }
    Ok(None)
}

/// Both plans read the same windows and shift them alike.
pub fn same_windows(a: &CScopePlan, b: &CScopePlan) -> Result<bool, SiftError> {
    Ok((a.spec.nperiods, a.spec.nlo, a.spec.nhi) == (b.spec.nperiods, b.spec.nlo, b.spec.nhi)
        && a.spec.bounds() == b.spec.bounds()
        && a.spec.has_period_shift == b.spec.has_period_shift
        && a.spec.period_shifts() == b.spec.period_shifts()
        && expr_eq(a.lo_exprs.cast(), b.lo_exprs.cast())?
        && expr_eq(a.hi_exprs.cast(), b.hi_exprs.cast())?)
}

#[inline]
pub fn is_var_att(n: u64, varno: i32, attno: i16) -> Result<bool, SiftError> {
    let (t, bare) = strip_relabel(n)?;
    if t != 1 {
        return Ok(false);
    }
    let v = scope_pg::variable(bare, 0)?;
    Ok(v[0] as i32 == varno && v[1] as i16 == attno && v[2] == 0)
}
#[inline]
pub fn is_not_null(n: u64, varno: i32, attno: i16) -> Result<bool, SiftError> {
    if tag(n)? != 6 {
        return Ok(false);
    }
    let nt = nodes::nulltest_arg_fields(n)?;
    Ok(nt.1 == 1 && nt.2 == 0 && is_var_att(nt.0, varno, attno)?)
}
#[inline]
pub fn is_int_eq_op(op: u64) -> Result<bool, SiftError> {
    let o = nodes::op_expr_fields(op)?;
    if list_len(o.0)? != 2 {
        return Ok(false);
    }
    let l = list_first(o.0)?;
    let r = list_nth(o.0, 1)?;
    let lt = expr_type_mod_coll(l)?.0;
    let rt = expr_type_mod_coll(r)?.0;
    Ok(is_int_type(lt) && is_int_type(rt) && nodes::operator_strategy(o.1, 1976)? == 3)
}
pub fn is_int_type(t: u32) -> bool {
    t == 20 || t == 21 || t == 23
}
pub fn eval_const_node(expr: u64, like: u64) -> Result<u64, SiftError> {
    Ok(cat::eval_const(crate::pg::node_ptr(expr), like)?)
}
