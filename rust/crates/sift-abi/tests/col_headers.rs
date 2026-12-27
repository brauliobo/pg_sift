#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Column schema and predicate codes against the C interface.

use std::collections::BTreeMap;

use sift_abi::col::*;

const HEADER: &str = include_str!("../../../../include/col/col.h");

fn strip_comments(mut src: &str) -> String {
    let mut out = String::new();
    while let Some(open) = src.find("/*") {
        out.push_str(&src[..open]);
        let close = src[open..].find("*/").expect("unterminated comment");
        src = &src[open + close + 2..];
    }
    out + src
}

fn literal(s: &str) -> Option<i64> {
    match s.strip_prefix("0x") {
        Some(hex) => i64::from_str_radix(hex, 16).ok(),
        None => s.parse().ok(),
    }
}

fn value(expr: &str, known: &BTreeMap<String, i64>) -> Option<i64> {
    expr.trim_matches(|c: char| c == '(' || c == ')' || c.is_whitespace())
        .split('|')
        .map(str::trim)
        .try_fold(0, |acc, t| {
            Some(acc | literal(t).or_else(|| known.get(t).copied())?)
        })
}

fn declared() -> BTreeMap<String, i64> {
    let mut known = BTreeMap::new();
    let header = strip_comments(HEADER).replace("SIFT_COLOP_", "SIFT_COL_CMP_");
    for line in header.lines() {
        let Some(rest) = line.strip_prefix("#define ") else {
            continue;
        };
        let Some((name, expr)) = rest.split_once(char::is_whitespace) else {
            continue;
        };
        if let Some(v) = value(expr, &known) {
            known.insert(name.to_owned(), v);
        }
    }
    for body in header.split("typedef enum").skip(1) {
        let body = &body[body.find('{').unwrap() + 1..body.find('}').unwrap()];
        let mut next = 0;
        for item in body.split(',').map(str::trim).filter(|i| !i.is_empty()) {
            let (name, v) = match item.split_once('=') {
                Some((n, e)) => (n.trim(), value(e, &known).expect("enum value")),
                None => (item, next),
            };
            known.insert(name.to_owned(), v);
            next = v + 1;
        }
    }
    known
}

macro_rules! rust_values {
    ($($name:ident),* $(,)?) => { [$((stringify!($name), i64::from($name))),*] };
}

#[test]
fn column_codes_match_c_headers() {
    let known = declared();
    let codes = rust_values![
        SIFT_COLK_SCALAR,
        SIFT_COLK_GROUP,
        SIFT_COLS_INT,
        SIFT_COLS_F4,
        SIFT_COLS_F8,
        SIFT_COLS_STR,
        SIFT_COLS_VAR,
        SIFT_COLT_OTHER,
        SIFT_COLT_BOOL,
        SIFT_COLT_INT2,
        SIFT_COLT_INT4,
        SIFT_COLT_INT8,
        SIFT_COLT_FLOAT4,
        SIFT_COLT_FLOAT8,
        SIFT_COLT_NUMERIC,
        SIFT_COLT_TEXT,
        SIFT_COLT_BYTEA,
        SIFT_COLT_DATE,
        SIFT_COLT_TIMESTAMP,
        SIFT_COLT_TIMESTAMPTZ,
        SIFT_COLT_UUID,
        SIFT_COLT_JSONB,
        SIFT_COLT_MONEY,
        SIFT_COLT_INTERVAL,
        SIFT_COLT_TIME,
        SIFT_COLT_ENUM,
        SIFT_COLT_VARLENA,
        SIFT_COLT_MACADDR,
        SIFT_COLT_MACADDR8,
        SIFT_COLT_TIMETZ,
        SIFT_COLD_LOSSY,
        SIFT_COLD_ASTEXT,
        SIFT_COLD_SHAPE,
        SIFT_COLD_NOIMAGE,
        SIFT_COLD_NET,
        SIFT_COLD_FOUND,
        SIFT_COLD_SCOPE,
        SIFT_COLD_DERIVED,
        SIFT_COLTAG_UNKNOWN,
        SIFT_COLTAG_STRING,
        SIFT_COLTAG_NUMBER,
        SIFT_COLTAG_OBJECT,
        SIFT_COLTAG_NONE,
        SIFT_COLTAG_JNULL,
        SIFT_COLTAG_ROOTKEY,
        SIFT_COLTAG_OVF_MAX,
        SIFT_COLTAG_MAX,
        SIFT_COLTAG_WIDE_BLOB,
        SIFT_COL_CMP_EQ,
        SIFT_COL_CMP_NE,
        SIFT_COL_CMP_LT,
        SIFT_COL_CMP_LE,
        SIFT_COL_CMP_GT,
        SIFT_COL_CMP_GE,
        SIFT_COL_CMP_IN,
        SIFT_COL_CMP_NOTIN,
        SIFT_COL_CMP_ISNULL,
        SIFT_COL_CMP_NOTNULL,
        SIFT_COL_CMP_PREFIX,
        SIFT_COL_CMP_CONTAINS,
        SIFT_COL_CMP_NOTCONTAINS,
        SIFT_COL_CMP_SUFFIX,
        SIFT_COL_CMP_ICONTAINS,
        SIFT_COL_CMP_SHAPE,
        SIFT_COL_CMP_KEY_EXISTS,
        SIFT_COL_CMP_JSON_TYPE,
        SIFT_COL_CMP_IPREFIX,
        SIFT_COL_CMP_IEQ,
        SIFT_COL_CMP_IIN,
        SIFT_COL_CMP_ARR_OVERLAP,
        SIFT_COL_CMP_ARR_CONTAINS,
    ];
    for (name, rust) in codes {
        assert_eq!(known.get(name), Some(&rust), "{name}");
    }
}

#[test]
fn rust_only_column_codes_keep_their_wire_values() {
    assert_eq!(SIFT_COLD_CODED, 0x0080);
    assert_eq!(SIFT_COLTAG_BOOLEAN, 3);
    assert_eq!(SIFT_COLTAG_ARRAY, 5);
    assert_eq!(SIFT_COLTAG_UNSURE, 8);
}
