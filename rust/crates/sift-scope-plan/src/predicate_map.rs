//! Pure-Rust predicate strategy, numeric range mapping, and column-class
//! predicate-kind classification (`#![forbid(unsafe_code)]`).

use crate::window::{BT_EQUAL, BT_GREATER, BT_GREATER_EQUAL, BT_LESS, BT_LESS_EQUAL};
use core::ffi::c_int;
use sift_abi::agg::{SAGG_C_BOOL, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_TEXT};
use sift_abi::pg::{
    BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID,
    TIMESTAMPTZOID, VARCHAROID, VARHDRSZ,
};

pub const NUM_AT: u32 = 0;
pub const NUM_INSIDE: u32 = 1;
pub const NUM_ABOVE: u32 = 2;
pub const NUM_BELOW: u32 = 3;
pub const NUM_NAN: u32 = 4;

/// Predicate operator constants matching `sift_plan_ir::plan_consts` / `sift_f2_agg`.
const OP_EQ: u32 = 0;
const OP_NE: u32 = 1;
const OP_LT: u32 = 2;
const OP_LE: u32 = 3;
const OP_GT: u32 = 4;
const OP_GE: u32 = 5;
const OP_IN: u32 = 6;
const OP_NOT_NULL: u32 = 8;

/// Predicate kind constants matching `sift_host::pg_consts_shared` (`SPK_*`).
const KIND_INT: u32 = 0;
const KIND_F64: u32 = 1;
const KIND_STR: u32 = 2;

#[inline]
pub const fn numeric_typmod_scale(typmod: i32) -> c_int {
    (((typmod - VARHDRSZ) & 0x7ff) ^ 1024) - 1024
}

#[inline]
pub const fn filter_op_of(strategy: c_int) -> Option<u32> {
    match strategy {
        BT_LESS => Some(OP_LT),
        BT_LESS_EQUAL => Some(OP_LE),
        BT_EQUAL => Some(OP_EQ),
        BT_GREATER_EQUAL => Some(OP_GE),
        BT_GREATER => Some(OP_GT),
        _ => None,
    }
}

pub fn filter_num_map(op: u32, place: u32, key: i64) -> Option<(u32, i64)> {
    let lower = op == OP_LT || op == OP_LE;
    let (mapped_op, raw_i) = match place {
        NUM_AT => (op, key),
        NUM_INSIDE => (
            if op == OP_EQ {
                OP_IN
            } else if op == OP_NE {
                OP_NOT_NULL
            } else if lower {
                OP_LE
            } else {
                OP_GT
            },
            key,
        ),
        NUM_ABOVE => (
            if op == OP_EQ {
                OP_IN
            } else if op == OP_NE {
                OP_NOT_NULL
            } else if lower {
                OP_LE
            } else {
                OP_GT
            },
            i64::MAX,
        ),
        NUM_BELOW => (
            if op == OP_EQ || lower {
                OP_IN
            } else {
                OP_NOT_NULL
            },
            0,
        ),
        NUM_NAN => (
            if op == OP_EQ || op == OP_GE {
                OP_GT
            } else if op == OP_NE || op == OP_LT {
                OP_LE
            } else if op == OP_LE {
                OP_NOT_NULL
            } else {
                OP_IN
            },
            i64::MAX,
        ),
        _ => return None,
    };
    let final_i = if mapped_op == OP_IN || mapped_op == OP_NOT_NULL {
        0
    } else {
        raw_i
    };
    Some((mapped_op, final_i))
}

pub fn filter_pred_kind(col_class: u32, coltype: u32, valtype: u32, op: u32) -> Option<u32> {
    let is_int = |t: u32| matches!(t, INT2OID | INT4OID | INT8OID);
    let is_text = |t: u32| matches!(t, TEXTOID | VARCHAROID);
    match col_class {
        SAGG_C_I32 | SAGG_C_I64 | SAGG_C_BOOL => ((is_int(coltype) && is_int(valtype))
            || (coltype == valtype
                && matches!(coltype, DATEOID | TIMESTAMPOID | TIMESTAMPTZOID | BOOLOID)))
        .then_some(KIND_INT),
        SAGG_C_F64 => (valtype == FLOAT4OID || valtype == FLOAT8OID).then_some(KIND_F64),
        SAGG_C_TEXT => {
            (is_text(valtype) && (op == OP_EQ || op == OP_NE || op == OP_IN)).then_some(KIND_STR)
        }
        _ => None,
    }
}
