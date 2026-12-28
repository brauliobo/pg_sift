//! Safe BM25 planner decision rules, executor limit/stat helpers, and maintenance
//! failure-metadata state transitions (`src/bm25/planner/{attr,planner,plan,post,ties}.c`,
//! `src/bm25/cscan/{cscan,exec}.c`, `src/bm25/step_run.c`).

use sift_abi::pg::{BOOLOID, DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};

use crate::planner_math::{SIFT_AT_EQ, SIFT_AT_NE};

/// `SIFT_AT_IN` (`src/bm25/attr.h`).
pub const SIFT_AT_IN: i32 = 6;
/// `SIFT_AT_NOT_IN` (`src/bm25/attr.h`).
pub const SIFT_AT_NOT_IN: i32 = 7;

pub const SIFT_MODE_RANKED: i32 = 1;

/// `SIFT_HYB_BM25_TO_COL` (`src/agg/planning.h`).
pub const SIFT_HYB_BM25_TO_COL: i32 = 2;

/// `SIFT_RETURNING_SCORE` prefix (`src/bm25/ffi.h`).
pub(crate) const SIFT_RETURNING_SCORE_PREFIX: &[u8] = b"sift_returning_score_";

/// `KEYED_INITIAL_ROWS` (`src/bm25/cscan/cscan.c`).
pub(crate) const KEYED_INITIAL_ROWS: i64 = 1024;

/// `SIFT_META_FAILURES_MASK` (`src/core/f1/page.h`).
pub(crate) const SIFT_META_FAILURES_MASK: u32 = 0xff;

/// PostgreSQL `JoinType` discriminants (`nodes/nodes.h`).
const PG_JOIN_LEFT: i32 = 1;
const PG_JOIN_FULL: i32 = 2;
const PG_JOIN_SEMI: i32 = 4;
const PG_JOIN_ANTI: i32 = 5;

/// True for integer-like INCLUDE column types (`planner/attr.c:int_type`).
#[inline]
#[must_use]
pub const fn attr_is_int_type(oid: u32) -> bool {
    matches!(
        oid,
        BOOLOID | INT2OID | INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID
    )
}

/// True for date/timestamp INCLUDE column types (`planner/attr.c:date_type`).
#[inline]
#[must_use]
pub(crate) const fn attr_is_date_type(oid: u32) -> bool {
    matches!(oid, DATEOID | TIMESTAMPOID | TIMESTAMPTZOID)
}

/// True when value/param/join-key type `val_oid` is compatible with INCLUDE column `col_oid`.
#[inline]
#[must_use]
pub const fn attr_type_compat(col_oid: u32, val_oid: u32) -> bool {
    attr_is_int_type(val_oid)
        && (!attr_is_date_type(col_oid) || val_oid == col_oid)
        && ((col_oid == BOOLOID) == (val_oid == BOOLOID))
}

/// Maps `(use_or, cmp_op)` of a `ScalarArrayOpExpr` to `SIFT_AT_IN` / `SIFT_AT_NOT_IN` or `-1`.
#[inline]
#[must_use]
pub const fn attr_saop_op(use_or: bool, cmp_op: i32) -> i32 {
    if use_or && cmp_op == SIFT_AT_EQ {
        SIFT_AT_IN
    } else if !use_or && cmp_op == SIFT_AT_NE {
        SIFT_AT_NOT_IN
    } else {
        -1
    }
}

/// True when a dimension table is small enough for semi-join IN-set pushdown (`semi_scan_worthwhile`).
#[inline]
#[must_use]
pub fn attr_semi_worthwhile(tuples: f64, pages: u32, max_set: i64, blcksz: u32) -> bool {
    tuples > 0.0 && tuples <= (max_set as f64) && blcksz > 0 && pages <= (2 * 1024 * 1024) / blcksz
}

#[derive(Debug)]
pub struct AttrSemiSjSafeArgs {
    pub jointype: i32,
    pub rel_in_min_lh: bool,
    pub rel_in_syn_lh: bool,
    pub rel_in_min_rh: bool,
    pub rel_in_syn_rh: bool,
    pub dim_in_min_lh: bool,
    pub dim_in_syn_lh: bool,
    pub dim_in_min_rh: bool,
    pub dim_in_syn_rh: bool,
    pub min_rh_is_dim_singleton: bool,
}
/// Checks whether one `SpecialJoinInfo` allows semi-join IN-set pushdown between `relid` and `dim_relid`.
#[inline]
#[must_use]
pub const fn attr_semi_sj_safe(
    AttrSemiSjSafeArgs {
        jointype,
        rel_in_min_lh,
        rel_in_syn_lh,
        rel_in_min_rh,
        rel_in_syn_rh,
        dim_in_min_lh,
        dim_in_syn_lh,
        dim_in_min_rh,
        dim_in_syn_rh,
        min_rh_is_dim_singleton,
    }: AttrSemiSjSafeArgs,
) -> bool {
    match jointype {
        PG_JOIN_SEMI => {
            if min_rh_is_dim_singleton && rel_in_min_lh {
                true
            } else {
                !(rel_in_min_rh || rel_in_syn_rh || dim_in_min_rh || dim_in_syn_rh)
            }
        }
        PG_JOIN_LEFT | PG_JOIN_ANTI => {
            !(rel_in_min_rh || rel_in_syn_rh || dim_in_min_rh || dim_in_syn_rh)
        }
        PG_JOIN_FULL => {
            !(rel_in_min_lh
                || rel_in_syn_lh
                || rel_in_min_rh
                || rel_in_syn_rh
                || dim_in_min_lh
                || dim_in_syn_lh
                || dim_in_min_rh
                || dim_in_syn_rh)
        }
        _ => false,
    }
}

/// Returns whether a generic ranked plan should attach `param_limits` (`planner/plan.c:limit_params`).
#[inline]
#[must_use]
pub const fn plan_use_limit_params(
    from_above: bool,
    k: i64,
    mode: i32,
    has_pathkeys: bool,
    has_query_pathkeys: bool,
) -> bool {
    !(from_above || k > 0 || mode != SIFT_MODE_RANKED || (!has_pathkeys && has_query_pathkeys))
}

/// Parses a `SIFT_RETURNING_SCORE` junk column name (`"sift_returning_score_<n>"`), returning `Some(n)`.
#[must_use]
pub fn post_returning_score_idx(resname: &[u8]) -> Option<i32> {
    let rest = resname.strip_prefix(SIFT_RETURNING_SCORE_PREFIX)?;
    if rest.is_empty() || !rest.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let mut n = 0i64;
    for &b in rest {
        n = n.checked_mul(10)?.checked_add(i64::from(b - b'0'))?;
        if n > i64::from(i32::MAX) {
            return None;
        }
    }
    Some(n as i32)
}

/// Checked `count + offset` clamped to `(0, max_hint]` (`planner/ties.c:limit_rows`).
#[inline]
#[must_use]
pub fn tie_limit_rows(count: i64, offset: i64, max_hint: i64) -> Option<i64> {
    let rows = count.checked_add(offset)?;
    if rows > 0 && rows <= max_hint {
        Some(rows)
    } else {
        None
    }
}

/// Computes the clamped `k` for `tie_hybrid_scan`, or `None` if ineligible.
#[inline]
#[must_use]
pub fn tie_hybrid_k(dir: i32, ranked: bool, k: i32, rows: i64) -> Option<i32> {
    if dir == SIFT_HYB_BM25_TO_COL || !ranked || k <= 0 {
        return None;
    }
    Some(rows.min(i64::from(i32::MAX)) as i32)
}

/// Eligibility check for `ranked_scan` in `planner/ties.c`.
#[inline]
#[must_use]
pub const fn tie_ranked_scan_ok(
    mode: i32,
    k: i64,
    late: i64,
    has_keyops: bool,
    has_qual: bool,
) -> bool {
    mode == SIFT_MODE_RANKED && k > 0 && late == 0 && !has_keyops && !has_qual
}

/// Checks whether late-qual evaluation improves over `k` (`planner/planner.c:consider_index`).
#[inline]
#[must_use]
pub fn planner_late_quals_k(asked: i64, k: i64, docs: f64) -> Option<i64> {
    if asked > k && docs > 4.0 * (asked as f64) {
        Some(asked)
    } else {
        None
    }
}

/// Deduplicates `group_cols` preserving first-seen order and checks every `target_cols` entry
/// appears in the deduplicated set (`planner/planner.c:count_match_groups`).
/// Returns indices into `group_cols` of the unique columns, or `None` if invalid.
#[must_use]
pub fn planner_match_groups(group_cols: &[i32], target_cols: &[i32]) -> Option<Vec<usize>> {
    let mut uniq_idx = Vec::new();
    let mut uniq_cols = Vec::new();
    for (idx, &col) in group_cols.iter().enumerate() {
        if col < 0 {
            return None;
        }
        if !uniq_cols.contains(&col) {
            uniq_cols.push(col);
            uniq_idx.push(idx);
        }
    }
    if uniq_cols.is_empty() {
        return None;
    }
    for &tc in target_cols {
        if tc < 0 || !uniq_cols.contains(&tc) {
            return None;
        }
    }
    Some(uniq_idx)
}

/// Evaluates `limit_hint` sum with saturation to `max_hint`, returning `0` if any value is null/negative.
#[must_use]
pub fn cscan_limit_hint(vals: &[Option<i64>], max_hint: i64) -> i64 {
    let mut k = 0i64;
    for &v in vals {
        let Some(n) = v else {
            return 0;
        };
        if n < 0 {
            return 0;
        }
        k = if n >= max_hint - k { max_hint } else { k + n };
    }
    k
}

#[derive(Debug)]
pub struct CscanStartPlanArgs {
    pub mode: i32,
    pub nkeys: i32,
    pub has_quals: bool,
    pub late_rows: i64,
    pub secure: bool,
    pub parallel: bool,
    pub k: i64,
    pub limit_hint_max: i64,
}
/// Computes `late` flag and `kheld` initial rows for `cscan.c:start_scan`.
#[inline]
#[must_use]
pub fn cscan_start_plan(
    CscanStartPlanArgs {
        mode,
        nkeys,
        has_quals,
        late_rows,
        secure,
        parallel,
        k,
        limit_hint_max,
    }: CscanStartPlanArgs,
) -> (bool, i64) {
    let late = mode == SIFT_MODE_RANKED
        && nkeys == 0
        && has_quals
        && late_rows > 0
        && !secure
        && !parallel;
    let kheld = if k > 0 {
        (k.saturating_add(1)).min(limit_hint_max)
    } else {
        KEYED_INITIAL_ROWS
    };
    (late, kheld)
}

/// Gate test for generic-plan filter pushdown (`cscan/cscan.c:gated` / `in_gate`).
#[inline]
#[must_use]
pub fn cscan_in_gate(gate: f64, gate_to: f64, docs: f64) -> bool {
    docs >= gate && docs <= gate_to
}

/// Accumulates scan totals from plan, visibility, and filter counters (`cscan.c:add_stats` & `exec.c:sift_explain`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CScanTotals {
    pub searches: i64,
    pub sb_scanned: i64,
    pub blocks_scored: i64,
    pub blocks_skipped: i64,
    pub candidates: i64,
    pub verified: i64,
    pub heap_checks: i64,
    pub heap_pages: i64,
    pub filter_sbs: i64,
    pub filter_exact: i64,
    pub filter_lossy: i64,
}

#[derive(Debug)]
pub struct CscanAccumTotalsArgs<'a0> {
    pub tot: &'a0 mut CScanTotals,
    pub has_plan: bool,
    pub searches: i64,
    pub sb_scanned: i64,
    pub blocks_scored: i64,
    pub blocks_skipped: i64,
    pub candidates: i64,
    pub verified: i64,
    pub vis_open: bool,
    pub heap_checks: i64,
    pub heap_pages: i64,
    pub has_filter: bool,
    pub filter_sbs: i64,
    pub filter_exact: i64,
    pub filter_lossy: i64,
}
/// Adds one scan's counters into `tot`.
pub fn cscan_accum_totals(
    CscanAccumTotalsArgs {
        tot,
        has_plan,
        searches,
        sb_scanned,
        blocks_scored,
        blocks_skipped,
        candidates,
        verified,
        vis_open,
        heap_checks,
        heap_pages,
        has_filter,
        filter_sbs,
        filter_exact,
        filter_lossy,
    }: CscanAccumTotalsArgs<'_>,
) {
    if has_filter {
        tot.filter_sbs += filter_sbs;
        tot.filter_exact += filter_exact;
        tot.filter_lossy += filter_lossy;
    }
    if has_plan {
        tot.searches += searches;
        tot.sb_scanned += sb_scanned;
        tot.blocks_scored += blocks_scored;
        tot.blocks_skipped += blocks_skipped;
        tot.candidates += candidates;
        tot.verified += verified;
        if vis_open {
            tot.heap_checks += heap_checks;
            tot.heap_pages += heap_pages;
        }
    }
}

/// Updates `(flags, failures_total)` on a maintenance failure (`step_run.c:stamp_failure`).
#[inline]
#[must_use]
pub fn step_stamp_failure_meta(flags: u32, failures_total: u32) -> (u32, u32) {
    let failures = flags & SIFT_META_FAILURES_MASK;
    let next_flags =
        (flags & !SIFT_META_FAILURES_MASK) | (failures + 1).min(SIFT_META_FAILURES_MASK);
    let next_total = failures_total.saturating_add(1).min(u32::MAX - 1);
    (next_flags, next_total)
}
