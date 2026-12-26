//! Live C-ABI exports for `src/agg/filter/pg.c` pure predicate mapping and serialization.

use core::ffi::{c_int, c_void};

use crate::agg1_exec_ffi::{
    BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, SAGG_C_BOOL, SAGG_C_F64,
    SAGG_C_I32, SAGG_C_I64, SAGG_C_TEXT, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID, VARCHAROID,
};

// `SiftPredOp` discriminants (`src/agg/filter/eval.h`).
use crate::abi::consts::SPO_NE;
use crate::agg::plan::consts::SPO_EQ;
const SPO_LT: u32 = 2;
const SPO_LE: u32 = 3;
use crate::abi::consts::SPO_GT;
const SPO_GE: u32 = 5;
use crate::abi::consts::SPO_IN;
use crate::abi::consts::SPO_NOT_NULL;

// `SiftPredKind` discriminants (`src/agg/filter/eval.h`).
use crate::abi::consts::SPK_F64;
use crate::abi::consts::SPK_INT;
use crate::abi::consts::SPK_STR;

// PostgreSQL btree strategy numbers (`access/stratnum.h`).
const BT_LESS: c_int = 1;
const BT_LESS_EQUAL: c_int = 2;
const BT_EQUAL: c_int = 3;
const BT_GREATER_EQUAL: c_int = 4;
const BT_GREATER: c_int = 5;

// `NumPlace` discriminants.
const NUM_AT: u32 = 0;
const NUM_INSIDE: u32 = 1;
const NUM_ABOVE: u32 = 2;
const NUM_BELOW: u32 = 3;
const NUM_NAN: u32 = 4;

use sift_abi::pg::VARHDRSZ;

/// Decodes the display scale from a PostgreSQL `numeric(p, s)` typmod (`sift_agg_numeric_typmod_scale`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_numeric_typmod_scale(typmod: i32) -> c_int {
    (((typmod - VARHDRSZ) & 0x7ff) ^ 1024) - 1024
}

pub(crate) fn filter_op_of(strategy: c_int) -> Option<u32> {
    match strategy {
        BT_LESS => Some(SPO_LT),
        BT_LESS_EQUAL => Some(SPO_LE),
        BT_EQUAL => Some(SPO_EQ),
        BT_GREATER_EQUAL => Some(SPO_GE),
        BT_GREATER => Some(SPO_GT),
        _ => None,
    }
}

pub(crate) fn filter_num_map(op: u32, place: u32, key: i64) -> Option<(u32, i64)> {
    let lower = op == SPO_LT || op == SPO_LE;
    let (mapped_op, raw_i) = match place {
        NUM_AT => (op, key),
        NUM_INSIDE => (
            if op == SPO_EQ {
                SPO_IN
            } else if op == SPO_NE {
                SPO_NOT_NULL
            } else if lower {
                SPO_LE
            } else {
                SPO_GT
            },
            key,
        ),
        NUM_ABOVE => (
            if op == SPO_EQ {
                SPO_IN
            } else if op == SPO_NE {
                SPO_NOT_NULL
            } else if lower {
                SPO_LE
            } else {
                SPO_GT
            },
            i64::MAX,
        ),
        NUM_BELOW => (
            if op == SPO_EQ || lower {
                SPO_IN
            } else {
                SPO_NOT_NULL
            },
            0,
        ),
        NUM_NAN => (
            if op == SPO_EQ || op == SPO_GE {
                SPO_GT
            } else if op == SPO_NE || op == SPO_LT {
                SPO_LE
            } else if op == SPO_LE {
                SPO_NOT_NULL
            } else {
                SPO_IN
            },
            i64::MAX,
        ),
        _ => return None,
    };
    let final_i = if mapped_op == SPO_IN || mapped_op == SPO_NOT_NULL {
        0
    } else {
        raw_i
    };
    Some((mapped_op, final_i))
}

pub(crate) fn filter_pred_kind(col_class: u32, coltype: u32, valtype: u32, op: u32) -> Option<u32> {
    let is_int = |t: u32| matches!(t, INT2OID | INT4OID | INT8OID);
    let is_text = |t: u32| matches!(t, TEXTOID | VARCHAROID);
    match col_class {
        SAGG_C_I32 | SAGG_C_I64 | SAGG_C_BOOL => ((is_int(coltype) && is_int(valtype))
            || (coltype == valtype
                && matches!(coltype, DATEOID | TIMESTAMPOID | TIMESTAMPTZOID | BOOLOID)))
        .then_some(SPK_INT),
        SAGG_C_F64 => (valtype == FLOAT4OID || valtype == FLOAT8OID).then_some(SPK_F64),
        SAGG_C_TEXT => {
            (is_text(valtype) && (op == SPO_EQ || op == SPO_NE || op == SPO_IN)).then_some(SPK_STR)
        }
        _ => None,
    }
}

/// Unused-import guard for `c_void`.
pub const _FILTER_PG_READY: usize = core::mem::size_of::<*mut c_void>();
