//! Partitioned scan pricing, star-join pass costing, scope readiness/repair
//! helpers, and refusal trace/explain FFI (`sift-cost`, `sift-scope-plan`,
//! `sift-plan-ir::refusal`).

use core::ffi::c_char;
use core::slice;

use sift_abi::SIFT_RS_BLCKSZ;
use sift_cost::{PartitionLeafPrice, price_partitioned_scan};
use sift_plan_ir::{PgCostParams, RefusalSlug, ScopeReadiness, pg_oid};
use sift_scope_plan::readiness_refusal;

/// C-ABI per-partition leaf price matching `PartitionLeafPrice`.
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct SiftRsPartLeafPrice {
    pub fixed: f64,
    pub open: f64,
    pub run: f64,
    pub emit: f64,
    pub alone: f64,
    pub rows: f64,
    pub tuples: f64,
}

/// Prices a partitioned scan via `sift_cost::price_partitioned_scan`
/// (replaces `sum_leaves` / `sum_template` / `add_leaf` in `agg/plan/part_price.c`).
///
/// # Safety
/// `leaves` must be valid for `nleaves` entries; `startup_out`, `total_out`, `rows_out` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_price_partitioned_scan(
    leaves: *const SiftRsPartLeafPrice,
    nleaves: u32,
    all_alike: bool,
    has_start_prune: bool,
    start_prune_share: f64,
    cpu_operator_cost: f64,
    startup_out: *mut f64,
    total_out: *mut f64,
    rows_out: *mut f64,
) -> bool {
    if leaves.is_null()
        || nleaves == 0
        || startup_out.is_null()
        || total_out.is_null()
        || rows_out.is_null()
    {
        return false;
    }
    // SAFETY: caller guarantees `leaves` has `nleaves` readable entries.
    let slice_in = unsafe { slice::from_raw_parts(leaves, nleaves as usize) };
    let rust_leaves: Vec<PartitionLeafPrice> = slice_in
        .iter()
        .map(|l| PartitionLeafPrice {
            fixed: l.fixed,
            open: l.open,
            run: l.run,
            emit: l.emit,
            alone: l.alone,
            rows: l.rows,
            tuples: l.tuples,
        })
        .collect();
    let params = PgCostParams {
        cpu_operator_cost,
        ..PgCostParams::default()
    };
    let priced = price_partitioned_scan(
        &rust_leaves,
        all_alike,
        has_start_prune.then_some(start_prune_share),
        &params,
    );
    // SAFETY: caller guarantees output pointers are valid and writable.
    unsafe {
        *startup_out = priced.startup;
        *total_out = priced.total;
        *rows_out = priced.rows;
    }
    true
}

/// Computes aligned string bytes per dimension row (`StarShape::str_bytes_per_row`).
///
/// # Safety
/// `kcls` / `pcls` must be null or valid for `nkeys` / `npay` bytes (`0=INT, 1=STR, 2=DATUM`).
pub unsafe fn sift_rs_star_str_bytes(
    kcls: *const u8,
    nkeys: u32,
    pcls: *const u8,
    npay: u32,
    row_width: f64,
    align_bytes: f64,
) -> f64 {
    let mut nstr = 0usize;
    if !kcls.is_null() && nkeys > 0 {
        // SAFETY: caller guarantees `kcls` has `nkeys` readable entries.
        let ks = unsafe { slice::from_raw_parts(kcls, nkeys as usize) };
        nstr += ks.iter().filter(|&&c| c == 1).count();
    }
    if !pcls.is_null() && npay > 0 {
        // SAFETY: caller guarantees `pcls` has `npay` readable entries.
        let ps = unsafe { slice::from_raw_parts(pcls, npay as usize) };
        nstr += ps.iter().filter(|&&c| c == 1).count();
    }
    if nstr > 0 {
        row_width + align_bytes * (nstr as f64)
    } else {
        0.0
    }
}

/// C-ABI per-dimension pass input for `sift_rs_star_pass_cost`.
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct SiftRsStarDimPassIn {
    pub reads: f64,
    pub parts: f64,
    pub bytes: f64,
    pub reread_cost: f64,
}

/// Multi-dimension star-join pass costing (replaces `sift_agg_star_pass_cost` in `agg/star/cost.c`).
/// Returns `false` if two dimensions both require multi-pass splitting (`-1` in C).
///
/// # Safety
/// `dims` must be valid for `ndims` entries; `passes_out` and `cost_out` must be valid.
pub unsafe fn sift_rs_star_pass_cost(
    dims: *const SiftRsStarDimPassIn,
    ndims: u32,
    fact_scan_cost: f64,
    seq_page_cost: f64,
    passes_out: *mut f64,
    cost_out: *mut f64,
) -> bool {
    // SAFETY: caller provides valid writable output pointers.
    let (Some(p_out), Some(c_out)) = (unsafe { passes_out.as_mut() }, unsafe { cost_out.as_mut() })
    else {
        return false;
    };
    let mut passes = 1.0_f64;
    let mut cost = 0.0_f64;
    if !dims.is_null() && ndims > 0 {
        // SAFETY: caller guarantees `dims` has `ndims` readable entries.
        let ds = unsafe { slice::from_raw_parts(dims, ndims as usize) };
        for d in ds.iter().rev() {
            if passes > 1.0 && d.parts > 1.0 {
                *p_out = passes;
                *c_out = -1.0;
                return false;
            }
            cost += (d.reads * passes - 1.0) * d.reread_cost;
            if d.parts > 1.0 && d.bytes > 0.0 {
                cost += 2.0 * (d.bytes / (SIFT_RS_BLCKSZ as f64)).ceil() * seq_page_cost;
            }
            passes *= d.parts;
        }
    }
    *p_out = passes;
    *c_out = cost + (passes - 1.0) * fact_scan_cost;
    true
}

/// Maps `ScopeReadiness` code to `RefusalSlug` index (0 = Ready / none, 1..=25 = `RefusalSlug::ALL` + 1).
pub extern "C" fn sift_rs_scope_readiness_refusal(readiness: u8) -> u32 {
    let r = match readiness {
        0 => ScopeReadiness::Ready,
        1 => ScopeReadiness::Stale,
        2 => ScopeReadiness::Serializable,
        3 => ScopeReadiness::TrackingUnsealed,
        4 => ScopeReadiness::Snapshot,
        5 => ScopeReadiness::Staged,
        6 => ScopeReadiness::Unlinked,
        _ => ScopeReadiness::Detached,
    };
    match readiness_refusal(r) {
        None => 0,
        Some(slug) => slug_to_c_enum(slug),
    }
}

/// Returns the static NUL-terminated scope repair reason string (`agg/scope/show.c`).
pub fn sift_rs_scope_repair_reason(distinct: bool, minmax: bool, updated: bool) -> *const c_char {
    if distinct {
        c"distinct values cannot be repaired".as_ptr()
    } else if minmax {
        if updated {
            c"minimum or maximum cannot be repaired after column updates".as_ptr()
        } else {
            c"minimum or maximum cannot be repaired after pair edits".as_ptr()
        }
    } else {
        c"aggregate values cannot be represented exactly".as_ptr()
    }
}

/// Validates whether an array element type & collation are valid for a scope dim set filter
/// (`set_elem_ok` in `agg/scope/dim_set.c`).
///
/// `dim_kind`: `0 = INT`, `1 = DICT`.
pub fn sift_rs_scope_dim_set_elem_ok(
    dim_kind: u8,
    elem_typid: u32,
    coll_valid: bool,
    coll_det: bool,
) -> bool {
    if dim_kind == 0 {
        matches!(elem_typid, pg_oid::INT2 | pg_oid::INT4 | pg_oid::INT8)
    } else if dim_kind == 1 {
        elem_typid == pg_oid::TEXT && (!coll_valid || coll_det)
    } else {
        false
    }
}

fn slug_to_c_enum(slug: RefusalSlug) -> u32 {
    RefusalSlug::ALL
        .iter()
        .position(|&s| s == slug)
        .map_or(0, |i| (i + 1) as u32)
}

/// Evaluates final arm refusal code (`arm_why` in `agg/refuse/arms.c`) using `RefusalSlug`.
///
/// Codes match `AggRefusal` (`0 = NONE`, `1 = OTHER`, `11 = COST`, `25 = GROUP_MEMORY`).
#[allow(clippy::too_many_arguments)]
pub extern "C" fn sift_rs_refusal_arm_why(
    used: bool,
    scan: f64,
    normal: f64,
    spill: f64,
    placed: bool,
    why_rows: f64,
    scan_rows: f64,
    raw_why: u32,
) -> u32 {
    if used {
        return 0;
    }
    let refused_larger = why_rows > scan_rows;
    if scan.is_infinite() || placed || refused_larger {
        return if raw_why != 0 {
            raw_why
        } else {
            slug_to_c_enum(RefusalSlug::Other)
        };
    }
    if spill > 0.0 && normal >= 0.0 && (scan - spill) <= normal {
        slug_to_c_enum(RefusalSlug::GroupMemory)
    } else {
        slug_to_c_enum(RefusalSlug::Cost)
    }
}
