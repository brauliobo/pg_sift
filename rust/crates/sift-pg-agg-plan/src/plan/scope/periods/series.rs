//! Relations of the query that list times, and the times a plan answers.

use super::rows::{BARRIERS, CTE, ConstRows, PlannedRel, SUBQUERY, constant};
use crate::plan::abi::scope::ScopePlan;
use crate::plan::pb::cost::cte_root_rs;
use crate::plan::query_reader::{NodeReader, NodeRef};
use crate::plan::scope::keys_cube::{QUERY_HAS_SET_RETURNING, selects_only};
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::nodes;
use crate::plan::scope::pg_leaf::{bms_members, list_nth, list_ptrs, p2u, rel_at, u2p};
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostPlannerInfo;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_sys::pg::{FuncExpr, RelabelType};
use sift_plan_ir::query::{ExprId, ExprType, Exprs, Facts, Interval, Value};
use sift_scope_plan::periods::{Cmp, MAX_LISTED, TimeType, month_series, time_groups};
use sift_scope_plan::window::{BOUND_UTC_ONLY, FN_DATE_TIMESTAMP, FN_GENERATE_SERIES_TIMESTAMP};

impl PlannedRel {
    /// The rows of a relation that lists constants, or a series of months for each row of such a relation.
    pub fn listed_rows(self) -> Result<Option<ConstRows>, SiftError> {
        let rows = self.const_rows()?;
        let rows = if rows.is_some() { rows } else { self.series_rows()? };
        Ok(rows.filter(|rows| rows.len() <= MAX_LISTED))
    }

    /// `SELECT <expressions, one of them a series of months> FROM <relation that lists rows>`.
    fn series_rows(self) -> Result<Option<ConstRows>, SiftError> {
        let rte = self.range_entry()?;
        let (flags, ..) = scope_pg::range_entry(rte)?;
        if flags & BARRIERS != 0 {
            return Ok(None);
        }
        let subroot: *mut HostPlannerInfo = match flags & 0xF {
            SUBQUERY => u2p(scope_pg::relation_size(self.rel)?[3]),
            // SAFETY: the planner state and its range table entry are live.
            CTE => unsafe { cte_root_rs(PgRef::from_raw(self.root), PgRef::from_raw(rte.cast())) }
                .map_or(core::ptr::null_mut(), PgRef::as_ptr),
            _ => return Ok(None),
        };
        if subroot.is_null() {
            return Ok(None);
        }
        let (query, rels, ..) = scope_pg::planner_query(subroot.cast())?;
        if !selects_only(query, QUERY_HAS_SET_RETURNING)?
            || nodes::volatile(query)? != 0
            || nodes::query_reads_rls(query)? != 0
        {
            return Ok(None);
        }
        let mut sources = Vec::new();
        for rti in bms_members(p2u(rels)) {
            let source = rel_at(subroot.cast(), rti)?;
            if !source.is_null() {
                sources.push((rti as u32, source));
            }
        }
        let &[(rti, source)] = sources.as_slice() else {
            return Ok(None);
        };
        let Some(rows) = (PlannedRel { root: subroot, rel: source }).listed_rows()? else {
            return Ok(None);
        };
        let mut lister = Lister::new(rti);
        let mut targets = Vec::new();
        for target in list_ptrs(scope_pg::query_shape(query)?[3]) {
            let (expr, resjunk) = nodes::target_entry_fields(target)?;
            if resjunk == 0 {
                targets.push(lister.target(expr)?);
            }
        }
        if targets.iter().filter(|target| matches!(target, Target::Series(..))).count() > 1 {
            return Ok(None);
        }
        let mut listed = ConstRows::new();
        for row in rows {
            let row = row.into_iter().map(|value| lister.read(value)).collect::<Result<Vec<_>, _>>()?;
            let Some(rows) = lister.rows(&targets, &row)? else {
                return Ok(None);
            };
            listed.extend(rows);
            if listed.len() > MAX_LISTED {
                return Ok(None);
            }
        }
        Ok((!targets.is_empty() && !listed.is_empty()).then_some(listed))
    }
}

/// The time groups of one period of `plan`, as constants of the type the query groups by.
pub fn period_groups(plan: &ScopePlan<'_>, period: usize) -> Result<Option<Vec<u64>>, SiftError> {
    let spec = &plan.spec;
    let to = TimeType::from_oid(spec.month_type).filter(|&to| to != TimeType::TimestampTz);
    let Some(to) = to.filter(|_| spec.by_month && spec.ranged) else {
        return Ok(None);
    };
    let (lower, upper) = spec.bounds();
    let mut bounds = Vec::with_capacity(lower.len() + upper.len());
    for (exprs, strategies) in [(plan.lo_exprs, lower), (plan.hi_exprs, upper)] {
        for (i, &strategy) in strategies.iter().enumerate() {
            let Some(value) = constant(list_nth(p2u(exprs), (period * strategies.len() + i) as c_int)?)? else {
                return Ok(None);
            };
            let [is_null, oid, value, _] = scope_pg::constant(value, 0)?;
            let cmp = Cmp::from_strategy(strategy & !BOUND_UTC_ONLY);
            match (is_null, cmp, TimeType::from_oid(oid as u32)) {
                (0, Some(cmp), Some(TimeType::Date)) => bounds.push((cmp, TimeType::Date, i64::from(value as i32))),
                (0, Some(cmp), Some(TimeType::Timestamp)) => bounds.push((cmp, TimeType::Timestamp, value as i64)),
                _ => return Ok(None),
            }
        }
    }
    let shift = if spec.has_period_shift {
        let Some(shift) = spec.period_shifts().get(period) else {
            return Ok(None);
        };
        Interval { months: shift.month, days: shift.day, micros: shift.time }
    } else if spec.month_shifted {
        Interval { months: spec.shift_months, days: spec.shift_days, micros: spec.shift_time }
    } else {
        Interval::default()
    };
    let Some(times) = time_groups(&bounds, spec.month_grain, shift, to) else {
        return Ok(None);
    };
    let mut lister = Lister::new(0);
    times.into_iter().map(|time| lister.time(time, to)).collect::<Result<_, _>>().map(Some)
}

enum Target {
    Value(ExprId),
    Series([ExprId; 3], TimeType),
}

/// Evaluates the output of a query for the constant rows of its only relation, `rel`.
struct Lister<'a> {
    exprs: Exprs,
    reader: NodeReader<'a>,
    rel: u32,
}

impl<'a> Lister<'a> {
    fn new(rel: u32) -> Self {
        // SAFETY: values are made in the memory context that is current now, which planning uses for its nodes.
        let reader = NodeReader::new(unsafe { McxtRef::from_raw(ptr::null_mut()) });
        Self { exprs: Exprs::default(), reader, rel }
    }

    fn address(&mut self, expr: ExprId) -> Result<u64, SiftError> {
        Ok(p2u(self.reader.node(&self.exprs, expr)?.as_ptr()))
    }

    fn time(&mut self, time: i64, ty: TimeType) -> Result<u64, SiftError> {
        let time = self.exprs.constant(Value::Word(time), ExprType { oid: ty.oid(), typmod: -1, collation: 0 });
        self.address(time)
    }

    fn node(expr: u64) -> Result<NodeRef<'a>, SiftError> {
        // SAFETY: the query and its constants live as long as the planning that `'a` stands for.
        unsafe { PgRef::from_raw(u2p(expr)) }.ok_or_else(|| SiftError::invariant("no expression"))
    }

    fn read(&mut self, expr: u64) -> Result<ExprId, SiftError> {
        Ok(self.reader.read(&mut self.exprs, Self::node(expr)?)?)
    }

    fn target(&mut self, expr: u64) -> Result<Target, SiftError> {
        let strip = |mut node: NodeRef<'a>| {
            while let Some(arg) = node.cast::<RelabelType>().and_then(|relabel| relabel.arg()) {
                node = arg;
            }
            node
        };
        let call = strip(Self::node(expr)?).cast::<FuncExpr>();
        let (call, to) = match call {
            Some(call) if call.funcid() == FN_DATE_TIMESTAMP => {
                (call.args().iter().flatten().next().and_then(|arg| strip(arg).cast::<FuncExpr>()), TimeType::Date)
            }
            call => (call, TimeType::Timestamp),
        };
        if let Some(call) = call.filter(|call| call.funcid() == FN_GENERATE_SERIES_TIMESTAMP) {
            let args = call.args().iter().flatten().map(|arg| self.reader.read(&mut self.exprs, arg));
            if let Ok(args) = args.collect::<Result<Vec<_>, _>>()?.try_into() {
                return Ok(Target::Series(args, to));
            }
        }
        Ok(Target::Value(self.read(expr)?))
    }

    /// The output rows for `row`. `None` when planning cannot know a value.
    fn rows(&mut self, targets: &[Target], row: &[ExprId]) -> Result<Option<ConstRows>, SiftError> {
        let mut values = Vec::with_capacity(targets.len());
        let mut series = None;
        for target in targets {
            let value = match target {
                Target::Value(expr) => self.value(*expr, row)?,
                Target::Series(args, to) => {
                    let mut known = *args;
                    for arg in &mut known {
                        let Some(value) = self.value(*arg, row)? else {
                            return Ok(None);
                        };
                        *arg = value;
                    }
                    let Some(times) = month_series(&self.exprs, known, *to) else {
                        return Ok(None);
                    };
                    series = Some((values.len(), times, *to));
                    known.first().copied()
                }
            };
            let Some(value) = value else {
                return Ok(None);
            };
            values.push(self.address(value)?);
        }
        let Some((position, times, to)) = series else {
            return Ok(Some(vec![values]));
        };
        let mut rows = ConstRows::with_capacity(times.len());
        for time in times {
            if let Some(value) = values.get_mut(position) {
                *value = self.time(time, to)?;
            }
            rows.push(values.clone());
        }
        Ok(Some(rows))
    }

    fn value(&mut self, expr: ExprId, row: &[ExprId]) -> Result<Option<ExprId>, SiftError> {
        let rel = self.rel;
        let expr = self.exprs.replace(expr, &mut |exprs, id| {
            let column = exprs.as_column(id).filter(|column| column.rel == rel)?;
            row.get(usize::try_from(column.att).ok()?.checked_sub(1)?).copied()
        });
        let unknown = Facts::VOLATILE | Facts::SUBPLAN | Facts::PARAM | Facts::RETURNS_SET;
        if self.exprs.facts(expr).has_any(unknown) || !self.exprs.rels(expr).is_empty() {
            return Ok(None);
        }
        Ok(self.reader.fold(&mut self.exprs, expr)?)
    }
}
