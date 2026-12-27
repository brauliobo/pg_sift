//! Exact ordered-set (`percentile_disc`, `percentile_cont`) index calculations
//! (`src/agg/pct.c`).

/// Computes the two bracketing 0-based sorted indices `(lo, hi)` for `percentile_cont(q)`
/// over `n` rows (`sift_agg_pct_positions` in `src/agg/pct.c`).
#[inline]
pub fn pct_cont_positions(fraction: f64, n: usize) -> (usize, usize) {
    let at = fraction * ((n - 1) as f64);
    (at.floor() as usize, at.ceil() as usize)
}

/// Computes the 0-based sorted index for `percentile_disc(q)` over `n` rows
/// (`sift_agg_pct_disc_pos` in `src/agg/pct.c`).
#[inline]
pub fn pct_disc_position(fraction: f64, n: usize) -> usize {
    let pos = (fraction * (n as f64)).ceil() as i64;
    if pos <= 1 {
        0
    } else if (pos as usize) >= n {
        n - 1
    } else {
        (pos - 1) as usize
    }
}
