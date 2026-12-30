//! pure-Rust CTE alternative decision rules, grouping-sets bounded
//! arithmetic interval prover, index-advice unit mapping, hybrid member retry,
//! star push clamping, series/semi helpers, and 3-valued unnest truth algebra.

pub(crate) const GSET_ARITH_MAX_ABS: f64 = 1e100;
pub(crate) const GSET_ARITH_MIN_NZ: f64 = 1e-100;

/// Interval magnitude bound for provably non-raising float8/numeric arithmetic
/// (`src/agg/plan/gsets_safe.c`).
#[derive(Copy, Clone, Default, PartialEq, Debug)]
pub struct ArithBound {
    pub max_abs: f64,
    pub min_nz: f64,
    pub nonzero: bool,
}

#[inline]
pub fn arith_const_bound(v: f64) -> Option<ArithBound> {
    if v.is_nan() || v.is_infinite() || v.abs() > GSET_ARITH_MAX_ABS {
        return None;
    }
    let a = v.abs();
    Some(ArithBound {
        max_abs: a,
        min_nz: a,
        nonzero: v != 0.0,
    })
}

/// Exact max absolute value for PostgreSQL integer widths (16, 32, 64 bits).
#[inline]
pub fn int_width_max_abs(bits: u8) -> f64 {
    match bits {
        16 => 32_768.0,
        32 => 2_147_483_648.0,
        64 => 9_223_372_036_854_775_808.0,
        _ => 0.0,
    }
}

/// Propagates `ArithBound` across `+` or `-` (`src/agg/plan/gsets_safe.c`).
#[inline]
pub fn arith_add_sub(a: ArithBound, b: ArithBound) -> Option<ArithBound> {
    let m = a.max_abs + b.max_abs;
    if m > GSET_ARITH_MAX_ABS {
        return None;
    }
    Some(ArithBound {
        max_abs: m,
        min_nz: 0.0,
        nonzero: false,
    })
}

/// Propagates `ArithBound` across `*` (`src/agg/plan/gsets_safe.c`).
#[inline]
pub fn arith_mul(a: ArithBound, b: ArithBound, is_f8: bool) -> Option<ArithBound> {
    let m = a.max_abs * b.max_abs;
    if m > GSET_ARITH_MAX_ABS {
        return None;
    }
    if is_f8
        && !(a.max_abs == 0.0
            || b.max_abs == 0.0
            || a.min_nz >= 1.0
            || b.min_nz >= 1.0
            || (a.min_nz > 0.0 && b.min_nz > 0.0 && a.min_nz * b.min_nz >= GSET_ARITH_MIN_NZ))
    {
        return None;
    }
    Some(ArithBound {
        max_abs: m,
        min_nz: if a.min_nz > 0.0 && b.min_nz > 0.0 {
            a.min_nz * b.min_nz
        } else {
            0.0
        },
        nonzero: a.nonzero && b.nonzero,
    })
}

/// Propagates `ArithBound` across `/` (`src/agg/plan/gsets_safe.c`).
#[inline]
pub fn arith_div(a: ArithBound, b: ArithBound, is_f8: bool) -> Option<ArithBound> {
    if !b.nonzero || b.min_nz <= 0.0 || a.max_abs / b.min_nz > GSET_ARITH_MAX_ABS {
        return None;
    }
    if is_f8 && a.max_abs > 0.0 && !(a.min_nz > 0.0 && a.min_nz / b.max_abs >= GSET_ARITH_MIN_NZ) {
        return None;
    }
    Some(ArithBound {
        max_abs: a.max_abs / b.min_nz,
        min_nz: if a.min_nz > 0.0 && b.max_abs > 0.0 {
            a.min_nz / b.max_abs
        } else {
            0.0
        },
        nonzero: a.nonzero,
    })
}

/// Maps a `date_bin` stride (microseconds) to an index-advice `date_trunc` unit name
/// (`src/agg/plan/index_advice.c`).
pub fn advice_trunc_unit(stride_us: i64) -> Option<&'static str> {
    const US_MIN: i64 = 60 * 1_000_000;
    const US_HOUR: i64 = 3600 * 1_000_000;
    const US_DAY: i64 = 86_400 * 1_000_000;
    match stride_us {
        US_MIN => Some("minute"),
        US_HOUR => Some("hour"),
        US_DAY => Some("day"),
        -1 => Some("month"),
        -2 => Some("week"),
        -3 => Some("quarter"),
        -4 => Some("year"),
        _ => None,
    }
}

/// CTE alternative join-order & parallel-append safety (`alternative_order_ok` in `agg/plan/cte/alternatives.c`).
#[inline]
pub fn cte_alt_order_ok(
    serial_append_needed: bool,
    trial_has_par_append: bool,
    full_join_order_needed: bool,
    hoisted: i32,
    bounded_union: bool,
    same_join_order: bool,
) -> bool {
    (!serial_append_needed || !trial_has_par_append)
        && (!full_join_order_needed || (hoisted == 0 && (bounded_union || same_join_order)))
}

/// CTE alternative aggregate acceptance check (`cte_alt_agg_ok`).
#[inline]
pub fn cte_alt_agg_ok(
    trial_has_agg: bool,
    union_scans_safe: bool,
    union_collapsed: bool,
    left_partials: bool,
    trial_has_family: bool,
    plain_has_family: bool,
) -> bool {
    (trial_has_agg && union_scans_safe)
        || (!union_collapsed && left_partials && trial_has_family && !plain_has_family)
}

/// Whether lateral CTE sharing beats the current best plan (`cte_plan_lateral_share_alternative`).
#[inline]
pub fn cte_lateral_beats(
    order_ok: bool,
    ds: i32,
    db: i32,
    cs: f64,
    extra: f64,
    cb: f64,
    fuzz: f64,
) -> bool {
    order_ok
        && if ds != db {
            ds < db
        } else {
            (cs + extra) * fuzz < cb
        }
}

/// Whether `sift_agg_members_again` should retry compiling without map members (`src/agg/plan/hybrid.c`).
#[inline]
pub fn agg_members_again(
    members: bool,
    reads_map_members: bool,
    ok: bool,
    int_casts: bool,
    exact_values: bool,
    members_raise: bool,
    has_post_filter: bool,
) -> bool {
    members
        && (reads_map_members || (!ok && int_casts))
        && !exact_values
        && (!ok || (members_raise && has_post_filter))
}

/// Clamps star-join integer push keys to `[tlo, thi]` (`fit_int_push` in `src/agg/star/keys.c`).
pub fn star_fit_int_keys(src: &[i64], tlo: i64, thi: i64, dst: &mut [i64]) -> usize {
    star_write_int_keys(src.iter().copied(), tlo, thi, dst)
}

pub fn star_write_int_keys(
    values: impl IntoIterator<Item = i64>,
    tlo: i64,
    thi: i64,
    dst: &mut [i64],
) -> usize {
    let mut n = 0;
    for (slot, value) in dst
        .iter_mut()
        .zip(values.into_iter().filter(|v| (tlo..=thi).contains(v)))
    {
        *slot = value;
        n += 1;
    }
    n
}

/// Clamps star-join integer push ranges to `[tlo, thi]` in place (`fit_int_push` in `src/agg/star/keys.c`).
pub fn star_fit_int_ranges(los: &mut [i64], his: &mut [i64], tlo: i64, thi: i64) -> usize {
    let n = los.len().min(his.len());
    let mut nr = 0usize;
    for i in 0..n {
        let lo = los[i].max(tlo);
        let hi = his[i].min(thi);
        if lo <= hi {
            los[nr] = lo;
            his[nr] = hi;
            nr += 1;
        }
    }
    nr
}

/// Lateral `generate_series` per-pair cost (`sift_agg_series_cost` in `src/agg/join/series_plan.c`).
#[inline]
pub fn series_cost_exact(pairs: f64, cpu_operator_cost: f64) -> f64 {
    pairs * cpu_operator_cost * 2.0
}

/// Semi-join tiny-relation skip threshold (`sift_agg_semi_paths` in `src/agg/join/semi.c`).
#[inline]
pub fn semi_rel_too_small(force: bool, pages: f64, tuples: f64) -> bool {
    !force && pages <= 2.0 && tuples <= 200.0
}

/// Three-valued SQL truth value (`0 = TRUE`, `1 = FALSE`, `2 = NULL`) (`src/agg/unnest/exists_flags.c`).
/// Applies `BooleanTest` (`booltesttype`: 0=IS_TRUE, 1=IS_NOT_TRUE, 2=IS_FALSE, 3=IS_NOT_FALSE, 4=IS_UNKNOWN, 5=IS_NOT_UNKNOWN)
/// or `NOT` (`is_not = true`) across all 3 inputs in `tv[0..3]`.
pub fn truth_apply_op(is_not: bool, booltesttype: u8, tv: &mut [u8; 3]) {
    if is_not {
        for v in tv.iter_mut() {
            *v = match *v {
                0 => 1,
                1 => 0,
                _ => 2,
            };
        }
    } else {
        let target: u8 = match booltesttype {
            0 | 1 => 0,
            2 | 3 => 1,
            _ => 2,
        };
        let positive = matches!(booltesttype, 0 | 2 | 4);
        for v in tv.iter_mut() {
            let eq = *v == target;
            *v = u8::from(eq != positive);
        }
    }
}

/// Bitmask of inputs for which the truth vector evaluates to `TRUE` (`TV_BIT(i)`).
#[inline]
pub fn truth_passes_mask(tv: [u8; 3]) -> u32 {
    let mut m = 0u32;
    for (i, &v) in tv.iter().enumerate() {
        if v == 0 {
            m |= 1u32 << (i as u32);
        }
    }
    m
}
