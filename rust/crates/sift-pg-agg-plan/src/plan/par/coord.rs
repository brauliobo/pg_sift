//! Live C-ABI exports for `src/agg/par/{node,scan,units,group_fold,scope,twostage,radix_run,topk}.c`.
//!
//! Pure Rust strategy naming, share/budget/local-cap math, DSM chunk-pool sizing,
//! unit zone-order sorting/pruning, HT batch-growth estimation, and stats folding.

use core::ffi::{c_char, c_int, c_void};

use sift_ht::hash::hash1;

use sift_abi::agg::{
    SAGG_AVG, SAGG_C_F64, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN,
    SAGG_SUM,
};
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_pg_agg_exec::consts::{CALL_OFF_KIND, SIFT_AGG_CALL_SIZE, SPEC_OFF_AGG, SPEC_OFF_NAGGS};

use crate::plan::consts::SAGG_P_RADIX_GROUPED_INT as SAGG_P_RADIX_GROUPED;
use crate::plan::consts::SAGG_P_RADIX_UNGROUPED_DIST_INT as SAGG_P_RADIX_UNGROUPED_DIST;
use crate::plan::consts::SAGG_P_ROWS_INT as SAGG_P_ROWS;
use crate::plan::consts::SAGG_P_TWO_STAGE_INT as SAGG_P_TWO_STAGE;

use sift_abi::agg::SAGG_AVG_DISTINCT;
use sift_abi::agg::SAGG_SUM_DISTINCT;

const SIFT_PAR_MIN_SHARE_BYTES: u64 = 64 * 1024;
const SIFT_PAR_LOCAL_BYTES: u64 = 32 << 20;
const SIFT_PAR_SCAN_BYTES: u64 = 3 * SIFT_PAR_MIN_SHARE_BYTES + 4 * 8192;
use crate::plan::consts::SIFT_RADIX_CHUNK_SIZE_COST as SIFT_RADIX_CHUNK_SIZE;
use crate::plan::consts::SIFT_RADIX_DSM_POOL_MAX_BYTES_COST as SIFT_RADIX_DSM_POOL_MAX_BYTES;
const SIFT_PAR_POOL_BIG_GROUPS: f64 = 400_000.0;
const SIFT_PAR_POOL_BIG: f64 = 1.5;
const SIFT_PAR_POOL_SAFETY: f64 = 1.25;
const SIFT_PAR_DIST_FLAT_SHARE: f64 = 0.3;

use crate::plan::consts::SIFT_HT_MIN_SLOTS_WORD as SIFT_HT_MIN_SLOTS;
use crate::plan::consts::SIFT_MEM_EXACT_BLOCK_WORD as SIFT_MEM_EXACT_BLOCK;
use sift_pg_agg_exec::abi::vec::SIFT_HT_MAX_LOAD_DEN;
use sift_pg_agg_exec::abi::vec::SIFT_HT_MAX_LOAD_NUM;

/// Returns human-readable name for a `SiftAggParStrategy` (`sift_agg_par_strategy_name`).
pub fn sift_agg_par_strategy_name(strategy: c_int) -> *const c_char {
    match strategy {
        SAGG_P_TWO_STAGE => c"two-stage".as_ptr(),
        SAGG_P_RADIX_GROUPED => c"radix".as_ptr(),
        SAGG_P_RADIX_UNGROUPED_DIST => c"radix distinct".as_ptr(),
        SAGG_P_ROWS => c"row Top-N".as_ptr(),
        _ => c"serial".as_ptr(),
    }
}

/// Counts distinct aggregates in `spec` (`sift_agg_par_count_distinct`).
///
/// # Safety
/// `spec` must be a valid `SiftAggSpec` pointer.
pub unsafe extern "C" fn sift_agg_par_count_distinct(spec: *const c_void) -> u32 {
    let base = spec.cast::<u8>();
    // SAFETY: offsets match `SiftAggSpec`.
    let (naggs, agg_ptr) = unsafe {
        (
            *base.add(SPEC_OFF_NAGGS).cast::<i32>(),
            *base.add(SPEC_OFF_AGG).cast::<*const u8>(),
        )
    };
    if agg_ptr.is_null() || naggs <= 0 {
        return 0;
    }
    let mut n = 0u32;
    for j in 0..naggs as usize {
        // SAFETY: `agg_ptr` has `naggs` `SiftAggCall` elements.
        let kind = unsafe {
            *agg_ptr
                .add(j * SIFT_AGG_CALL_SIZE + CALL_OFF_KIND)
                .cast::<u32>()
        };
        if matches!(
            kind,
            SAGG_COUNT_DISTINCT | SAGG_SUM_DISTINCT | SAGG_AVG_DISTINCT
        ) {
            n += 1;
        }
    }
    n
}

/// Computes per-participant share bytes (`sift_rs_par_share`).
pub fn sift_rs_par_share(
    slot_bytes: u64,
    stage_cap: u32,
    n_parts: u32,
    is_ungrouped_dist: bool,
) -> u64 {
    let staging = u64::from(stage_cap) * u64::from(n_parts);
    let avail = slot_bytes.saturating_sub(staging);
    let owners = if is_ungrouped_dist { 2u64 } else { 1u64 };
    (avail / owners).clamp(SIFT_PAR_MIN_SHARE_BYTES, SIFT_PAR_LOCAL_BYTES)
}

/// Computes effective local-table export cap (`sift_rs_par_local_cap`).
pub fn sift_rs_par_local_cap(
    slot_bytes: u64,
    budget: u64,
    direct_bytes: usize,
    scan_bytes: usize,
    is_ungrouped_dist: bool,
) -> u64 {
    if slot_bytes == 0 {
        return budget;
    }
    let fixed = direct_bytes as u64 + (scan_bytes as u64).min(SIFT_PAR_SCAN_BYTES);
    let owners = if is_ungrouped_dist { 2u64 } else { 1u64 };
    let rem = slot_bytes.saturating_sub(fixed) / owners;
    budget.min(rem.max(SIFT_PAR_MIN_SHARE_BYTES))
}

/// Computes DSM chunk-pool budget (`sift_rs_par_chunk_budget`).
#[allow(clippy::too_many_arguments)]
pub fn sift_rs_par_chunk_budget(
    rows: f64,
    groups_est: f64,
    nparticipants: c_int,
    radix_nparts: u32,
    naggs: c_int,
    nkeys: c_int,
    ndist: u32,
    lean_dist: bool,
    rec_hdr_size: usize,
    dist_rec_size: usize,
    agg_acc_size: usize,
    hash_mem_limit: u64,
) -> f64 {
    let groups = groups_est.max(1.0);
    let np = f64::from(nparticipants);
    let rec_size = rec_hdr_size as f64 + (naggs as f64) * (agg_acc_size as f64) + 32.0;
    let group_recs = np * groups * (1.0 - (-rows / np / groups).exp());
    let mut bytes = if ndist == 0 {
        group_recs * rec_size
    } else if !lean_dist {
        rows * (rec_hdr_size as f64 + 32.0)
    } else if nkeys == 0 {
        rows * SIFT_PAR_DIST_FLAT_SHARE * (dist_rec_size as f64 + 8.0)
    } else {
        rows * (dist_rec_size as f64 + 8.0 * f64::from(nkeys + 2)) + group_recs * rec_size
    };
    let mult = if groups >= SIFT_PAR_POOL_BIG_GROUPS {
        SIFT_PAR_POOL_BIG
    } else {
        SIFT_PAR_POOL_SAFETY
    };
    bytes = bytes * mult + f64::from(radix_nparts) * SIFT_RADIX_CHUNK_SIZE;
    let cap = (hash_mem_limit as f64 * 0.50).min(SIFT_RADIX_DSM_POOL_MAX_BYTES);
    cap.min(bytes)
}

/// Elementwise adds `n` `u64` stat counters (`sift_rs_par_add_u64s`).
///
/// # Safety
/// `dst` and `src` must point to at least `n` valid `u64`s.
pub unsafe fn sift_rs_par_add_u64s(dst: *mut u64, src: *const u64, n: usize) {
    for i in 0..n {
        // SAFETY: `dst` and `src` cover `n` `u64` elements.
        unsafe { *dst.add(i) = (*dst.add(i)).wrapping_add(*src.add(i)) };
    }
}

/// Checks whether a type supports unit zone-order bounds (`sift_rs_par_zone_bound_type`).
pub fn sift_rs_par_zone_bound_type(typid: u32) -> bool {
    matches!(
        typid,
        INT2OID | INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID
    )
}

/// Checks whether a unit is excluded by a Top-N bound (`sift_rs_par_unit_excluded`).
///
/// # Safety
/// `stop_out` must be writable.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_par_unit_excluded(
    active: bool,
    known: bool,
    worst_null: bool,
    nulls_first: bool,
    ties: bool,
    desc: bool,
    best_val: i64,
    bound_val: i64,
    zone_ordered: bool,
    stop_out: *mut bool,
) -> bool {
    // SAFETY: `stop_out` is valid.
    unsafe { *stop_out = false };
    if !active || !known {
        return false;
    }
    if worst_null {
        if !nulls_first {
            return false;
        }
    } else {
        let keep = if ties {
            if desc {
                best_val >= bound_val
            } else {
                best_val <= bound_val
            }
        } else if desc {
            best_val > bound_val
        } else {
            best_val < bound_val
        };
        if keep {
            return false;
        }
    }
    // SAFETY: `stop_out` is valid.
    unsafe { *stop_out = zone_ordered };
    true
}

/// Computes worst-case HT resize growth for adding `rows` to a single set (`sift_rs_par_ht_growth`).
pub fn sift_rs_par_ht_growth(
    count: u32,
    capacity: u32,
    grow_at: u32,
    inline_ext: bool,
    ext_cap: u32,
    ext_stride: u32,
    rows: u32,
) -> u64 {
    let groups = u64::from(count) + u64::from(rows);
    let mut growth = 0u64;
    if groups > u64::from(grow_at) {
        let mut cap = u64::from(capacity).max(SIFT_HT_MIN_SLOTS);
        while groups > cap * SIFT_HT_MAX_LOAD_NUM / SIFT_HT_MAX_LOAD_DEN {
            cap *= 2;
        }
        growth += cap * 65 + 2 * SIFT_MEM_EXACT_BLOCK;
    }
    if !inline_ext && groups > u64::from(ext_cap) {
        let mut cap = u64::from(ext_cap).max(SIFT_HT_MIN_SLOTS);
        while cap < groups {
            cap *= 2;
        }
        let prev = u64::from(ext_cap).min(cap / 2);
        growth += (cap + cap / 2 - prev) * u64::from(ext_stride) + SIFT_MEM_EXACT_BLOCK;
    }
    growth
}

/// Computes routing hash for an empty grouping set (`sift_rs_par_plain_set_hash`).
pub fn sift_rs_par_plain_set_hash(set_idx: u32) -> u64 {
    hash1(u64::from(set_idx))
}

/// Checks whether a scope-worker aggregate call is mergeable (`sift_rs_par_scope_mergeable`).
pub fn sift_rs_par_scope_mergeable(kind: u32, arg_class: u32, exact_float: bool) -> bool {
    match kind {
        SAGG_COUNT_STAR | SAGG_COUNT | SAGG_COUNT_DISTINCT | SAGG_MIN | SAGG_MAX => true,
        SAGG_SUM | SAGG_AVG => !exact_float || arg_class != SAGG_C_F64,
        _ => false,
    }
}
