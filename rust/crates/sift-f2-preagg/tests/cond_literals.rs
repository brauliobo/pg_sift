use sift_abi::col::{SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLT_NUMERIC, SIFT_COLT_TEXT};
use sift_f2_preagg::cond_parse::{Literal, comparison, term_value};
use sift_f2_preagg::cond_stream::{CondOp, CondValKind, SIFT_PREAGG_COND_STR_MAX};

#[test]
fn literals_take_the_column_storage_form() {
    let int = |lit| term_value(SIFT_COLS_INT, 0, lit).map(|v| (v.kind, v.num));
    assert_eq!(int(Literal::Bool(true)), Some((CondValKind::I64, 1)));
    assert_eq!(
        int(Literal::Numeral {
            text: " 42",
            value: 42.0
        }),
        Some((CondValKind::I64, 42))
    );
    assert_eq!(int(Literal::Float(1.5)), None);
    let float = |lit| term_value(SIFT_COLS_F8, 0, lit).map(|v| v.num);
    assert_eq!(float(Literal::Int(2)), Some(2.0f64.to_bits() as i64));
    assert_eq!(float(Literal::Float(f64::NAN)), None);
    assert!(term_value(SIFT_COLS_INT, SIFT_COLT_NUMERIC, Literal::Int(1)).is_none());
}

#[test]
fn text_is_kept_up_to_the_stored_length() {
    let fits = vec![b'a'; SIFT_PREAGG_COND_STR_MAX];
    let long = vec![b'a'; SIFT_PREAGG_COND_STR_MAX + 1];
    assert_eq!(
        term_value(0, SIFT_COLT_TEXT, Literal::Text(&fits))
            .unwrap()
            .text,
        fits
    );
    assert!(term_value(0, SIFT_COLT_TEXT, Literal::Text(&long)).is_none());
}

#[test]
fn reversed_comparisons_mirror_the_ordering_ones() {
    assert_eq!(comparison(b"<", true), Some(CondOp::Gt));
    assert_eq!(comparison(b">=", true), Some(CondOp::Le));
    assert_eq!(comparison(b"!=", true), Some(CondOp::Ne));
    assert_eq!(comparison(b"~~", false), None);
}
