use std::collections::BTreeSet;

use sift_plan_ir::query::{
    Aggregate, ArgKey, Call, CallForm, CastForm, Column, ExprId, ExprType, Exprs, Facts, Interval, Kind, RelSet,
    TimeRange, Value,
};

const INT4: ExprType = ExprType { oid: 23, typmod: -1, collation: 0 };

fn column(exprs: &mut Exprs, rel: u32, att: i16) -> ExprId {
    exprs.add(Kind::Var { column: Column { rel, att }, level: 0, nulling: RelSet::default() }, INT4, Facts::default())
}

fn sum(exprs: &mut Exprs, left: ExprId, right: ExprId, own: Facts) -> ExprId {
    let call = Call {
        form: CallForm::Operator,
        function: 177,
        operator: 551,
        input_collation: 0,
        args: Box::new([left, right]),
    };
    exprs.add(Kind::Call(call), INT4, own)
}

#[test]
fn equal_expressions_share_an_id() {
    let mut exprs = Exprs::default();
    let (a, b) = (column(&mut exprs, 1, 1), column(&mut exprs, 2, 1));
    let first = sum(&mut exprs, a, b, Facts::default());
    let (a, b) = (column(&mut exprs, 1, 1), column(&mut exprs, 2, 1));
    assert_eq!(first, sum(&mut exprs, a, b, Facts::default()));
    assert_ne!(first, sum(&mut exprs, b, a, Facts::default()));
    let one = exprs.constant(Value::Word(1), INT4);
    assert_ne!(one, exprs.constant(Value::Word(1), ExprType { typmod: 4, ..INT4 }));
    assert_ne!(one, exprs.constant(Value::Null, INT4));
}

#[test]
fn cast_spelling_does_not_make_expressions_differ() {
    let mut exprs = Exprs::default();
    let a = column(&mut exprs, 1, 1);
    let cast = exprs.add(Kind::IoCast(a, CastForm::Cast), INT4, Facts::default());
    assert_eq!(cast, exprs.add(Kind::IoCast(a, CastForm::FunctionCall), INT4, Facts::default()));
}

#[test]
fn facts_and_relations_cover_every_part() {
    let mut exprs = Exprs::default();
    let (a, b) = (column(&mut exprs, 1, 1), column(&mut exprs, 70, 1));
    let inner = sum(&mut exprs, a, b, Facts::VOLATILE);
    let outer = sum(&mut exprs, inner, a, Facts::default());
    assert!(!exprs.own_facts(outer).has_any(Facts::VOLATILE));
    assert!(exprs.facts(outer).has_any(Facts::VOLATILE | Facts::PARAM));
    assert!(!exprs.facts(outer).has_any(Facts::PARAM));
    assert_eq!(exprs.rels(outer), &[1, 70].into_iter().collect());
    let above = Kind::Var { column: Column { rel: 1, att: 1 }, level: 1, nulling: RelSet::default() };
    let above = exprs.add(above, INT4, Facts::default());
    assert!(exprs.rels(above).is_empty());
    assert_eq!(exprs.as_column(above), None);
}

#[test]
fn replacing_a_part_updates_relations_and_keeps_the_rest() {
    let mut exprs = Exprs::default();
    let (a, b) = (column(&mut exprs, 1, 1), column(&mut exprs, 2, 1));
    let expr = sum(&mut exprs, a, b, Facts::NOT_IMMUTABLE);
    let one = exprs.constant(Value::Word(1), INT4);
    let replaced = exprs.replace(expr, &mut |_, id| (id == b).then_some(one));
    assert_eq!(replaced, sum(&mut exprs, a, one, Facts::NOT_IMMUTABLE));
    assert_eq!(exprs.rels(replaced), &RelSet::single(1));
    assert!(exprs.own_facts(replaced).has_any(Facts::NOT_IMMUTABLE));
    assert_eq!(exprs.replace(expr, &mut |_, _| None), expr);
}

#[test]
fn a_rebuilt_expression_names_the_one_it_came_from() {
    let mut exprs = Exprs::default();
    let (a, b) = (column(&mut exprs, 1, 1), column(&mut exprs, 2, 1));
    let expr = sum(&mut exprs, a, b, Facts::default());
    let swapped = exprs.replace(expr, &mut |_, id| (id == b).then_some(a));
    assert_eq!((exprs.origin(swapped), exprs.origin(expr), exprs.origin(a)), (Some(expr), None, None));
    let back = exprs.replace(swapped, &mut |_, id| (id == a).then_some(b));
    assert_eq!(exprs.origin(back), Some(swapped));
    let same = exprs.replace(back, &mut |_, id| (id == b).then_some(a));
    assert_eq!((same, exprs.origin(same)), (swapped, Some(expr)));
}

#[test]
fn relation_sets_match_ordinary_sets() {
    let lists: [&[u32]; 6] = [&[], &[0], &[1, 63], &[63, 64], &[1, 64, 200], &[200]];
    for a in lists {
        for b in lists {
            let (x, y): (RelSet, RelSet) = (a.iter().copied().collect(), b.iter().copied().collect());
            let (p, q): (BTreeSet<u32>, BTreeSet<u32>) = (a.iter().copied().collect(), b.iter().copied().collect());
            assert_eq!(x == y, p == q);
            assert_eq!(x.is_empty(), p.is_empty());
            let mut both = x.clone();
            both.union_with(&y);
            assert_eq!(both.iter().collect::<BTreeSet<_>>(), p.union(&q).copied().collect());
            assert!(p.iter().all(|&rel| x.contains(rel)) && !x.contains(130));
            assert_eq!(x.minus(&y), p.difference(&q).copied().collect());
            assert_eq!((x.is_subset(&y), x.overlaps(&y)), (p.is_subset(&q), !p.is_disjoint(&q)));
            assert_eq!((x.len(), x.only()), (p.len(), p.first().copied().filter(|_| p.len() == 1)));
            let words = (0..5).map(|i| (0..64).filter(|b| p.contains(&(i * 64 + b))).map(|b| 1 << b).sum());
            assert_eq!(RelSet::from_words(words), x);
        }
    }
}

fn interval(micros: i64, days: i32, months: i32) -> Vec<u8> {
    [&micros.to_ne_bytes()[..], &days.to_ne_bytes(), &months.to_ne_bytes()].concat()
}

#[test]
fn intervals_are_read_from_their_stored_form() {
    let read = Interval::from_bytes(&interval(5, -2, 3));
    assert_eq!(read, Some(Interval { months: 3, days: -2, micros: 5 }));
    assert_eq!(read.and_then(Interval::negated), Some(Interval { months: -3, days: 2, micros: -5 }));
    assert_eq!(Interval::from_bytes(&interval(i64::MAX, i32::MAX, i32::MAX)), None);
    assert_eq!(Interval::from_bytes(&interval(i64::MIN, i32::MIN, i32::MIN)), None);
    assert_eq!(Interval::from_bytes(&interval(0, i32::MIN, 0)).and_then(Interval::negated), None);
    assert_eq!(Interval::from_bytes(&interval(0, 0, 0)[..15]), None);
}

#[test]
fn ranges_are_read_from_their_stored_form() {
    let header = 3912u32.to_ne_bytes();
    let date = |days: i32| days.to_ne_bytes();
    let closed_open = [&header[..], &date(10), &date(20), &[0x02]].concat();
    let from_ten = Some((10, true));
    assert_eq!(
        TimeRange::from_bytes(&closed_open, true),
        Some(TimeRange::Bounds { lo: from_ten, hi: Some((20, false)) })
    );
    let open_end = [&header[..], &date(10), &[0x02 | 0x10]].concat();
    assert_eq!(TimeRange::from_bytes(&open_end, true), Some(TimeRange::Bounds { lo: from_ten, hi: None }));
    assert_eq!(TimeRange::from_bytes(&[&header[..], &[0x01]].concat(), true), Some(TimeRange::Empty));
    assert_eq!(TimeRange::from_bytes(&closed_open, false), None);
    assert_eq!(TimeRange::from_bytes(&header, true), None);
}

#[test]
fn aggregates_differ_by_filter_and_order_and_replace_every_part() {
    let mut exprs = Exprs::default();
    let (a, b) = (column(&mut exprs, 1, 1), column(&mut exprs, 2, 1));
    let plain = Aggregate {
        function: 2108,
        input_collation: 0,
        args: Box::new([a]),
        distinct: Box::new([]),
        order: Box::new([]),
        filter: None,
        star: false,
        variadic: false,
    };
    let mut add = |aggregate: Aggregate| exprs.add(Kind::Aggregate(aggregate), INT4, Facts::AGGREGATE);
    let filtered = add(Aggregate { filter: Some(b), ..plain.clone() });
    let key = ArgKey { arg: 0, equality: 96, less: 97, nulls_first: false };
    let ordered = add(Aggregate { order: Box::new([key]), ..plain.clone() });
    let first = add(plain.clone());
    assert_eq!(add(plain), first);
    assert_eq!(BTreeSet::from([first, filtered, ordered]).len(), 3);
    assert_eq!(exprs.rels(filtered), &[1, 2].into_iter().collect());
    let swapped = exprs.replace(filtered, &mut |_, id| if id == a { Some(b) } else { (id == b).then_some(a) });
    let Kind::Aggregate(aggregate) = exprs.kind(swapped) else { panic!("still an aggregate") };
    assert_eq!((&*aggregate.args, aggregate.filter), (&[b][..], Some(a)));
    assert!(exprs.own_facts(swapped).has_any(Facts::AGGREGATE));
}
