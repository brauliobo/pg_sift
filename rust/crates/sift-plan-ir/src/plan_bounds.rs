//! pure-Rust IR helpers replacing refusal tracking helpers, TID bound
//! narrowing, aggregate kind classification, calendar step/run algebra, JSONB
//! float-to-int exactness checks, and text qual operator classification.

use crate::agg2_time_bounds::USECS_PER_MINUTE;
use sift_abi::pg::USECS_PER_DAY;
pub use sift_abi::pg::USECS_PER_HOUR;
use sift_abi::pg::USECS_PER_SEC;
pub(crate) const DAYS_PER_YEAR: f64 = 365.25;
pub(crate) const MONTHS_PER_YEAR: f64 = 12.0;
pub(crate) const US_MONTH: f64 = (USECS_PER_DAY as f64) * DAYS_PER_YEAR / MONTHS_PER_YEAR;
pub(crate) const US_YEAR: f64 = (USECS_PER_DAY as f64) * DAYS_PER_YEAR;
pub(crate) const PG_COST_FUZZ: f64 = 1.01;

/// Refusal category display name (`sift_agg_refusal_cat_name`).
pub fn refusal_cat_name(cat: u32) -> &'static str {
    match cat {
        1 => "eval-order",
        2 => "budget",
        3 => "child-unavailable",
        _ => "shape",
    }
}

/// Maps plan arm name to `SiftAggPlanArm` discriminant (`sift_agg_plan_arm_from_name`).
pub fn plan_arm_from_name(name: &str) -> u32 {
    match name {
        "single" => 1,
        "topn" => 2,
        "two_level" => 3,
        _ => 0,
    }
}

/// Whether `scan` lost to `normal` within PG's 1% fuzz factor (`arm_detail`).
#[inline]
pub fn arm_cost_within_fuzz(scan: f64, normal: f64) -> bool {
    scan < normal && scan * PG_COST_FUZZ >= normal
}

#[derive(Debug)]
pub struct ArmRestoreClassifyArgs {
    pub is_scope: bool,
    pub is_single: bool,
    pub trial_scan_inf: bool,
    pub trial_why: u32,
    pub trial_of_shape: bool,
    pub has_cost_arm: bool,
    pub propagate_mask: u32,
    pub refuse_cost_code: u32,
    pub refuse_none_code: u32,
}
/// Evaluates whether a trial arm should propagate during `sift_agg_arms_restore`.
/// Returns `(is_cost_prop, is_shape_prop)`.
#[inline]
pub fn arm_restore_classify(
    ArmRestoreClassifyArgs {
        is_scope,
        is_single,
        trial_scan_inf,
        trial_why,
        trial_of_shape,
        has_cost_arm,
        propagate_mask,
        refuse_cost_code,
        refuse_none_code,
    }: ArmRestoreClassifyArgs,
) -> (bool, bool) {
    let cost = !trial_scan_inf
        && trial_why == refuse_cost_code
        && if is_scope {
            (propagate_mask & 2) != 0
        } else {
            (propagate_mask & 1) != 0 && is_single
        };
    let shape = !has_cost_arm && is_scope && !trial_of_shape && trial_why != refuse_none_code;
    (cost, shape)
}

#[derive(Debug)]
pub struct ArmRestoreShouldReplaceArgs {
    pub saved_used: bool,
    pub saved_why: u32,
    pub saved_of_shape: bool,
    pub saved_scan_inf: bool,
    pub cost: bool,
    pub shape: bool,
    pub propagate_mask: u32,
    pub refuse_cost_code: u32,
}
/// Whether a trial arm should overwrite an existing saved arm during `sift_agg_arms_restore`.
#[inline]
pub fn arm_restore_should_replace(
    ArmRestoreShouldReplaceArgs {
        saved_used,
        saved_why,
        saved_of_shape,
        saved_scan_inf,
        cost,
        shape,
        propagate_mask,
        refuse_cost_code,
    }: ArmRestoreShouldReplaceArgs,
) -> bool {
    if saved_used {
        return false;
    }
    (cost && saved_why != refuse_cost_code)
        || (shape && saved_of_shape && saved_scan_inf && (propagate_mask & 2) != 0)
}

/// Commutes a TID comparison operator code when the column is on the right (`src/agg/plan/tid.c`).
/// Codes: `1='='`, `2='<'`, `3='<='`, `4='>'`, `5='>='`, `0=none`.
#[inline]
pub fn tid_column_first(op_code: u8, col_on_left: bool) -> u8 {
    match op_code {
        1 => 1,
        2 => {
            if col_on_left {
                2
            } else {
                4
            }
        }
        3 => {
            if col_on_left {
                3
            } else {
                5
            }
        }
        4 => {
            if col_on_left {
                4
            } else {
                2
            }
        }
        5 => {
            if col_on_left {
                5
            } else {
                3
            }
        }
        _ => 0,
    }
}

/// Narrows `[lo, hi)` by a TID comparison `(op_code, key)` (`src/agg/plan/tid.c`).
#[inline]
pub fn tid_narrow(op_code: u8, key: u64, lo: &mut u64, hi: &mut u64) {
    if op_code == 1 || op_code == 5 {
        *lo = (*lo).max(key);
    }
    if op_code == 4 {
        *lo = (*lo).max(key.saturating_add(1));
    }
    if op_code == 2 {
        *hi = (*hi).min(key);
    }
    if op_code == 3 || op_code == 1 {
        *hi = (*hi).min(key.saturating_add(1));
    }
}

/// Classifies a pg_catalog aggregate name + star/distinct flags into `SiftAggKind` discriminant
/// (`src/agg/plan/kind.c`). Returns `None` when not handled here.
pub fn agg_kind_from_catalog_name(name: &str, is_star: bool, has_distinct: bool) -> Option<u32> {
    match name {
        "count" => Some(if is_star {
            0 // SAGG_COUNT_STAR
        } else if has_distinct {
            6 // SAGG_COUNT_DISTINCT
        } else {
            1 // SAGG_COUNT
        }),
        "sum" => Some(if has_distinct {
            18 // SAGG_SUM_DISTINCT
        } else {
            2 // SAGG_SUM
        }),
        "avg" => Some(if has_distinct {
            19 // SAGG_AVG_DISTINCT
        } else {
            3 // SAGG_AVG
        }),
        "min" if !has_distinct => Some(4), // SAGG_MIN
        "max" if !has_distinct => Some(5), // SAGG_MAX
        _ => None,
    }
}

/// Checks `sift_agg_kind_takes` given `SiftAggKind` discriminant, `SiftAggClass` discriminant,
/// and type flags (`src/agg/plan/kind.c`).
#[inline]
pub fn agg_kind_takes(
    kind: u32,
    cls: u32,
    is_float4: bool,
    is_numeric: bool,
    is_text_oid: bool,
    is_dkey_datum: bool,
    is_arg_val: bool,
) -> bool {
    const C_NONE: u32 = 0;
    const C_I32: u32 = 1;
    const C_I64: u32 = 2;
    const C_F64: u32 = 3;
    const C_BOOL: u32 = 4;
    const C_TEXT: u32 = 5;

    match kind {
        1 => cls != C_NONE,                                           // SAGG_COUNT
        6 => cls != C_NONE || is_dkey_datum,                          // SAGG_COUNT_DISTINCT
        2 | 18 => !is_float4 && matches!(cls, C_I32 | C_I64 | C_F64), // SAGG_SUM / SAGG_SUM_DISTINCT
        3 | 19 => matches!(cls, C_I32 | C_I64 | C_F64), // SAGG_AVG / SAGG_AVG_DISTINCT
        4 | 5 => matches!(cls, C_I32 | C_I64 | C_F64 | C_TEXT), // SAGG_MIN / SAGG_MAX
        10..=13 => cls == C_F64,                        // STDDEV / VAR
        14 | 15 => cls == C_BOOL,                       // BOOL_OR / BOOL_AND
        21 => is_text_oid,                              // SAGG_STRING_AGG
        8 | 9 => is_arg_val,                            // ARG_MAX / ARG_MIN
        20 => !is_numeric && matches!(cls, C_I32 | C_I64), // SAGG_COUNT_ROWS
        _ => true,
    }
}

#[derive(Debug)]
pub struct AggKindTakesColArgs {
    pub kind: u32,
    pub jleaf: i32,
    pub cls: u32,
    pub is_float4: bool,
    pub is_numeric: bool,
    pub is_text_oid: bool,
    pub is_dkey_datum: bool,
    pub is_arg_val: bool,
    pub exact_float: bool,
    pub check_path_avg: bool,
    pub path_avg_needs_check: bool,
}
/// Checks `sift_agg_kind_takes_col` (`src/agg/plan/kind.c`).
#[inline]
pub fn agg_kind_takes_col(
    AggKindTakesColArgs {
        kind,
        jleaf,
        cls,
        is_float4,
        is_numeric,
        is_text_oid,
        is_dkey_datum,
        is_arg_val,
        exact_float,
        check_path_avg,
        path_avg_needs_check,
    }: AggKindTakesColArgs,
) -> bool {
    if jleaf > 0 && is_numeric {
        return (1..=5).contains(&kind);
    }
    if jleaf > 0 && is_float4 && kind == 2 {
        return !exact_float;
    }
    (check_path_avg || !path_avg_needs_check)
        && agg_kind_takes(
            kind,
            cls,
            is_float4,
            is_numeric,
            is_text_oid,
            is_dkey_datum,
            is_arg_val,
        )
}

/// Calendar step unit descriptor (`src/agg/qual/step.c`).
#[derive(Copy, Clone, Debug)]
pub struct StepUnitInfo {
    pub us: i64,
    pub len: f64,
    pub cycle: i32,
}

/// Looks up a `date_trunc` or `extract`/`date_part` unit name case-insensitively (`src/agg/qual/step.c`).
pub fn step_unit_lookup(is_field: bool, name: &str) -> Option<StepUnitInfo> {
    let lower = name.to_ascii_lowercase();
    let (us, len, field_cycle) = match lower.as_str() {
        "second" if !is_field => (USECS_PER_SEC, USECS_PER_SEC as f64, 0),
        "minute" => (USECS_PER_MINUTE, USECS_PER_MINUTE as f64, 60),
        "hour" => (USECS_PER_HOUR, USECS_PER_HOUR as f64, 24),
        "day" => (USECS_PER_DAY, USECS_PER_DAY as f64, 31),
        "dow" | "isodow" if is_field => (USECS_PER_DAY, USECS_PER_DAY as f64, 7),
        "doy" if is_field => (USECS_PER_DAY, USECS_PER_DAY as f64, 366),
        "week" => (USECS_PER_DAY, 7.0 * (USECS_PER_DAY as f64), 53),
        "month" => (USECS_PER_DAY, US_MONTH, 12),
        "quarter" => (USECS_PER_DAY, 3.0 * US_MONTH, 4),
        "year" => (USECS_PER_DAY, US_YEAR, 0),
        "isoyear" if is_field => (USECS_PER_DAY, US_YEAR, 0),
        "decade" => (USECS_PER_DAY, 10.0 * US_YEAR, 0),
        "century" => (USECS_PER_DAY, 100.0 * US_YEAR, 0),
        "millennium" => (USECS_PER_DAY, 1000.0 * US_YEAR, 0),
        _ => return None,
    };
    Some(StepUnitInfo {
        us,
        len,
        cycle: if is_field { field_cycle } else { 0 },
    })
}

/// Computes `date_bin(stride, x, origin)` step GCD in microseconds (`bin_step` in `src/agg/qual/step.c`).
pub fn bin_step_gcd(iv_month: i32, iv_day: i32, iv_time: i64, origin: i64) -> i64 {
    if iv_month != 0 || origin == i64::MIN || origin == i64::MAX {
        return 0;
    }
    let Some(day_us) = i64::from(iv_day).checked_mul(USECS_PER_DAY) else {
        return 0;
    };
    let Some(mut us) = day_us.checked_add(iv_time) else {
        return 0;
    };
    if us <= 0 || us % USECS_PER_SEC != 0 {
        return 0;
    }
    let mut org = origin % us;
    if org < 0 {
        org += us;
    }
    if org % USECS_PER_SEC != 0 {
        return 0;
    }
    while org != 0 {
        let t = us % org;
        us = org;
        org = t;
    }
    us
}

/// Distinct calendar values over `span_us` (`sift_agg_calendar_values`).
#[inline]
pub fn calendar_values_count(span_us: f64, unit_len: f64, unit_cycle: i32, calls: i32) -> f64 {
    let n = (span_us.max(0.0) / unit_len).floor() + 1.0;
    if calls == 1 && unit_cycle > 0 {
        n.min(f64::from(unit_cycle))
    } else {
        n
    }
}

/// Floor division `floor(t / us)` (`step_of` in `src/agg/qual/step.c`).
#[inline]
pub(crate) fn step_floor_div(t: i64, us: i64) -> i64 {
    if t >= 0 {
        t / us
    } else {
        -((-(t + 1)) / us) - 1
    }
}

#[derive(Debug)]
pub struct StepRunsGroupArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub n_raw: u16,
    pub us: i64,
    pub data: &'a0 [i64],
    pub valid: Option<&'a1 [u64]>,
    pub in_mask: &'a2 [u64],
    pub offsets: Option<&'a3 [i64]>,
    pub heads_mask: &'a4 mut [u64],
    pub head_of: &'a5 mut [u16],
}
/// Groups active rows into consecutive calendar-step runs (`sift_agg_step_runs`).
/// Returns `heads_active_count`.
pub fn step_runs_group(
    StepRunsGroupArgs {
        n_raw,
        us,
        data,
        valid,
        in_mask,
        offsets,
        heads_mask,
        head_of,
    }: StepRunsGroupArgs<'_, '_, '_, '_, '_, '_>,
) -> u16 {
    let words = (n_raw as usize).div_ceil(64);
    for w in heads_mask.iter_mut().take(words) {
        *w = 0;
    }
    let mut k = 0i64;
    let mut off = 0i64;
    let mut open = false;
    let mut head = 0u16;
    let mut n_active = 0u16;

    for (w, &mask_word) in in_mask.iter().take(words).enumerate() {
        let mut bits = mask_word;
        while bits != 0 {
            let bit = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let r = w * 64 + bit;
            let is_valid = valid.is_none_or(|v| ((v[r >> 6] >> (r & 63)) & 1) != 0);
            let tv = data[r];
            let finite = is_valid && tv != i64::MIN && tv != i64::MAX;
            let o = if finite {
                offsets.map_or(0, |ofs| ofs[r])
            } else {
                0
            };
            let s = if finite {
                step_floor_div(tv.wrapping_add(o), us)
            } else {
                0
            };
            if !(open && finite && s == k && o == off) {
                head = r as u16;
                heads_mask[w] |= 1u64 << (r & 63);
                n_active += 1;
            }
            head_of[r] = head;
            open = finite;
            k = s;
            off = o;
        }
    }
    n_active
}

/// JSONB float8 -> integer cast exactness & bounds check (`sift_agg_json_float_int`).
/// `int_bits`: 16 (`int2`), 32 (`int4`), or 64 (`int8`).
/// Returns: `0 = VALUE`, `1 = RAISES`, `2 = INEXACT` (matching `SiftAggJsonExc` codes
/// after mapping in C: `SAGG_JX_VALUE=0`, `SAGG_JX_NULL=1`, `SAGG_JX_RAISES=2`, `SAGG_JX_INEXACT=3`).
pub fn json_float_to_int(int_bits: u8, f: f64) -> (u8, i64) {
    const TWO_POW_52: f64 = 4_503_599_627_370_496.0;
    const TWO_POW_63: f64 = 9_223_372_036_854_775_808.0;
    let r = f.round();
    let inexact = if f.abs() < TWO_POW_52 {
        (f - r).abs() == 0.5
    } else {
        int_bits == 64 && f.abs() <= TWO_POW_63
    };
    if inexact {
        return (2, 0);
    }
    let in_range = match int_bits {
        16 => r >= f64::from(i16::MIN) && r <= f64::from(i16::MAX),
        32 => r >= f64::from(i32::MIN) && r <= f64::from(i32::MAX),
        64 => (-TWO_POW_63..TWO_POW_63).contains(&r),
        _ => false,
    };
    if !in_range {
        return (1, 0);
    }
    (0, r as i64)
}

/// Classifies a pg_catalog text comparison operator (`src/agg/text_qual.c`).
/// Returns `0 = unsupported`, `1 = eq`, `2 = ne`, `3 = like`, `4 = not_like`.
pub fn text_qual_op_classify(name: &str) -> u8 {
    match name {
        "=" => 1,
        "<>" => 2,
        "~~" => 3,
        "!~~" => 4,
        _ => 0,
    }
}
