//! Ranges of integers, dates and timestamps against every value of small ranges.

use sift_abi::pg::{DATEOID, TIMESTAMPOID, USECS_PER_DAY};
use sift_agg_exec::bounds::{
    DATES, IntOp, Range, TIMESTAMP_DATES, TIMESTAMPS, TRUNC_DAYS, Window, dates_before_shift, extract_date_field,
    interval_days, is_far_from_ends, parse_iso_date, trunc_unit_days,
};

const MINUS_INFINITY: i64 = i32::MIN as i64;
const INFINITY: i64 = i32::MAX as i64;

fn small_ranges() -> impl Iterator<Item = Range> {
    (-4..=4).flat_map(|low| (low..=4).map(move |high| Range::new(low, high)))
}
fn values(range: Range) -> impl Iterator<Item = i64> {
    range.low..=range.high
}

#[test]
fn an_operator_gives_the_least_range_of_its_results() {
    let ops: [(IntOp, fn(i64, i64) -> i64); 4] = [
        (IntOp::Add, |a, b| a + b),
        (IntOp::Subtract, |a, b| a - b),
        (IntOp::Multiply, |a, b| a * b),
        (IntOp::Divide, |a, b| a / b),
    ];
    for (op, result) in ops {
        for (a, b) in small_ranges().flat_map(|a| small_ranges().map(move |b| (a, b))) {
            if op == IntOp::Divide && values(b).any(|b| b == 0) {
                assert_eq!(op.results(a, b), None);
                continue;
            }
            let results = values(a).flat_map(|a| values(b).map(move |b| Range::of(result(a, b))));
            assert_eq!(op.results(a, b), Some(results.fold(Range::EMPTY, Range::hull)), "{op:?} {a:?} {b:?}");
        }
    }
    for a in small_ranges() {
        let results = |of: fn(i64) -> i64| Some(values(a).map(|a| Range::of(of(a))).fold(Range::EMPTY, Range::hull));
        assert_eq!(IntOp::Negate.results(a, a), results(|a| -a));
        assert_eq!(IntOp::Abs.results(a, a), results(i64::abs));
    }
}

#[test]
fn a_result_that_may_not_fit_has_no_range() {
    let (least, greatest) = (Range::of(i64::MIN), Range::of(i64::MAX));
    let cases = [
        (IntOp::Add, greatest, Range::of(1)),
        (IntOp::Subtract, least, Range::of(1)),
        (IntOp::Multiply, greatest, Range::of(2)),
        (IntOp::Divide, least, Range::of(-1)),
        (IntOp::Negate, least, least),
        (IntOp::Abs, least, least),
    ];
    for (op, a, b) in cases {
        assert_eq!(op.results(a, b), None, "{op:?}");
    }
}

#[test]
fn a_comparison_keeps_the_values_for_which_it_holds() {
    let ops: [(IntOp, fn(&i64, &i64) -> bool); 5] = [
        (IntOp::Less, i64::lt),
        (IntOp::LessEqual, i64::le),
        (IntOp::Greater, i64::gt),
        (IntOp::GreaterEqual, i64::ge),
        (IntOp::Equal, i64::eq),
    ];
    let all = Range::new(-4, 4);
    for (op, holds) in ops {
        for bound in values(all) {
            for (op, holds) in [
                (op, Box::new(|v: &i64| holds(v, &bound)) as Box<dyn Fn(&i64) -> bool>),
                (op.commuted(), Box::new(|v| holds(&bound, v))),
            ] {
                let kept = values(all).filter(holds).map(Range::of).fold(Range::EMPTY, Range::hull);
                let known = op.matching(bound).expect("a comparison").meet(all);
                assert!(known == kept || (known.is_empty() && kept.is_empty()), "{op:?} {bound}");
            }
        }
    }
    assert_eq!(IntOp::Add.matching(1), None);
}

#[test]
fn the_name_of_a_function_tells_its_operator_and_widest_type() {
    let cases = [
        ("int4pl", Some((IntOp::Add, i64::from(i32::MAX)))),
        ("int28mul", Some((IntOp::Multiply, i64::MAX))),
        ("int2um", Some((IntOp::Negate, i64::from(i16::MAX)))),
        ("int84eq", Some((IntOp::Equal, i64::MAX))),
        ("int4", None),
        ("intpl", None),
        ("int248pl", None),
        ("int4larger", None),
        ("float8pl", None),
    ];
    for (name, expected) in cases {
        assert_eq!(IntOp::parse(name), expected, "{name}");
    }
}

#[test]
fn a_date_window_knows_which_infinities_are_left() {
    let day = Range::of(10);
    let cases = [
        (3, day, (true, true, day)),
        (4, day, (true, false, Range::new(10, DATES.high))),
        (5, day, (true, false, Range::new(11, DATES.high))),
        (2, day, (false, true, Range::new(DATES.low, 10))),
        (1, day, (false, true, Range::new(DATES.low, 9))),
        (4, Range::of(MINUS_INFINITY), (false, false, DATES)),
        (5, Range::of(MINUS_INFINITY), (true, false, DATES)),
        (1, Range::of(INFINITY), (false, true, DATES)),
        (2, Range::of(INFINITY), (false, false, DATES)),
    ];
    for (strategy, bound, expected) in cases {
        let mut window = Window::new(DATES);
        window.compare_date(strategy, bound);
        assert_eq!((window.is_above, window.is_below, window.range), expected, "{strategy} {bound:?}");
    }
}

#[test]
fn a_time_window_knows_which_infinities_are_left() {
    let cases = [
        (3, 10, (true, true, Range::of(10))),
        (5, 10, (true, false, Range::new(11, TIMESTAMPS.high))),
        (1, 10, (false, true, Range::new(TIMESTAMPS.low, 9))),
        (5, i64::MIN, (true, false, TIMESTAMPS)),
        (4, i64::MIN, (false, false, TIMESTAMPS)),
        (1, i64::MAX, (false, true, TIMESTAMPS)),
        (2, i64::MAX, (false, false, TIMESTAMPS)),
    ];
    for (strategy, time, expected) in cases {
        let mut window = Window::new(TIMESTAMPS);
        window.compare_time(strategy, time);
        assert_eq!((window.is_above, window.is_below, window.range), expected, "{strategy} {time}");
    }
}

#[test]
fn an_interval_moves_a_date_by_no_more_than_its_days() {
    let cases = [
        ((0, 0, 0), Some(Range::of(0))),
        ((1, 0, 0), Some(Range::new(0, 31))),
        ((-1, 3, 0), Some(Range::new(-31, 0))),
        ((0, 2, -1), Some(Range::new(0, 2))),
        ((0, 0, 1), Some(Range::new(0, 1))),
        ((i32::MAX, i32::MAX, i64::MAX), None),
        ((i32::MIN, i32::MIN, i64::MIN), None),
    ];
    for ((months, days, time), expected) in cases {
        assert_eq!(interval_days(months, days, time), expected, "{months} {days} {time}");
    }
}

#[test]
fn dates_near_the_ends_cannot_be_moved_past_them() {
    assert_eq!(dates_before_shift(5), Range::new(DATES.low, DATES.high - 5));
    assert_eq!(dates_before_shift(-5), Range::new(DATES.low + 5, DATES.high));
    let far = TIMESTAMP_DATES.shrunk(TRUNC_DAYS);
    let far_times = TIMESTAMPS.shrunk(TRUNC_DAYS * USECS_PER_DAY);
    for (kind, range) in [(DATEOID, far), (TIMESTAMPOID, far_times)] {
        assert!(is_far_from_ends(kind, range.low, true) && is_far_from_ends(kind, range.high, true));
        assert!(!is_far_from_ends(kind, range.low - 1, false) && !is_far_from_ends(kind, range.high + 1, true));
        assert!(is_far_from_ends(kind, range.high + 1, false));
    }
    assert!(!is_far_from_ends(DATEOID, INFINITY, false) && !is_far_from_ends(TIMESTAMPOID, i64::MAX, false));
    assert_eq!(Range::new(-1, USECS_PER_DAY + 1).whole_days(), Range::new(0, 1));
    assert_eq!(Range::new(1, -1).whole_days(), Range::new(1, -1));
}

#[test]
fn units_and_texts_are_read_as_postgresql_reads_them() {
    for (text, day) in [("2000-01-01", Some(0)), ("2024-02-29", Some(8825)), ("2023-02-29", None), ("2000-1-01", None)]
    {
        assert_eq!(parse_iso_date(text.as_bytes()), day, "{text}");
    }
    assert_eq!(extract_date_field("DOY"), Some((Range::new(1, 366), true)));
    assert_eq!(extract_date_field("epoch"), None);
    assert_eq!((trunc_unit_days("Quarter"), trunc_unit_days("fortnight")), (Some(92), None));
}
