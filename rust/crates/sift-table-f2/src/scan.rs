const SIFT_TBL_ROWS_PER_VBLOCK: u16 = 291;
const SIFT_TBL_F2_FETCH_ROW_US: f64 = 40.0;
const SIFT_TBL_F2_FETCH_ATTR_US: f64 = 6.0;

/// Computes the F2 index fetch cost for an `IndexPath` (`cost_hook.c`).
pub fn tbl_f2_fetch_cost(
    is_index_only: bool,
    nrows: f64,
    nattrs: i32,
    bounded_key_follows_storage: bool,
    cost_unit_us: f64,
) -> f64 {
    if is_index_only {
        return 0.0;
    }
    let attrs = nattrs.max(1) as f64;
    let cell_us = attrs * SIFT_TBL_F2_FETCH_ATTR_US;
    if nrows > 1.0 && cell_us < SIFT_TBL_F2_FETCH_ROW_US && bounded_key_follows_storage {
        let blocks = 1.0 + (nrows - 1.0) / (SIFT_TBL_ROWS_PER_VBLOCK as f64);
        return (blocks * SIFT_TBL_F2_FETCH_ROW_US + (nrows - blocks) * cell_us) / cost_unit_us;
    }
    nrows * SIFT_TBL_F2_FETCH_ROW_US / cost_unit_us
}
