//! Pure-Rust Format 1 engine comparison, bound narrowing, walk budgeting, and virtual-attno rules (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;
use sift_abi::pg::{BOOLOID, FLOAT4OID, FLOAT8OID, INT8OID};
use sift_host::pg_consts_shared::{
    SIFT_AGG_JB_VATT, SIFT_AGG_JHELD_VATT, SIFT_AGG_JINT_VATT, SIFT_AGG_JMEMBER_VATT,
    SIFT_AGG_JPRES_VATT, SIFT_AGG_JTEXT_VATT, SIFT_AGG_JVIRT_SPAN, SIFT_AGG_JVIRT_VATT,
};

pub const SF1V_NONE: c_int = 0;
pub const SF1V_ALL: c_int = 2;
pub const SF1O_LT: c_int = 1;
pub const SF1O_LE: c_int = 2;
pub const SF1O_EQ: c_int = 3;
pub const SF1O_GE: c_int = 4;
pub const SF1O_GT: c_int = 5;
pub const SF1O_NE: c_int = 6;

pub const F1_AGG_JTYPE_VATT: c_int = SIFT_AGG_JVIRT_VATT;
pub const F1_AGG_JF8_VATT: c_int = SIFT_AGG_JVIRT_VATT + 2 * SIFT_AGG_JVIRT_SPAN;
pub const F1_LIKE_PREFIX: u32 = 2;
pub const F1P_NULL: c_int = 0;
pub const F1P_NOTNULL: c_int = 1;
pub const SF1P_CMP: c_int = 2;
pub const F1P_ANY: c_int = 3;
pub const F1P_AND: c_int = 4;
pub const F1P_OR: c_int = 5;
pub const F1P_CAL: c_int = 6;

pub const GORD_UNIT_FETCH: f64 = 16.0;
pub const GORD_VET_PAGE: f64 = 4.0;
pub const GORD_NEXT_FETCH: f64 = 0.25;
pub const GORD_PLAN_COVER: f64 = 0.9;

const BT_LESS: c_int = 1;
const BT_LESS_EQUAL: c_int = 2;
const BT_EQUAL: c_int = 3;
const BT_GREATER_EQUAL: c_int = 4;
const BT_GREATER: c_int = 5;

const SIFT_CAL_DAY: c_int = 1;
const SIFT_CAL_MONTH: c_int = 2;

#[inline]
pub const fn sift_rs_eng_cmp_holds(op: c_int, c: c_int) -> bool {
    match op {
        SF1O_LT => c < 0,
        SF1O_LE => c <= 0,
        SF1O_EQ => c == 0,
        SF1O_GE => c >= 0,
        SF1O_GT => c > 0,
        SF1O_NE => c != 0,
        _ => false,
    }
}

#[inline]
pub const fn sift_rs_eng_grain_in(cells: c_int, grain: c_int) -> bool {
    match grain {
        SIFT_CAL_DAY => (cells & crate::engine_logic::SIFT_AGG_CELL_DAY) != 0,
        SIFT_CAL_MONTH => (cells & crate::engine_logic::SIFT_AGG_CELL_MONTH) != 0,
        _ => (cells & crate::engine_logic::SIFT_AGG_CELL_YEAR) != 0,
    }
}

pub fn sift_rs_eng_int_bound_narrow(
    strat: c_int,
    v: i64,
    has_lo: &mut bool,
    lo: &mut i64,
    has_hi: &mut bool,
    hi: &mut i64,
) {
    let apply_end = |is_hi: bool,
                     strict: bool,
                     h_dst: &mut bool,
                     r_dst: &mut i64,
                     h_opp: &mut bool,
                     r_opp: &mut i64| {
        let e = if strict {
            let shifted = if is_hi {
                v.checked_sub(1)
            } else {
                v.checked_add(1)
            };
            match shifted {
                Some(x) => x,
                None => {
                    *h_opp = true;
                    *r_opp = if is_hi { 1 } else { 0 };
                    if is_hi { 0 } else { 1 }
                }
            }
        } else {
            v
        };
        *r_dst = if *h_dst {
            if is_hi {
                (*r_dst).min(e)
            } else {
                (*r_dst).max(e)
            }
        } else {
            e
        };
        *h_dst = true;
    };
    if strat == BT_LESS || strat == BT_LESS_EQUAL || strat == BT_EQUAL {
        apply_end(true, strat == BT_LESS, has_hi, hi, has_lo, lo);
    }
    if strat == BT_GREATER || strat == BT_GREATER_EQUAL || strat == BT_EQUAL {
        apply_end(false, strat == BT_GREATER, has_lo, lo, has_hi, hi);
    }
}

pub fn sift_rs_eng_strat_range(strat: c_int, v: i64, lo: &mut i64, hi: &mut i64) -> bool {
    let mut rlo = i64::MIN;
    let mut rhi = i64::MAX;
    if strat == BT_LESS {
        match v.checked_sub(1) {
            Some(x) => rhi = x,
            None => return false,
        }
    } else if strat == BT_GREATER {
        match v.checked_add(1) {
            Some(x) => rlo = x,
            None => return false,
        }
    } else {
        if strat != BT_GREATER_EQUAL {
            rhi = v;
        }
        if strat != BT_LESS_EQUAL {
            rlo = v;
        }
    }
    *lo = rlo;
    *hi = rhi;
    true
}

#[allow(clippy::too_many_arguments)]
pub fn sift_rs_eng_walk_budget_calc(
    rows: f64,
    relpages: f64,
    vis: f64,
    corr: f64,
    cur_rows: u64,
    skip_rows: u64,
    uquals: bool,
    out_budget: &mut u64,
) -> bool {
    let denom = 1.0 - corr * corr * (1.0 - GORD_NEXT_FETCH);
    let fetches = (rows / GORD_UNIT_FETCH
        + GORD_VET_PAGE * (1.0 - vis) * rows.min(relpages.max(1.0)))
        / denom;
    let skipped = if uquals { skip_rows.min(cur_rows) } else { 0 };
    let winners = rows.min((cur_rows - skipped) as f64);
    if fetches < winners {
        return false;
    }
    *out_budget = (fetches - winners) as u64;
    true
}

pub fn sift_rs_eng_walk_rows_est(
    pinned: bool,
    gord_cover: f64,
    ndistinct: f64,
    sel: f64,
    rows: u64,
    budget: u64,
) -> f64 {
    if !pinned && gord_cover < GORD_PLAN_COVER {
        return -1.0;
    }
    let rest = if pinned && ndistinct > 0.0 {
        (sel * ndistinct).min(1.0)
    } else {
        sel
    };
    let walked = (rows as f64) / rest.max(1e-9);
    if walked <= (budget as f64) {
        walked
    } else {
        -1.0
    }
}

#[inline]
pub const fn sift_agg_vatt_is_json(attno: c_int) -> bool {
    attno >= SIFT_AGG_JVIRT_VATT
}

#[inline]
pub const fn sift_agg_vatt_is_member(attno: c_int) -> bool {
    attno >= SIFT_AGG_JMEMBER_VATT
}

#[inline]
pub const fn sift_agg_vatt_leaf(attno: c_int) -> c_int {
    (attno - SIFT_AGG_JVIRT_VATT) % SIFT_AGG_JVIRT_SPAN
}

#[inline]
pub const fn sift_agg_vatt_is_presence(attno: c_int) -> bool {
    attno >= SIFT_AGG_JPRES_VATT && attno < SIFT_AGG_JPRES_VATT + SIFT_AGG_JVIRT_SPAN
}

#[inline]
pub const fn sift_agg_vatt_is_held(attno: c_int) -> bool {
    attno >= SIFT_AGG_JHELD_VATT && attno < SIFT_AGG_JHELD_VATT + SIFT_AGG_JVIRT_SPAN
}

#[inline]
pub const fn sift_agg_vatt_is_type(attno: c_int) -> bool {
    (attno >= F1_AGG_JTYPE_VATT && attno < SIFT_AGG_JTEXT_VATT) || sift_agg_vatt_is_presence(attno)
}

#[inline]
pub const fn sift_agg_vatt_is_int_cast(attno: c_int) -> bool {
    attno >= SIFT_AGG_JINT_VATT && attno < SIFT_AGG_JINT_VATT + SIFT_AGG_JVIRT_SPAN
}

#[inline]
pub const fn sift_agg_member_vatt(jmember: c_int, jsonb_cast: bool) -> c_int {
    SIFT_AGG_JMEMBER_VATT + 2 * (jmember - 1) + if jsonb_cast { 1 } else { 0 }
}

#[inline]
pub const fn sift_agg_jvatt_base(jtype: bool, jint: bool, typid: u32) -> c_int {
    if jtype {
        if typid == BOOLOID {
            SIFT_AGG_JPRES_VATT
        } else {
            F1_AGG_JTYPE_VATT
        }
    } else if jint {
        SIFT_AGG_JINT_VATT
    } else if typid == FLOAT8OID || typid == FLOAT4OID {
        F1_AGG_JF8_VATT
    } else if typid == BOOLOID {
        SIFT_AGG_JB_VATT
    } else if typid == INT8OID {
        SIFT_AGG_JHELD_VATT
    } else {
        SIFT_AGG_JTEXT_VATT
    }
}
