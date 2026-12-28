//! Pure-Rust hybrid scan, hybrid aggregate, parallel morsel/costing, visibility
//! batch grouping, and structured qual classification kernels for `agg/hybrid`.

pub use crate::analytical_plan::{OID_INT4, OID_INT8, OID_UUID};
pub use crate::fusion_safety::{OID_BOOL, OID_FLOAT8, OID_JSONB, OID_NUMERIC, OID_TEXT};
use core::cmp::Ordering;
use sift_abi::pg::{FLOAT4OID, INT2OID, TIMESTAMPTZOID};

pub(crate) const OID_INT4ARRAY: u32 = 1007;
pub(crate) const OID_TEXTARRAY: u32 = 1009;
pub(crate) const OID_INT8ARRAY: u32 = 1016;
pub const OID_VARCHAR: u32 = 1043;
pub const OID_DATE: u32 = 1082;
pub(crate) const OID_TIMESTAMP: u32 = 1114;

pub const SIFT_HYB_COL_TO_BM25: u32 = 1;
pub const SIFT_HYB_BM25_TO_COL: u32 = 2;
pub const SIFT_HYB_ADAPTIVE: u32 = 3;

pub use sift_abi::format::SIFT_OFFMASK_WORDS;

pub use sift_abi::pg::INVALID_BLOCK_NUMBER;

pub use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_ICONTAINS, SIFT_COL_CMP_IEQ,
    SIFT_COL_CMP_IPREFIX, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT,
};

pub(crate) const SIFT_LIKE_CONTAINS: u32 = 1;
pub const SIFT_LIKE_PREFIX: u32 = 2;
pub const SIFT_LIKE_EQUAL: u32 = 4;

pub const SAGG_P_TWO_STAGE: u32 = 1;
pub const SAGG_P_RADIX_GROUPED: u32 = 2;
pub const SAGG_P_RADIX_UNGROUPED_DIST: u32 = 3;

/// Returns true if `typid` is directly usable as a hybrid store column (`sift_hybrid_type_usable`).
#[inline]
pub const fn hybrid_type_usable(typid: u32) -> bool {
    matches!(
        typid,
        OID_BOOL
            | INT2OID
            | OID_INT4
            | OID_INT8
            | OID_DATE
            | OID_TIMESTAMP
            | TIMESTAMPTZOID
            | FLOAT4OID
            | OID_FLOAT8
            | OID_UUID
            | OID_TEXT
            | OID_VARCHAR
    )
}

/// Returns true if `typid` is filterable in hybrid quals (usable types + numeric).
#[inline]
pub const fn hybrid_filter_type(typid: u32) -> bool {
    typid == OID_NUMERIC || hybrid_type_usable(typid)
}

/// Returns true if `typid` can be folded directly from heap rows in point mode (`sift_hybrid_point_type`).
#[inline]
pub const fn hybrid_point_type(typid: u32) -> bool {
    matches!(
        typid,
        INT2OID
            | OID_INT4
            | OID_INT8
            | OID_DATE
            | OID_TIMESTAMP
            | TIMESTAMPTZOID
            | OID_BOOL
            | FLOAT4OID
            | OID_FLOAT8
            | OID_TEXT
            | OID_VARCHAR
            | OID_NUMERIC
    )
}

/// Returns true if `typid` is directly returned from a `sift_table` store column without heap fetch.
#[inline]
pub const fn hybrid_table_output_type(typid: u32) -> bool {
    matches!(
        typid,
        OID_BOOL | INT2OID | OID_INT4 | OID_INT8 | OID_DATE | OID_TIMESTAMP | TIMESTAMPTZOID
    )
}

/// Returns true if `typid` is a supported array image type in hybrid output.
#[inline]
pub const fn hybrid_array_output_type(typid: u32) -> bool {
    matches!(typid, OID_TEXTARRAY | OID_INT4ARRAY | OID_INT8ARRAY)
}

/// Maps PG B-tree strategy `1..=5` (`<`, `<=`, `=`, `>=`, `>`) to `SiftColOp`.
#[inline]
pub const fn hybrid_btree_op(strat: i32) -> u32 {
    match strat {
        1 => SIFT_COL_CMP_LT,
        2 => SIFT_COL_CMP_LE,
        3 => SIFT_COL_CMP_EQ,
        4 => SIFT_COL_CMP_GE,
        5 => SIFT_COL_CMP_GT,
        _ => 0,
    }
}

/// Lowercases ASCII `'A'..='Z'` into `dst` (same length as `src`).
#[inline]
pub fn hybrid_ascii_lower(src: &[u8], dst: &mut [u8]) {
    for (&b, out) in src.iter().zip(dst.iter_mut()) {
        *out = if b.is_ascii_uppercase() { b | 0x20 } else { b };
    }
}

/// Returns true if `s` contains any ASCII uppercase letter or non-ASCII byte (`>= 0x80`).
#[inline]
pub fn hybrid_has_upper_or_high(s: &[u8]) -> bool {
    s.iter().any(|&b| b.is_ascii_uppercase() || b >= 0x80)
}

/// Returns true if `s` contains any non-ASCII byte (`>= 0x80`).
#[inline]
pub fn hybrid_has_non_ascii(s: &[u8]) -> bool {
    s.iter().any(|&b| b >= 0x80)
}

/// Verdict for evaluating a case-folded string qual (`SHQ_IEQ` / `SHQ_IPREFIX`).
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum HybridStringVerdict {
    ToHeap,
    Unsat,
    Pred { col_op: u32, nvals: i32 },
}

/// Classifies a parsed LIKE/IEQ literal for `eval_string`.
pub fn hybrid_classify_string_lit(
    is_ieq: bool,
    fold: bool,
    shape: u32,
    lit: &[u8],
) -> HybridStringVerdict {
    if !is_ieq
        && shape != SIFT_LIKE_PREFIX
        && shape != SIFT_LIKE_EQUAL
        && !(fold && shape == SIFT_LIKE_CONTAINS)
    {
        return HybridStringVerdict::ToHeap;
    }
    if hybrid_has_non_ascii(lit) {
        return HybridStringVerdict::ToHeap;
    }
    if hybrid_has_upper_or_high(lit) {
        return HybridStringVerdict::Unsat;
    }
    let col_op = if shape == SIFT_LIKE_EQUAL {
        SIFT_COL_CMP_IEQ
    } else if shape == SIFT_LIKE_PREFIX {
        SIFT_COL_CMP_IPREFIX
    } else {
        SIFT_COL_CMP_ICONTAINS
    };
    let nvals = if col_op == SIFT_COL_CMP_ICONTAINS {
        1
    } else {
        2
    };
    HybridStringVerdict::Pred { col_op, nvals }
}

/// Estimates variable-length allocation overhead for one decoded column value in `keep_row`.
#[inline]
pub const fn hybrid_col_var_bytes(typid: u32, slen: u32) -> usize {
    let s = slen as usize;
    match typid {
        OID_TEXT | OID_VARCHAR => ((s + 4 + 7) & !7) + 16,
        OID_TEXTARRAY | OID_INT4ARRAY | OID_INT8ARRAY => ((s + 7) & !7) + 16,
        OID_UUID => 32, // MAXALIGN(16) + 16
        OID_NUMERIC => 48,
        _ => 0,
    }
}

/// Computes next row array capacity bounded by `rows_budget` in `keep_row`.
#[inline]
pub fn hybrid_next_rows_cap(rows_cap: i64, rows_budget: usize, row_size: usize) -> i64 {
    let max_rows = (rows_budget / row_size.max(1)).max(64) as i64;
    let doubled = (2 * rows_cap).max(64);
    if rows_cap < max_rows && doubled > max_rows {
        max_rows
    } else if doubled > max_rows {
        rows_cap + 64
    } else {
        doubled
    }
}

/// Projects chunk context memory after growing `vals` and `nulls` arrays.
#[inline]
pub fn hybrid_vals_proj_bytes(
    used: usize,
    old_vals_cap: i64,
    next_cap: i64,
    ncols: i32,
    datum_sz: usize,
    init_block: usize,
) -> usize {
    let nc = ncols.max(0) as usize;
    let cap = (next_cap.max(0) as usize).saturating_mul(nc);
    let need = cap.saturating_mul(datum_sz + 1);
    let old_vals = (old_vals_cap.max(0) as usize)
        .saturating_mul(nc)
        .saturating_mul(datum_sz);
    let old_nulls = (old_vals_cap.max(0) as usize).saturating_mul(nc);
    let reclaim = (if old_vals > init_block { old_vals } else { 0 })
        + (if old_nulls > init_block { old_nulls } else { 0 });
    used.saturating_sub(reclaim).saturating_add(need)
}

/// Compares two hybrid rows by descending score, then ascending TID key.
#[inline]
pub fn hybrid_row_cmp(a_score: f32, a_key: u64, b_score: f32, b_key: u64) -> Ordering {
    if a_score > b_score {
        Ordering::Less
    } else if a_score < b_score {
        Ordering::Greater
    } else {
        a_key.cmp(&b_key)
    }
}

/// Pops the next set offset bit from a page match `offmask` starting at `*word`.
/// Packs `(blk, off)` as `((blk as u64) << 16) | (off as u64)`.
#[inline]
pub fn hybrid_match_page_next(
    offmask: &mut [u64; SIFT_OFFMASK_WORDS],
    blk: u32,
    word: &mut i32,
) -> Option<u64> {
    while (*word as usize) < SIFT_OFFMASK_WORDS {
        let w = *word as usize;
        let m = offmask[w];
        if m == 0 {
            *word += 1;
            continue;
        }
        offmask[w] = m & (m - 1);
        let off = (w as u32) * 64 + m.trailing_zeros() + 1;
        return Some((u64::from(blk) << 16) | u64::from(off));
    }
    None
}

/// Partitions `live_in` and optional `maybe_in` masks into disjoint `(live_out, maybe_out)` words.
#[inline]
pub fn hybrid_fold_partition_masks(
    live_in: &[u64],
    maybe_in: Option<&[u64]>,
    recheck_all: bool,
    live_out: &mut [u64],
    maybe_out: &mut [u64],
) {
    for w in 0..live_in.len() {
        let m = if recheck_all {
            live_in[w]
        } else if let Some(mb) = maybe_in {
            mb[w]
        } else {
            0
        };
        maybe_out[w] = m;
        live_out[w] = live_in[w] & !m;
    }
}

/// Plans parallel hybrid block-range morsel units (`blk_step`, `n_units`).
#[inline]
pub fn hybrid_par_plan_units(nblocks: u32, nworkers: i32, sb_pages: u32) -> (u32, u32) {
    if nblocks <= 1 {
        return (1, 1);
    }
    let target = ((nworkers.max(0) as u32) + 1).saturating_mul(4).max(8);
    let mut blk_step = u64::from(nblocks).div_ceil(u64::from(target)) as u32;
    if blk_step > sb_pages {
        blk_step = sb_pages;
    }
    if blk_step < 1 {
        blk_step = 1;
    }
    let n_units = u64::from(nblocks).div_ceil(u64::from(blk_step)) as u32;
    (blk_step, n_units)
}

/// Maps a morsel range `[first, first + n)` to `[blk_lo, blk_hi)`.
#[inline]
pub fn hybrid_par_morsel_blocks(first: u32, n: u32, n_units: u32, blk_step: u32) -> (u32, u32) {
    let lo64 = u64::from(first) * u64::from(blk_step);
    let hi64 = u64::from(first + n) * u64::from(blk_step);
    let blk_lo = lo64 as u32;
    let blk_hi = if first + n >= n_units || hi64 >= u64::from(INVALID_BLOCK_NUMBER) {
        INVALID_BLOCK_NUMBER
    } else {
        hi64 as u32
    };
    (blk_lo, blk_hi)
}

#[derive(Debug)]
pub struct HybridParChunkBudgetArgs {
    pub groups_est: f64,
    pub naggs: i32,
    pub rec_hdr_sz: usize,
    pub acc_sz: usize,
    pub nparticipants: i32,
    pub radix_nparts: u32,
    pub radix_chunk_sz: usize,
    pub hash_limit: usize,
    pub pool_max: usize,
}
/// Computes DSM chunk pool budget for parallel hybrid aggregate.
#[inline]
pub fn hybrid_par_chunk_budget(
    HybridParChunkBudgetArgs {
        groups_est,
        naggs,
        rec_hdr_sz,
        acc_sz,
        nparticipants,
        radix_nparts,
        radix_chunk_sz,
        hash_limit,
        pool_max,
    }: HybridParChunkBudgetArgs,
) -> f64 {
    let groups = groups_est.max(1.0);
    let rec_size = (rec_hdr_sz + (naggs.max(1) as usize) * acc_sz + 32) as f64;
    let bytes = (nparticipants as f64) * groups * rec_size * 1.25
        + (radix_nparts as f64) * (radix_chunk_sz as f64);
    let cap = (hash_limit as f64).min(pool_max as f64);
    cap.min(bytes)
}

/// Chooses parallel aggregation strategy (`two_stage` vs `radix`).
#[inline]
pub fn hybrid_par_choose_strategy(
    count_distinct: i32,
    nkeys: i32,
    nsets: i32,
    groups: f64,
    two_stage_cap: u64,
) -> u32 {
    if count_distinct > 0 {
        if nkeys == 0 && nsets == 0 {
            SAGG_P_RADIX_UNGROUPED_DIST
        } else {
            SAGG_P_RADIX_GROUPED
        }
    } else if groups <= (two_stage_cap as f64) {
        SAGG_P_TWO_STAGE
    } else {
        SAGG_P_RADIX_GROUPED
    }
}

/// Computes parallel worker count before budget clamping.
#[inline]
pub fn hybrid_par_nworkers(force: bool, max_par: i32, heap_blocks: f64) -> i32 {
    if force {
        max_par
    } else {
        let by_blocks = (heap_blocks.max(1.0) / 4.0).ceil() as i32;
        max_par.min(by_blocks.max(1))
    }
}

/// Computes total parallel Gather cost for hybrid aggregate.
#[inline]
pub fn hybrid_par_total_cost(
    setup_cost: f64,
    serial_cost: f64,
    participants: f64,
    cpu_tuple: f64,
    par_tuple: f64,
    groups: f64,
) -> f64 {
    setup_cost + serial_cost / participants + (cpu_tuple + par_tuple) * groups
}

/// Computes key-set selectivity scaling factor relative to `array_guess`.
#[inline]
pub fn hybrid_key_set_scale(est_rows: f64, n: i32, cap: i32, array_guess: f64) -> f64 {
    let eff = if n > cap { est_rows } else { f64::from(n) };
    eff / array_guess
}

/// Runtime routing decision for `sift_hybrid_runtime_route`.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct HybridRouteOutcome {
    pub proceed: bool,
    pub empty: bool,
    pub new_dir: u32,
    pub resolved: bool,
}

#[derive(Debug)]
pub struct HybridRuntimeRouteDecideArgs {
    pub has_plan: bool,
    pub plan_docs: f64,
    pub is_table: bool,
    pub has_store_quals: bool,
    pub surv_granules: f64,
    pub adaptive: bool,
    pub cur_dir: u32,
    pub picked_dir: u32,
}
/// Resolves empty-short-circuit and adaptive/fixed direction routing at scan start.
pub fn hybrid_runtime_route_decide(
    HybridRuntimeRouteDecideArgs {
        has_plan,
        plan_docs,
        is_table,
        has_store_quals,
        surv_granules,
        adaptive,
        cur_dir,
        picked_dir,
    }: HybridRuntimeRouteDecideArgs,
) -> HybridRouteOutcome {
    if has_plan && plan_docs == 0.0 {
        return HybridRouteOutcome {
            proceed: false,
            empty: true,
            new_dir: if adaptive {
                SIFT_HYB_BM25_TO_COL
            } else {
                cur_dir
            },
            resolved: adaptive,
        };
    }
    if !is_table && has_store_quals && surv_granules == 0.0 {
        return HybridRouteOutcome {
            proceed: false,
            empty: true,
            new_dir: if adaptive {
                SIFT_HYB_COL_TO_BM25
            } else {
                cur_dir
            },
            resolved: adaptive,
        };
    }
    if adaptive {
        HybridRouteOutcome {
            proceed: true,
            empty: false,
            new_dir: picked_dir,
            resolved: true,
        }
    } else if cur_dir == SIFT_HYB_COL_TO_BM25 && !has_store_quals {
        HybridRouteOutcome {
            proceed: true,
            empty: false,
            new_dir: SIFT_HYB_BM25_TO_COL,
            resolved: false,
        }
    } else {
        HybridRouteOutcome {
            proceed: true,
            empty: false,
            new_dir: cur_dir,
            resolved: false,
        }
    }
}

#[derive(Debug)]
pub struct HybridBetterColIndexArgs {
    pub agg: bool,
    pub covers: bool,
    pub pushed: i32,
    pub held: i32,
    pub lead: bool,
    pub ncols: i32,
    pub best_covers: bool,
    pub best_pushed: i32,
    pub best_held: i32,
    pub best_lead: bool,
    pub best_cols: i32,
}
/// Compares two candidate F2 `sift_col` indexes for hybrid scan / aggregate planning.
#[inline]
pub const fn hybrid_better_col_index(
    HybridBetterColIndexArgs {
        agg,
        covers,
        pushed,
        held,
        lead,
        ncols,
        best_covers,
        best_pushed,
        best_held,
        best_lead,
        best_cols,
    }: HybridBetterColIndexArgs,
) -> bool {
    if !agg && (pushed > 0) != (best_pushed > 0) {
        return pushed > 0;
    }
    if agg && covers != best_covers {
        return covers;
    }
    if pushed != best_pushed {
        return pushed > best_pushed;
    }
    if !agg && covers != best_covers {
        return covers;
    }
    if held != best_held {
        return held > best_held;
    }
    if lead != best_lead {
        lead
    } else {
        ncols < best_cols
    }
}
