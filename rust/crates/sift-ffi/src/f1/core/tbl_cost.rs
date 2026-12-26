//! C-ABI FFI exports for Format 1 `sift_table` planner cost formulas (`src/table/f1/cost.h`),
//! replacing the arithmetic core of `src/table/f1/cost.c`.

use crate::f1::consts::MAX_HEAP_TUPLES_PER_PAGE;
const SIFT_TBL_COST_UNIT_US: f64 = 10.0;
const SIFT_TBL_F1_BUILD_US: f64 = 0.15;
const SIFT_TBL_F1_BLOCK_US: f64 = 4.0;
const SIFT_TBL_F1_FETCH_US: f64 = 1.2;
const SIFT_TBL_F1_FETCH_NEXT_US: f64 = 0.5;
const SIFT_TBL_F1_VISIT_US: f64 = 1.2;
const SIFT_TBL_F1_SCAN_ROW_US: f64 = 0.3;
const SIFT_TBL_F1_NUMBER_US: f64 = 1.5;
const SIFT_TBL_F1_STRING_US: f64 = 0.2;
const SIFT_TBL_F1_UNIT_BLOCK_US: f64 = 22.0;
const SIFT_TBL_F1_UNIT_FETCH_US: f64 = 650.0;

#[inline]
fn touched_blocks(tuples: f64, rows: f64) -> f64 {
    let blocks = (tuples / MAX_HEAP_TUPLES_PER_PAGE as f64).ceil().max(1.0);
    blocks * (1.0 - (1.0 - 1.0 / blocks).powf(rows))
}

/// Computes expected distinct values of one attribute in a page window.
pub extern "C" fn sift_rs_f1_tbl_window_distinct(
    stadistinct: f64,
    tuples: f64,
    has_stat: bool,
) -> f64 {
    let window = tuples.clamp(1.0, MAX_HEAP_TUPLES_PER_PAGE as f64);
    if !has_stat {
        return window;
    }
    let nd = if stadistinct < 0.0 {
        -stadistinct * tuples
    } else {
        stadistinct
    };
    if nd <= 1.0 {
        1.0
    } else {
        nd * (1.0 - (1.0 - 1.0 / nd).powf(window))
    }
}

/// Accumulates one column's block/fetch vector decode microseconds (`kind`: 0=fixed, 1=string, 2=other).
///
/// # Safety
/// `block_us` and `fetch_us` must be writable.
pub unsafe extern "C" fn sift_rs_f1_tbl_add_col_price(
    kind: u8,
    distinct: f64,
    block_us: *mut f64,
    fetch_us: *mut f64,
) {
    if block_us.is_null() || fetch_us.is_null() {
        return;
    }
    let (db, df) = match kind {
        0 => (SIFT_TBL_F1_NUMBER_US, SIFT_TBL_F1_NUMBER_US),
        1 => {
            let s = SIFT_TBL_F1_STRING_US * distinct;
            (s, s)
        }
        _ => (SIFT_TBL_F1_UNIT_BLOCK_US, SIFT_TBL_F1_UNIT_FETCH_US),
    };
    // SAFETY: caller guarantees `block_us` and `fetch_us` are writable.
    unsafe {
        *block_us += db;
        *fetch_us += df;
    }
}

/// Computes Format 1 `sift_table` index-scan or index-only-scan fetch price.
pub extern "C" fn sift_rs_f1_tbl_index_price(
    is_ios: bool,
    allvisfrac: f64,
    tuples: f64,
    rows: f64,
    correlation: f64,
    block_us: f64,
    fetch_us: f64,
) -> f64 {
    if is_ios {
        return rows * (1.0 - allvisfrac) * SIFT_TBL_F1_VISIT_US / SIFT_TBL_COST_UNIT_US;
    }
    let ordered = correlation * correlation;
    (rows
        * (SIFT_TBL_F1_BUILD_US
            + ordered * SIFT_TBL_F1_FETCH_NEXT_US
            + (1.0 - ordered) * (SIFT_TBL_F1_FETCH_US + fetch_us))
        + ordered * touched_blocks(tuples, rows) * block_us)
        / SIFT_TBL_COST_UNIT_US
}

/// Computes Format 1 `sift_table` bitmap-scan fetch price.
pub extern "C" fn sift_rs_f1_tbl_bitmap_price(tuples: f64, rows: f64, block_us: f64) -> f64 {
    (touched_blocks(tuples, rows) * (SIFT_TBL_F1_BLOCK_US + block_us) + rows * SIFT_TBL_F1_BUILD_US)
        / SIFT_TBL_COST_UNIT_US
}

/// Computes Format 1 `sift_table` sequential scan row-build cost surcharge.
pub extern "C" fn sift_rs_f1_tbl_seq_cost_add(
    rel_tuples: f64,
    path_rows: f64,
    rel_rows: f64,
) -> f64 {
    rel_tuples * path_rows / rel_rows * SIFT_TBL_F1_SCAN_ROW_US / SIFT_TBL_COST_UNIT_US
}
