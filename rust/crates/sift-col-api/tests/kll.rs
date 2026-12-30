use sift_abi::pg::{DATEOID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_col_api::kll::{CSiftF2KllCols, SIFT_F2_KLL_MAX_COLS, integer_values};

#[test]
fn ordered_columns_keep_matching_parameters_and_types() {
    let mut cols = CSiftF2KllCols::default();
    let mut expected = Vec::new();
    for i in 0..SIFT_F2_KLL_MAX_COLS as u16 {
        let col = (i * 37) % 101;
        let typid = u32::from(i) + 100;
        cols.insert(col.into(), i, typid);
        expected.push((col, i, typid));
    }
    expected.sort_by_key(|row| row.0);
    assert_eq!(cols.n as usize, expected.len());
    for (i, row) in expected.into_iter().enumerate() {
        assert_eq!((cols.col[i], cols.k[i], cols.typid[i]), row);
    }
}

#[test]
fn temporal_infinities_are_excluded_only_for_their_type() {
    for (typid, min, max) in [
        (DATEOID, i64::from(i32::MIN), i64::from(i32::MAX)),
        (TIMESTAMPOID, i64::MIN, i64::MAX),
        (TIMESTAMPTZOID, i64::MIN, i64::MAX),
    ] {
        let values = [min, min + 1, 0, max - 1, max];
        assert_eq!(
            integer_values(values.into_iter(), typid, 0).collect::<Vec<_>>(),
            [(min + 1) as f64, 0.0, (max - 1) as f64]
        );
        assert!(
            integer_values(values.into_iter(), INT8OID, 2).eq(values.map(|v| v as f64 / 100.0))
        );
    }
}

#[test]
fn initialization_stops_at_first_failure_with_uninitialized_slots() {
    let mut cols = CSiftF2KllCols::default();
    for i in 1..=3 {
        cols.insert(i, 100 + i as u16, INT8OID);
    }
    let mut slots = [core::mem::MaybeUninit::<u64>::uninit(); 3];
    let mut calls = Vec::new();
    assert!(!cols.initialize(&mut slots, u64::MAX, |slot, k, seed| {
        calls.push((k, seed));
        if k == 102 {
            return false;
        }
        slot.write(seed);
        true
    }));
    assert_eq!(
        calls,
        [(101, u64::MAX - 1_000_001), (102, u64::MAX - 1_000_000)]
    );
}

#[test]
fn float_sketches_skip_nonfinite_values_and_ignore_scale() {
    let values = [f64::NAN, -1.5, f64::INFINITY, 0.0, f64::NEG_INFINITY, 2.25];
    let mut result = Vec::new();
    sift_col_api::kll::add_values(
        values.into_iter().map(|v| v.to_bits() as i64),
        true,
        sift_abi::pg::FLOAT8OID,
        2,
        |v| result.push(v),
    );
    assert_eq!(result, [-1.5, 0.0, 2.25]);
}

#[test]
fn only_present_rows_reach_the_sketch_reader() {
    use sift_col_api::kll::present_values;
    let rows = [1, 2, 3, 4];
    assert!(present_values(&rows, &[]).copied().eq(rows));
    assert!(
        present_values(&rows, &[true, false, true, false])
            .copied()
            .eq([2, 4])
    );
    assert_eq!(present_values(&rows, &[true; 4]).count(), 0);
}
