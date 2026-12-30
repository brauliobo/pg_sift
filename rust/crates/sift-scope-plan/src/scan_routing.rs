//! Pure-Rust scope routing, journal selection, and scope scan weight/cost helpers.

/// Sorts and deduplicates `keys` in place, returning the number of unique keys (`sift_agg_route_keys`).
pub fn sort_dedup_i64(keys: &mut [i64]) -> usize {
    if keys.is_empty() {
        return 0;
    }
    keys.sort_unstable();
    let mut w = 1usize;
    for r in 1..keys.len() {
        if keys[r] != keys[w - 1] {
            keys[w] = keys[r];
            w += 1;
        }
    }
    w
}

/// Journal preference rank for `col/scope/guard.c`:
/// - `2`: tagged by `scope_key`
/// - `1`: untagged (`tag == 0`)
/// - `0`: tagged by another column
#[inline]
pub const fn journal_rank_score(tag_att: i16, scope_key_att: i16) -> i32 {
    if tag_att == scope_key_att {
        2
    } else if tag_att == 0 {
        1
    } else {
        0
    }
}

/// Returns `(member_att, scope_key_att)` for hop `hop` (`col/scope/guard.c::sift_scope_hop_journal`).
#[inline]
pub const fn hop_journal_attrs(hop: i32, a: i16, b: i16) -> (i16, i16) {
    if hop == 2 { (b, a) } else { (a, b) }
}

/// Computes the parallel scan body cost for `agg/scope/scan.c::source_parallel_body`.
#[inline]
pub fn scope_parallel_body_cost(
    par_workers: i32,
    is_table: bool,
    parallel_scan: bool,
    leader_participation: bool,
    parallel_setup_cost: f64,
    body: f64,
) -> f64 {
    if par_workers <= 0 || is_table || !parallel_scan {
        return body;
    }
    let mut div = f64::from(par_workers);
    if leader_participation {
        let leader = 1.0 - 0.3 * f64::from(par_workers);
        if leader > 0.0 {
            div += leader;
        }
    }
    let par_cost = parallel_setup_cost + body / div.max(1.0);
    body.min(par_cost)
}
