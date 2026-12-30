use sift_agg_exec::spec::{AggCall, AggFunc, AggSpec, ColumnRead, Origin, Stage};

const fn column(attribute: i16) -> ColumnRead {
    ColumnRead { origin: Origin::Attribute(attribute), type_oid: 23, collation: 0, numeric: None, derived: None }
}

const fn call(func: AggFunc) -> AggCall {
    AggCall { func, filter: None, result_type: 20 }
}

#[test]
fn reads_number_the_columns_by_the_stage_that_needs_them() {
    let spec = AggSpec {
        keys: vec![column(1)],
        calls: vec![
            call(AggFunc::CountStar),
            call(AggFunc::ArgMax { value: column(2), order: column(3) }),
            call(AggFunc::CountDistinct(vec![column(4), column(5)])),
            call(AggFunc::General { arg: None, aggref: 0 }),
        ],
        filter_columns: vec![column(6)],
        join_columns: vec![column(7)],
        ..AggSpec::default()
    };
    let reads = spec.reads().map(|(read, stage)| (read.origin, stage)).collect::<Vec<_>>();
    let expected = [
        (6, Stage::Filter),
        (7, Stage::Join),
        (1, Stage::Argument),
        (2, Stage::Argument),
        (3, Stage::Argument),
        (4, Stage::Argument),
        (5, Stage::Argument),
    ];
    assert_eq!(reads, expected.map(|(attribute, stage)| (Origin::Attribute(attribute), stage)));
}

#[test]
fn only_a_single_distinct_column_takes_nan() {
    assert!(AggFunc::CountDistinct(vec![column(1)]).takes_nan());
    assert!(!AggFunc::CountDistinct(vec![column(1), column(2)]).takes_nan());
    assert!(AggFunc::Sum { arg: column(1), distinct: true }.takes_nan());
    assert!(!AggFunc::BoolOr(column(1)).takes_nan());
}
