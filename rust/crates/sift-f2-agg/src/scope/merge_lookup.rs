//! Pure safe Rust execution kernels for `src/col/f2/agg/scope/{merge,lookup*,run_ext,run_map_each,run}.c`.
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`), zero `mul_add`, zero host callbacks.

use sift_f2_cube::shape::{SIFT_SCOPE_DIMS_CAP, SIFT_SLA_BINS, SIFT_SLA_FLOAT, SIFT_SLA_SKIP};
use sift_f2_wire::meas_mask::SiftMeasMask;

use crate::scope::window_membership::merge_minmax;

/// Sentinel constants matching `src/col/f2/cube/record.h`.
pub const SIFT_SCOPE_DIM_NULL: i64 = i64::MIN;
pub const SIFT_SCOPE_DIM_DICT_NULL: i64 = -1;
pub const SIFT_SCOPE_DIM_DICT_UNSEEN: i64 = -2;
pub const SIFT_SDIM_DICT: u32 = 1;

/// `SiftAggKind` constants matching `src/agg/engine.h`.
pub use sift_abi::agg::{
    SAGG_AVG, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SAGG_SUM,
};

/// `ScopeDimFilterOp` constants matching `src/agg/scope/scope.h`.
pub const SDFLT_EQ_INT: u8 = 0;
pub const SDFLT_EQ_STR: u8 = 1;
pub const SDFLT_KEY_EXISTS: u8 = 2;
pub const SDFLT_ARR_FLAG_HAS: u8 = 3;
pub const SDFLT_JOIN_KEYS: u8 = 4;
pub const SDFLT_IS_NULL: u8 = 5;
pub const SDFLT_IS_NOT_NULL: u8 = 6;
pub const SDFLT_IN_SET: u8 = 7;

/// `SCOPE_FCLAUSE_*` bit flags matching `src/agg/scope/{scope,ext}.h`.
pub const SCOPE_FCLAUSE_DIST_NOTNULL: i32 = 0x0800;
pub const SCOPE_FCLAUSE_ARR_FLAG: i32 = 0x1000;
pub const SCOPE_FCLAUSE_DIM_EQ_STR: i32 = 0x2000;
pub const SCOPE_FCLAUSE_DIM_EQ_INT: i32 = 0x4000;
pub const SCOPE_FCLAUSE_DIM_NULL: i32 = 0x6000;
pub const SCOPE_FCLAUSE_DIM_KEY_EX: i32 = 0x8000;
pub const SCOPE_FCLAUSE_DIM_JOIN_FLT: i32 = 0xA000;
pub const SCOPE_FCLAUSE_DIM_TAG_MASK: i32 = 0xE000;

/// `SCOPE_LKEY_*` constants matching `src/agg/scope/lookup.h`.
pub const SCOPE_LKEY_DIM_INT: u8 = 0;
pub const SCOPE_LKEY_DIM_DICT: u8 = 1;
pub const SCOPE_LKEY_MAP_KEY: u8 = 2;
pub const SCOPE_LKEY_MEMBER: u8 = 3;

/// `SCOPE_COL_*` constants matching `src/agg/scope/scope.h`.
pub const SCOPE_COL_KEY: i32 = -1;
pub const SCOPE_COL_MONTH: i32 = -2;
pub const SCOPE_COL_KEYS: i32 = -3;
pub const SCOPE_COL_HEAP: i32 = -4;
pub const SCOPE_COL_MEMBER: i32 = -5;
pub const SCOPE_COL_DIM: i32 = 0;
pub const SCOPE_COL_KEY_REL_GROUP: i32 = 1;
pub const SCOPE_COL_MAP_KEY: i32 = 3;
pub const SCOPE_COL_PERIOD: i32 = 4;
pub const SCOPE_COL_LOOKUP: i32 = 5;
pub const SCOPE_COL_KIND_COUNT: i32 = 8;

/// SplitMix64 finalizer matching `sift_fmix64` (`src/core/hash.h`).
#[inline]
pub const fn fmix64(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Decodes negative `ScopeSpec.col[i]` slot into `(kind, idx)` matching `scope_col_idx`.
#[inline]
pub const fn scope_col_decode(col: i32) -> Option<(i32, usize)> {
    let slot = -6i64 - (col as i64);
    if slot < 0 {
        return None;
    }
    let kind = (slot % (SCOPE_COL_KIND_COUNT as i64)) as i32;
    let idx = (slot / (SCOPE_COL_KIND_COUNT as i64)) as usize;
    Some((kind, idx))
}

/// Returns `true` iff `sorted` contains `key` (`sift_f2_scope_sorted_has_i64`).
#[inline]
pub fn sorted_has_i64(sorted: &[i64], key: i64) -> bool {
    sorted.binary_search(&key).is_ok()
}

/// Exact C-compatible float8 accumulator addition (`sift_scube_f8_add`):
/// fails (returns `false`) on non-finite operands or overflow to non-finite.
#[inline]
pub fn scube_f8_add(acc: &mut f64, x: f64) -> bool {
    if !acc.is_finite() || !x.is_finite() {
        return false;
    }
    let sum = *acc + x;
    if !sum.is_finite() {
        return false;
    }
    *acc = sum;
    true
}

/// Pure safe Rust mirror of `ScopeAggAcc` (`src/col/f2/agg/scope/acc.h`).
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct ScopeAggAccState {
    pub cnt: u64,
    pub sum: i128,
    pub sum_f: f64,
    pub min_bits: i64,
    pub max_bits: i64,
    pub last_eid: i32,
}

impl ScopeAggAccState {
    /// Accumulates a cube-level leaf (`accumulate_cube_slot` in `scope/lookup.c`).
    /// Returns `false` if the query must fall back (`inexact`).
    #[allow(clippy::too_many_arguments)]
    pub fn accumulate_leaf(
        &mut self,
        agg_kind: u32,
        fclause: i32,
        is_map: bool,
        map_each: bool,
        row_count: u64,
        slot_nnull: u64,
        leaf_nnull: u64,
        leaf_zflags: u16,
        leaf_sum: i128,
        leaf_sum_f: f64,
        leaf_min: i64,
        leaf_max: i64,
        leaf_bins: &[u64; 5],
        member_seq: i32,
    ) -> bool {
        let nn = row_count.saturating_sub(leaf_nnull);
        if agg_kind == SAGG_COUNT_DISTINCT {
            if member_seq > 0 {
                let hit = if fclause == 0 { row_count > 0 } else { nn > 0 };
                if hit && self.last_eid != member_seq {
                    self.last_eid = member_seq;
                    self.cnt = self.cnt.wrapping_add(1);
                }
            }
            return true;
        }
        if agg_kind == SAGG_COUNT_STAR {
            self.cnt = self.cnt.wrapping_add(if is_map { nn } else { row_count });
            return true;
        }
        if map_each && !is_map && slot_nnull > 0 {
            return false;
        }
        if (1..=63).contains(&fclause) {
            let mask = (fclause - 1) as u32;
            if (leaf_zflags & SIFT_SLA_BINS) == 0 {
                return false;
            }
            for (bi, &bn) in leaf_bins.iter().enumerate() {
                if ((mask >> bi) & 1) != 0 {
                    self.cnt = self.cnt.wrapping_add(bn);
                }
            }
            if !is_map && (mask & 32) != 0 {
                self.cnt = self.cnt.wrapping_add(leaf_nnull);
            }
            return true;
        }
        if agg_kind == SAGG_MIN || agg_kind == SAGG_MAX {
            if nn > 0 {
                merge_minmax(
                    &mut self.min_bits,
                    &mut self.max_bits,
                    leaf_min,
                    leaf_max,
                    (leaf_zflags & SIFT_SLA_FLOAT) != 0,
                    self.cnt == 0,
                );
                self.cnt = self.cnt.wrapping_add(nn);
            }
            return true;
        }
        self.cnt = self.cnt.wrapping_add(nn);
        if (leaf_zflags & SIFT_SLA_FLOAT) != 0 {
            scube_f8_add(&mut self.sum_f, leaf_sum_f)
        } else {
            self.sum = self.sum.wrapping_add(leaf_sum);
            true
        }
    }

    /// Accumulates one dimension-group record measure (`ext_accumulate` / `sift_f2_scope_map_dim_acc`).
    /// Returns `false` on float overflow or invalid map-each non-map partial null.
    #[allow(clippy::too_many_arguments)]
    pub fn accumulate_dim_group(
        &mut self,
        agg_kind: u32,
        fclause: i32,
        is_map: bool,
        map_each: bool,
        cnt: u64,
        slot_nn: u64,
        m_nn: u64,
        m_sum: i128,
        m_sum_f: f64,
        is_float: bool,
        ext_minmax: Option<(i64, i64)>,
        bin_cnt: u64,
    ) -> bool {
        if agg_kind == SAGG_COUNT_STAR {
            self.cnt = self.cnt.wrapping_add(if is_map { slot_nn } else { cnt });
            return true;
        }
        if map_each && !is_map && slot_nn < cnt {
            return false;
        }
        if (1..=63).contains(&fclause) {
            self.cnt = self.cnt.wrapping_add(bin_cnt);
            return true;
        }
        if agg_kind == SAGG_MIN || agg_kind == SAGG_MAX {
            if m_nn > 0
                && let Some((emin, emax)) = ext_minmax
            {
                merge_minmax(
                    &mut self.min_bits,
                    &mut self.max_bits,
                    emin,
                    emax,
                    is_float,
                    self.cnt == 0,
                );
                self.cnt = self.cnt.wrapping_add(m_nn);
            }
            return true;
        }
        self.cnt = self.cnt.wrapping_add(m_nn);
        if is_float {
            scube_f8_add(&mut self.sum_f, m_sum_f)
        } else {
            self.sum = self.sum.wrapping_add(m_sum);
            true
        }
    }
}

/// Summary shape plan computed by `sift_scope_merge_begin`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeMergeShapePlan {
    pub nmeas: u16,
    pub ndsets: u8,
    pub dset1_meas: i32,
}

/// Compact agg descriptor for pure planning helpers.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeAggPlanItem {
    pub kind: u32,
    pub fclause: i32,
    pub attno: i32,
    pub is_map: bool,
}

/// Computes `(nmeas, ndsets, dset1_meas)` matching `sift_scope_merge_begin`.
pub fn plan_scope_merge_shape(
    by_member: bool,
    map_each: bool,
    map_slots: &[u8],
    aggs: &[ScopeAggPlanItem],
) -> ScopeMergeShapePlan {
    let mut plan = ScopeMergeShapePlan {
        nmeas: 0,
        ndsets: 0,
        dset1_meas: -1,
    };
    for a in aggs {
        if a.kind == SAGG_COUNT_DISTINCT {
            if !by_member {
                let need = if a.fclause == SCOPE_FCLAUSE_DIST_NOTNULL {
                    2
                } else {
                    1
                };
                if need > plan.ndsets {
                    plan.ndsets = need;
                }
            }
            if a.fclause == SCOPE_FCLAUSE_DIST_NOTNULL && !a.is_map {
                let nm = (a.attno + 1).max(0) as u16;
                if nm > plan.nmeas {
                    plan.nmeas = nm;
                }
                if plan.dset1_meas == -1 {
                    plan.dset1_meas = a.attno;
                } else if plan.dset1_meas != a.attno {
                    plan.dset1_meas = -2;
                }
            }
        } else if a.kind != SAGG_COUNT_STAR && !a.is_map {
            let nm = (a.attno + 1).max(0) as u16;
            if nm > plan.nmeas {
                plan.nmeas = nm;
            }
        }
    }
    if map_each {
        for &slot in map_slots {
            let nm = u16::from(slot) + 1;
            if nm > plan.nmeas {
                plan.nmeas = nm;
            }
        }
        if map_slots.len() == 1 {
            plan.dset1_meas = i32::from(map_slots[0]);
        } else if map_slots.len() > 1 {
            plan.dset1_meas = -2;
        }
    }
    plan
}

/// Computes the open-summary measure mask and `want_dim_bins` (`sift_f2_scope_open_summary`).
pub fn plan_scope_open_measures(
    map_each: bool,
    map_slots: &[u8],
    nbin_bands: i32,
    bin_band_meas: i32,
    has_dim_usage: bool,
    aggs: &[ScopeAggPlanItem],
) -> (SiftMeasMask, bool) {
    let mut measures = SiftMeasMask::ZERO;
    let mut want_dim_bins = false;
    if map_each {
        let count = map_slots.len().max(1);
        for &slot in map_slots.iter().take(count) {
            measures.set(u32::from(slot));
        }
    } else if nbin_bands > 0 && bin_band_meas >= 0 {
        measures.set(bin_band_meas as u32);
    }
    for a in aggs {
        if !a.is_map
            && ((a.kind != SAGG_COUNT_STAR && a.kind != SAGG_COUNT_DISTINCT)
                || a.fclause == SCOPE_FCLAUSE_DIST_NOTNULL)
            && a.attno >= 0
        {
            measures.set(a.attno as u32);
        }
        if has_dim_usage && (1..=63).contains(&a.fclause) {
            want_dim_bins = true;
        }
    }
    (measures, want_dim_bins)
}

/// Evaluates whether a single dimension filter matches (`sift_f2_scope_ext_cell_matches`).
/// Returns `Some(matched)` or `None` when the cell is inexact (`SIFT_SCOPE_DIM_DICT_UNSEEN`).
#[allow(clippy::too_many_arguments)]
pub fn eval_dim_filter_cell(
    op: u8,
    neg: bool,
    ival: i64,
    kind: u32,
    v: i64,
    str_code: i64,
    str_missing: bool,
    join_keys: &[i64],
    set_match: impl FnOnce(&mut bool) -> bool,
) -> Option<bool> {
    let matched = match op {
        SDFLT_EQ_INT => {
            if v == SIFT_SCOPE_DIM_NULL {
                return Some(false);
            }
            (v == ival) ^ neg
        }
        SDFLT_EQ_STR => {
            if v == SIFT_SCOPE_DIM_DICT_NULL {
                return Some(false);
            }
            if v == SIFT_SCOPE_DIM_DICT_UNSEEN && str_missing {
                return None;
            }
            if str_missing {
                neg
            } else {
                (v == str_code) ^ neg
            }
        }
        SDFLT_KEY_EXISTS => {
            if v == SIFT_SCOPE_DIM_NULL {
                return Some(false);
            }
            ((v != 0) == (ival != 0)) ^ neg
        }
        SDFLT_ARR_FLAG_HAS => ((v & ival) != 0) ^ neg,
        SDFLT_JOIN_KEYS => {
            if v == SIFT_SCOPE_DIM_NULL {
                return Some(false);
            }
            sorted_has_i64(join_keys, v)
        }
        SDFLT_IS_NULL => {
            if kind == SIFT_SDIM_DICT {
                v == SIFT_SCOPE_DIM_DICT_NULL
            } else {
                v == SIFT_SCOPE_DIM_NULL
            }
        }
        SDFLT_IS_NOT_NULL => {
            if kind == SIFT_SDIM_DICT {
                v != SIFT_SCOPE_DIM_DICT_NULL
            } else {
                v != SIFT_SCOPE_DIM_NULL
            }
        }
        SDFLT_IN_SET => {
            let mut inexact = false;
            let hit = set_match(&mut inexact);
            if inexact {
                return None;
            }
            hit
        }
        _ => false,
    };
    Some(matched)
}

/// Evaluates an aggregate `FILTER (WHERE ...)` clause on a dim cell (`sift_f2_scope_ext_filter_matches`).
/// Returns `Some(matched)` or `None` when inexact.
#[allow(clippy::too_many_arguments)]
pub fn eval_dim_fclause_cell(
    fc: i32,
    has_ext: bool,
    keys: &[i64],
    dim_slot: &[i32; SIFT_SCOPE_DIMS_CAP],
    dim_kinds: &[u32; SIFT_SCOPE_DIMS_CAP],
    fclause_code: i64,
    fclause_missing: bool,
    join_flt: impl FnOnce(usize, i64) -> bool,
) -> Option<bool> {
    if (fc & SCOPE_FCLAUSE_ARR_FLAG) != 0 {
        let ad = ((fc >> 4) & 0x7) as usize;
        let bit = (fc & 0x7) as u32;
        let neg = ((fc >> 3) & 1) != 0;
        let slot = dim_slot[ad] as usize;
        let has = ((keys[slot] >> bit) & 1) != 0;
        return Some(has != neg);
    }
    if has_ext && (fc & SCOPE_FCLAUSE_DIM_TAG_MASK) != 0 {
        let tag = fc & SCOPE_FCLAUSE_DIM_TAG_MASK;
        let d = (fc & 0x7) as usize;
        let neg = ((fc >> 3) & 1) != 0;
        let slot = dim_slot[d] as usize;
        let v = keys[slot];
        let kind = dim_kinds[d];
        return match tag {
            SCOPE_FCLAUSE_DIM_EQ_STR => {
                if v == SIFT_SCOPE_DIM_DICT_NULL {
                    Some(false)
                } else if v == SIFT_SCOPE_DIM_DICT_UNSEEN && fclause_missing {
                    None
                } else if fclause_missing {
                    Some(neg)
                } else {
                    Some((v == fclause_code) != neg)
                }
            }
            SCOPE_FCLAUSE_DIM_EQ_INT => {
                if v == SIFT_SCOPE_DIM_NULL {
                    Some(false)
                } else {
                    Some((v == fclause_code) != neg)
                }
            }
            SCOPE_FCLAUSE_DIM_NULL => {
                let is_null = if kind == SIFT_SDIM_DICT {
                    v == SIFT_SCOPE_DIM_DICT_NULL
                } else {
                    v == SIFT_SCOPE_DIM_NULL
                };
                Some(if neg { !is_null } else { is_null })
            }
            SCOPE_FCLAUSE_DIM_KEY_EX => Some(v != SIFT_SCOPE_DIM_NULL && (v != 0) != neg),
            SCOPE_FCLAUSE_DIM_JOIN_FLT => {
                let idx = ((fc >> 16) & 0x7FFF) as usize;
                Some(join_flt(idx, v))
            }
            _ => Some(true),
        };
    }
    Some(true)
}

/// Validates that all referenced dimensions in filters, groups, and fclauses exist in `dim_slot`
/// (`sift_f2_scope_dim_setup`).
pub fn check_dim_slots_present(
    dim_slot: &[i32; SIFT_SCOPE_DIMS_CAP],
    filter_dims: &[i32],
    group_dims: &[i32],
    agg_fclauses: &[i32],
    has_ext: bool,
) -> bool {
    for &d in filter_dims {
        if d < 0 || (d as usize) >= SIFT_SCOPE_DIMS_CAP || dim_slot[d as usize] < 0 {
            return false;
        }
    }
    for &d in group_dims {
        if d < 0 || (d as usize) >= SIFT_SCOPE_DIMS_CAP || dim_slot[d as usize] < 0 {
            return false;
        }
    }
    for &fc in agg_fclauses {
        let ad = if (fc & SCOPE_FCLAUSE_ARR_FLAG) != 0 {
            (fc >> 4) & 0x7
        } else if has_ext && (fc & SCOPE_FCLAUSE_DIM_TAG_MASK) != 0 {
            fc & 0x7
        } else {
            -1
        };
        if ad >= 0 && dim_slot[ad as usize] < 0 {
            return false;
        }
    }
    true
}

/// Open-addressing PK hash table probe (`sift_f2_scope_ext_pk_lookup`).
#[inline]
pub fn pk_table_find(pk_used: &[u8], pk_keys: &[i64], pk_mask: u32, pk: i64) -> Option<usize> {
    if pk_used.is_empty() {
        return None;
    }
    let mut h = (fmix64(pk as u64) as u32) & pk_mask;
    while pk_used[h as usize] != 0 {
        if pk_keys[h as usize] == pk {
            return Some(h as usize);
        }
        h = (h + 1) & pk_mask;
    }
    None
}

/// Combines one per-key hash component into a tuple hash (`lookup_prep.c` / `lookup.c` / `run_map_each.c`).
#[inline]
pub const fn mix_hash_component(acc: u32, h: u32, salt: u64) -> u32 {
    acc ^ (fmix64((h as u64).wrapping_add(salt)) as u32)
}

/// Computes the byte budget of a lookup hash table (`lookup_table_array_bytes`).
#[inline]
pub const fn lookup_table_array_bytes(cap: u32, nk: usize, no: usize) -> usize {
    (cap as usize) * (1 + nk * (8 + 8) + no * (8 + 1))
}

/// Pure safe Rust representation of a merged scope leaf for `merge_slot_leaf`.
#[derive(Copy, Clone, Debug, Default)]
pub struct ScopeLeafMergeView {
    pub sum: i128,
    pub nnull: u64,
    pub min: i64,
    pub max: i64,
    pub sum_f: f64,
    pub bin_n: [u64; 5],
    pub zflags: u16,
}

/// Merges `src` (from a cube with `row_count`) into `dst` (`merge_slot_leaf` in `scope/run_map_each.c`).
pub fn merge_slot_leaf_view(
    dst: &mut ScopeLeafMergeView,
    total_nn: &mut u64,
    src: &ScopeLeafMergeView,
    row_count: u64,
    first: bool,
) -> bool {
    let nn = row_count.saturating_sub(src.nnull);
    if nn == 0 {
        return false;
    }
    if first {
        *dst = *src;
        dst.nnull = 0;
        *total_nn = nn;
        return true;
    }
    *total_nn = total_nn.wrapping_add(nn);
    merge_minmax(
        &mut dst.min,
        &mut dst.max,
        src.min,
        src.max,
        (dst.zflags & SIFT_SLA_FLOAT) != 0,
        false,
    );
    if (dst.zflags & SIFT_SLA_FLOAT) != 0 {
        if !scube_f8_add(&mut dst.sum_f, src.sum_f) {
            dst.zflags |= SIFT_SLA_SKIP;
        }
    } else {
        dst.sum = dst.sum.wrapping_add(src.sum);
    }
    if (dst.zflags & SIFT_SLA_BINS) != 0 && (src.zflags & SIFT_SLA_BINS) != 0 {
        for b in 0..5 {
            dst.bin_n[b] = dst.bin_n[b].wrapping_add(src.bin_n[b]);
        }
    } else {
        dst.zflags &= !SIFT_SLA_BINS;
    }
    true
}

/// Exact-NaN wrapper for [`ScopeAggAccState::accumulate_dim_group`] matching `leaf_f8.h`.
#[allow(clippy::too_many_arguments)]
#[inline]
pub fn acc_dim_group_exact(
    st: &mut ScopeAggAccState,
    agg_kind: u32,
    fclause: i32,
    is_map: bool,
    map_each: bool,
    cnt: u64,
    slot_nn: u64,
    m_nn: u64,
    m_sum: i128,
    m_sum_f: f64,
    is_float: bool,
    ext_minmax: Option<(i64, i64)>,
    bin_cnt: u64,
) -> bool {
    if is_float
        && agg_kind != SAGG_COUNT_STAR
        && agg_kind != SAGG_MIN
        && agg_kind != SAGG_MAX
        && !(1..=63).contains(&fclause)
    {
        if map_each && !is_map && slot_nn < cnt {
            return false;
        }
        st.cnt = st.cnt.wrapping_add(m_nn);
        return sift_f2_cube::shape::f8_add(&mut st.sum_f, m_sum_f);
    }
    st.accumulate_dim_group(
        agg_kind, fclause, is_map, map_each, cnt, slot_nn, m_nn, m_sum, m_sum_f, is_float,
        ext_minmax, bin_cnt,
    )
}

/// Exact-NaN wrapper for [`ScopeAggAccState::accumulate_leaf`] matching `leaf_f8.h`.
#[allow(clippy::too_many_arguments)]
#[inline]
pub fn acc_leaf_exact(
    st: &mut ScopeAggAccState,
    agg_kind: u32,
    fclause: i32,
    is_map: bool,
    map_each: bool,
    row_count: u64,
    slot_nnull: u64,
    leaf_nnull: u64,
    leaf_zflags: u16,
    leaf_sum: i128,
    leaf_sum_f: f64,
    leaf_min: i64,
    leaf_max: i64,
    leaf_bins: &[u64; 5],
    member_seq: i32,
) -> bool {
    if (leaf_zflags & SIFT_SLA_FLOAT) != 0
        && agg_kind != SAGG_COUNT_DISTINCT
        && agg_kind != SAGG_COUNT_STAR
        && agg_kind != SAGG_MIN
        && agg_kind != SAGG_MAX
        && !(1..=63).contains(&fclause)
    {
        if map_each && !is_map && slot_nnull > 0 {
            return false;
        }
        st.cnt = st.cnt.wrapping_add(row_count.saturating_sub(leaf_nnull));
        return sift_f2_cube::shape::f8_add(&mut st.sum_f, leaf_sum_f);
    }
    st.accumulate_leaf(
        agg_kind,
        fclause,
        is_map,
        map_each,
        row_count,
        slot_nnull,
        leaf_nnull,
        leaf_zflags,
        leaf_sum,
        leaf_sum_f,
        leaf_min,
        leaf_max,
        leaf_bins,
        member_seq,
    )
}

/// Exact-NaN wrapper for [`merge_slot_leaf_view`] matching `leaf_f8.h`.
#[inline]
pub fn merge_slot_leaf_exact(
    dst: &mut ScopeLeafMergeView,
    total_nn: &mut u64,
    src: &ScopeLeafMergeView,
    row_count: u64,
    first: bool,
) -> bool {
    let prev_sum = dst.sum_f;
    let prev_skip = (dst.zflags & SIFT_SLA_SKIP) != 0;
    let ok = merge_slot_leaf_view(dst, total_nn, src, row_count, first);
    if ok && !first && !prev_skip && (dst.zflags & SIFT_SLA_FLOAT) != 0 {
        let mut s = prev_sum;
        if sift_f2_cube::shape::f8_add(&mut s, src.sum_f) {
            dst.sum_f = s;
            dst.zflags &= !SIFT_SLA_SKIP;
        } else {
            dst.sum_f = s;
            dst.zflags |= SIFT_SLA_SKIP;
        }
    }
    ok
}

/// Byte offsets of a packed scope dim/rollup record given shape dimensions and element sizes.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ScopeRecLayout {
    pub cnt_off: usize,
    pub gm_off: usize,
    pub ge_off: Option<usize>,
    pub gb_off: Option<usize>,
    pub total_size: usize,
}

/// Computes the count of binned measures in a scope shape.
#[inline]
pub const fn scope_shape_nbins(dim_bins: bool, bin_w0: u64, bin_w1: u64) -> usize {
    if dim_bins && (bin_w0 | bin_w1) != 0 {
        (bin_w0.count_ones() + bin_w1.count_ones()) as usize
    } else {
        0
    }
}

/// Computes the byte offsets and total size of a packed scope record.
#[inline]
pub const fn scope_rec_layout(
    nk: u32,
    nmeas: usize,
    minmax: bool,
    dim_bins: bool,
    nbins: usize,
    gm_sz: usize,
    ge_sz: usize,
    gb_sz: usize,
) -> ScopeRecLayout {
    let cnt_off = (nk as usize) * 8;
    let gm_off = ((nk as usize) + 1) * 8;
    let ext_sz = if minmax { ge_sz } else { 0 };
    let ge_off = if minmax {
        Some(gm_off + nmeas * gm_sz)
    } else {
        None
    };
    let after_meas = gm_off + nmeas * (gm_sz + ext_sz);
    let gb_off = if dim_bins { Some(after_meas) } else { None };
    let total_size = after_meas + nbins * gb_sz;
    ScopeRecLayout {
        cnt_off,
        gm_off,
        ge_off,
        gb_off,
        total_size,
    }
}
