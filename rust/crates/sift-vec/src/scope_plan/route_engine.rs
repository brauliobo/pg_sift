//! Pure routing helpers for scope route selection, share combination, and candidate eviction.

use core::ffi::CStr;

/// Maximum route candidates kept per `AggPlan`.
pub const ROUTE_CANDS_MAX: usize = 8;

/// Route-why reason strings indexed by code `1..=6`.
pub const fn route_why_text(code: u8) -> Option<&'static CStr> {
    match code {
        1 => Some(c"no_router"),
        2 => Some(c"no_card_stats"),
        3 => Some(c"est_share >= 1"),
        4 => Some(c"est_share > 0.60"),
        5 => Some(c"no_keys"),
        6 => Some(c"ord != 0"),
        _ => None,
    }
}

/// Pure predicate matching `routing_key` in `src/agg/scope/route_plan.c`.
pub const fn routing_key_ok(
    is_inner_or_semi: bool,
    is_src_attr: bool,
    kx: i32,
    kres: i32,
    first_row: bool,
    probed: bool,
) -> bool {
    is_inner_or_semi && is_src_attr && kx == 0 && kres == 0 && !first_row && !probed
}

/// Pure candidate comparison matching `sift_rs_route_cand_better` / `route_better`.
pub fn route_cand_better(share_a: f64, once_a: bool, share_b: f64, once_b: bool) -> bool {
    let a_prunes = share_a < 1.0;
    let b_prunes = share_b < 1.0;
    if a_prunes != b_prunes {
        return a_prunes;
    }
    if share_a != share_b {
        return share_a < share_b;
    }
    once_a && !once_b
}

/// Pure combined route share across a chain of scope routes (`sift_agg_scope_plan_route_share`).
pub fn combine_route_chain_shares(head_share: f64, head_why_code: u8, next_shares: &[f64]) -> (f64, u8) {
    let mut share = head_share;
    let mut why = head_why_code;
    for &ns in next_shares {
        if ns < 1.0 {
            share = if share < 1.0 { share * ns } else { ns };
            why = 0;
        }
    }
    (share, why)
}

/// Pure `sift_agg_scope_route_price` decision: returns `Some(rshare)` if `key_share` updates.
pub fn route_price_join_share(input_rows: f64, rel_rows: f64, elem_tuples: Option<f64>) -> f64 {
    let mult = elem_tuples.map_or(1.0, |t| t.max(1.0));
    let denom = (rel_rows * mult).max(1.0);
    (input_rows / denom).min(1.0)
}

/// Pure dedup/eviction insertion into a fixed-size candidate table (for `route_plan.c`).
///
/// Returns `(action, slot, new_len)` where `action`: `0` = skip, `1` = write at `slot`.
pub fn route_cand_insert_slot(
    shares: &[f64],
    onces: &[bool],
    dup_idx: i32,
    cand_share: f64,
    cand_once: bool,
) -> (u8, usize, usize) {
    let n = shares.len().min(onces.len());
    if dup_idx >= 0 && (dup_idx as usize) < n {
        let idx = dup_idx as usize;
        if route_cand_better(cand_share, cand_once, shares[idx], onces[idx]) {
            return (1, idx, n);
        }
        return (0, idx, n);
    }
    if n < ROUTE_CANDS_MAX {
        return (1, n, n + 1);
    }
    let mut worst = 0usize;
    for i in 1..n {
        if route_cand_better(shares[worst], onces[worst], shares[i], onces[i]) {
            worst = i;
        }
    }
    if route_cand_better(cand_share, cand_once, shares[worst], onces[worst]) { (1, worst, n) } else { (0, worst, n) }
}
