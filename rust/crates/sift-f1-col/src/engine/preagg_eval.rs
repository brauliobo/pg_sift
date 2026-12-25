//! Safe Format 1 pre-aggregate predicate evaluation, zone tests, rollup dimension
//! mapping, distinct-value chunking, cube histogram binding/folding, and
//! dict-count/range-count/ktab segment tracking drained from
//! `src/col/f1_engine/{pg_preagg_a.c,pg_preagg_b.c,pg_preagg_b_ext.c}` into
//! `#![forbid(unsafe_code)]` Rust.

use sift_abi::col::{SIFT_COLOP_CONTAINS, SIFT_COLOP_EQ, SIFT_COLOP_PREFIX};
use std::collections::{HashMap, HashSet};

use crate::engine_logic::{bytes_contains_subslice, dict_count_cmp_op};

/// Verdict codes matching `SiftF1Verdict`.
pub const SF1V_NONE: i32 = 0;
pub const SF1V_SOME: i32 = 1;
pub const SF1V_ALL: i32 = 2;

/// Predicate kind codes matching `SiftF1PredKind`.
pub const SF1P_NULL: i32 = 0;
pub const SF1P_NOTNULL: i32 = 1;
pub const SF1P_CMP: i32 = 2;
pub const SF1P_ANY: i32 = 3;
pub const SF1P_AND: i32 = 4;
pub const SF1P_OR: i32 = 5;
pub const SF1P_CAL: i32 = 6;

/// Comparison operator codes matching `SiftF1CmpOp`.
pub const SF1O_LT: i32 = 1;
pub const SF1O_LE: i32 = 2;
pub const SF1O_EQ: i32 = 3;
pub const SF1O_GE: i32 = 4;
pub const SF1O_GT: i32 = 5;
pub const SF1O_NE: i32 = 6;

/// Aggregate kind codes matching `SiftAggKind`.
pub use sift_abi::agg::{
    SAGG_AVG, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SAGG_SUM,
};

/// `SIFT_COLOP_*` values for `dict_count`.
pub const COLOP_EQ: i32 = SIFT_COLOP_EQ as i32;
pub const COLOP_PREFIX: i32 = SIFT_COLOP_PREFIX as i32;
pub const COLOP_CONTAINS: i32 = SIFT_COLOP_CONTAINS as i32;

/// B-tree strategy numbers matching PostgreSQL `access/stratnum.h`.
pub const BT_LESS: i32 = 1;
pub const BT_LESS_EQUAL: i32 = 2;
pub const BT_EQUAL: i32 = 3;
pub const BT_GREATER_EQUAL: i32 = 4;
pub const BT_GREATER: i32 = 5;

/// Zone read sentinel matching `SIFT_F1_ZONE_READ`.
pub const SIFT_F1_ZONE_READ: i32 = -2;

#[inline]
#[must_use]
pub const fn cmp_holds(op: i32, c: i32) -> bool {
    match op {
        SF1O_LT => c < 0,
        SF1O_LE => c <= 0,
        SF1O_EQ => c == 0,
        SF1O_GE => c >= 0,
        SF1O_GT => c > 0,
        SF1O_NE => c != 0,
        _ => false,
    }
}

#[inline]
#[must_use]
pub const fn cmp_verdict(op: i32, v: i64, zmin: i64, zmax: i64, nnull: i64) -> i32 {
    let all = match op {
        SF1O_LT => zmax < v,
        SF1O_LE => zmax <= v,
        SF1O_EQ => zmin == v && zmax == v,
        SF1O_GE => zmin >= v,
        SF1O_GT => zmin > v,
        SF1O_NE => zmax < v || zmin > v,
        _ => false,
    };
    if all {
        return if nnull == 0 { SF1V_ALL } else { SF1V_SOME };
    }
    let none = match op {
        SF1O_LT => zmin >= v,
        SF1O_LE => zmin > v,
        SF1O_EQ => v < zmin || v > zmax,
        SF1O_GE => zmax < v,
        SF1O_GT => zmax <= v,
        SF1O_NE => zmin == v && zmax == v && nnull == 0,
        _ => false,
    };
    if none { SF1V_NONE } else { SF1V_SOME }
}

#[inline]
#[must_use]
pub fn any_verdict(set: &[i64], zmin: i64, zmax: i64, nnull: i64) -> i32 {
    let mut hits = false;
    let mut covers = false;
    for &x in set {
        if x >= zmin && x <= zmax {
            hits = true;
            if zmin == zmax {
                covers = true;
            }
        }
    }
    if !hits {
        SF1V_NONE
    } else if covers && nnull == 0 {
        SF1V_ALL
    } else {
        SF1V_SOME
    }
}

/// Evaluates zone verdict for a non-composite predicate (`SF1P_NULL`, `NOTNULL`, `CAL`, `CMP`, `ANY`).
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn leaf_pred_verdict(
    kind: i32,
    op: i32,
    val: i64,
    set: &[i64],
    has_str: bool,
    nvals: i64,
    nnull: i64,
    has_minmax: bool,
    zmin: i64,
    zmax: i64,
    overflow: bool,
) -> i32 {
    match kind {
        SF1P_CAL => SF1V_SOME,
        SF1P_NULL => {
            if nnull == 0 {
                SF1V_NONE
            } else if nnull == nvals && !overflow {
                SF1V_ALL
            } else {
                SF1V_SOME
            }
        }
        SF1P_NOTNULL => {
            if nnull == 0 {
                SF1V_ALL
            } else if nnull == nvals && !overflow {
                SF1V_NONE
            } else {
                SF1V_SOME
            }
        }
        _ => {
            if nnull == nvals {
                SF1V_NONE
            } else if !has_minmax || has_str {
                SF1V_SOME
            } else if kind == SF1P_CMP {
                cmp_verdict(op, val, zmin, zmax, nnull)
            } else {
                any_verdict(set, zmin, zmax, nnull)
            }
        }
    }
}

/// Evaluates non-string, non-cal leaf predicate against a histogram group value (`sift_f1_pred_passes`).
#[must_use]
pub fn leaf_pred_passes_int(
    kind: i32,
    op: i32,
    val: i64,
    set: &[i64],
    is_null: bool,
    key: i64,
) -> bool {
    if is_null {
        return kind == SF1P_NULL;
    }
    if kind == SF1P_NULL || kind == SF1P_NOTNULL {
        return kind == SF1P_NOTNULL;
    }
    if kind == SF1P_ANY {
        return set.contains(&key);
    }
    let c = i32::from(key > val) - i32::from(key < val);
    cmp_holds(op, c)
}

/// Evaluates a string equality/ANY predicate (`SF1P_ANY` or `SF1O_EQ`/`SF1O_NE`) against `val_bytes`.
#[must_use]
pub fn leaf_pred_passes_str_eq(kind: i32, op: i32, needles: &[&[u8]], val_bytes: &[u8]) -> bool {
    let found = needles.contains(&val_bytes);
    found == (kind == SF1P_ANY || op == SF1O_EQ)
}

/// Evaluates `sift_f1_zone_tests_net` given per-predicate `(kind, leaf)` and a zone-verdict callback.
/// Callback returns `None` when zone is unavailable/size mismatch, or `Some(verdict)`.
pub fn eval_zone_tests_net<F>(preds: &[(i32, i32)], mut verdict_of: F) -> i32
where
    F: FnMut(usize) -> Option<i32>,
{
    let mut except = -1i32;
    for (i, &(kind, leaf)) in preds.iter().enumerate() {
        let Some(v) = verdict_of(i) else {
            return SIFT_F1_ZONE_READ;
        };
        if v == SF1V_ALL {
            continue;
        }
        if v == SF1V_NONE || except >= 0 || kind != SF1P_NULL {
            return SIFT_F1_ZONE_READ;
        }
        except = leaf;
    }
    except
}

/// Evaluates `cube_unit_verdict` over `preds`: returns `(overall_verdict, except_leaf, alone, by_group)`.
pub fn eval_cube_unit_verdict<F>(
    preds: &[(i32, i32)],
    hist_leaf: i32,
    mut zone_verdict_of: F,
) -> (i32, i32, bool, bool)
where
    F: FnMut(usize) -> Option<i32>,
{
    let mut all = SF1V_ALL;
    let mut some = 0i32;
    let mut by_group = false;
    let mut except = -1i32;
    for (i, &(kind, leaf)) in preds.iter().enumerate() {
        let dim = leaf == hist_leaf;
        let zv = zone_verdict_of(i);
        let zone = zv.is_some();
        let v = zv.unwrap_or(SF1V_SOME);
        if zone && v == SF1V_NONE {
            return (SF1V_NONE, -1, false, by_group);
        }
        if dim && v == SF1V_SOME {
            by_group = true;
        }
        if !dim {
            all = all.min(v);
            if v == SF1V_SOME {
                some += 1;
            }
            if zone && v == SF1V_SOME && except < 0 && kind == SF1P_NULL {
                except = leaf;
            }
        }
    }
    (all, except, some == 1, by_group)
}

/// Metadata descriptor for one cube aggregate (`CubeAgg`).
#[derive(Copy, Clone, Debug, Default)]
pub struct CubeAggMeta {
    pub kind: i32,
    pub leaf: i32,
    pub is_float: bool,
    pub linear: bool,
    pub sketch: bool,
}

/// Binds each cube aggregate to its measure slot in a histogram (`cube_bind_hist`).
/// Returns `Some(slots)` on success, `None` if any aggregate cannot be served.
#[must_use]
pub fn cube_bind_hist_slots(
    aggs: &[CubeAggMeta],
    key_leaf0: i32,
    hist_leaf: i32,
    hist_meas: &[i32],
    has_sum: &[bool],
    has_sumf: &[bool],
    has_minmax: &[bool],
) -> Option<Vec<i32>> {
    let mut slots = vec![-1i32; aggs.len()];
    for (j, g) in aggs.iter().enumerate() {
        if g.sketch {
            return None;
        }
        let kind = g.kind as u32;
        if g.leaf < 0 || g.leaf == key_leaf0 || (g.leaf == hist_leaf && kind == SAGG_COUNT) {
            continue;
        }
        let m = hist_meas.iter().position(|&ml| ml == g.leaf)?;
        slots[j] = m as i32;
        if g.linear && (!has_sum[m] || !has_minmax[m]) {
            return None;
        }
        if kind == SAGG_SUM || kind == SAGG_AVG {
            if g.is_float {
                if !has_sumf[m] {
                    return None;
                }
            } else if !has_sum[m] {
                return None;
            }
        } else if (kind == SAGG_MIN || kind == SAGG_MAX) && (g.is_float || !has_minmax[m]) {
            return None;
        }
    }
    Some(slots)
}

/// Determines the segment-level key-table leaf (`sift_f1_cube_seg_leaf`), or `-1` if ineligible.
#[must_use]
pub fn cube_seg_leaf_select(
    hist_leaf: i32,
    hist_text: bool,
    nkeys: i32,
    has_cal_key: bool,
    dist_leaf: i32,
    pred_leaves: &[i32],
) -> i32 {
    if hist_leaf < 0 || hist_text || nkeys > 1 || has_cal_key || (nkeys == 0 && dist_leaf >= 0) {
        return -1;
    }
    if pred_leaves.iter().any(|&l| l != hist_leaf) {
        return -1;
    }
    hist_leaf
}

/// Deduplicates rollup dimension leaves (`sift_f1_rollup_open`), returning `None` if
/// fewer than 2 distinct dims or more than `max_rdims`.
#[must_use]
pub fn rollup_collect_dims(
    key_leaves: &[i32],
    pred_leaves: &[i32],
    max_rdims: usize,
) -> Option<Vec<i32>> {
    let mut dims = Vec::with_capacity(max_rdims);
    for &leaf in key_leaves.iter().chain(pred_leaves.iter()) {
        if !dims.contains(&leaf) {
            if dims.len() >= max_rdims {
                return None;
            }
            dims.push(leaf);
        }
    }
    if dims.len() < 2 { None } else { Some(dims) }
}

/// Maps key and predicate leaves to their indices in a loaded rollup's `dim` array (`sift_f1_rollup_read`).
#[must_use]
pub fn rollup_map_dims(
    rollup_dims: &[i32],
    rollup_has_dict: &[bool],
    key_leaves: &[i32],
    key_text: &[bool],
    pred_leaves: &[i32],
) -> Option<(Vec<i32>, Vec<i32>)> {
    let mut kdim = Vec::with_capacity(key_leaves.len());
    for (k, &kl) in key_leaves.iter().enumerate() {
        let pos = rollup_dims.iter().position(|&d| d == kl)?;
        if key_text[k] && !rollup_has_dict[pos] {
            return None;
        }
        kdim.push(pos as i32);
    }
    let mut pdim = Vec::with_capacity(pred_leaves.len());
    for &pl in pred_leaves {
        let pos = rollup_dims.iter().position(|&d| d == pl)?;
        pdim.push(pos as i32);
    }
    Some((kdim, pdim))
}

/// Expands `SiftSrcPresence` (either key list or little-endian bitmap words) in chunks of up to `chunk_max`.
pub fn expand_presence_chunks<F>(
    keys: &[i64],
    wbase: i64,
    words_bytes: &[u8],
    nwords: u64,
    chunk_max: usize,
    mut flush: F,
) where
    F: FnMut(&[i64]),
{
    let mut buf = Vec::with_capacity(chunk_max);
    if !keys.is_empty() {
        for chunk in keys.chunks(chunk_max) {
            flush(chunk);
        }
        return;
    }
    for w in 0..nwords as usize {
        let off = w * 8;
        if off + 8 > words_bytes.len() {
            break;
        }
        let mut bits = u64::from_le_bytes(words_bytes[off..off + 8].try_into().unwrap_or([0; 8]));
        while bits != 0 {
            let bit = bits.trailing_zeros() as i64;
            buf.push((wbase + (w as i64)) * 64 + bit);
            if buf.len() == chunk_max {
                flush(&buf);
                buf.clear();
            }
            bits &= bits - 1;
        }
    }
    if !buf.is_empty() {
        flush(&buf);
    }
}

/// Narrowed integer range state (`RangeCount` in `pg_preagg_b_ext.c`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct IntRangeBound {
    pub lo: i64,
    pub hi: i64,
}

impl Default for IntRangeBound {
    fn default() -> Self {
        Self {
            lo: i64::MIN,
            hi: i64::MAX,
        }
    }
}

impl IntRangeBound {
    /// Applies B-tree strategy `strat` with operand `x` using overflow-safe arithmetic.
    pub fn apply(&mut self, strat: i32, x: i64) {
        match strat {
            BT_LESS => match x.checked_sub(1) {
                Some(y) => self.hi = self.hi.min(y),
                None => {
                    self.lo = i64::MAX;
                    self.hi = i64::MIN;
                }
            },
            BT_GREATER => match x.checked_add(1) {
                Some(y) => self.lo = self.lo.max(y),
                None => {
                    self.lo = i64::MAX;
                    self.hi = i64::MIN;
                }
            },
            BT_LESS_EQUAL => self.hi = self.hi.min(x),
            BT_GREATER_EQUAL => self.lo = self.lo.max(x),
            _ => {
                self.lo = self.lo.max(x);
                self.hi = self.hi.min(x);
            }
        }
    }
}

/// Checks whether a secondary dict-count predicate `(o_op, o_val)` is implied by primary `(d_op, d_val)`
/// (`pg_preagg_b.c:sift_r3_eng_dict_count_begin`).
#[must_use]
pub fn dict_count_implies(
    d_leaf: i32,
    d_op: i32,
    d_val: &[u8],
    o_leaf: i32,
    o_op: i32,
    o_val: &[u8],
) -> bool {
    if o_leaf != d_leaf {
        return false;
    }
    if o_op == COLOP_CONTAINS {
        return (d_op == COLOP_EQ || d_op == COLOP_PREFIX) && bytes_contains_subslice(d_val, o_val);
    }
    o_op == d_op && o_val == d_val
}

/// Maps SQL operator name for `dc_bind` (re-exporting `dict_count_cmp_op`).
#[must_use]
pub fn resolve_dict_count_op(name: &[u8], is_c_collate: bool) -> i32 {
    dict_count_cmp_op(name, is_c_collate)
}

/// Tracks per-segment fast-path outcomes (`answered` vs `read` fallback) for `Ktab` / `DictCount` / `RangeCount`.
#[derive(Debug, Default)]
pub struct SegFastTracker {
    answered: HashSet<usize>,
    read: HashSet<usize>,
    range_read_sbs: HashMap<usize, HashSet<u32>>,
}

impl SegFastTracker {
    /// Returns: `0` = unseen, `1` = already answered, `2` = fallback to read.
    #[must_use]
    pub fn probe(&self, seg_ptr: usize) -> i32 {
        if self.read.contains(&seg_ptr) {
            2
        } else if self.answered.contains(&seg_ptr) {
            1
        } else {
            0
        }
    }

    pub fn record(&mut self, seg_ptr: usize, ok: bool) {
        if ok {
            self.answered.insert(seg_ptr);
        } else {
            self.read.insert(seg_ptr);
        }
    }

    pub fn record_range(&mut self, seg_ptr: usize, ok: bool, read_sbs: &[u32]) {
        if ok {
            self.answered.insert(seg_ptr);
            if !read_sbs.is_empty() {
                self.range_read_sbs
                    .insert(seg_ptr, read_sbs.iter().copied().collect());
            }
        } else {
            self.read.insert(seg_ptr);
        }
    }

    #[must_use]
    pub fn range_unit_needs_read(&self, seg_ptr: usize, sb: u32) -> bool {
        if self.read.contains(&seg_ptr) {
            return true;
        }
        self.range_read_sbs
            .get(&seg_ptr)
            .is_some_and(|set| set.contains(&sb))
    }
}
