//! Format 1 aggregate/order/unnest engine cutover (`src/col/f1_engine/*.c`).

pub mod cube_abi;
pub mod cube_orch;
pub mod cube_sinks;
pub mod gorder;
pub mod gorder_exec;
pub mod misc_driver;
pub mod misc_orch;
pub mod misc_test_sql;
pub mod pagg_sql;
pub mod preagg;
pub mod preagg_eval_ffi;
pub mod preagg_orch;
pub mod unnest;
pub mod unnest_driver;
pub mod unnest_exec;
pub mod unnest_orch;

use core::ffi::c_int;

pub const SF1V_NONE: c_int = 0;
pub const SF1V_SOME: c_int = 1;
pub const SF1V_ALL: c_int = 2;

pub const SF1O_LT: c_int = 1;
pub const SF1O_LE: c_int = 2;
pub const SF1O_EQ: c_int = 3;
pub const SF1O_GE: c_int = 4;
pub const SF1O_GT: c_int = 5;
pub const SF1O_NE: c_int = 6;

pub const SIFT_CAL_DAY: c_int = 1;
pub const SIFT_CAL_MONTH: c_int = 2;
pub const SIFT_AGG_CELL_DAY: c_int = 1;
pub const SIFT_AGG_CELL_MONTH: c_int = 2;
pub const SIFT_AGG_CELL_YEAR: c_int = 4;

pub const BT_LESS: c_int = 1;
pub const BT_LESS_EQUAL: c_int = 2;
pub const BT_EQUAL: c_int = 3;
pub const BT_GREATER_EQUAL: c_int = 4;
pub const BT_GREATER: c_int = 5;

const GORD_UNIT_FETCH: f64 = 16.0;
const GORD_VET_PAGE: f64 = 4.0;
const GORD_NEXT_FETCH: f64 = 0.25;
const GORD_PLAN_COVER: f64 = 0.9;

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_eng_cmp_holds(op: c_int, c: c_int) -> bool {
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

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_eng_grain_in(cells: c_int, grain: c_int) -> bool {
    match grain {
        SIFT_CAL_DAY => (cells & SIFT_AGG_CELL_DAY) != 0,
        SIFT_CAL_MONTH => (cells & SIFT_AGG_CELL_MONTH) != 0,
        _ => (cells & SIFT_AGG_CELL_YEAR) != 0,
    }
}

/// # Safety
/// `has_lo`, `lo`, `has_hi`, `hi` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_eng_int_bound_narrow(
    strat: c_int,
    v: i64,
    has_lo: *mut bool,
    lo: *mut i64,
    has_hi: *mut bool,
    hi: *mut i64,
) {
    // SAFETY: out pointers are non-null.
    let (hlo, rlo, hhi, rhi) = unsafe { (&mut *has_lo, &mut *lo, &mut *has_hi, &mut *hi) };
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
        apply_end(true, strat == BT_LESS, hhi, rhi, hlo, rlo);
    }
    if strat == BT_GREATER || strat == BT_GREATER_EQUAL || strat == BT_EQUAL {
        apply_end(false, strat == BT_GREATER, hlo, rlo, hhi, rhi);
    }
}

/// # Safety
/// `lo`, `hi` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_eng_strat_range(
    strat: c_int,
    v: i64,
    lo: *mut i64,
    hi: *mut i64,
) -> bool {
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
    // SAFETY: out pointers are non-null.
    unsafe {
        *lo = rlo;
        *hi = rhi;
    }
    true
}

/// # Safety
/// `out_budget` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_eng_walk_budget_calc(
    rows: f64,
    relpages: f64,
    vis: f64,
    corr: f64,
    cur_rows: u64,
    skip_rows: u64,
    uquals: bool,
    out_budget: *mut u64,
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
    // SAFETY: `out_budget` is non-null.
    unsafe { *out_budget = (fetches - winners) as u64 };
    true
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_eng_walk_rows_est(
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
