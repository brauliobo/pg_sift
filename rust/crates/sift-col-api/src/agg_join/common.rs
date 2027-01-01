use sift_abi::pg::BOOLOID;
use sift_abi::pg::DATEOID;
use sift_abi::pg::FIRST_NORMAL_OID;
use sift_abi::pg::FLOAT4OID;
use sift_abi::pg::FLOAT8OID;
use sift_abi::pg::INT2OID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::INT8OID;
use sift_abi::pg::NUMERICOID;
use sift_abi::pg::TEXTOID;
use sift_abi::pg::TIMESTAMPOID;
use sift_abi::pg::TIMESTAMPTZOID;
use sift_abi::pg::VARCHAROID;
use std::collections::HashSet;

use crate::agg_join::host::CLS_BOOL;
use crate::agg_join::host::CLS_F64;
use crate::agg_join::host::CLS_I32;
use crate::agg_join::host::CLS_I64;
use crate::agg_join::host::CLS_TEXT;

#[inline]
pub const fn is_text_oid(t: u32) -> bool {
    t == TEXTOID || t == VARCHAROID
}

#[inline]
pub const fn is_int_oid(t: u32) -> bool {
    t == INT2OID || t == INT4OID || t == INT8OID
}

#[inline]
pub const fn is_float_oid(t: u32) -> bool {
    t == FLOAT4OID || t == FLOAT8OID
}

#[inline]
pub const fn date_ts_pair(a: u32, b: u32) -> bool {
    (a == DATEOID && b == TIMESTAMPOID) || (a == TIMESTAMPOID && b == DATEOID)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyComparison {
    Compatible,
    Incompatible,
    Text,
    Image,
}

pub fn key_comparison(f: u32, d: u32) -> KeyComparison {
    use KeyComparison::*;
    if is_text_oid(f) && is_text_oid(d) {
        Text
    } else if (is_int_oid(f) && is_int_oid(d))
        || (is_float_oid(f) && is_float_oid(d))
        || date_ts_pair(f, d)
        || (f == d && matches!(f, DATEOID | TIMESTAMPOID | TIMESTAMPTZOID | BOOLOID | NUMERICOID))
    {
        Compatible
    } else if f == d {
        Image
    } else {
        Incompatible
    }
}

pub fn native_key_class(class: u32) -> bool {
    matches!(class, CLS_I32 | CLS_I64 | CLS_F64 | CLS_BOOL | CLS_TEXT)
}

pub fn dense_span(rows: f64, width: i32, span: f64, bytes: f64) -> (f64, bool) {
    let sparse = bytes < 0. || bytes > 2. * dim_hash_bytes_calc(rows, width);
    (if sparse { 0. } else { span }, sparse)
}

pub fn ec_equates(children: impl IntoIterator<Item = bool>) -> bool {
    children.into_iter().filter(|child| !child).nth(1).is_some()
}

pub fn std_ec_ops(families: impl IntoIterator<Item = u32>, sources: impl IntoIterator<Item = Option<u32>>) -> bool {
    families.into_iter().any(|oid| oid < FIRST_NORMAL_OID)
        && sources.into_iter().all(|op| op.is_some_and(|oid| oid < FIRST_NORMAL_OID))
}

pub fn join_for_clauses<T: Copy + Eq + std::hash::Hash>(
    clauses: impl IntoIterator<Item = T>,
) -> impl Iterator<Item = T> {
    let mut seen = HashSet::new();
    clauses.into_iter().filter(move |&clause| seen.insert(clause))
}

#[inline]
pub fn dim_hash_bytes_calc(rows: f64, width: i32) -> f64 {
    rows * (width as f64 + 48.0)
}
