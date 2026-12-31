use std::convert::Infallible;

use sift_plan_ir::query::{
    BoolOp, Call, CallForm, CastForm, Column, ExprId, ExprType, Exprs, Facts, Interval, Kind, RelSet, Value,
};
use sift_scope_plan::periods::{
    Bound, Cmp, GroupShift, Period, PeriodPlan, PeriodQuery, PeriodRows, PeriodShift, PlanHost, Scope, Span,
    TimeBounds, TimeGroup, TimeType, Window, date_literal, month_series, split_by_arms, time_groups,
};
use sift_scope_plan::window::{GRAIN_DAY, GRAIN_MONTH};

const DATE: u32 = 1082;
const TEXT: u32 = 25;
const INT4: u32 = 23;
const INTERVAL: u32 = 1186;
const JSONB: u32 = 3802;
const FACTS: u32 = 1;
const PERIODS: u32 = 2;
const SCOPE: Scope = Scope { time: Column { rel: FACTS, att: 3 }, periods: Some(PERIODS) };
const NO_PERIODS: Scope = Scope { periods: None, ..SCOPE };

/// Operators are numbered by their comparison; 0 is an unknown one.
struct Host;

impl PlanHost for Host {
    type Error = Infallible;

    fn comparison(&mut self, operator: u32, _: u32) -> Result<Option<Cmp>, Infallible> {
        Ok(Cmp::from_strategy(operator as i32))
    }

    fn index_comparison(&mut self, _: u32) -> Result<Option<Cmp>, Infallible> {
        Ok(None)
    }

    fn commutator(&mut self, operator: u32) -> Result<Option<u32>, Infallible> {
        Ok((1..=5).contains(&operator).then(|| 6 - operator))
    }

    fn may_raise(&mut self, _: &Exprs, _: ExprId) -> Result<bool, Infallible> {
        Ok(false)
    }

    fn fold(&mut self, exprs: &mut Exprs, expr: ExprId) -> Result<Option<ExprId>, Infallible> {
        let text = format!("{:?}", exprs.kind(expr).children()).into_bytes();
        Ok(Some(exprs.constant(Value::Bytes(text.into()), ty(JSONB))))
    }

    fn jsonb_equal(&mut self, a: &[u8], b: &[u8]) -> Result<bool, Infallible> {
        Ok(a == b)
    }
}

const fn ty(oid: u32) -> ExprType {
    ExprType { oid, typmod: -1, collation: 0 }
}

struct Query {
    exprs: Exprs,
    ask: PeriodQuery,
}

impl Query {
    fn new() -> Self {
        Self { exprs: Exprs::default(), ask: PeriodQuery::default() }
    }

    fn column(&mut self, rel: u32, att: i16, oid: u32) -> ExprId {
        let kind = Kind::Var { column: Column { rel, att }, level: 0, nulling: RelSet::default() };
        self.exprs.add(kind, ty(oid), Facts::default())
    }

    fn time(&mut self) -> ExprId {
        self.column(FACTS, 3, DATE)
    }

    fn date(&mut self, day: i64) -> ExprId {
        self.exprs.constant(Value::Word(day), ty(DATE))
    }

    fn text(&mut self, text: &str) -> ExprId {
        self.exprs.constant(Value::Bytes(text.as_bytes().into()), ty(TEXT))
    }

    fn call(&mut self, form: CallForm, function: u32, operator: u32, args: &[ExprId], oid: u32) -> ExprId {
        let call = Call { form, function, operator, input_collation: 0, args: args.into() };
        self.exprs.add(Kind::Call(call), ty(oid), Facts::default())
    }

    fn test(&mut self, left: ExprId, cmp: Cmp, right: ExprId) -> ExprId {
        self.call(CallForm::Operator, 1, cmp.strategy() as u32, &[left, right], 16)
    }

    fn all(&mut self, op: BoolOp, args: &[ExprId]) -> ExprId {
        self.exprs.add(Kind::Bool(op, args.into()), ty(16), Facts::default())
    }

    /// `lo <= time AND time <= hi`.
    fn between(&mut self, lo: i64, hi: i64) -> ExprId {
        let (time, lo, hi) = (self.time(), self.date(lo), self.date(hi));
        let tests = [self.test(lo, Cmp::LessEqual, time), self.test(time, Cmp::LessEqual, hi)];
        self.all(BoolOp::And, &tests)
    }

    fn case(&mut self, whens: &[(ExprId, ExprId)], default: Option<ExprId>, oid: u32) -> ExprId {
        self.exprs.add(Kind::Case { arg: None, whens: whens.into(), default }, ty(oid), Facts::default())
    }

    /// Joins a period list with a text name, a first and a last day.
    fn list(&mut self, periods: &[(&str, i64, i64)]) {
        let (time, first, last) = (self.time(), self.column(PERIODS, 2, DATE), self.column(PERIODS, 3, DATE));
        let conditions = vec![self.test(time, Cmp::GreaterEqual, first), self.test(time, Cmp::LessEqual, last)];
        let rows =
            periods.iter().map(|&(name, lo, hi)| [self.text(name), self.date(lo), self.date(hi)].into()).collect();
        self.ask.listed = Some(PeriodRows { rows, conditions });
    }

    fn plan(&mut self, scope: &Scope) -> Option<PeriodPlan> {
        self.ask.plan(&mut self.exprs, &mut Host, scope).unwrap_or_else(|never| match never {})
    }

    fn windows(&mut self, scope: &Scope) -> Option<Vec<(Vec<i64>, Vec<i64>, Vec<ExprId>)>> {
        let plan = self.plan(scope)?;
        let days = |bounds: &[Bound]| {
            bounds.iter().filter_map(|b| self.exprs.as_const(b.value).and_then(Value::word)).collect()
        };
        Some(plan.periods.iter().map(|p| (days(&p.lo), days(&p.hi), p.labels.clone())).collect())
    }
}

#[test]
fn a_query_without_periods_needs_none() {
    assert_eq!(Query::new().plan(&NO_PERIODS), Some(PeriodPlan::default()));
}

#[test]
fn listed_periods_keep_their_order_bounds_and_names() {
    let mut q = Query::new();
    q.list(&[("b", 10, 20), ("a", 15, 40)]);
    let name = q.column(PERIODS, 1, TEXT);
    q.ask.labels = vec![name];
    let (a, b) = (q.text("a"), q.text("b"));
    assert_eq!(q.windows(&SCOPE), Some(vec![(vec![10], vec![20], vec![b]), (vec![15], vec![40], vec![a])]));
}

#[test]
fn periods_with_the_same_label_are_refused() {
    let mut q = Query::new();
    q.list(&[("a", 10, 20), ("a", 30, 40)]);
    let name = q.column(PERIODS, 1, TEXT);
    q.ask.labels = vec![name];
    assert_eq!(q.plan(&SCOPE), None);
}

#[test]
fn periods_without_a_label_are_refused() {
    let mut q = Query::new();
    q.list(&[("a", 10, 20)]);
    assert_eq!(q.plan(&SCOPE), None);
}

#[test]
fn arms_split_the_listed_period_that_they_label() {
    let mut q = Query::new();
    q.list(&[("p", 10, 40)]);
    let (first, second) = (q.between(0, 19), q.between(15, 29));
    let (one, two) = (q.text("one"), q.text("two"));
    let name = q.column(PERIODS, 1, TEXT);
    let case = q.case(&[(first, one), (second, two)], None, TEXT);
    q.ask.labels = vec![name, case];
    let p = q.text("p");
    let none = q.exprs.constant(Value::Null, ty(TEXT));
    let expected = [(10, 19, one), (20, 29, two), (30, 40, none)];
    let expected = expected.map(|(lo, hi, label)| (vec![lo], vec![hi], vec![p, label]));
    assert_eq!(q.windows(&SCOPE), Some(expected.into()));
}

#[test]
fn alternative_windows_must_not_overlap() {
    for (second, planned) in [(21, true), (20, false)] {
        let mut q = Query::new();
        let arms = [q.between(10, 20), q.between(second, 30)];
        q.ask.arms = Some(q.all(BoolOp::Or, &arms));
        let (now, before) = (q.text("now"), q.text("before"));
        let case = q.case(&[(arms[0], now)], Some(before), TEXT);
        q.ask.labels = vec![case];
        let expected = vec![(vec![10], vec![20], vec![now]), (vec![21], vec![30], vec![before])];
        assert_eq!(q.windows(&NO_PERIODS), planned.then_some(expected));
    }
}

#[test]
fn listed_periods_must_lie_in_one_alternative_window() {
    for (last, planned) in [(20, true), (21, false)] {
        let mut q = Query::new();
        q.list(&[("a", 12, last)]);
        let name = q.column(PERIODS, 1, TEXT);
        q.ask.labels = vec![name];
        let arms = [q.between(10, 20), q.between(21, 40)];
        q.ask.arms = Some(q.all(BoolOp::Or, &arms));
        assert_eq!(q.plan(&SCOPE).is_some(), planned);
    }
}

#[test]
fn a_single_window_is_split_by_its_label() {
    let mut q = Query::new();
    let (lo, hi) = (q.date(10), q.date(30));
    let bound = |value, cmp| Bound { value, cmp, utc_only: false };
    q.ask.shared = TimeBounds {
        time_type: Some(TimeType::Date),
        lo: vec![bound(lo, Cmp::GreaterEqual)],
        hi: vec![bound(hi, Cmp::Less)],
    };
    let recent = q.between(20, 99);
    let (yes, no) = (q.text("yes"), q.text("no"));
    let case = q.case(&[(recent, yes)], Some(no), TEXT);
    q.ask.labels = vec![case];
    let expected = vec![(vec![20], vec![29], vec![yes]), (vec![10], vec![19], vec![no])];
    assert_eq!(q.windows(&NO_PERIODS), Some(expected));
    q.ask.shared.lo[0].utc_only = true;
    assert_eq!(q.plan(&NO_PERIODS), None);
}

#[test]
fn a_text_label_cast_to_date_is_read_as_a_date() {
    for (text, planned) in [("2024-02-29", true), ("2023-02-29", false), ("29.02.2024", false)] {
        let mut q = Query::new();
        q.list(&[("a", 10, 20)]);
        let window = q.between(0, 99);
        let label = q.text(text);
        let case = q.case(&[(window, label)], None, TEXT);
        let cast = q.exprs.add(Kind::IoCast(case, CastForm::Cast), ty(DATE), Facts::NOT_IMMUTABLE);
        q.ask.labels = vec![cast];
        let date = q.date(8825);
        assert_eq!(q.windows(&SCOPE), planned.then(|| vec![(vec![10], vec![20], vec![date])]));
    }
}

#[test]
fn a_label_can_be_shifted_by_a_period_column() {
    const DATE_PLUS_INTERVAL: u32 = 2071;
    const DATE_OF_TIMESTAMP: u32 = 2029;
    let mut q = Query::new();
    let interval = |months: i32| [&[0; 12][..], &months.to_ne_bytes()].concat();
    q.list(&[("a", 0, 9), ("b", 10, 20)]);
    let shifts = [1, 12].map(|months| q.exprs.constant(Value::Bytes(interval(months).into()), ty(INTERVAL)));
    if let Some(listed) = &mut q.ask.listed {
        for (row, shift) in listed.rows.iter_mut().zip(shifts) {
            *row = row.iter().copied().chain([shift]).collect();
        }
    }
    let window = q.between(0, 99);
    let start = q.date(0);
    let case = q.case(&[(window, start)], None, DATE);
    let by = q.column(PERIODS, 4, INTERVAL);
    let shifted = q.call(CallForm::Operator, DATE_PLUS_INTERVAL, 9, &[case, by], 1114);
    let label = q.call(CallForm::Function, DATE_OF_TIMESTAMP, 0, &[shifted], DATE);
    q.ask.labels = vec![label];
    let (month, year) = (q.date(31), q.date(366));
    assert_eq!(q.windows(&SCOPE), Some(vec![(vec![0], vec![9], vec![month]), (vec![10], vec![20], vec![year])]));
}

#[test]
fn a_derived_label_is_evaluated_for_each_part() {
    let mut q = Query::new();
    q.list(&[("a", 10, 20)]);
    let (window, one, two) = (q.between(0, 14), q.text("one"), q.text("two"));
    let case = q.case(&[(window, one)], Some(two), TEXT);
    let name = q.column(PERIODS, 1, TEXT);
    let label = q.call(CallForm::Function, 3273, 0, &[name, case], JSONB);
    q.ask.labels = vec![label];
    let a = q.text("a");
    let mut folded = |parts: [ExprId; 2]| {
        let call = q.call(CallForm::Function, 3273, 0, &parts, JSONB);
        Host.fold(&mut q.exprs, call).ok().flatten()
    };
    let labels = [folded([a, one]), folded([a, two])];
    let planned = q.windows(&SCOPE).unwrap_or_default();
    assert_eq!(planned.iter().map(|p| p.2.first().copied()).collect::<Vec<_>>(), labels);
    assert_eq!(planned.iter().map(|p| (p.0[0], p.1[0])).collect::<Vec<_>>(), [(10, 14), (15, 20)]);
}

#[test]
fn a_shift_comes_from_the_period_list() {
    let mut q = Query::new();
    q.list(&[("a", 10, 20)]);
    let days = q.exprs.constant(Value::Word(7), ty(INT4));
    if let Some(listed) = &mut q.ask.listed {
        listed.rows[0] = listed.rows[0].iter().copied().chain([days]).collect();
    }
    let name = q.column(PERIODS, 1, TEXT);
    q.ask.labels = vec![name];
    let shift = |q: &mut Query, position| {
        q.ask.shift = Some(PeriodShift { position, negated: true });
        q.plan(&SCOPE).map(|plan| plan.periods.iter().map(|p: &Period| p.shift.map(|s| s.days)).collect::<Vec<_>>())
    };
    assert_eq!(shift(&mut q, 3), Some(vec![Some(-7)]));
    assert_eq!(shift(&mut q, 0), None);
    assert_eq!(shift(&mut q, 4), None);
}

#[test]
fn a_constant_range_gives_both_bounds() {
    let cases: [(u8, Option<(i64, Cmp, i64, Cmp)>); 3] = [
        (0x02, Some((10, Cmp::GreaterEqual, 20, Cmp::Less))),
        (0x02 | 0x04, Some((10, Cmp::GreaterEqual, 21, Cmp::Less))),
        (0x00, Some((11, Cmp::GreaterEqual, 20, Cmp::Less))),
    ];
    for (flags, expected) in cases {
        let mut q = Query::new();
        let stored = [&3912u32.to_ne_bytes()[..], &10i32.to_ne_bytes(), &20i32.to_ne_bytes(), &[flags]].concat();
        let range = q.exprs.constant(Value::Bytes(stored.into()), ty(3912));
        let time = q.time();
        let condition = q.call(CallForm::Operator, 3860, 9, &[time, range], 16);
        let bounds =
            TimeBounds::of_all(&mut q.exprs, &mut Host, &SCOPE, &[condition]).ok().flatten().unwrap_or_default();
        let word = |b: &Bound| q.exprs.as_const(b.value).and_then(Value::word);
        let found = bounds.lo.first().zip(bounds.hi.first());
        assert_eq!(found.and_then(|(lo, hi)| Some((word(lo)?, lo.cmp, word(hi)?, hi.cmp))), expected);
    }
}

#[test]
fn a_volatile_bound_or_an_equality_is_not_a_window() {
    let mut q = Query::new();
    let (time, day) = (q.time(), q.date(5));
    let call = Call { form: CallForm::Function, function: 9999, operator: 0, input_collation: 0, args: Box::default() };
    let volatile = q.exprs.add(Kind::Call(call), ty(DATE), Facts::VOLATILE);
    for (cmp, value) in [(Cmp::Less, volatile), (Cmp::Equal, day)] {
        let condition = q.test(time, cmp, value);
        assert_eq!(TimeBounds::of_all(&mut q.exprs, &mut Host, &SCOPE, &[condition]), Ok(None));
    }
}

#[test]
fn every_day_of_a_window_gets_the_first_arm_that_holds() {
    let ends = [None, Some(2), Some(5), Some(8)];
    let windows: Vec<Span> = ends.iter().flat_map(|&lo| ends.iter().map(move |&hi| Span { lo, hi })).collect();
    let holds = |s: &Span, day| s.lo.is_none_or(|lo| lo <= day) && s.hi.is_none_or(|hi| day <= hi);
    let arm = |s: &Span| {
        if matches!((s.lo, s.hi), (Some(lo), Some(hi)) if lo > hi) { Window::Empty } else { Window::Span(*s) }
    };
    for span in windows.iter().filter(|s| arm(s) != Window::Empty) {
        for a in &windows {
            for b in &windows {
                let parts = split_by_arms(*span, &[arm(a), arm(b)], TimeType::Date).unwrap_or_default();
                for day in 0..11 {
                    let found: Vec<_> = parts.iter().filter(|(part, _)| holds(part, day)).map(|p| p.1).collect();
                    let first = [a, b].iter().position(|arm| holds(arm, day));
                    assert_eq!(
                        found,
                        if holds(span, day) { vec![first] } else { vec![] },
                        "{span:?} {a:?} {b:?} {day}"
                    );
                }
            }
        }
    }
}

#[test]
fn only_texts_that_every_session_reads_alike_are_dates() {
    let known = [("2000-01-01", 0), (" 1999-12-31 ", -1), ("epoch", -10957), ("Infinity", i64::from(i32::MAX))];
    for (text, day) in known {
        assert_eq!(date_literal(text.as_bytes()), Some(day));
    }
    for text in ["", "today", "01/02/2000", "2000-13-01", "2000-00-10", "0000-01-01", "2000-1-01"] {
        assert_eq!(date_literal(text.as_bytes()), None);
    }
}

#[test]
fn a_truncated_time_groups_by_its_unit() {
    const TRUNC: u32 = 1217;
    const DATE_PLUS_DAYS: u32 = 1141;
    const DATE_MINUS_DAYS: u32 = 1142;
    const TIMESTAMPTZ_OF_DATE: u32 = 1174;
    const DATE_OF_TIMESTAMPTZ: u32 = 1178;
    let mut q = Query::new();
    let (time, unit) = (q.time(), q.text("Quarter"));
    let time = q.call(CallForm::Function, TIMESTAMPTZ_OF_DATE, 0, &[time], 1184);
    let trunc = q.call(CallForm::Function, TRUNC, 0, &[unit, time], 1184);
    let day = q.call(CallForm::Function, DATE_OF_TIMESTAMPTZ, 0, &[trunc], DATE);
    let plain = TimeGroup { time_type: TimeType::Date, grain: 3, utc: false, zoned: false, shift: GroupShift::None };
    assert_eq!(NO_PERIODS.time_group(&q.exprs, trunc), Some(plain));
    assert_eq!(NO_PERIODS.time_group(&q.exprs, day), Some(plain));

    let seven = q.exprs.constant(Value::Word(7), ty(INT4));
    let earlier = q.call(CallForm::Operator, DATE_MINUS_DAYS, 9, &[day, seven], DATE);
    let shift = GroupShift::Constant(Interval { days: -7, ..Interval::default() });
    assert_eq!(NO_PERIODS.time_group(&q.exprs, earlier), Some(TimeGroup { shift, ..plain }));

    let days = q.column(PERIODS, 4, INT4);
    let later = q.call(CallForm::Operator, DATE_PLUS_DAYS, 9, &[day, days], DATE);
    let shift = GroupShift::Period(PeriodShift { position: 3, negated: false });
    assert_eq!(SCOPE.time_group(&q.exprs, later), Some(TimeGroup { shift, ..plain }));
    assert_eq!(NO_PERIODS.time_group(&q.exprs, later), None);

    let unit = q.text("hour");
    let hourly = q.call(CallForm::Function, TRUNC, 0, &[unit, time], 1184);
    assert_eq!(NO_PERIODS.time_group(&q.exprs, hourly), None);
    assert_eq!(NO_PERIODS.time_group(&q.exprs, time), None);
}

#[test]
fn a_truncation_zone_must_be_utc() {
    const TRUNC_IN_ZONE: u32 = 1284;
    for (zone, planned) in [("utc", true), ("Asia/Tokyo", false)] {
        let mut q = Query::new();
        let args = [q.text("month"), q.column(FACTS, 3, 1184), q.text(zone)];
        let trunc = q.call(CallForm::Function, TRUNC_IN_ZONE, 0, &args, 1184);
        let group = NO_PERIODS.time_group(&q.exprs, trunc);
        assert_eq!(group.map(|group| (group.grain, group.utc, group.zoned)), planned.then_some((0, true, true)));
    }
}

const DAY: i64 = 86_400_000_000;

fn series(start: i64, stop: i64, step: Interval, to: TimeType) -> Option<Vec<i64>> {
    let mut exprs = Exprs::default();
    let ty = |oid| ExprType { oid, typmod: -1, collation: 0 };
    let mut bytes = step.micros.to_ne_bytes().to_vec();
    bytes.extend(step.days.to_ne_bytes());
    bytes.extend(step.months.to_ne_bytes());
    let args = [
        exprs.constant(Value::Word(start), ty(TimeType::Timestamp.oid())),
        exprs.constant(Value::Word(stop), ty(TimeType::Timestamp.oid())),
        exprs.constant(Value::Bytes(bytes.into()), ty(INTERVAL)),
    ];
    month_series(&exprs, args, to)
}

#[test]
fn a_series_of_months_steps_from_its_last_time() {
    let months = |months| Interval { months, ..Interval::default() };
    let days = Some(vec![30, 59, 88]);
    assert_eq!(series(30 * DAY, 90 * DAY, months(1), TimeType::Date), days, "31 January, 29 February, 29 March 2000");
    assert_eq!(series(DAY, 0, months(1), TimeType::Date), Some(vec![]));
    assert_eq!(series(0, i64::MAX, months(1), TimeType::Date), None, "a series without end");
    assert_eq!(series(0, DAY, months(0), TimeType::Date), None);
    assert_eq!(series(0, DAY, Interval { days: 1, ..months(1) }, TimeType::Date), None);
}

#[test]
fn time_groups_cover_the_window_in_its_grain() {
    let groups = |bounds: &[_], grain| time_groups(bounds, grain, Interval::default(), TimeType::Date);
    let date = |cmp, day| (cmp, TimeType::Date, day);
    let january = [date(Cmp::GreaterEqual, 0), date(Cmp::LessEqual, 2)];
    assert_eq!(groups(&january, GRAIN_MONTH), Some(vec![0]));
    assert_eq!(groups(&january, GRAIN_DAY), Some(vec![0, 1, 2]));
    assert_eq!(groups(&[date(Cmp::Greater, 30), date(Cmp::Less, 60)], GRAIN_MONTH), Some(vec![31]));
    assert_eq!(groups(&[date(Cmp::Equal, 40)], GRAIN_MONTH), Some(vec![31]));
    assert_eq!(groups(&january[..1], GRAIN_MONTH), None, "an open window");
    assert_eq!(groups(&[date(Cmp::GreaterEqual, 3), date(Cmp::Less, 3)], GRAIN_MONTH), None, "an empty window");
    let last_micro = [(Cmp::GreaterEqual, TimeType::Timestamp, 0), (Cmp::Less, TimeType::Timestamp, 31 * DAY)];
    assert_eq!(groups(&last_micro, GRAIN_MONTH), Some(vec![0]));
    let shift = Interval { months: 12, ..Interval::default() };
    assert_eq!(time_groups(&january, GRAIN_MONTH, shift, TimeType::Date), Some(vec![366]));
}

#[test]
fn an_upper_bound_admits_times_up_to_its_last_microsecond() {
    let cases = [
        (TimeType::Date, 3, false, Some(3 * DAY - 1)),
        (TimeType::Date, 3, true, Some(4 * DAY - 1)),
        (TimeType::Date, i64::from(i32::MAX), true, None),
        (TimeType::TimestampTz, 50, false, Some(49)),
        (TimeType::Timestamp, 50, true, Some(50)),
        (TimeType::Timestamp, i64::MIN, false, None),
    ];
    for (time, value, inclusive, last) in cases {
        assert_eq!(time.last_micros(value, inclusive), last, "{time:?} {value} {inclusive}");
    }
}
