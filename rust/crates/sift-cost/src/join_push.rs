//! Safe-Rust implementation of Sift Join Key Aggregate pushdown eligibility,
//! skew/probe pricing, fact-probe path analysis, safe `now()` timestamp bounds,
//! small-side key deduplication, and chunked scan planning (`src/agg/join/push.c`).

use sift_abi::pg::DATEOID;
use sift_abi::pg::INT2OID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::INT8OID;
use sift_abi::pg::USECS_PER_DAY;
/// Pushdown constants (`src/agg/join/push.c`).
pub const PUSH_SORTED_MIN_VALS: i32 = 4096;
pub(crate) const PUSH_SKEW_FLOOR: f64 = 2.0;
pub(crate) const PUSH_MIN_ROWS_CAP: u64 = 1024;
pub(crate) const PUSH_MAX_CHUNK: u64 = 65_536;

/// PostgreSQL timestamp & function OID constants (`safe_now_ts_op`).
pub const PG_F_TIMESTAMPTZ_PL_INTERVAL: u32 = 1189;
pub const PG_F_TIMESTAMPTZ_MI_INTERVAL: u32 = 1190;
pub const PG_F_INTERVAL_PL_TIMESTAMPTZ: u32 = 2549;
pub const PG_F_NOW: u32 = 1299;
pub(crate) const PG_F_TRANSACTION_TIMESTAMP: u32 = 2647;
pub(crate) const PG_F_STATEMENT_TIMESTAMP: u32 = 2648;

pub const PG_MIN_TIMESTAMP: i64 = -211_813_488_000_000_000;
pub const PG_END_TIMESTAMP: i64 = 9_223_371_331_200_000_000;
pub(crate) const PUSH_NOW_MAX_DAYS: i64 = 365_000;
pub(crate) const PUSH_NOW_MARGIN_DAYS: i64 = 3_650;

/// Small-side key row limit from `sift_hash_budget()` (`push_rows_max`).
#[inline]
pub fn push_rows_max(hash_budget: u64) -> f64 {
    let lim = hash_budget / (4 * 8);
    lim.max(PUSH_MIN_ROWS_CAP) as f64
}

/// Returns true iff `typid` is an integer or date pushdown key type (`key_type`).
#[inline]
pub const fn push_key_type_ok(typid: u32) -> bool {
    matches!(typid, INT2OID | INT4OID | INT8OID | DATEOID)
}

#[derive(Debug)]
pub struct PushQueryEligibleArgs {
    pub enable_agg: bool,
    pub without_sift_agg: bool,
    pub has_aggs: bool,
    pub has_rls: bool,
    pub has_distinct_on: bool,
    pub has_target_srfs: bool,
    pub has_window_funcs: bool,
    pub has_grouping_sets: bool,
    pub nrels: i32,
    pub has_reltarget: bool,
    pub njoins: i32,
    pub first_is_semi: bool,
}
/// Checks query-level eligibility for `sift_agg_join_push_paths`.
#[inline]
pub const fn push_query_eligible(
    PushQueryEligibleArgs {
        enable_agg,
        without_sift_agg,
        has_aggs,
        has_rls,
        has_distinct_on,
        has_target_srfs,
        has_window_funcs,
        has_grouping_sets,
        nrels,
        has_reltarget,
        njoins,
        first_is_semi,
    }: PushQueryEligibleArgs,
) -> bool {
    enable_agg
        && !without_sift_agg
        && has_aggs
        && !has_rls
        && !has_distinct_on
        && !has_target_srfs
        && !has_window_funcs
        && !has_grouping_sets
        && nrels == 2
        && has_reltarget
        && (njoins == 0 || (njoins == 1 && first_is_semi))
}

/// Validates and orders `(a, b)` varnos/types for `join_vars`.
/// Returns `0` = invalid, `1` = fact is `a` / dim is `b`, `2` = swapped (fact is `b` / dim is `a`).
pub const fn push_classify_join_vars(
    fact_rti: u32,
    dim_rti: u32,
    a_varno: u32,
    a_type: u32,
    b_varno: u32,
    b_type: u32,
) -> u8 {
    let fact_first = a_varno == fact_rti;
    let (fv, ft, dv, dt) = if fact_first {
        (a_varno, a_type, b_varno, b_type)
    } else {
        (b_varno, b_type, a_varno, a_type)
    };
    if fv != fact_rti || dv != dim_rti || !push_key_type_ok(ft) || !push_key_type_ok(dt) {
        return 0;
    }
    if fact_first { 1 } else { 2 }
}

/// Computes `sift_agg_skew_charge`.
pub fn push_skew_charge(
    small_rows: f64,
    hash_budget: u64,
    key_skew: f64,
    fact_rows: f64,
    input_rows: f64,
) -> f64 {
    if small_rows > push_rows_max(hash_budget) {
        return 1.0;
    }
    let raw = (key_skew / PUSH_SKEW_FLOOR).max(1.0);
    let cap = (fact_rows / input_rows.max(1.0)).max(1.0);
    raw.min(cap)
}

#[derive(Debug)]
pub struct PushChargeProbeCostArgs {
    pub g: f64,
    pub charged: f64,
    pub is_btree_ios_allvis: bool,
    pub loops: f64,
    pub probe_rows: f64,
    pub ix_pages: f64,
    pub ix_tuples: f64,
    pub page_cost: f64,
    pub cpu_index_tuple_cost: f64,
    pub cpu_tuple_cost: f64,
    pub startup: f64,
    pub total: f64,
}
/// Updates `(startup, total)` cost for one probe path in `sift_agg_charge_probes`.
pub fn push_charge_probe_cost(
    PushChargeProbeCostArgs {
        g,
        charged,
        is_btree_ios_allvis,
        loops,
        probe_rows,
        ix_pages,
        ix_tuples,
        page_cost,
        cpu_index_tuple_cost,
        cpu_tuple_cost,
        startup,
        total,
    }: PushChargeProbeCostArgs,
) -> (f64, f64) {
    let step = g / charged;
    if step <= 1.0 {
        return (startup, total);
    }
    if is_btree_ios_allvis {
        let row_cost =
            cpu_index_tuple_cost + cpu_tuple_cost + (ix_pages / ix_tuples.max(1.0)) * page_cost;
        let extra = (g - charged) * loops * probe_rows * row_cost;
        let ds = if total > 0.0 {
            extra * (startup / total)
        } else {
            0.0
        };
        (startup + ds, total + extra)
    } else {
        (startup * step, total * step)
    }
}

#[derive(Debug)]
pub struct PushPathCostsArgs {
    pub dim_total: f64,
    pub dim_rows: f64,
    pub open: f64,
    pub scan: f64,
    pub spill: f64,
    pub fact_rows: f64,
    pub key_runs: i32,
    pub key_share: f64,
    pub agg_row_cost: f64,
    pub join_rows: f64,
    pub cpu_op_cost: f64,
    pub groups: f64,
    pub having_sel: f64,
}
/// Computes `(startup, total, est_rows)` for `add_push_path`.
pub fn push_path_costs(
    PushPathCostsArgs {
        dim_total,
        dim_rows,
        open,
        scan,
        spill,
        fact_rows,
        key_runs,
        key_share,
        agg_row_cost,
        join_rows,
        cpu_op_cost,
        groups,
        having_sel,
    }: PushPathCostsArgs,
) -> (f64, f64, f64) {
    let share = if key_runs > 0 { key_share } else { 1.0 };
    let startup = dim_total + open + spill;
    let total = dim_total
        + scan
        + spill
        + cpu_op_cost * (dim_rows + 2.0 * fact_rows * share)
        + agg_row_cost * join_rows;
    let rows = groups * having_sel;
    (startup, total, rows)
}

/// One step along the descent in `fact_probe`.
///
/// `kind`: `0` = stop/reject, `1` = Hash/Merge descended, `2` = NestPath.
/// `flags`:
/// - bit 0: `inner_is_probe` (IndexPath/BitmapHeapPath, param_info != NULL, parent == fact)
/// - bit 1: `outer_is_joinrel`
/// - bit 2: `outer_is_baserel`
/// - bit 3: `outer_has_fact`
/// - bit 4: `inner_has_fact`
/// - bit 5: `outer_is_values`
/// - bit 6: `inner_is_values`
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct PushProbeStep {
    pub kind: u8,
    pub flags: u8,
    pub outer_rows: f64,
}

/// Evaluates a single `fact_probe` descent step.
///
/// Returns:
/// - `0`: reject / not a probe
/// - `1`: found probe (`inner` of this NestPath); `*loops` updated
/// - `2`: continue descending along `outer` (or already chosen Hash/Merge branch)
/// - `3`: continue descending along `inner` (`*loops` updated)
pub fn push_probe_step(
    step: &PushProbeStep,
    descended_values: &mut bool,
    descended_join: &mut bool,
    loops: &mut f64,
) -> u8 {
    match step.kind {
        1 => {
            *descended_join = true;
            2
        }
        2 => {
            let f = step.flags;
            let inner_probe = (f & 1) != 0;
            let outer_joinrel = (f & 2) != 0;
            let outer_baserel = (f & 4) != 0;
            let outer_fact = (f & 8) != 0;
            let inner_fact = (f & 16) != 0;
            let outer_vals = (f & 32) != 0;
            let inner_vals = (f & 64) != 0;

            if inner_probe
                && ((!*descended_values && !*descended_join)
                    || (*descended_join && outer_joinrel)
                    || (!*descended_join && *descended_values && outer_baserel))
            {
                *loops *= step.outer_rows;
                return 1;
            }
            if outer_fact {
                if inner_vals {
                    *descended_values = true;
                } else {
                    *descended_join = true;
                }
                return 2;
            }
            if inner_fact {
                if outer_vals {
                    *descended_values = true;
                } else {
                    *descended_join = true;
                }
                *loops *= step.outer_rows;
                return 3;
            }
            0
        }
        _ => 0,
    }
}

/// Classifies a `timestamptz +/- interval` function OID (`safe_now_ts_op`):
/// - `0`: not a matching op
/// - `1`: `timestamptz + interval` (ts=arg0, iv=arg1)
/// - `2`: `timestamptz - interval` (ts=arg0, iv=arg1, negate interval)
/// - `3`: `interval + timestamptz` (iv=arg0, ts=arg1)
#[inline]
pub const fn push_now_ts_op_kind(fid: u32, nargs: i32) -> u8 {
    if nargs != 2 {
        return 0;
    }
    match fid {
        PG_F_TIMESTAMPTZ_PL_INTERVAL => 1,
        PG_F_TIMESTAMPTZ_MI_INTERVAL => 2,
        PG_F_INTERVAL_PL_TIMESTAMPTZ => 3,
        _ => 0,
    }
}

/// Returns true iff `fid` is `now()`, `transaction_timestamp()`, or `statement_timestamp()`.
#[inline]
pub const fn push_now_fn_ok(fid: u32, nargs: i32) -> bool {
    nargs == 0
        && matches!(
            fid,
            PG_F_NOW | PG_F_TRANSACTION_TIMESTAMP | PG_F_STATEMENT_TIMESTAMP
        )
}

/// Validates that `now_ts +/- [iv_lo, iv_hi]` days stays strictly inside valid
/// PostgreSQL `timestamptz` bounds with a 10-year safety margin (`safe_now_ts_op`).
pub const fn push_now_ts_bounds_ok(is_minus: bool, now_ts: i64, raw_lo: i64, raw_hi: i64) -> bool {
    let (iv_lo, iv_hi) = if is_minus {
        let Some(lo) = raw_hi.checked_neg() else {
            return false;
        };
        let Some(hi) = raw_lo.checked_neg() else {
            return false;
        };
        (lo, hi)
    } else {
        (raw_lo, raw_hi)
    };
    if iv_lo < -PUSH_NOW_MAX_DAYS || iv_hi > PUSH_NOW_MAX_DAYS {
        return false;
    }
    let margin = PUSH_NOW_MARGIN_DAYS * USECS_PER_DAY;
    let Some(lo_us) = iv_lo.checked_mul(USECS_PER_DAY) else {
        return false;
    };
    let Some(hi_us) = iv_hi.checked_mul(USECS_PER_DAY) else {
        return false;
    };
    let Some(lo0) = now_ts.checked_add(lo_us) else {
        return false;
    };
    let Some(lo) = lo0.checked_sub(margin) else {
        return false;
    };
    let Some(hi0) = now_ts.checked_add(hi_us) else {
        return false;
    };
    let Some(hi) = hi0.checked_add(margin) else {
        return false;
    };
    lo >= PG_MIN_TIMESTAMP && hi < PG_END_TIMESTAMP
}

/// Sorts and deduplicates `buf[..n]` in place, returning the unique count.
pub fn push_sort_unique_i64(buf: &mut [i64]) -> usize {
    if buf.len() <= 1 {
        return buf.len();
    }
    buf.sort_unstable();
    let mut w = 1usize;
    for r in 1..buf.len() {
        if buf[r] != buf[w - 1] {
            buf[w] = buf[r];
            w += 1;
        }
    }
    w
}

/// Computes `(use_array_mode, chunk_size)` for `push_run`.
pub fn push_scan_chunk_plan(
    n: i32,
    budget: u64,
    used: u64,
    work_budget: u64,
    is_unnest: bool,
) -> (bool, i32) {
    let room = budget.saturating_sub(used);
    let chunk = PUSH_MAX_CHUNK.min(room.min(work_budget) / (4 * 8)) as i32;
    let use_weights = (n > PUSH_SORTED_MIN_VALS || n > chunk) && !is_unnest;
    (!use_weights, chunk)
}

/// Safe growable deduplicating `i64` key collector for `small_side` (`src/agg/join/push.c`).
#[derive(Debug)]
pub struct PushKeyCollector {
    vals: Vec<i64>,
    cap: usize,
    sorted: usize,
    budget_bytes: u64,
}

impl PushKeyCollector {
    pub fn new(budget_bytes: u64) -> Self {
        Self {
            vals: Vec::with_capacity(256),
            cap: 256,
            sorted: 0,
            budget_bytes,
        }
    }

    /// Inserts `key`; returns `false` iff growth would exceed `budget_bytes`.
    pub fn insert(&mut self, key: i64) -> bool {
        if self.vals.last().copied() == Some(key) {
            return true;
        }
        if self.vals.len() == self.cap && self.sorted < self.vals.len() {
            let u = push_sort_unique_i64(&mut self.vals);
            self.vals.truncate(u);
            self.sorted = u;
        }
        if self.sorted > 0
            && key <= self.vals[self.sorted - 1]
            && self.vals[..self.sorted].binary_search(&key).is_ok()
        {
            return true;
        }
        if self.vals.len() == self.cap {
            let next_cap = self.cap.saturating_mul(2);
            let next_bytes = (next_cap as u64).saturating_mul(8);
            if next_bytes > self.budget_bytes {
                return false;
            }
            self.vals.reserve(next_cap - self.vals.len());
            self.cap = next_cap;
        }
        if self.sorted == self.vals.len() && (self.sorted == 0 || key > self.vals[self.sorted - 1])
        {
            self.sorted += 1;
        }
        self.vals.push(key);
        true
    }

    /// Finalizes sorted unique keys and returns `(slice, cap_bytes)`.
    pub fn finish(&mut self) -> (&[i64], u64) {
        if self.sorted < self.vals.len() {
            let u = push_sort_unique_i64(&mut self.vals);
            self.vals.truncate(u);
            self.sorted = u;
        }
        (&self.vals, (self.cap as u64).saturating_mul(8))
    }
}
