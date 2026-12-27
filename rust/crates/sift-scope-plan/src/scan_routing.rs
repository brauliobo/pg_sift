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

/// Weight handling mode for one aggregate call in `agg/scope/scan.c`.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
#[repr(u8)]
pub enum ScopeWeightMode {
    Idempotent = 0,
    Scalable = 1,
    Loop = 2,
}

/// Classifies how a `SiftAggKind` handles multiplied row weights (`agg/scope/scan.c::weight_mode`).
///
/// `kind` matches `SiftAggKind` (`src/agg/engine.h`), `is_f64` is `sift_agg_class(typid) == SAGG_C_F64`.
#[inline]
pub const fn classify_scope_weight_mode(
    kind: u32,
    is_f64: bool,
    exact_float: bool,
) -> ScopeWeightMode {
    // SAGG_COUNT_STAR=0, SAGG_COUNT=1, SAGG_SUM=2, SAGG_AVG=3, SAGG_MIN=4, SAGG_MAX=5,
    // SAGG_COUNT_DISTINCT=6, SAGG_SUM_DISTINCT=7, SAGG_AVG_DISTINCT=8,
    // SAGG_BOOL_OR=11, SAGG_BOOL_AND=12, SAGG_ARG_MAX=14, SAGG_ARG_MIN=15, SAGG_GROUPING=18
    match kind {
        4 | 5 | 6 | 7 | 8 | 11 | 12 | 14 | 15 | 18 => ScopeWeightMode::Idempotent,
        0 | 1 => ScopeWeightMode::Scalable,
        2 | 3 => {
            if is_f64 && exact_float {
                ScopeWeightMode::Loop
            } else {
                ScopeWeightMode::Scalable
            }
        }
        _ => ScopeWeightMode::Loop,
    }
}

/// Splits a signed 64-bit integer into two 32-bit halves `(hi, lo)` for `ScopeSpec` packing.
#[inline]
pub const fn split_i64_hi_lo(v: i64) -> (i32, i32) {
    let u = v as u64;
    ((u >> 32) as u32 as i32, u as u32 as i32)
}

/// Joins `(hi, lo)` 32-bit halves back into a signed 64-bit integer.
#[inline]
pub const fn join_i64_hi_lo(hi: i32, lo: i32) -> i64 {
    (((hi as u32 as u64) << 32) | (lo as u32 as u64)) as i64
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
