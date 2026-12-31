//! Period labels: `CASE` expressions over the time column that hold one value in each part of a period.

use sift_abi::pg::{
    BOOLOID, BPCHAROID, DATEOID, INT2OID, INT4OID, INT8OID, INTERVALOID, JSONBOID, JSONOID, NAMEOID, NUMERICOID,
    TEXTOID, UUIDOID, VARCHAROID,
};
use sift_host::pg_consts::UNKNOWNOID;
use sift_host::pg_consts_shared::F_TIMESTAMP_DATE;
use sift_plan_ir::query::{
    BoolOp, Call, CallForm, CastForm, Column, ExprId, ExprType, Exprs, Facts, Interval, Kind, Value,
};

use super::span::{Bounds, Span, Window, split_by_arms};
use super::time::{TimeType, date_literal, shift_time};
use super::{Cmp, PlanHost};
use crate::window::{
    FN_DATE_MI_INTERVAL, FN_DATE_PL_INTERVAL, FN_DATE_TIMESTAMP, FN_INTERVAL_PL_DATE, FN_INTERVAL_PL_TIMESTAMP,
    FN_TIMESTAMP_MI_INTERVAL, FN_TIMESTAMP_PL_INTERVAL,
};

const FN_JSONB_BUILD_OBJECT: [u32; 2] = [3273, 3274];
const CSTRINGOID: u32 = 2275;

/// The time column of the summarized table and the relation that lists the periods.
#[derive(Copy, Clone, Debug)]
pub struct Scope {
    pub time: Column,
    pub periods: Option<u32>,
}

/// One value of a label for each part of a period.
pub(super) type Parts = Vec<(Window, ExprId)>;

#[derive(Clone, Eq, PartialEq, Debug)]
enum ShiftBy {
    Column(usize),
    Constant(ExprId),
}

#[derive(Clone, Eq, PartialEq, Debug)]
struct Shift {
    by: ShiftBy,
    negated: bool,
}

/// `CASE WHEN <time window> THEN <constant> ... ELSE <constant> END`, cast from text to date and shifted by an
/// interval where the query does so.
#[derive(Clone, Eq, PartialEq, Debug)]
pub struct CaseLabel {
    expr: ExprId,
    time_type: TimeType,
    case_type: ExprType,
    arms: Vec<Window>,
    results: Vec<ExprId>,
    default: Option<ExprId>,
    from_text: bool,
    shift: Option<Shift>,
}

#[derive(Clone, Eq, PartialEq, Debug)]
pub enum PeriodLabel {
    /// A column of the period list, by position.
    Column(usize),
    Case(CaseLabel),
    /// An immutable expression of `CASE` labels and period columns.
    Derived(ExprId, Vec<CaseLabel>),
}

impl Scope {
    pub(super) fn is_time(&self, exprs: &Exprs, expr: ExprId) -> bool {
        exprs.as_column(expr) == Some(self.time)
    }

    /// Position of a period column that can label a period.
    pub fn period_column(&self, exprs: &Exprs, expr: ExprId) -> Option<usize> {
        self.period_position(exprs, expr).filter(|_| is_label_type(exprs, expr))
    }

    pub(super) fn period_position(&self, exprs: &Exprs, expr: ExprId) -> Option<usize> {
        let column = exprs.as_column(expr).filter(|column| Some(column.rel) == self.periods)?;
        usize::try_from(column.att).ok()?.checked_sub(1)
    }

    /// Reads `expr` as a period label, `None` when it is not one.
    pub fn label<H: PlanHost>(
        &self,
        exprs: &Exprs,
        host: &mut H,
        expr: ExprId,
    ) -> Result<Option<PeriodLabel>, H::Error> {
        if let Some(position) = self.period_column(exprs, expr) {
            return Ok(Some(PeriodLabel::Column(position)));
        }
        if let Some(case) = self.case_label(exprs, host, expr, is_label_type)? {
            return Ok(Some(PeriodLabel::Case(case)));
        }
        self.derived_label(exprs, host, expr)
    }

    fn case_label<H: PlanHost>(
        &self,
        exprs: &Exprs,
        host: &mut H,
        expr: ExprId,
        type_ok: fn(&Exprs, ExprId) -> bool,
    ) -> Result<Option<CaseLabel>, H::Error> {
        if !type_ok(exprs, expr) {
            return Ok(None);
        }
        let inner = exprs.strip_relabel(expr);
        if let Some((case, from_text)) = strip_date_cast(exprs, inner) {
            return self.case_arms(exprs, host, expr, case, from_text, type_ok);
        }
        let Some((arg, shift)) = self.shifted(exprs, inner) else {
            return Ok(None);
        };
        let Some((case, from_text)) = strip_date_cast(exprs, strip_call(exprs, arg, F_TIMESTAMP_DATE)) else {
            return Ok(None);
        };
        let plain_time = |oid| matches!(TimeType::from_oid(oid), Some(TimeType::Date | TimeType::Timestamp));
        if !plain_time(exprs.ty(expr).oid) || !(from_text || plain_time(exprs.ty(case).oid)) {
            return Ok(None);
        }
        let label = self.case_arms(exprs, host, expr, case, from_text, is_label_type)?;
        Ok(label.map(|label| CaseLabel { shift: Some(shift), ..label }))
    }

    /// `arg + interval`, `arg - interval` or `interval + arg`, where the interval is a constant or a period column.
    fn shifted(&self, exprs: &Exprs, expr: ExprId) -> Option<(ExprId, Shift)> {
        self.periods?;
        let call =
            exprs.as_call(strip_call(exprs, expr, FN_DATE_TIMESTAMP)).filter(|c| c.form == CallForm::Operator)?;
        let &[left, right] = &*call.args else {
            return None;
        };
        let (arg, by, negated) = match call.function {
            FN_DATE_PL_INTERVAL | FN_TIMESTAMP_PL_INTERVAL => (left, right, false),
            FN_DATE_MI_INTERVAL | FN_TIMESTAMP_MI_INTERVAL => (left, right, true),
            FN_INTERVAL_PL_DATE | FN_INTERVAL_PL_TIMESTAMP => (right, left, false),
            _ => return None,
        };
        let by = exprs.strip_relabel(by);
        if exprs.ty(by).oid != INTERVALOID {
            return None;
        }
        let by = match exprs.kind(by) {
            Kind::Const(_) => ShiftBy::Constant(by),
            _ => ShiftBy::Column(self.period_position(exprs, by)?),
        };
        Some((exprs.strip_relabel(arg), Shift { by, negated }))
    }

    fn case_arms<H: PlanHost>(
        &self,
        exprs: &Exprs,
        host: &mut H,
        expr: ExprId,
        case: ExprId,
        from_text: bool,
        type_ok: fn(&Exprs, ExprId) -> bool,
    ) -> Result<Option<CaseLabel>, H::Error> {
        let Kind::Case { arg: None, whens, default } = exprs.kind(case) else {
            return Ok(None);
        };
        let type_ok = if from_text { is_deterministic_text(exprs, case) } else { type_ok(exprs, case) };
        let result = |id| {
            let id = exprs.strip_relabel(id);
            let usable = if from_text { text_to_date(exprs, id).is_some() } else { exprs.as_const(id).is_some() };
            usable.then_some(id)
        };
        let default_result = default.map(result);
        if !type_ok || default_result == Some(None) {
            return Ok(None);
        }
        let (mut arms, mut results, mut time_type) = (Vec::new(), Vec::new(), None);
        for &(when, then) in whens {
            let Some(result) = result(then) else {
                return Ok(None);
            };
            let Some((ty, window)) = self.arm_window(exprs, host, when)? else {
                return Ok(None);
            };
            if *time_type.get_or_insert(ty) != ty {
                return Ok(None);
            }
            arms.push(window);
            results.push(result);
        }
        Ok(time_type.map(|time_type| CaseLabel {
            expr,
            time_type,
            case_type: exprs.ty(case),
            arms,
            results,
            default: default_result.flatten(),
            from_text,
            shift: None,
        }))
    }

    fn arm_window<H: PlanHost>(
        &self,
        exprs: &Exprs,
        host: &mut H,
        when: ExprId,
    ) -> Result<Option<(TimeType, Window)>, H::Error> {
        let tests = conjuncts(exprs, &when);
        let mut bounds = Bounds::default();
        let mut time_type = None;
        for &test in tests {
            let Some((ty, cmp, value)) = self.time_test(exprs, host, test)? else {
                return Ok(None);
            };
            if *time_type.get_or_insert(ty) != ty {
                return Ok(None);
            }
            match cmp {
                Cmp::Greater | Cmp::GreaterEqual => bounds.tighten_lo(value, cmp == Cmp::Greater),
                Cmp::Less | Cmp::LessEqual => bounds.tighten_hi(value, cmp == Cmp::Less),
                Cmp::Equal => return Ok(None),
            }
        }
        Ok(time_type.and_then(|ty| Some((ty, bounds.window(ty)?))))
    }

    /// `time <cmp> constant` with a finite constant of the column's type.
    fn time_test<H: PlanHost>(
        &self,
        exprs: &Exprs,
        host: &mut H,
        test: ExprId,
    ) -> Result<Option<(TimeType, Cmp, i64)>, H::Error> {
        let Some(Call { form: CallForm::Operator, operator, args, .. }) = exprs.as_call(test) else {
            return Ok(None);
        };
        let &[left, right] = &**args else {
            return Ok(None);
        };
        let (mut left, mut right) = (exprs.strip_relabel(left), exprs.strip_relabel(right));
        let mut operator = Some(*operator);
        if !self.is_time(exprs, left) {
            core::mem::swap(&mut left, &mut right);
            operator = operator.map_or(Ok(None), |operator| host.commutator(operator))?;
        }
        let ty = exprs.ty(left).oid;
        let (Some(operator), Some(time_type), Some(&Value::Word(value))) =
            (operator, TimeType::from_oid(ty), exprs.as_const(right))
        else {
            return Ok(None);
        };
        if !self.is_time(exprs, left) || exprs.ty(right).oid != ty || !time_type.is_finite(value) {
            return Ok(None);
        }
        Ok(host.comparison(operator, ty)?.map(|cmp| (time_type, cmp, value)))
    }

    fn derived_label<H: PlanHost>(
        &self,
        exprs: &Exprs,
        host: &mut H,
        expr: ExprId,
    ) -> Result<Option<PeriodLabel>, H::Error> {
        let shape_ok = match exprs.kind(expr) {
            Kind::Case { .. } | Kind::Coalesce(_) | Kind::Relabel(_) | Kind::IoCast(..) => true,
            Kind::Call(call) => matches!(call.form, CallForm::Function | CallForm::Operator),
            _ => false,
        };
        if !shape_ok
            || exprs.ty(expr).oid != JSONBOID
            || exprs.facts(expr).has_any(Facts::RETURNS_SET)
            || may_raise(exprs, host, expr)?
        {
            return Ok(None);
        }
        let mut cases = Vec::new();
        let ok = self.collect_cases(exprs, host, expr, &mut cases)? && !cases.is_empty();
        Ok(ok.then_some(PeriodLabel::Derived(expr, cases)))
    }

    /// Collects the `CASE` labels below `expr`. False when anything else depends on more than the period or the session.
    fn collect_cases<H: PlanHost>(
        &self,
        exprs: &Exprs,
        host: &mut H,
        expr: ExprId,
        cases: &mut Vec<CaseLabel>,
    ) -> Result<bool, H::Error> {
        if !is_deterministic(exprs, expr) {
            return Ok(false);
        }
        if let Some(case) = self.case_label(exprs, host, expr, is_deterministic)? {
            if cases.iter().all(|known| known.expr != case.expr) {
                cases.push(case);
            }
            return Ok(true);
        }
        let arg_type = |id: ExprId| exprs.ty(id).oid;
        let node_ok = match exprs.kind(expr) {
            Kind::Var { .. } => self.period_column(exprs, expr).is_some(),
            Kind::Const(_)
            | Kind::CaseArg
            | Kind::Case { .. }
            | Kind::Bool(..)
            | Kind::NullTest { .. }
            | Kind::BoolTest(..)
            | Kind::Coalesce(_)
            | Kind::Relabel(_) => true,
            Kind::Call(call) if call.form != CallForm::Function => is_immutable(exprs, expr),
            Kind::Call(call) if FN_JSONB_BUILD_OBJECT.contains(&call.function) => call.args.iter().all(|&arg| {
                let ty = arg_type(arg);
                has_fixed_text_form(ty) || matches!(ty, JSONBOID | JSONOID | UNKNOWNOID)
            }),
            Kind::Call(_) => arg_type(expr) != CSTRINGOID && is_immutable(exprs, expr),
            Kind::IoCast(arg, _) => has_fixed_text_form(arg_type(*arg)) && has_fixed_text_form(arg_type(expr)),
            Kind::Param { .. } | Kind::Aggregate(_) | Kind::Other { .. } => false,
        };
        if !node_ok {
            return Ok(false);
        }
        for child in exprs.kind(expr).children() {
            if !self.collect_cases(exprs, host, child, cases)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

impl PeriodLabel {
    /// The label in each part of `window`, for the period listed in `row`. `None` when it is not a constant there.
    pub(super) fn split<H: PlanHost>(
        &self,
        exprs: &mut Exprs,
        host: &mut H,
        scope: &Scope,
        row: &[ExprId],
        window: Window,
        time_type: TimeType,
        label_type: u32,
    ) -> Result<Option<Parts>, H::Error> {
        let parts = match self {
            Self::Column(position) => row.get(*position).map(|&value| vec![(window, value)]),
            Self::Case(case) => case.split(exprs, row, window, time_type),
            Self::Derived(expr, cases) => {
                let mut parts = vec![(window, Vec::new())];
                for case in cases {
                    let Some(next) = extend_parts(parts, |window| Ok(case.split(exprs, row, window, time_type)))?
                    else {
                        return Ok(None);
                    };
                    parts = next;
                }
                let mut labels = Vec::with_capacity(parts.len());
                for (window, values) in parts {
                    let Some(value) = fold_label(exprs, host, scope, row, *expr, cases, &values)? else {
                        return Ok(None);
                    };
                    labels.push((window, value));
                }
                Some(labels)
            }
        };
        let is_label = |&(_, id): &(Window, ExprId)| exprs.as_const(id).is_some() && exprs.ty(id).oid == label_type;
        Ok(parts.filter(|parts| parts.iter().all(is_label)))
    }
}

/// Splits every part by `split` and appends the value it gives to the values of the part.
pub(super) fn extend_parts<E>(
    parts: Vec<(Window, Vec<ExprId>)>,
    mut split: impl FnMut(Window) -> Result<Option<Parts>, E>,
) -> Result<Option<Vec<(Window, Vec<ExprId>)>>, E> {
    let mut out = Vec::with_capacity(parts.len());
    for (window, values) in parts {
        let Some(split) = split(window)? else {
            return Ok(None);
        };
        out.extend(split.into_iter().map(|(window, value)| {
            let values = values.iter().copied().chain([value]).collect();
            (window, values)
        }));
    }
    Ok(Some(out))
}

impl CaseLabel {
    fn split(&self, exprs: &mut Exprs, row: &[ExprId], window: Window, time_type: TimeType) -> Option<Parts> {
        let span = match window {
            Window::Empty => return Some(vec![(window, self.value(exprs, row, None)?)]),
            Window::Span(span) => span,
        };
        if self.time_type != time_type {
            return None;
        }
        split_by_arms(span, &self.arms, time_type)?
            .into_iter()
            .map(|(span, arm): (Span, _)| {
                let result = arm.map_or(self.default, |arm| self.results.get(arm).copied());
                Some((Window::Span(span), self.value(exprs, row, result)?))
            })
            .collect()
    }

    /// The label for an arm's result. A `CASE` without a matching arm gives NULL.
    fn value(&self, exprs: &mut Exprs, row: &[ExprId], result: Option<ExprId>) -> Option<ExprId> {
        let null = |ty: ExprType| ExprType { typmod: -1, ..ty };
        let mut value = match result {
            Some(result) => result,
            None => exprs.constant(Value::Null, null(self.case_type)),
        };
        if self.from_text {
            let date = text_to_date(exprs, value)?;
            value = exprs.constant(date, constant_type(DATEOID));
        }
        let Some(shift) = &self.shift else {
            return Some(value);
        };
        let by = match shift.by {
            ShiftBy::Column(position) => *row.get(position)?,
            ShiftBy::Constant(by) => by,
        };
        if exprs.ty(by).oid != INTERVALOID {
            return None;
        }
        let label_type = exprs.ty(self.expr);
        let shifted = match (exprs.as_const(value)?, exprs.as_const(by)?) {
            (Value::Null, _) | (_, Value::Null) => {
                return Some(exprs.constant(Value::Null, null(label_type)));
            }
            (time, by) => {
                let by = Interval::from_bytes(by.bytes()?)?;
                let by = if shift.negated { by.negated()? } else { by };
                let from = TimeType::from_oid(exprs.ty(value).oid)?;
                shift_time(from, time.word()?, by, TimeType::from_oid(label_type.oid)?)?
            }
        };
        Some(exprs.constant(shifted, constant_type(label_type.oid)))
    }
}

/// Evaluates `expr` with the `CASE` labels replaced by `values` and the period columns by the values of `row`.
fn fold_label<H: PlanHost>(
    exprs: &mut Exprs,
    host: &mut H,
    scope: &Scope,
    row: &[ExprId],
    expr: ExprId,
    cases: &[CaseLabel],
    values: &[ExprId],
) -> Result<Option<ExprId>, H::Error> {
    let label = exprs.replace(expr, &mut |exprs, id| {
        let case = cases.iter().position(|case| case.expr == id).and_then(|case| values.get(case));
        case.or_else(|| row.get(scope.period_position(exprs, id)?)).copied()
    });
    if !exprs.rels(label).is_empty() || may_raise(exprs, host, label)? {
        return Ok(None);
    }
    host.fold(exprs, label)
}

fn may_raise<H: PlanHost>(exprs: &Exprs, host: &mut H, expr: ExprId) -> Result<bool, H::Error> {
    Ok(exprs.facts(expr).has_any(Facts::VOLATILE | Facts::SUBPLAN | Facts::PARAM) || host.may_raise(exprs, expr)?)
}

pub(super) const fn constant_type(oid: u32) -> ExprType {
    ExprType { oid, typmod: -1, collation: 0 }
}

pub(super) fn conjuncts<'a>(exprs: &'a Exprs, expr: &'a ExprId) -> &'a [ExprId] {
    match exprs.kind(*expr) {
        Kind::Bool(BoolOp::And, args) => args,
        _ => core::slice::from_ref(expr),
    }
}

/// The argument of `function(arg)`, or `expr` when it is not that call.
pub(super) fn strip_call(exprs: &Exprs, expr: ExprId, function: u32) -> ExprId {
    match exprs.as_call(expr) {
        Some(Call { form: CallForm::Function, function: f, args, .. }) if *f == function && args.len() == 1 => {
            exprs.strip_relabel(args[0])
        }
        _ => expr,
    }
}

/// The `CASE` that `expr` is, or that it casts from text to date.
fn strip_date_cast(exprs: &Exprs, expr: ExprId) -> Option<(ExprId, bool)> {
    let (case, from_text) = match exprs.kind(expr) {
        Kind::IoCast(arg, CastForm::Cast) if exprs.ty(expr).oid == DATEOID && exprs.ty(*arg).oid == TEXTOID => {
            let inner = exprs.strip_relabel(*arg);
            (is_text(exprs.ty(inner).oid).then_some(inner)?, true)
        }
        _ => (expr, false),
    };
    matches!(exprs.kind(case), Kind::Case { .. }).then_some((case, from_text))
}

fn text_to_date(exprs: &Exprs, expr: ExprId) -> Option<Value> {
    match exprs.as_const(expr)? {
        Value::Null => Some(Value::Null),
        Value::Bytes(text) if is_text(exprs.ty(expr).oid) => date_literal(text).map(Value::Word),
        Value::Bytes(_) | Value::Word(_) => None,
    }
}

const fn is_text(oid: u32) -> bool {
    matches!(oid, TEXTOID | VARCHAROID)
}

fn is_deterministic(exprs: &Exprs, expr: ExprId) -> bool {
    !exprs.own_facts(expr).has_any(Facts::NONDETERMINISTIC)
}

fn is_deterministic_text(exprs: &Exprs, expr: ExprId) -> bool {
    is_text(exprs.ty(expr).oid) && is_deterministic(exprs, expr)
}

fn is_immutable(exprs: &Exprs, expr: ExprId) -> bool {
    !exprs.own_facts(expr).has_any(Facts::NOT_IMMUTABLE)
}

/// Types whose values are equal exactly when they print the same, so that one period label is one group.
fn is_label_type(exprs: &Exprs, expr: ExprId) -> bool {
    let oid = exprs.ty(expr).oid;
    matches!(oid, BOOLOID | INT2OID | INT4OID | INT8OID | JSONBOID)
        || TimeType::from_oid(oid).is_some()
        || is_deterministic_text(exprs, expr)
}

/// Types whose text form is the same in every session.
const fn has_fixed_text_form(oid: u32) -> bool {
    is_text(oid) || matches!(oid, BOOLOID | INT2OID | INT4OID | INT8OID | NAMEOID | BPCHAROID | NUMERICOID | UUIDOID)
}
