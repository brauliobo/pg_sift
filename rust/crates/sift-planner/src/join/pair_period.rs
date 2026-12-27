//! Safe-Rust join pair-column validation and period bounds-range AST planning for
//! `src/agg/join/{pairs,period}.c`.

use sift_abi::pg::{
    BTLESS_STRATEGY_NUMBER, BTLESSEQUAL_STRATEGY_NUMBER, DATEOID, INT4OID, INT8OID,
};

use crate::plan_tail::SIFT_AGG_XFLAG_VATT;
use crate::plan_tail::SIFT_AGG_XTESTS;
use crate::plan_tail::upsert_bounded_slot;

/// PostgreSQL `datatype/timestamp.h` constants for finite `DATE` boundary clamping.
pub(crate) const PG_POSTGRES_EPOCH_JDATE: i32 = 2_451_545;
pub(crate) const PG_DATE_END_JULIAN: i32 = 2_147_483_494;

/// Last representable finite `DateADT` value (`DATE_END_JULIAN - POSTGRES_EPOCH_JDATE - 1`).
pub const PG_DATE_LAST_FINITE_DAY: i32 = PG_DATE_END_JULIAN - PG_POSTGRES_EPOCH_JDATE - 1;

/// Validates that an `INDEX_VAR` attribute references a live test-flag slot in `xseed`.
#[inline]
pub const fn pair_flag_attno_valid(attno: i32, ntests: i32) -> bool {
    let limit = if ntests < 0 {
        0
    } else if ntests > SIFT_AGG_XTESTS {
        SIFT_AGG_XTESTS
    } else {
        ntests
    };
    attno >= SIFT_AGG_XFLAG_VATT && (attno - SIFT_AGG_XFLAG_VATT) < limit
}

/// Plans reuse or insertion of a residual pair column slot in `SiftAggExt.rcol`.
#[inline]
pub const fn pair_resid_slot_plan(
    nrcol: usize,
    max_resid: usize,
    found_idx: Option<usize>,
) -> Option<(usize, bool)> {
    upsert_bounded_slot(nrcol, max_resid, found_idx)
}

/// Combines query-level flags to decide whether join planning requires a blocking node above.
#[allow(clippy::too_many_arguments)]
#[inline]
pub fn pair_need_block(
    has_limit: bool,
    tuple_fraction: f64,
    has_window: bool,
    has_srf: bool,
    sorts_raise: bool,
    having_raises: bool,
    tlist_raises: bool,
) -> bool {
    has_limit
        || tuple_fraction > 0.0
        || has_window
        || has_srf
        || sorts_raise
        || having_raises
        || tlist_raises
}

/// Pure AST construction plan for `period.c:build_bounds_range_ast`.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct BoundsRangePlan {
    pub date_last_finite_day: i32,
    pub cmp_strategy: i32,
    pub flags: [u8; 3],
    pub int_max_nullif_width: u8,
    pub need_date_lo_arm: bool,
    pub date_lo_unbounded: bool,
    pub need_date_hi_arm: bool,
    pub date_hi_flags: [u8; 3],
}

/// Computes the range-constructor flags, comparison strategy, and overflow-guard CASE arms.
#[inline]
pub const fn plan_bounds_range(typid: u32, lo_inc: bool, hi_inc: bool) -> BoundsRangePlan {
    let flags = [
        if lo_inc { b'[' } else { b'(' },
        if hi_inc { b']' } else { b')' },
        0,
    ];
    let cmp_strategy = if lo_inc {
        BTLESSEQUAL_STRATEGY_NUMBER
    } else {
        BTLESS_STRATEGY_NUMBER
    };
    let int_max_nullif_width = if hi_inc && typid == INT4OID {
        4
    } else if hi_inc && typid == INT8OID {
        8
    } else {
        0
    };
    let need_date_lo_arm = typid == DATEOID && !lo_inc;
    let need_date_hi_arm = typid == DATEOID && hi_inc;
    let date_hi_flags = if lo_inc { *b"[)\0" } else { *b"()\0" };
    BoundsRangePlan {
        date_last_finite_day: PG_DATE_LAST_FINITE_DAY,
        cmp_strategy,
        flags,
        int_max_nullif_width,
        need_date_lo_arm,
        date_lo_unbounded: hi_inc,
        need_date_hi_arm,
        date_hi_flags,
    }
}
