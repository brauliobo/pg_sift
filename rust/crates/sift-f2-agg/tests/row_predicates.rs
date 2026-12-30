use sift_abi::col::*;
use sift_f2_agg::select::{Cell, Compare, LeafKind, NullTest, Verdict, retain_ints};

fn marked(rows: &[u64]) -> Vec<usize> {
    (0..rows.len() * 64).filter(|r| rows[r / 64] >> (r % 64) & 1 != 0).collect()
}

#[test]
fn integer_comparisons_refuse_nulls_and_failing_rows() {
    let values = [Some(i64::MIN), None, Some(-1), Some(0), Some(1), None, Some(i64::MAX)];
    for (op, want) in [
        (SIFT_COL_CMP_EQ, vec![3]),
        (SIFT_COL_CMP_NE, vec![0, 2, 4, 6]),
        (SIFT_COL_CMP_LT, vec![0, 2]),
        (SIFT_COL_CMP_LE, vec![0, 2, 3]),
        (SIFT_COL_CMP_GT, vec![4, 6]),
        (SIFT_COL_CMP_GE, vec![3, 4, 6]),
    ] {
        let mut rows = [0b111_1111];
        let cmp = Compare::from_op(op).unwrap();
        retain_ints(&mut rows, cmp, 0, |r| values[r]);
        assert_eq!(marked(&rows), want, "{cmp:?}");
        let holds: Vec<usize> = (0..7).filter(|&r| values[r].is_some_and(|v| cmp.holds(v.cmp(&0)))).collect();
        assert_eq!(holds, want, "{cmp:?}");
    }
    assert_eq!(Compare::from_op(SIFT_COL_CMP_IN), None);
}

#[test]
fn nulls_decide_a_predicate_without_its_value() {
    use Verdict::{Maybe, No, Yes};
    let (int, numeric) = (
        LeafKind { json_tag: SIFT_COLTAG_NUMBER, numeric: false },
        LeafKind { json_tag: SIFT_COLTAG_NUMBER, numeric: true },
    );
    let (value, null) = (Cell { isnull: false, tag: 0 }, Cell { isnull: true, tag: 0 });
    let (text, unsure) =
        (Cell { isnull: true, tag: SIFT_COLTAG_STRING }, Cell { isnull: true, tag: SIFT_COLTAG_UNSURE });
    for (op, unheld_passes, leaf, cell, want) in [
        (SIFT_COL_CMP_EQ, false, int, value, None),
        (SIFT_COL_CMP_ISNULL, false, int, value, Some(No)),
        (SIFT_COL_CMP_NOTNULL, false, int, value, Some(Yes)),
        (SIFT_COL_CMP_EQ, false, int, null, Some(No)),
        (SIFT_COL_CMP_ISNULL, false, int, null, Some(Yes)),
        (SIFT_COL_CMP_EQ, false, int, text, Some(Maybe)),
        (SIFT_COL_CMP_NE, true, int, text, Some(Yes)),
        (SIFT_COL_CMP_GT, false, int, unsure, Some(Maybe)),
        (SIFT_COL_CMP_GT, false, numeric, unsure, Some(Yes)),
        (SIFT_COL_CMP_IN, true, numeric, unsure, Some(No)),
        (SIFT_COL_CMP_NE, false, numeric, unsure, Some(Maybe)),
    ] {
        assert_eq!(NullTest { op, unheld_passes }.verdict(leaf, cell), want, "op {op} {cell:?}");
    }
    let number = 1 << SIFT_COLTAG_NUMBER;
    for (cell, want) in [(value, Yes), (null, No), (text, No), (unsure, Maybe)] {
        assert_eq!(cell.json_type_in(int, number), want, "{cell:?}");
    }
}
