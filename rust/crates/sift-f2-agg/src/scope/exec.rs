//! Pure safe Rust execution engines for `src/col/f2/agg/scope/{bin_band,dim_set,cover,keys,window,merge,run_list_cube,topn}.c`.
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`), zero `mul_add`, zero host callbacks.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet};

use sift_f2_cube::shape::{
    scope_day_of, scope_day_start, scope_month_end, scope_month_of, scope_month_start,
    scope_year_of,
};

use crate::two_scope::USECS_PER_DAY;

/// `ScopeTimeGrain` C enum values (`src/agg/star/ffi.h`).
pub const GRAIN_MONTH: u32 = 0;
pub const GRAIN_YEAR: u32 = 1;
pub const GRAIN_DAY: u32 = 2;
pub const GRAIN_QUARTER: u32 = 3;
pub const GRAIN_WEEK: u32 = 4;

/// `ScopeListCubeFilter.op` values (`src/agg/star/ffi.h`).
pub const SLC_FLT_EQ: u8 = 0;
pub const SLC_FLT_NE: u8 = 1;
pub const SLC_FLT_IS_NULL: u8 = 2;
pub const SLC_FLT_IS_NOT_NULL: u8 = 3;
pub const SLC_FLT_VAL_NOT_NULL: u8 = 4;
pub const SLC_FLT_ROLLUP_ARM: u8 = 5;

/// `LcAggDescC.attno` special encodings for per-fact and non-null element counts.
pub const LC_ATT_PF_VAL_BASE: i32 = 200;
pub const LC_ATT_PF_FACT_COUNT: i32 = 210;
pub const LC_ATT_PF_DISTINCT_MEMBER: i32 = 211;
pub const LC_ATT_PF_BIN_BASE: i32 = 220;
pub const LC_ATT_ELEM_VAL_NN_BASE: i32 = 300;

pub(crate) const SIFT_SLC_MAX_STR: usize = 3;
pub(crate) const SIFT_SLC_MAX_VAL: usize = 2;
pub(crate) const SIFT_SCOPE_TOPK_WINDOW_MAX: u32 = 4096;

/// `BoundVerdict` constants matching `scope/window.c`.
pub const BOUND_OK: i32 = 0;
pub const BOUND_EMPTY: i32 = 1;
pub const BOUND_FALLBACK: i32 = 2;

/// PostgreSQL btree strategy numbers (`access/stratnum.h`).
pub const BT_LESS: i32 = 1;
pub const BT_LESS_EQUAL: i32 = 2;
pub(crate) const BT_GREATER_EQUAL: i32 = 4;
pub const BT_GREATER: i32 = 5;

// ---------------------------------------------------------------------------
// 1. Bin-band math (`scope/bin_band.c`)
// ---------------------------------------------------------------------------

/// Sums the bin counts selected by `bm` (bits 0..4 = `bin_n[0..4]`, bit 5 = `nnull`).
#[inline]
pub const fn bin_band_rows(bin_n: &[u64; 5], nnull: u64, bm: u8) -> u64 {
    let mut rows = if (bm & 32) != 0 { nnull } else { 0 };
    if (bm & 1) != 0 {
        rows += bin_n[0];
    }
    if (bm & 2) != 0 {
        rows += bin_n[1];
    }
    if (bm & 4) != 0 {
        rows += bin_n[2];
    }
    if (bm & 8) != 0 {
        rows += bin_n[3];
    }
    if (bm & 16) != 0 {
        rows += bin_n[4];
    }
    rows
}

/// Computes the effective bin mask for one aggregate column in a bin-band row.
#[inline]
pub const fn bin_band_agg_mask(bm: u8, fclause: i32, map_slot_rep: i32, is_count: bool) -> u8 {
    if fclause > 0 {
        bm & ((fclause - 1) as u8)
    } else if map_slot_rep < 0 && is_count {
        bm & 31
    } else {
        bm
    }
}

// ---------------------------------------------------------------------------
// 2. Sorted i64 dedup, subset & intersection (`dim_set.c`, `cover.c`, `keys.c`)
// ---------------------------------------------------------------------------

/// Sorts and deduplicates `vals` in place, returning the unique count.
pub(crate) fn sort_dedup_slice<T: Copy + Ord>(vals: &mut [T]) -> usize {
    if vals.len() <= 1 {
        return vals.len();
    }
    vals.sort_unstable();
    let mut u = 0usize;
    for i in 0..vals.len() {
        if u == 0 || vals[u - 1] != vals[i] {
            vals[u] = vals[i];
            u += 1;
        }
    }
    u
}

/// Sorts and deduplicates `vals` in place, returning the unique count.
pub fn sort_dedup_i64(vals: &mut [i64]) -> usize {
    sort_dedup_slice(vals)
}

/// Returns `true` iff sorted `sub` is a subset of sorted `sup` (`subset_sorted` in `cover.c`).
pub fn subset_sorted_i64(sub: &[i64], sup: &[i64]) -> bool {
    let (mut ra, mut rb) = (sub, sup);
    while let (Some(&a), Some(&b)) = (ra.first(), rb.first()) {
        match a.cmp(&b) {
            Ordering::Equal => {
                ra = &ra[1..];
                rb = &rb[1..];
            }
            Ordering::Greater => {
                rb = &rb[1..];
            }
            Ordering::Less => return false,
        }
    }
    ra.is_empty()
}

/// Intersects sorted unique `named` and `got` arrays, returning matching keys and
/// (when `want_got_idx`) their matching indices in `got`.
pub fn intersect_sorted_keys(
    named: &[i64],
    got: &[i64],
    want_got_idx: bool,
) -> (Vec<i64>, Vec<usize>) {
    let cap = named.len().min(got.len());
    let mut keys = Vec::with_capacity(cap);
    let mut got_idx = if want_got_idx {
        Vec::with_capacity(cap)
    } else {
        Vec::new()
    };
    let mut ni = named.iter().copied().peekable();
    let mut gi = got.iter().copied().enumerate().peekable();
    while let (Some(&nv), Some(&(j, gv))) = (ni.peek(), gi.peek()) {
        match nv.cmp(&gv) {
            Ordering::Equal => {
                keys.push(nv);
                if want_got_idx {
                    got_idx.push(j);
                }
                ni.next();
                gi.next();
            }
            Ordering::Less => {
                ni.next();
            }
            Ordering::Greater => {
                gi.next();
            }
        }
    }
    (keys, got_idx)
}

/// Computes `max_req` for Top-N reach check (`sift_f2_scope_meta_topk_in_reach`).
#[inline]
pub const fn topk_reach_max_req(want: i32) -> u32 {
    let mut max_req = if want > 1 { want as u32 } else { 1 };
    while max_req.saturating_mul(4) <= SIFT_SCOPE_TOPK_WINDOW_MAX {
        max_req *= 4;
    }
    max_req
}

/// Estimates rows strictly above `hi` inside a single month cube for Top-N reach check.
#[inline]
pub fn topk_month_rows_above(
    month_id: i32,
    hi_month: i32,
    hi: i64,
    row_count: u64,
    has_time: bool,
    time_min: i64,
    time_max: i64,
) -> u64 {
    if month_id > hi_month {
        row_count
    } else if month_id == hi_month && has_time && time_max > hi {
        if time_min > hi {
            row_count
        } else {
            let span = (time_max - time_min).max(1) as f64;
            ((row_count as f64) * ((time_max - hi) as f64) / span) as u64
        }
    } else {
        0
    }
}

// ---------------------------------------------------------------------------
// 3. Calendar, quarter, bucket & time-window math (`scope/window.c`)
// ---------------------------------------------------------------------------

#[inline]
pub const fn quarter_of_month(month_id: i32) -> i32 {
    month_id.div_euclid(3)
}

#[inline]
pub(crate) const fn quarter_start(quarter_id: i32) -> i64 {
    scope_month_start(quarter_id.wrapping_mul(3))
}

#[inline]
pub const fn quarter_end(quarter_id: i32) -> i64 {
    scope_month_end(quarter_id.wrapping_mul(3).wrapping_add(2))
}

#[inline]
pub(crate) const fn year_start(year: i32) -> i64 {
    scope_month_start(year.wrapping_sub(2000).wrapping_mul(12))
}

#[inline]
pub(crate) const fn year_end(year: i32) -> i64 {
    scope_month_end(year.wrapping_sub(2000).wrapping_mul(12).wrapping_add(11))
}

#[inline]
pub const fn week_day(d: i32) -> i32 {
    d - (((d % 7) + 12) % 7)
}

#[inline]
pub const fn bucket_start(grain: u32, bucket: i32) -> i64 {
    match grain {
        GRAIN_YEAR => year_start(bucket),
        GRAIN_QUARTER => quarter_start(bucket),
        GRAIN_DAY | GRAIN_WEEK => scope_day_start(bucket),
        _ => scope_month_start(bucket),
    }
}

#[inline]
pub const fn bucket_end(grain: u32, bucket: i32) -> i64 {
    match grain {
        GRAIN_YEAR => year_end(bucket),
        GRAIN_QUARTER => quarter_end(bucket),
        _ => scope_month_end(bucket),
    }
}

/// Evaluates `tz_to_ts_bound` DST transition math given `ZoneOff` intervals (`n <= 2`).
#[inline]
pub const fn eval_tz_to_ts_dst(
    tz_b: i64,
    n_zones: i32,
    from1: i64,
    off0: i64,
    off1: i64,
    strat: i32,
    upper: bool,
) -> (i32, i64, bool) {
    let t = if n_zones == 1 || off0 == off1 {
        tz_b + off0
    } else if off1 > off0 {
        if tz_b < from1 {
            tz_b + off0
        } else if tz_b > from1 + (off1 - off0) {
            tz_b + off1
        } else {
            return (BOUND_FALLBACK, 0, false);
        }
    } else if tz_b < from1 - (off0 - off1) {
        tz_b + off0
    } else if tz_b >= from1 {
        tz_b + off1
    } else {
        return (BOUND_OK, from1 + off1, upper);
    };
    let plus1 = if (!upper && strat == BT_GREATER) || (upper && strat == BT_LESS_EQUAL) {
        1
    } else {
        0
    };
    (BOUND_OK, t + plus1, upper)
}

/// Evaluates an infinite bound (`neg_inf` or `pos_inf`) for `eval_bound`.
#[inline]
pub const fn eval_inf_bound(
    neg_inf: bool,
    is_date_col: bool,
    strat: i32,
    upper: bool,
) -> (i32, i64, bool) {
    if neg_inf {
        if strat == BT_LESS {
            return (BOUND_EMPTY, 0, false);
        }
        let v = if strat == BT_GREATER_EQUAL {
            i64::MIN
        } else {
            i64::MIN + 1
        };
        return (BOUND_OK, v, false);
    }
    if strat == BT_GREATER {
        return (BOUND_EMPTY, 0, false);
    }
    if is_date_col && strat != BT_LESS_EQUAL {
        return (BOUND_FALLBACK, 0, false);
    }
    let hi_max = upper && strat == BT_LESS_EQUAL;
    (BOUND_OK, i64::MAX, hi_max)
}

/// Evaluates `DATE` column bound against `DATE` or `TIMESTAMP` value (`eval_bound`).
#[inline]
pub const fn eval_date_col_bound(is_date_bound: bool, raw_val: i64, strat: i32) -> (i32, i64) {
    let day_bound = if is_date_bound {
        raw_val
            + if strat == BT_GREATER || strat == BT_LESS_EQUAL {
                1
            } else {
                0
            }
    } else {
        let fd = raw_val / USECS_PER_DAY - if raw_val % USECS_PER_DAY < 0 { 1 } else { 0 };
        let exact = raw_val == fd * USECS_PER_DAY;
        if strat == BT_GREATER || strat == BT_LESS_EQUAL || !exact {
            fd + 1
        } else {
            fd
        }
    };
    match day_bound.checked_mul(USECS_PER_DAY) {
        Some(v) => (BOUND_OK, v),
        None => (BOUND_FALLBACK, 0),
    }
}

/// Checks if two zoned timestamps `t0` and `t1` stay inside the same UTC bucket (`date_utc_bucket_safe`).
#[inline]
pub const fn check_date_utc_bucket_safe(grain: u32, bucket: i32, t0: i64, t1: i64) -> bool {
    match grain {
        GRAIN_DAY => scope_day_of(t0) == bucket,
        GRAIN_WEEK => week_day(scope_day_of(t0)) == bucket && week_day(scope_day_of(t1)) == bucket,
        GRAIN_YEAR => {
            scope_year_of(scope_month_of(t0)) == bucket
                && scope_year_of(scope_month_of(t1)) == bucket
        }
        GRAIN_QUARTER => {
            quarter_of_month(scope_month_of(t0)) == bucket
                && quarter_of_month(scope_month_of(t1)) == bucket
        }
        _ => scope_month_of(t0) == bucket && scope_month_of(t1) == bucket,
    }
}

// ---------------------------------------------------------------------------
// 4. List-Cube Execution Engine (`scope/run_list_cube.c`)
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct LcAggAccC {
    pub cnt: u64,
    pub sum: f64,
    pub comp: f64,
    pub mn: f64,
    pub mx: f64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct LcGroupKeyC {
    pub scope_key: i64,
    pub bucket: i32,
    pub str_id: [i32; SIFT_SLC_MAX_STR],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct LcCellC {
    pub group_idx: u8,
    pub pad: [u8; 3],
    pub month: i32,
    pub str_id: [i32; SIFT_SLC_MAX_STR],
    pub elem_count: u64,
    pub val_count: [u64; SIFT_SLC_MAX_VAL],
    pub val_sum: [f64; SIFT_SLC_MAX_VAL],
    pub val_min: [f64; SIFT_SLC_MAX_VAL],
    pub val_max: [f64; SIFT_SLC_MAX_VAL],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct LcFilterDescC {
    pub str_idx: u8,
    pub op: u8,
    pub is_where: bool,
    pub target_id: i32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct LcAggDescC {
    pub kind: u32,
    pub attno: i32,
    pub fclause: i32,
}

/// Finds `needle` in a flat `(offs, data)` string dictionary, returning `-2` when absent.
pub fn lc_dict_find(offs: &[u32], data: &[u8], needle: &[u8]) -> i32 {
    if offs.len() < 2 {
        return -2;
    }
    let nstrings = offs.len() - 1;
    for i in 0..nstrings {
        let lo = offs[i] as usize;
        let hi = offs[i + 1] as usize;
        if hi >= lo && hi <= data.len() && &data[lo..hi] == needle {
            return i as i32;
        }
    }
    -2
}

#[inline]
pub(crate) fn lc_eval_filter(f: LcFilterDescC, str_ids: &[i32; SIFT_SLC_MAX_STR]) -> bool {
    let idx = usize::from(f.str_idx);
    if idx >= SIFT_SLC_MAX_STR {
        return false;
    }
    let sid = str_ids[idx];
    match f.op {
        SLC_FLT_EQ => sid >= 0 && sid == f.target_id,
        SLC_FLT_NE => sid >= 0 && sid != f.target_id,
        SLC_FLT_IS_NULL => sid < 0,
        SLC_FLT_IS_NOT_NULL => sid >= 0,
        _ => false,
    }
}

#[inline]
pub const fn lc_bucket_of(month: i32, grain: u32) -> i32 {
    if grain == GRAIN_YEAR {
        if month >= 0 {
            month / 12
        } else {
            (month - 11) / 12
        }
    } else if grain == GRAIN_QUARTER {
        quarter_of_month(month)
    } else {
        month
    }
}

#[inline]
pub const fn lc_bucket_of_ex(time_b: i32, grain: u32, is_day: bool) -> i32 {
    if is_day && grain == GRAIN_DAY {
        return time_b;
    }
    let month = if is_day {
        scope_month_of(scope_day_start(time_b))
    } else {
        time_b
    };
    lc_bucket_of(month, grain)
}

#[inline]
pub(crate) fn lc_kahan_add(sum: &mut f64, comp: &mut f64, v: f64) {
    let t = *sum + v;
    if sum.abs() >= v.abs() {
        *comp += (*sum - t) + v;
    } else {
        *comp += (v - t) + *sum;
    }
    *sum = t;
}

/// Safe Rust grouped hash-table for `run_list_cube.c`.
#[derive(Clone, Debug)]
pub struct ListCubeExecTable {
    naggs: usize,
    pub keys: Vec<LcGroupKeyC>,
    pub aggs: Vec<LcAggAccC>,
    pub distinct_members: Vec<HashSet<i64>>,
    index: HashMap<LcGroupKeyC, usize>,
}

#[derive(Debug)]
pub struct FoldPfCellsArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub scope_key: i64,
    pub members: &'a0 [i64],
    pub cells: &'a1 [sift_f2_cube::list_cube_pf::SiftScopeListCubePfCell],
    pub lc_group_idx: u8,
    pub str_mask: u8,
    pub ranged: bool,
    pub lo_day: i32,
    pub hi_day: i32,
    pub by_key: bool,
    pub by_month: bool,
    pub grain: u32,
    pub group_strs: &'a2 [u8],
    pub filters: &'a3 [LcFilterDescC],
    pub agg_descs: &'a4 [LcAggDescC],
    pub val_nn_vidx: Option<usize>,
}

#[derive(Debug)]
pub struct FoldCellsArgs<'a0, 'a1, 'a2, 'a3> {
    pub scope_key: i64,
    pub cells: &'a0 [LcCellC],
    pub lc_group_idx: u8,
    pub ranged: bool,
    pub first_month: i32,
    pub last_month: i32,
    pub by_key: bool,
    pub by_month: bool,
    pub grain: u32,
    pub group_strs: &'a1 [u8],
    pub filters: &'a2 [LcFilterDescC],
    pub agg_descs: &'a3 [LcAggDescC],
}
#[inline]
pub fn lc_passes_where(filters: &[LcFilterDescC], str_id: &[i32; SIFT_SLC_MAX_STR]) -> bool {
    filters
        .iter()
        .all(|f| !f.is_where || f.op == SLC_FLT_VAL_NOT_NULL || lc_eval_filter(*f, str_id))
}

#[inline]
fn lc_fold_val_stats(acc: &mut LcAggAccC, cnt: u64, sum: f64, mn: f64, mx: f64) {
    if cnt == 0 {
        return;
    }
    if acc.cnt == 0 {
        acc.mn = mn;
        acc.mx = mx;
    } else {
        if mn < acc.mn {
            acc.mn = mn;
        }
        if mx > acc.mx {
            acc.mx = mx;
        }
    }
    acc.cnt = acc.cnt.wrapping_add(cnt);
    lc_kahan_add(&mut acc.sum, &mut acc.comp, sum);
}

impl ListCubeExecTable {
    pub fn new(naggs: usize) -> Self {
        Self {
            naggs: naggs.max(1),
            keys: Vec::with_capacity(64),
            aggs: Vec::with_capacity(64 * naggs.max(1)),
            distinct_members: Vec::new(),
            index: HashMap::with_capacity(64),
        }
    }

    fn slot_for(
        &mut self,
        scope_key: i64,
        time_b: i32,
        str_id: &[i32; SIFT_SLC_MAX_STR],
        by_key: bool,
        by_month: bool,
        grain: u32,
        is_day: bool,
        group_strs: &[u8],
    ) -> usize {
        let mut gk = LcGroupKeyC {
            scope_key: if by_key { scope_key } else { 0 },
            bucket: if by_month {
                lc_bucket_of_ex(time_b, grain, is_day)
            } else {
                0
            },
            str_id: [-1; SIFT_SLC_MAX_STR],
        };
        for (s, &gs) in group_strs.iter().enumerate().take(SIFT_SLC_MAX_STR) {
            if usize::from(gs) < SIFT_SLC_MAX_STR {
                gk.str_id[s] = str_id[usize::from(gs)];
            }
        }
        if let Some(&idx) = self.index.get(&gk) {
            return idx;
        }
        let idx = self.keys.len();
        self.keys.push(gk);
        self.aggs
            .resize(self.aggs.len() + self.naggs, LcAggAccC::default());
        self.index.insert(gk, idx);
        idx
    }

    pub fn fold_cells(&mut self, args: FoldCellsArgs<'_, '_, '_, '_>) {
        self.fold_cells_ex(args, false);
    }

    pub fn fold_cells_ex(&mut self, args: FoldCellsArgs<'_, '_, '_, '_>, is_day_bucketed: bool) {
        for c in args.cells {
            if c.group_idx != args.lc_group_idx
                || (args.ranged && (c.month < args.first_month || c.month > args.last_month))
                || !lc_passes_where(args.filters, &c.str_id)
            {
                continue;
            }
            let row_idx = self.slot_for(
                args.scope_key,
                c.month,
                &c.str_id,
                args.by_key,
                args.by_month,
                args.grain,
                is_day_bucketed,
                args.group_strs,
            );
            let base = row_idx * self.naggs;
            for (j, a) in args.agg_descs.iter().enumerate() {
                if (LC_ATT_PF_VAL_BASE..LC_ATT_ELEM_VAL_NN_BASE).contains(&a.attno) {
                    continue;
                }
                if a.fclause > 0 {
                    let fidx = (a.fclause - 1) as usize;
                    if fidx >= args.filters.len() || !lc_eval_filter(args.filters[fidx], &c.str_id)
                    {
                        continue;
                    }
                }
                let acc = &mut self.aggs[base + j];
                if a.attno >= LC_ATT_ELEM_VAL_NN_BASE
                    && (a.attno - LC_ATT_ELEM_VAL_NN_BASE) < (SIFT_SLC_MAX_VAL as i32)
                {
                    let vidx = (a.attno - LC_ATT_ELEM_VAL_NN_BASE) as usize;
                    acc.cnt = acc.cnt.wrapping_add(c.val_count[vidx]);
                } else if a.kind == 0 {
                    acc.cnt = acc.cnt.wrapping_add(c.elem_count);
                } else if a.kind == 1 && a.attno >= 100 && a.attno < 100 + (SIFT_SLC_MAX_STR as i32)
                {
                    let sidx = (a.attno - 100) as usize;
                    if c.str_id[sidx] >= 0 {
                        acc.cnt = acc.cnt.wrapping_add(c.elem_count);
                    }
                } else if a.attno >= 0 && (a.attno as usize) < SIFT_SLC_MAX_VAL {
                    let vidx = a.attno as usize;
                    lc_fold_val_stats(
                        acc,
                        c.val_count[vidx],
                        c.val_sum[vidx],
                        c.val_min[vidx],
                        c.val_max[vidx],
                    );
                }
            }
        }
    }

    pub fn fold_pf_cells(&mut self, args: FoldPfCellsArgs<'_, '_, '_, '_, '_>) -> bool {
        self.fold_pf_cells_ex(args, false)
    }

    pub fn fold_pf_cells_ex(
        &mut self,
        FoldPfCellsArgs {
            scope_key,
            members,
            cells,
            lc_group_idx,
            str_mask,
            ranged,
            lo_day,
            hi_day,
            by_key,
            by_month,
            grain,
            group_strs,
            filters,
            agg_descs,
            val_nn_vidx,
        }: FoldPfCellsArgs<'_, '_, '_, '_, '_>,
        skip_null_sub_dist_fact: bool,
    ) -> bool {
        let want_dist_mem = agg_descs
            .iter()
            .any(|a| a.attno == LC_ATT_PF_DISTINCT_MEMBER);
        for c in cells {
            if c.group_idx != lc_group_idx
                || c.str_mask != str_mask
                || (ranged && (c.day < lo_day || c.day > hi_day))
                || !lc_passes_where(filters, &c.str_id)
            {
                continue;
            }
            if want_dist_mem
                && let Some(v) = val_nn_vidx
                && (v >= SIFT_SLC_MAX_VAL || c.val_fact_count[v] != c.fact_count)
            {
                return false;
            }
            let row_idx = self.slot_for(
                scope_key, c.day, &c.str_id, by_key, by_month, grain, true, group_strs,
            );
            if want_dist_mem {
                if self.distinct_members.len() <= row_idx {
                    self.distinct_members.resize_with(row_idx + 1, HashSet::new);
                }
                let set = &mut self.distinct_members[row_idx];
                for &ord in &c.member_ords {
                    if let Some(&mid) = members.get(ord as usize) {
                        set.insert(mid);
                    }
                }
            }
            let base = row_idx * self.naggs;
            for (j, a) in agg_descs.iter().enumerate() {
                let acc = &mut self.aggs[base + j];
                if a.attno == LC_ATT_PF_FACT_COUNT {
                    if skip_null_sub_dist_fact && a.fclause != 0 && c.str_id[1] < 0 {
                        continue;
                    }
                    let fc = match val_nn_vidx {
                        Some(v) if v < SIFT_SLC_MAX_VAL => c.val_fact_count[v],
                        _ => c.fact_count,
                    };
                    acc.cnt = acc.cnt.wrapping_add(fc);
                } else if a.attno >= LC_ATT_PF_VAL_BASE
                    && a.attno < LC_ATT_PF_VAL_BASE + (SIFT_SLC_MAX_VAL as i32)
                {
                    let vidx = (a.attno - LC_ATT_PF_VAL_BASE) as usize;
                    lc_fold_val_stats(
                        acc,
                        c.val_fact_count[vidx],
                        c.val_fact_sum[vidx],
                        c.val_fact_min[vidx],
                        c.val_fact_max[vidx],
                    );
                } else if a.attno >= LC_ATT_PF_BIN_BASE && a.attno < LC_ATT_ELEM_VAL_NN_BASE {
                    let enc = (a.attno - LC_ATT_PF_BIN_BASE) as usize;
                    let vidx = enc >> 5;
                    let bmask = enc & 31;
                    if vidx < SIFT_SLC_MAX_VAL {
                        for b in 0..sift_f2_cube::list_cube_pf::SIFT_SLC_PF_BINS {
                            if (bmask & (1usize << b)) != 0 {
                                acc.cnt = acc.cnt.wrapping_add(c.val_fact_bins[vidx][b]);
                            }
                        }
                    }
                }
            }
        }
        true
    }
}

// ---------------------------------------------------------------------------
// 5. Top-N Multi-Key Sort, K-Way Merge & Dedup (`scope/topn.c`)
// ---------------------------------------------------------------------------

/// C-ABI mirror of `TopRow` (`src/col/f2/agg/scope/topn.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct TopRowC {
    pub time: i64,
    pub tie: i64,
    pub key: i64,
    pub seq: i32,
    pub added: bool,
    pub ring_time: i64,
    pub ring_gidx: u32,
    pub ring_row_ord: u32,
    pub add_time: i64,
    pub add_src: u32,
    pub add_g: u32,
    pub add_row: u32,
}

#[inline]
pub(crate) fn cmp_top_rows(a: &TopRowC, b: &TopRowC, tie_desc: bool) -> Ordering {
    if a.time != b.time {
        return b.time.cmp(&a.time);
    }
    if a.tie != b.tie {
        let lt = a.tie < b.tie;
        return if lt != tie_desc {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    a.seq.cmp(&b.seq)
}

/// Sorts `rows` by `(time DESC, tie ASC/DESC, seq ASC)` in place.
pub fn topn_sort_rows(rows: &mut [TopRowC], tie_desc: bool) {
    sift_host::sort::sort_unstable_by(&mut rows[..], &mut |a, b| cmp_top_rows(a, b, tie_desc));
}

#[derive(Copy, Clone)]
struct HeapItem<'a> {
    stream_idx: usize,
    pos: usize,
    row: &'a TopRowC,
    tie_desc: bool,
}

impl PartialEq for HeapItem<'_> {
    fn eq(&self, other: &Self) -> bool {
        cmp_top_rows(self.row, other.row, self.tie_desc) == Ordering::Equal
    }
}
impl Eq for HeapItem<'_> {}
impl PartialOrd for HeapItem<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for HeapItem<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        // BinaryHeap is a max-heap; reverse so smallest (best) row pops first.
        cmp_top_rows(other.row, self.row, self.tie_desc)
    }
}

/// K-way merges pre-sorted per-key `streams` into up to `limit` top rows,
/// optionally deduplicating by physical row identity when `dedup` (`sp->once`) is `true`.
pub fn topn_merge_kway(
    streams: &[&[TopRowC]],
    limit: usize,
    tie_desc: bool,
    dedup: bool,
) -> Vec<TopRowC> {
    let mut heap: BinaryHeap<HeapItem<'_>> = BinaryHeap::with_capacity(streams.len());
    for (sidx, st) in streams.iter().enumerate() {
        if !st.is_empty() {
            heap.push(HeapItem {
                stream_idx: sidx,
                pos: 0,
                row: &st[0],
                tie_desc,
            });
        }
    }
    let mut seen: Option<HashSet<(bool, u64, u32)>> = if dedup && heap.len() > 1 {
        Some(HashSet::with_capacity(limit.max(1) * 2))
    } else {
        None
    };
    let mut out = Vec::with_capacity(limit);
    while out.len() < limit {
        let Some(top) = heap.pop() else {
            break;
        };
        let next_pos = top.pos + 1;
        if next_pos < streams[top.stream_idx].len() {
            heap.push(HeapItem {
                stream_idx: top.stream_idx,
                pos: next_pos,
                row: &streams[top.stream_idx][next_pos],
                tie_desc,
            });
        }
        if let Some(ref mut set) = seen {
            let w = top.row;
            let a = if w.added {
                (u64::from(w.add_src) << 32) | u64::from(w.add_g)
            } else {
                u64::from(w.ring_gidx)
            };
            let b = if w.added { w.add_row } else { w.ring_row_ord };
            if !set.insert((w.added, a, b)) {
                continue;
            }
        }
        out.push(*top.row);
    }
    out
}
