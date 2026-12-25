//! Pure-Rust CTE join-order equivalence & swap matching over multi-word bitsets
//! (`src/agg/plan/cte_join_order.c`).

#[inline]
fn words_overlap(a: &[u64], b: &[u64]) -> bool {
    a.iter().zip(b.iter()).any(|(&x, &y)| (x & y) != 0)
}

/// Checks whether a single join-input pair `(x, y)` matches against the unions of
/// all other inputs `(x_other_scans, y_other_scans, y_other_raising)`:
/// - `(x_scans \ x_other_scans)` overlaps `(y_scans \ y_other_scans)`
/// - `(x_scans \ x_other_scans)` is disjoint from `y_other_scans`
/// - `x_raising` is disjoint from `y_other_raising`
pub fn join_input_pair_matches(
    x_scans: &[u64],
    x_other_scans: &[u64],
    x_raising: &[u64],
    y_scans: &[u64],
    y_other_scans: &[u64],
    y_other_raising: &[u64],
) -> bool {
    let mut overlaps_rewritten = false;
    let n = x_scans.len();
    for w in 0..n {
        let plain_only = x_scans[w] & !x_other_scans[w];
        let rewritten_only = y_scans[w] & !y_other_scans[w];
        if (plain_only & y_other_scans[w]) != 0 {
            return false;
        }
        if (plain_only & rewritten_only) != 0 {
            overlaps_rewritten = true;
        }
    }
    overlaps_rewritten && !words_overlap(x_raising, y_other_raising)
}

/// Checks whether `n_inputs` join inputs of `plain` and `rewritten` match in the same order
/// (`swapped == false`) or swapped order (`swapped == true`, requires `n_inputs == 2`).
///
/// Each input `i` occupies words `[i * stride .. (i + 1) * stride]` in the flat slices.
pub fn cte_join_orders_match(
    n_inputs: usize,
    stride: usize,
    plain_scans: &[u64],
    plain_raising: &[u64],
    rew_scans: &[u64],
    rew_raising: &[u64],
    swapped: bool,
) -> bool {
    if n_inputs == 0 || stride == 0 {
        return false;
    }
    if swapped && n_inputs != 2 {
        return false;
    }
    let need = n_inputs.saturating_mul(stride);
    if plain_scans.len() < need
        || plain_raising.len() < need
        || rew_scans.len() < need
        || rew_raising.len() < need
    {
        return false;
    }
    let mut a_other = vec![0u64; stride];
    let mut b_other = vec![0u64; stride];
    let mut b_other_raising = vec![0u64; stride];

    for i in 0..n_inputs {
        let bi = if swapped { 1 - i } else { i };
        a_other.fill(0);
        b_other.fill(0);
        b_other_raising.fill(0);
        for j in 0..n_inputs {
            if j == i {
                continue;
            }
            let bj = if swapped { 1 - j } else { j };
            let ao = j * stride;
            let bo = bj * stride;
            for w in 0..stride {
                a_other[w] |= plain_scans[ao + w];
                b_other[w] |= rew_scans[bo + w];
                b_other_raising[w] |= rew_raising[bo + w];
            }
        }
        let xo = i * stride;
        let yo = bi * stride;
        if !join_input_pair_matches(
            &plain_scans[xo..xo + stride],
            &a_other,
            &plain_raising[xo..xo + stride],
            &rew_scans[yo..yo + stride],
            &b_other,
            &b_other_raising,
        ) {
            return false;
        }
    }
    true
}
