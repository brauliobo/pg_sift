//! The expression machine: against the oracle, and against the answers of PostgreSQL.
mod common;
use common::chunks::Encoding;
use common::oracle::{Expected, expect, sort_key};
use common::program::*;
use common::*;
use sift_codec::f8_key;
use sift_gpu::job::{ProgramError, Status};
use sift_gpu::vk_consts::*;
use sift_gpu::vk_types::*;

const ROWS: [usize; 5] = [8192, 8192, 8192, 4099, 5001];
fn bits(value: f64) -> i64 {
    value.to_bits() as i64
}
fn ungrouped(ops: &[Op]) -> Case {
    Case::new(SIFT_VK_UNGROUPED, COLUMNS, ops)
}

#[test]
fn arithmetic_and_its_errors() {
    let mut gpu = open(64);
    let data = base(&mut Rng(0x55), &ROWS);
    let mut check = |name: &str, case: &Case, error: Option<u32>| {
        let expected = match expect(&data, case) {
            Expected::Error(error) => Some(error.code),
            Expected::Groups(_) => None,
        };
        assert_eq!(expected, error, "{name}: the oracle");
        data.check(&mut gpu, name, case);
    };
    let (small, by) = (load(0, V32, I64), load(1, DIVISOR, I64));
    let divided = [
        small,
        by,
        compare_constant(I64, 1, 1, 0, NE),
        Op { act: 1, ..binary(op::DIV, I64, 2, 0, 1) },
        binary(op::MUL, I64, 3, 0, 0),
        binary(op::SUB, I64, 4, 3, 0),
    ];
    let divided = ungrouped(&divided).summary_where(2, false, 1).summary(4, false);
    check("a division where the divisor is not zero", &divided, None);
    let zero = ungrouped(&[small, by, binary(op::DIV, I64, 2, 0, 1)]).summary(2, false);
    check("a division by zero", &zero, Some(DIVISION_BY_ZERO));
    let nulls = [
        small,
        unary(op::LOAD_NULL, I64, 1, 0),
        binary(op::DIV, I64, 2, 0, 1),
        unary(op::LOAD_NULL, F64, 3, 0),
        with_constant(op::DIV, F64, 4, 3, bits(0.0)),
    ];
    check("a NULL raises nothing", &ungrouped(&nulls).summary(2, false).summary(4, true), None);
    let near = load(0, NEAR_INT4, I32);
    let added = with_constant(op::ADD, I32, 2, 0, 100);
    check("an int4 too large", &ungrouped(&[near, added]).summary(2, false), Some(INT4));
    let masked = [near, compare_constant(I64, 1, 0, 2_147_483_500, LT), Op { act: 1, ..added }];
    check("an int4 too large on other rows", &ungrouped(&masked).summary_where(2, false, 1), None);
    let big = load(0, BIG, I64);
    check("an int8 too large", &ungrouped(&[big, binary(op::ADD, I64, 1, 0, 0)]).summary(1, false), Some(INT8));
    check("the negative of int8", &ungrouped(&[big, unary(op::NEG, I64, 1, 0)]).summary(1, false), None);
    let double = load(0, DOUBLE, F64);
    let doubles = [
        double,
        with_constant(op::MUL, F64, 1, 0, bits(1.5)),
        with_constant(op::SUB, F64, 2, 1, bits(900.25)),
        with_constant(op::DIV, F64, 3, 2, bits(3.0)),
        unary(op::ABS, F64, 4, 3),
        unary(op::NEG, F64, 5, 4),
    ];
    let doubles = ungrouped(&doubles).summary(3, true).summary(4, true).summary(5, true);
    check("doubles", &doubles, None);
    let large = [double, with_constant(op::MUL, F64, 1, 0, bits(1e306))];
    check("a double too large", &ungrouped(&large).summary(1, true), Some(FLOAT_OVERFLOW));
    let numeric = load(0, NUMERIC, NUM);
    let scaled = [
        numeric,
        Op { to_ty: F64, aux: 2, ..unary(op::CAST, NUM, 1, 0) },
        Op { aux: 3, ..unary(op::RESCALE, NUM, 2, 0) },
    ];
    check("numeric to double and to another scale", &ungrouped(&scaled).summary(1, true).summary(2, false), None);
    let cast = [big, Op { to_ty: NUM, scale: 9, ..unary(op::CAST, I64, 1, 0) }];
    check("a numeric too large", &ungrouped(&cast).summary(1, false), Some(INT8));
}

#[test]
fn masks_of_three_values_and_of_the_rows_of_a_case() {
    let mut gpu = open(64);
    let data = base(&mut Rng(0x56), &ROWS);
    let columns = [load(0, V32, I64), load(1, DOUBLE, F64), load(2, K1, I64)];
    let compared = [compare_constant(I64, 1, 0, 0, GT), compare_constant(F64, 2, 1, bits(500.0), LT)];
    let logic = [
        mask(op::MASK_AND, 3, 1, 2),
        mask(op::MASK_OR, 4, 1, 2),
        mask(op::MASK_NOT, 5, 1, 0),
        mask(op::MASK_OR, 6, 5, 3),
        unary(op::IS_NULL, 0, 7, 0),
        mask(op::MASK_AND, 8, 4, 6),
    ];
    let case = ungrouped(&[&columns[..], &compared, &logic].concat()).filter(8).count_rows();
    let case = case.agg(SIFT_VK_AK_SUM_I, 2, 7).agg(SIFT_VK_AK_COUNT, 0, NONE);
    data.check(&mut gpu, "a WHERE of three values", &case);

    let blend = [
        columns[0],
        constant(1, 7),
        unary(op::IS_NULL, 0, 1, 0),
        unary(op::COPY, 0, 2, 0),
        Op { c: 1, ..unary(op::BLEND, 0, 2, 1) },
    ];
    data.check(&mut gpu, "COALESCE", &ungrouped(&blend).summary(2, false).agg(SIFT_VK_AK_COUNT, 2, NONE));

    // CASE WHEN v32 > 0 THEN ... WHEN double < 500 THEN ... ELSE ... END, each branch with its own rows.
    let rows = [
        mask(op::ACT_COPY, 3, 0, 0),
        mask(op::ACT_AND, 4, 3, 1),
        mask(op::ACT_ANDN, 5, 3, 1),
        mask(op::ACT_NOTFALSE, 6, 5, 2),
        mask(op::ACT_UNKNOWN, 7, 3, 1),
        mask(op::ACT_NOTVALID, 8, 3, 1),
        mask(op::MASK_ISNULL, 9, 2, 0),
        Op { flags: 3, ..mask(op::MASK_CONST, 10, 0, 0) },
        mask(op::MASK_UNKNOWN, 11, 0, 0),
        Op { c: 4, ..mask(op::MASK_BLEND, 11, 10, 0) },
        mask(op::MASK_ISNULL, 12, 11, 0),
        Op { op: op::MASK_COL, ..mask(0, 13, FLAG as u32, 0) },
    ];
    let case = ungrouped(&[&columns[..], &compared, &rows].concat());
    let case = (3..=13).fold(case, |case, slot| case.agg(SIFT_VK_AK_COUNT_STAR, NONE, slot));
    data.check(&mut gpu, "the rows of each branch", &case);
}

#[test]
fn parts_of_dates_and_timestamps() {
    let mut gpu = open(64);
    let data = base(&mut Rng(0x57), &ROWS);
    for (column, ty) in [(TIMESTAMP, I64), (DATE, I32)] {
        for (op, parts) in [(op::DATE_TRUNC, 0..8), (op::EXTRACT, 0..10)] {
            for part in parts {
                let has_part = ty == I64 || if op == op::EXTRACT { part != 7 && part != 8 } else { part > 2 };
                if has_part {
                    let case = ungrouped(&[load(0, column, ty), Op { aux: part, ..unary(op, ty, 1, 0) }]);
                    let name = format!("operation {op}, part {part}, type {ty}");
                    data.check(&mut gpu, &name, &case.summary(1, false));
                }
            }
        }
    }
}

/// One granule of one column.
fn one_column(enc: u32, values: &[i64]) -> Data {
    Data::new(vec![vec![values.iter().map(|&value| Some(value)).collect()]], |_, _| Encoding::new("for", enc))
}
fn assert_rows(name: &str, enc: u32, values: &[i64], ops: &[Op], answers: &[Option<i64>]) {
    let is_float = ops[ops.len() - 1].ty == F64 || ops[ops.len() - 1].to_ty == F64;
    let found = every_row(&mut open(64), &one_column(enc, values), Case::new(SIFT_VK_TOPN, 1, ops), is_float);
    assert_eq!(found[0], answers, "{name}");
}
fn assert_fails(name: &str, enc: u32, values: &[i64], ops: &[Op], row: u32, code: u32) {
    let case = Case::new(SIFT_VK_UNGROUPED, 1, ops).summary(1, ops[ops.len() - 1].ty == F64);
    one_column(enc, values).run(&mut open(64), &case, |out| {
        assert_eq!(out.status, Status::ProgramError, "{name}: {}", out.why);
        assert_eq!(out.answer.error, ProgramError { granule: 0, row, action: ops.len() as u32 - 1, code }, "{name}");
    });
}

#[test]
fn numerics_become_the_doubles_of_postgresql() {
    let values = [1234, -5, 0, 999_999, 1];
    for (scale, answers) in
        [(2, [12.34, -0.05, 0.0, 9999.99, 0.01]), (20, [1.234e-17, -5e-20, 0.0, 9.999_99e-15, 1e-20])]
    {
        let ops = [load(0, 0, NUM), Op { to_ty: F64, aux: scale, ..unary(op::CAST, NUM, 1, 0) }];
        assert_rows("a cast", SIFT_VK_ENC_NUM64, &values, &ops, &answers.map(|value| Some(sort_key(value))));
    }
}
#[test]
fn dates_before_christ_and_infinite_ones_are_those_of_postgresql() {
    // 0001-01-01 BC, 0002-12-31 BC, 0001-01-01, 2000-01-01, infinity, -infinity
    let days = [-730_485, -730_486, -730_119, 0, i32::MAX.into(), i32::MIN.into()];
    let ends = [Some(i64::MAX), Some(i64::MIN)];
    let check = |op, part, answers: [i64; 4], ends: [Option<i64>; 2]| {
        let ops = [load(0, 0, I32), Op { aux: part, ..unary(op, I32, 1, 0) }];
        let answers = [&answers.map(Some)[..], &ends].concat();
        assert_rows(&format!("operation {op}, part {part}"), SIFT_VK_ENC_INT_FOR, &days, &ops, &answers);
    };
    check(op::EXTRACT, 0, [-1, -2, 1, 2000], ends);
    check(op::EXTRACT, 2, [1, 12, 1, 1], [None; 2]);
    check(op::EXTRACT, 9, [-62_167_219_200, -62_167_305_600, -62_135_596_800, 946_684_800], ends);
    check(op::DATE_TRUNC, 7, [-730_485, -730_850, -730_119, 0].map(|day| day * DAY), ends);
    check(op::DATE_TRUNC, 3, [-730_485, -730_486, -730_119, 0].map(|day| day * DAY), ends);
    check(op::DATE_TRUNC, 2, [-730_485, -730_486, -730_119, 0].map(|day| day * DAY), ends);
}
#[test]
fn a_date_without_a_timestamp_is_an_error() {
    let truncate = |ty, part| [load(0, 0, ty), Op { aux: part, ..unary(op::DATE_TRUNC, ty, 1, 0) }];
    // 300000-01-01, and the first timestamp to its month
    assert_fails("a late date", SIFT_VK_ENC_INT_FOR, &[0, 110_000_000], &truncate(I32, 3), 1, DATE_RANGE);
    let first = [0, -211_813_488_000_000_000];
    assert_fails("an early month", SIFT_VK_ENC_INT_FOR, &first, &truncate(I64, 5), 1, TIMESTAMP_RANGE);
}
#[test]
fn doubles_divide_as_in_postgresql() {
    let divide = |by: f64| [load(0, 0, F64), with_constant(op::DIV, F64, 1, 0, bits(by))];
    let values = [1.0, -3.5, 1e-300, 0.0].map(f8_key);
    for by in [f64::INFINITY, f64::NEG_INFINITY] {
        assert_rows("by infinity", SIFT_VK_ENC_FLOAT_RAW, &values, &divide(by), &[Some(sort_key(0.0)); 4]);
    }
    assert_fails("too small", SIFT_VK_ENC_FLOAT_RAW, &values, &divide(1e300), 2, FLOAT_UNDERFLOW);
    for by in [0.0, -0.0] {
        let nan = [f64::NAN, -f64::NAN].map(f8_key);
        assert_rows("NaN by zero", SIFT_VK_ENC_FLOAT_RAW, &nan, &divide(by), &nan.map(Some));
    }
}
