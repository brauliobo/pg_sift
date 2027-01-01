//! Pure-Rust logic for `src/agg/join/period.c`:
//! period-dimension placement, bound pairing, range-CASE construction orchestration,
//! and unperiodizing when an ON clause coexists with a range.

use crate::agg_join::host::BT_GE;
use crate::agg_join::host::BT_GT;
use crate::agg_join::host::BT_LE;
use crate::agg_join::host::BT_LT;
use crate::agg_join::host::FN_DATERANGE_3;
use crate::agg_join::host::FN_INT4RANGE_3;
use crate::agg_join::host::FN_INT8RANGE_3;
use crate::agg_join::host::FN_TSRANGE_3;
use crate::agg_join::host::FN_TSTZRANGE_3;
use crate::agg_join::host::JM_ANTI_EQUI;
use crate::agg_join::host::JM_INNER_EQUI;
use crate::agg_join::host::JM_LEFT_EQUI;
use crate::agg_join::host::JM_RANGE_ANTI;
use crate::agg_join::host::JM_RANGE_LEFT;
use crate::agg_join::host::JM_RANGE_RIGHT;
use crate::agg_join::host::JM_RANGE_SEMI;
use crate::agg_join::host::JM_RANGE_SMALL;
use crate::agg_join::host::JM_RIGHT_EQUI;
use crate::agg_join::host::JM_SEMI_EQUI;
use crate::agg_join::host::OID_DATERANGE;
use crate::agg_join::host::OID_INT4RANGE;
use crate::agg_join::host::OID_INT8RANGE;
use crate::agg_join::host::OID_RANGE_CONTAINS_ELEM_OP;
use crate::agg_join::host::OID_RANGE_ELEM_CONTAINED_OP;
use crate::agg_join::host::OID_TSRANGE;
use crate::agg_join::host::OID_TSTZRANGE;
use sift_abi::pg::DATEOID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::INT8OID;
use sift_abi::pg::TIMESTAMPOID;
use sift_abi::pg::TIMESTAMPTZOID;

#[inline]
pub const fn range_of(elem: u32) -> (u32, u32) {
    match elem {
        DATEOID => (OID_DATERANGE, FN_DATERANGE_3),
        INT4OID => (OID_INT4RANGE, FN_INT4RANGE_3),
        INT8OID => (OID_INT8RANGE, FN_INT8RANGE_3),
        TIMESTAMPOID => (OID_TSRANGE, FN_TSRANGE_3),
        TIMESTAMPTZOID => (OID_TSTZRANGE, FN_TSTZRANGE_3),
        _ => (0, 0),
    }
}

#[inline]
pub const fn period_mode(mode: u32) -> u32 {
    match mode {
        JM_INNER_EQUI => JM_RANGE_SMALL,
        JM_LEFT_EQUI => JM_RANGE_LEFT,
        JM_SEMI_EQUI => JM_RANGE_SEMI,
        JM_ANTI_EQUI => JM_RANGE_ANTI,
        JM_RIGHT_EQUI => JM_RANGE_RIGHT,
        _ => 0,
    }
}

#[inline]
pub const fn equi_mode(mode: u32) -> u32 {
    match mode {
        JM_RANGE_SMALL => JM_INNER_EQUI,
        JM_RANGE_LEFT => JM_LEFT_EQUI,
        JM_RANGE_SEMI => JM_SEMI_EQUI,
        JM_RANGE_ANTI => JM_ANTI_EQUI,
        _ => JM_RIGHT_EQUI,
    }
}

#[inline]
pub const fn clause_level_ok(is_pushed_down: bool, mode: u32) -> bool {
    mode == JM_SEMI_EQUI || is_pushed_down == (mode == JM_INNER_EQUI)
}

pub const fn range_operand(op: u32) -> Option<bool> {
    match op {
        OID_RANGE_CONTAINS_ELEM_OP => Some(true),
        OID_RANGE_ELEM_CONTAINED_OP => Some(false),
        _ => None,
    }
}
pub const fn bound_strategy(strategy: i32, commuted: bool) -> Option<(bool, bool)> {
    match strategy {
        BT_LT | BT_LE | BT_GE | BT_GT => {
            Some((matches!(strategy, BT_LT | BT_LE) != commuted, matches!(strategy, BT_LE | BT_GE)))
        }
        _ => None,
    }
}
