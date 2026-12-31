//! Compiles the periods of a query into one time window and one row of labels per period.

use sift_plan_ir::query::{BoolOp, ExprId, Exprs, Interval, Kind, Value};

use super::bound::{Bound, TimeBounds};
use super::label::{PeriodLabel, Scope, conjuncts, constant_type, extend_parts};
use super::span::{Bounds, Span, Window};
use super::time::TimeType;
use super::{Cmp, PlanHost};
use sift_abi::pg::{INT4OID, INTERVALOID, JSONBOID};

/// The relation that lists the periods.
#[derive(Clone, Default, Debug)]
pub struct PeriodRows {
    /// Its rows, all constants.
    pub rows: Vec<Box<[ExprId]>>,
    /// The conditions that join it to the summarized table.
    pub conditions: Vec<ExprId>,
}

/// A period column the grouped month is shifted by.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct PeriodShift {
    pub position: usize,
    pub negated: bool,
}

#[derive(Clone, Default, Debug)]
pub struct PeriodQuery {
    pub listed: Option<PeriodRows>,
    /// An `OR` of time windows on the summarized table.
    pub arms: Option<ExprId>,
    /// The grouping expressions that label a period.
    pub labels: Vec<ExprId>,
    /// Time bounds that hold for every period.
    pub shared: TimeBounds,
    pub shift: Option<PeriodShift>,
}

#[derive(Clone, Default, Eq, PartialEq, Debug)]
pub struct Period {
    pub lo: Vec<Bound>,
    pub hi: Vec<Bound>,
    pub labels: Vec<ExprId>,
    pub shift: Option<Interval>,
}

/// The periods of a query. The bounds of all periods have the same comparisons, in the same order.
#[derive(Clone, Default, Eq, PartialEq, Debug)]
pub struct PeriodPlan {
    pub time_type: Option<TimeType>,
    pub periods: Vec<Period>,
}

/// A period before its labels split it.
struct Listed {
    row: Box<[ExprId]>,
    bounds: TimeBounds,
    span: Known,
}

/// What planning knows about a window.
#[derive(Copy, Clone)]
enum Known {
    Bounds(Bounds),
    /// A bound is NULL.
    Empty,
    /// A bound is not a constant of the column's type.
    Nothing,
}

impl PeriodQuery {
    /// `None` when the summary cannot answer the periods. A query without periods gives a plan without periods.
    pub fn plan<H: PlanHost>(
        &self,
        exprs: &mut Exprs,
        host: &mut H,
        scope: &Scope,
    ) -> Result<Option<PeriodPlan>, H::Error> {
        if self.listed.is_none() && self.arms.is_none() && self.labels.is_empty() {
            return Ok(self.shift.is_none().then(PeriodPlan::default));
        }
        let mut labels = Vec::with_capacity(self.labels.len());
        for &expr in &self.labels {
            let Some(label) = scope.label(exprs, host, expr)? else {
                return Ok(None);
            };
            labels.push((label, exprs.ty(expr).oid));
        }
        let split = labels.iter().any(|(label, _)| !matches!(label, PeriodLabel::Column(_)));
        let Some((time_type, listed)) = self.listed_periods(exprs, host, scope, split)? else {
            return Ok(None);
        };
        let mut periods = Vec::new();
        for period in listed {
            let Some(parts) = self.split_period(exprs, host, scope, &labels, split, time_type, period)? else {
                return Ok(None);
            };
            periods.extend(parts);
        }
        if periods.is_empty() || repeats_labels(exprs, host, &periods)? {
            return Ok(None);
        }
        Ok(Some(PeriodPlan { time_type: Some(time_type), periods }))
    }

    /// The periods as the query lists them.
    fn listed_periods<H: PlanHost>(
        &self,
        exprs: &mut Exprs,
        host: &mut H,
        scope: &Scope,
        split: bool,
    ) -> Result<Option<(TimeType, Vec<Listed>)>, H::Error> {
        if self.listed.is_none() && self.arms.is_none() {
            return Ok(self.single_period(exprs));
        }
        if self.labels.is_empty() {
            return Ok(None);
        }
        let conditions: Vec<(Box<[ExprId]>, Vec<ExprId>)> = match (&self.listed, self.arms) {
            (Some(listed), _) => {
                listed.rows.iter().map(|row| (row.clone(), listed.conditions_for(exprs, scope, row))).collect()
            }
            (None, Some(arms)) => arm_conditions(exprs, arms).into_iter().map(|arm| (Box::default(), arm)).collect(),
            (None, None) => Vec::new(),
        };
        let mut listed: Vec<Listed> = Vec::with_capacity(conditions.len());
        for (row, conditions) in conditions {
            let Some(bounds) = TimeBounds::of_all(exprs, host, scope, &conditions)? else {
                return Ok(None);
            };
            let span = bounds.known(exprs);
            let usable = match span {
                Known::Bounds(_) => true,
                Known::Empty => self.arms.is_none(),
                Known::Nothing => self.arms.is_none() && !split,
            };
            let same = listed.first().is_none_or(|first| first.bounds.same_comparisons(&bounds));
            if !usable || !same || (split && bounds.utc_only()) {
                return Ok(None);
            }
            listed.push(Listed { row, bounds, span });
        }
        let Some(time_type) = listed.first().and_then(|first| first.bounds.time_type) else {
            return Ok(None);
        };
        let ok = match (&self.listed, self.arms) {
            (None, Some(_)) => are_disjoint(&listed),
            (Some(_), Some(arms)) => self.arms_cover(exprs, host, scope, arms, time_type, &listed)?,
            _ => true,
        };
        Ok(ok.then_some((time_type, listed)))
    }

    /// The one period of a query that only labels parts of its window.
    fn single_period(&self, exprs: &Exprs) -> Option<(TimeType, Vec<Listed>)> {
        let time_type = self.shared.time_type?;
        let span = self.shared.known(exprs);
        let usable = matches!(span, Known::Bounds(bounds) if matches!(bounds.window(time_type), Some(Window::Span(_))));
        let bounds = TimeBounds { time_type: Some(time_type), ..TimeBounds::default() };
        (usable && self.shift.is_none() && !self.shared.utc_only())
            .then(|| (time_type, vec![Listed { row: Box::default(), bounds, span }]))
    }

    /// Every listed period lies in one arm of the `OR`, so the `OR` drops no row of it.
    fn arms_cover<H: PlanHost>(
        &self,
        exprs: &mut Exprs,
        host: &mut H,
        scope: &Scope,
        arms: ExprId,
        time_type: TimeType,
        listed: &[Listed],
    ) -> Result<bool, H::Error> {
        let mut spans: Vec<Span> = Vec::new();
        for conditions in arm_conditions(exprs, arms) {
            let Some(bounds) = TimeBounds::of_all(exprs, host, scope, &conditions)? else {
                return Ok(false);
            };
            let Some(span) = bounds.known(exprs).span(time_type) else {
                return Ok(false);
            };
            if bounds.time_type != Some(time_type) || bounds.utc_only() {
                return Ok(false);
            }
            spans.push(span);
        }
        let covered = |period: &Listed| {
            !period.bounds.utc_only()
                && period.span.span(time_type).is_some_and(|span| spans.iter().any(|arm| arm.contains(&span)))
        };
        Ok(listed.iter().all(covered))
    }

    fn split_period<H: PlanHost>(
        &self,
        exprs: &mut Exprs,
        host: &mut H,
        scope: &Scope,
        labels: &[(PeriodLabel, u32)],
        split: bool,
        time_type: TimeType,
        period: Listed,
    ) -> Result<Option<Vec<Period>>, H::Error> {
        let Listed { row, bounds, span } = period;
        let shift = match self.shift {
            Some(shift) => match shift.of_row(exprs, &row) {
                Some(shift) => Some(shift),
                None => return Ok(None),
            },
            None => None,
        };
        let window = match span {
            _ if !split => Window::Empty,
            Known::Bounds(bounds) => match bounds.window(time_type) {
                Some(window) => window,
                None => return Ok(None),
            },
            Known::Empty | Known::Nothing => Window::Empty,
        };
        let mut parts = vec![(window, Vec::with_capacity(labels.len()))];
        for (label, ty) in labels {
            let Some(next) =
                extend_parts(parts, |window| label.split(exprs, host, scope, &row, window, time_type, *ty))?
            else {
                return Ok(None);
            };
            parts = next;
        }
        let shared = if split && self.listed.is_none() && self.arms.is_none() { None } else { Some(&self.shared) };
        let period = |(window, labels): (Window, Vec<ExprId>)| {
            let (lo, hi) =
                if split { window_bounds(exprs, window, time_type) } else { (bounds.lo.clone(), bounds.hi.clone()) };
            let with = |shared: Option<&Vec<Bound>>, own: Vec<Bound>| {
                shared.into_iter().flatten().copied().chain(own).collect()
            };
            Period { lo: with(shared.map(|s| &s.lo), lo), hi: with(shared.map(|s| &s.hi), hi), labels, shift }
        };
        Ok(Some(parts.into_iter().map(period).collect()))
    }
}

impl PeriodRows {
    /// The join conditions with the period columns replaced by the values of `row`.
    fn conditions_for(&self, exprs: &mut Exprs, scope: &Scope, row: &[ExprId]) -> Vec<ExprId> {
        let mut value = |exprs: &Exprs, id| row.get(scope.period_position(exprs, id)?).copied();
        self.conditions.iter().map(|&condition| exprs.replace(condition, &mut value)).collect()
    }
}

impl PeriodShift {
    fn of_row(self, exprs: &Exprs, row: &[ExprId]) -> Option<Interval> {
        let by = *row.get(self.position)?;
        let shift = match (exprs.ty(by).oid, exprs.as_const(by)?) {
            (INTERVALOID, Value::Bytes(bytes)) => Interval::from_bytes(bytes)?,
            (INT4OID, &Value::Word(days)) => Interval { days: i32::try_from(days).ok()?, ..Interval::default() },
            _ => return None,
        };
        if self.negated { shift.negated() } else { Some(shift) }
    }
}

impl TimeBounds {
    fn known(&self, exprs: &Exprs) -> Known {
        let mut bounds = Bounds::default();
        for bound in self.lo.iter().chain(&self.hi) {
            let same_type = self.time_type.is_some_and(|ty| exprs.ty(bound.value).oid == ty.oid());
            match exprs.as_const(bound.value) {
                Some(Value::Null) if same_type => return Known::Empty,
                Some(&Value::Word(value)) if same_type => match bound.cmp {
                    Cmp::Greater | Cmp::GreaterEqual => bounds.tighten_lo(value, bound.cmp == Cmp::Greater),
                    _ => bounds.tighten_hi(value, bound.cmp == Cmp::Less),
                },
                _ => return Known::Nothing,
            }
        }
        Known::Bounds(bounds)
    }

    fn utc_only(&self) -> bool {
        self.lo.iter().chain(&self.hi).any(|bound| bound.utc_only)
    }

    fn same_comparisons(&self, other: &Self) -> bool {
        let same =
            |a: &[Bound], b: &[Bound]| a.iter().map(|b| (b.cmp, b.utc_only)).eq(b.iter().map(|b| (b.cmp, b.utc_only)));
        same(&self.lo, &other.lo) && same(&self.hi, &other.hi)
    }
}

impl Known {
    fn span(self, ty: TimeType) -> Option<Span> {
        match self {
            Self::Bounds(bounds) => match bounds.window(ty)? {
                Window::Span(span) => Some(span),
                Window::Empty => None,
            },
            Self::Empty | Self::Nothing => None,
        }
    }
}

fn arm_conditions(exprs: &Exprs, arms: ExprId) -> Vec<Vec<ExprId>> {
    match exprs.kind(arms) {
        Kind::Bool(BoolOp::Or, arms) => arms.iter().map(|arm| conjuncts(exprs, arm).to_vec()).collect(),
        _ => vec![conjuncts(exprs, &arms).to_vec()],
    }
}

fn are_disjoint(listed: &[Listed]) -> bool {
    let bounds = |period: &Listed| match period.span {
        Known::Bounds(bounds) => Some(bounds),
        Known::Empty | Known::Nothing => None,
    };
    listed.iter().enumerate().all(|(i, a)| {
        listed.iter().take(i).all(|b| match (bounds(a), bounds(b)) {
            (Some(a), Some(b)) => a.is_before(&b) || b.is_before(&a),
            _ => false,
        })
    })
}

/// The window as one `>=` and one `<=` bound. NULL bounds make it empty and infinite ones leave it open.
fn window_bounds(exprs: &mut Exprs, window: Window, ty: TimeType) -> (Vec<Bound>, Vec<Bound>) {
    let (begin, end) = ty.infinities();
    let (lo, hi) = match window {
        Window::Empty => (Value::Null, Value::Null),
        Window::Span(span) => (Value::Word(span.lo.unwrap_or(begin)), Value::Word(span.hi.unwrap_or(end))),
    };
    let mut bound =
        |value, cmp| vec![Bound { value: exprs.constant(value, constant_type(ty.oid())), cmp, utc_only: false }];
    (bound(lo, Cmp::GreaterEqual), bound(hi, Cmp::LessEqual))
}

/// Two periods with the same labels would be one group of the query.
fn repeats_labels<H: PlanHost>(exprs: &Exprs, host: &mut H, periods: &[Period]) -> Result<bool, H::Error> {
    for (i, a) in periods.iter().enumerate() {
        for b in periods.iter().take(i) {
            if same_labels(exprs, host, &a.labels, &b.labels)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn same_labels<H: PlanHost>(exprs: &Exprs, host: &mut H, a: &[ExprId], b: &[ExprId]) -> Result<bool, H::Error> {
    for (&a, &b) in a.iter().zip(b) {
        let ty = exprs.ty(a).oid;
        let same = ty == exprs.ty(b).oid
            && match (exprs.as_const(a), exprs.as_const(b)) {
                (Some(Value::Bytes(a)), Some(Value::Bytes(b))) if ty == JSONBOID => host.jsonb_equal(a, b)?,
                (a, b) => a == b,
            };
        if !same {
            return Ok(false);
        }
    }
    Ok(true)
}
