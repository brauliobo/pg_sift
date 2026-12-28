//! Safe series/VALUES evaluation, non-emptiness, quietness, and multi-row
//! tracking for `src/agg/plan/cte_read_series.c`.

use crate::cte_plan::QF_DISTINCT;
use crate::cte_plan::QF_FROM_ONE_REF;
use crate::cte_plan::QF_GROUP;
use crate::cte_plan::QF_GSETS;
use crate::cte_plan::QF_HAS_AGGS;
use crate::cte_plan::QF_HAS_JT;
use crate::cte_plan::QF_HAVING;
use crate::cte_plan::QF_JT_QUALS;
use crate::cte_plan::QF_LIMIT;
use crate::cte_plan::QF_OFFSET;
use crate::cte_plan::QF_ROWMARKS;
use crate::cte_plan::QF_SELECT;
use crate::cte_plan::QF_SETOP;
use crate::cte_plan::QF_SUBLINKS;
use crate::cte_plan::QF_TARGET_SRFS;
use crate::cte_plan::QF_WINDOW;

/// Evaluates `generate_series` for `int4`/`int8` with overflow-safe wrapping math.
///
/// Returns `(ok, nonempty, multi, second_val)`.
pub fn eval_series_int(start: i64, stop: i64, step: i64) -> (bool, bool, bool, i64) {
    if step == 0 {
        return (false, false, false, 0);
    }
    let nonempty = (step > 0 && start <= stop) || (step < 0 && start >= stop);
    if !nonempty {
        return (true, false, false, 0);
    }
    let multi = if step > 0 {
        (stop as u64).wrapping_sub(start as u64) >= (step as u64)
    } else {
        (start as u64).wrapping_sub(stop as u64) >= (step as u64).wrapping_neg()
    };
    let second = if multi {
        (start as u64).wrapping_add(step as u64) as i64
    } else {
        0
    };
    (true, true, multi, second)
}

/// Phase-1 evaluation for `generate_series(numeric, numeric[, numeric])`.
///
/// Returns `(ok, nonempty)`.
pub fn eval_series_numeric_p1(
    any_nan_or_inf: bool,
    step_cmp: i32,
    start_stop_cmp: i32,
) -> (bool, bool) {
    if any_nan_or_inf || step_cmp == 0 {
        return (false, false);
    }
    let nonempty = (step_cmp > 0 && start_stop_cmp <= 0) || (step_cmp < 0 && start_stop_cmp >= 0);
    (true, nonempty)
}

/// Phase-2 evaluation for `generate_series` (numeric or timestamp): returns `multi`.
#[inline]
pub fn eval_series_cmp_multi(step_cmp: i32, nxt_stop_cmp: i32) -> bool {
    if step_cmp > 0 {
        nxt_stop_cmp <= 0
    } else {
        nxt_stop_cmp >= 0
    }
}

/// Phase-1 evaluation for `generate_series(timestamp[tz], timestamp[tz], interval)`.
///
/// Returns `(ok, nonempty)`.
pub fn eval_series_ts_p1(
    any_not_finite: bool,
    iv_month: i32,
    iv_day: i32,
    iv_time: i64,
    step_cmp: i32,
    start: i64,
    stop: i64,
) -> (bool, bool) {
    if any_not_finite || step_cmp == 0 {
        return (false, false);
    }
    let has_pos = iv_month > 0 || iv_day > 0 || iv_time > 0;
    let has_neg = iv_month < 0 || iv_day < 0 || iv_time < 0;
    if has_pos && has_neg {
        return (false, false);
    }
    let cmp = start.cmp(&stop) as i32;
    let nonempty = (step_cmp > 0 && cmp <= 0) || (step_cmp < 0 && cmp >= 0);
    (true, nonempty)
}

/// Validates `simple_values_query(q, allow_srfs)` structural flags.
pub fn simple_values_query_ok(q_flags: u64, allow_srfs: bool, tlist_bad: bool) -> bool {
    (q_flags & QF_SELECT) != 0
        && (q_flags
            & (QF_HAS_AGGS
                | QF_GROUP
                | QF_GSETS
                | QF_HAVING
                | QF_WINDOW
                | QF_DISTINCT
                | QF_SUBLINKS
                | QF_SETOP
                | QF_LIMIT
                | QF_OFFSET
                | QF_ROWMARKS
                | QF_JT_QUALS))
            == 0
        && (allow_srfs || (q_flags & QF_TARGET_SRFS) == 0)
        && (q_flags & (QF_HAS_JT | QF_FROM_ONE_REF)) == (QF_HAS_JT | QF_FROM_ONE_REF)
        && !tlist_bad
}

/// Evaluates `series_distinct_vals_ok` from per-column distinct counts, `is_srf`, and `nonnull`.
pub fn series_distinct_vals_ok(counts: &[i32], is_srf: &[u8], nonnull: &[u8]) -> bool {
    let n = counts.len().min(is_srf.len());
    if n == 0 {
        return false;
    }
    let any_multi = counts[..n].iter().any(|&c| c >= 2);
    if !any_multi {
        return false;
    }
    for i in 0..n {
        let is_nn = nonnull.get(i).copied().unwrap_or(0) != 0;
        if !is_nn {
            let need = if is_srf[i] != 0 { 1 } else { 2 };
            if counts[i] < need {
                return false;
            }
        }
    }
    true
}

#[derive(Debug)]
pub struct ValuesInspectFinishArgs<'a0, 'a1> {
    pub has_series: bool,
    pub any_nonempty: bool,
    pub all_quiet: bool,
    pub multi_ok: bool,
    pub allow_series: bool,
    pub total_emitted: i32,
    pub counts: &'a0 [i32],
    pub is_srf: &'a1 [u8],
}
/// Evaluates final `values_query_inspect` outputs `(nonempty, quiet, multi_ok)`.
pub fn values_inspect_finish(
    ValuesInspectFinishArgs {
        has_series,
        any_nonempty,
        all_quiet,
        multi_ok,
        allow_series,
        total_emitted,
        counts,
        is_srf,
    }: ValuesInspectFinishArgs<'_, '_>,
) -> (bool, bool, bool) {
    let nonempty = if has_series { any_nonempty } else { true };
    let is_single_srf = allow_series && is_srf.len() == 1 && is_srf[0] != 0;
    let final_multi = nonempty
        && (is_single_srf
            || (multi_ok && total_emitted >= 2 && series_distinct_vals_ok(counts, is_srf, &[])));
    (nonempty, all_quiet, final_multi)
}
