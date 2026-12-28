//! Pure-Rust analytical planner rules for `agg/plan/*` and `agg/part_prune`:
//! CTE dim-use merging, adaptive branch classification, lineage/invert type checks,
//! and partition compaction planning.

use sift_abi::pg::INT2OID;
pub const OID_INT4: u32 = 23;
pub const OID_INT8: u32 = 20;
pub const OID_UUID: u32 = 2950;
pub const PG_CATALOG_NAMESPACE: u32 = 11;

pub const SIFT_ADAPTIVE_NONE: u32 = 0;
pub const SIFT_ADAPTIVE_SMALL: u32 = 1;
pub const SIFT_ADAPTIVE_LARGE: u32 = 2;

/// Mirrors `DimCteUse` in `src/agg/plan/cte_policy.c`.
pub use sift_plan_ir::cte::policy_driver::DimCteUse;

/// Merges a sub-query's `DimCteUse` into `dst`, saturating `copies` at `max_copies + 1`.
#[inline]
pub fn dim_cte_use_merge(dst: &mut DimCteUse, src: &DimCteUse, max_copies: i32) {
    if !src.has_target {
        return;
    }
    dst.copies = dst.copies.saturating_add(src.copies).min(max_copies + 1);
    dst.has_target = true;
    dst.has_other_scan |= src.has_other_scan;
    dst.has_lateral |= src.has_lateral;
    dst.solo |= src.solo;
}

/// Decides whether a shared non-scope dimension CTE should stay materialized (`cte_policy.c`).
#[inline]
pub const fn dim_cte_keep_shared(u: &DimCteUse) -> bool {
    u.has_target && !u.solo && u.has_other_scan && u.has_lateral && u.copies >= 2
}

/// Classifies an adaptive-key subquery alias (`adaptive_keys.c`).
#[inline]
pub fn adaptive_branch_from_alias(alias: &str) -> u32 {
    if alias == "_sift_small" {
        SIFT_ADAPTIVE_SMALL
    } else if alias == "_sift_large" {
        SIFT_ADAPTIVE_LARGE
    } else {
        SIFT_ADAPTIVE_NONE
    }
}

/// Returns true if `typid` is an exact-equality key type for CTE lineage stripping (`lineage.c`).
#[inline]
pub const fn lineage_exact_key_type(typid: u32) -> bool {
    matches!(typid, INT2OID | OID_INT4 | OID_INT8 | OID_UUID)
}

/// Returns true if `typid` is an integer key type eligible for parent-EXISTS inversion (`invert.c`).
#[inline]
pub const fn invert_int_key_type(typid: u32) -> bool {
    matches!(typid, INT2OID | OID_INT4 | OID_INT8)
}

/// Checks whether an `Aggref` matches PostgreSQL's built-in `pg_catalog.count` (`ast.c`).
#[inline]
pub fn is_pg_count_agg(
    agglevelsup: u32,
    is_normal_kind: bool,
    has_directargs: bool,
    aggvariadic: bool,
    namespace_oid: u32,
    func_name: Option<&str>,
) -> bool {
    agglevelsup == 0
        && is_normal_kind
        && !has_directargs
        && !aggvariadic
        && namespace_oid == PG_CATALOG_NAMESPACE
        && func_name == Some("count")
}

/// Computes `parts_none` and surviving partition count after runtime partition pruning.
#[inline]
pub const fn part_prune_outcome(
    kept_count: i32,
    nparts: i32,
    preserves_dims: bool,
) -> (bool, i32, i32) {
    let empty = kept_count == 0;
    let parts_none = empty && !preserves_dims;
    let effective_kept = if empty { 1 } else { kept_count };
    let removed = nparts - effective_kept;
    (parts_none, effective_kept, removed)
}

/// Capability-refusal code for `agg/plan/plan.c::format_lacks`.
#[repr(u8)]
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum FormatLackCode {
    Ok = 0,
    NoOps = 1,
    NoZoneOpenOnly = 2,
    BatchTooManyCols = 3,
    TableText = 4,
    TableStar = 5,
    OrderRows = 6,
    JsonbUnnest = 7,
    ParallelScan = 8,
}

#[derive(Debug)]
pub struct SingleFormatLacksArgs {
    pub has_ops: bool,
    pub has_zone: bool,
    pub open_scan_ok: bool,
    pub batch_fits: bool,
    pub is_table: bool,
    pub has_text_index: bool,
    pub zone_table_text: bool,
    pub ext_piped: bool,
    pub zone_table_star: bool,
    pub is_rows: bool,
    pub has_order_scan_rows: bool,
    pub is_unnest: bool,
    pub has_jsonb: bool,
    pub has_par_strategy: bool,
    pub has_par_ops: bool,
}
/// Checks whether the storage format satisfies all capabilities required by the compiled spec.
pub const fn single_format_lacks(
    SingleFormatLacksArgs {
        has_ops,
        has_zone,
        open_scan_ok,
        batch_fits,
        is_table,
        has_text_index,
        zone_table_text,
        ext_piped,
        zone_table_star,
        is_rows,
        has_order_scan_rows,
        is_unnest,
        has_jsonb,
        has_par_strategy,
        has_par_ops,
    }: SingleFormatLacksArgs,
) -> FormatLackCode {
    if !has_ops {
        return FormatLackCode::NoOps;
    }
    if !has_zone {
        return if open_scan_ok {
            FormatLackCode::Ok
        } else {
            FormatLackCode::NoZoneOpenOnly
        };
    }
    if !batch_fits {
        return FormatLackCode::BatchTooManyCols;
    }
    if is_table && has_text_index && !zone_table_text {
        return FormatLackCode::TableText;
    }
    if is_table && ext_piped && !zone_table_star {
        return FormatLackCode::TableStar;
    }
    if is_rows && !has_order_scan_rows {
        return FormatLackCode::OrderRows;
    }
    if is_unnest && !has_jsonb {
        return FormatLackCode::JsonbUnnest;
    }
    if has_par_strategy && !has_par_ops {
        return FormatLackCode::ParallelScan;
    }
    FormatLackCode::Ok
}

/// Encodes `range_prune in (0, 1)` as parts-per-million (`>= 1`), or `0` outside `(0, 1)`.
#[inline]
pub fn single_prune_share_ppm(range_prune: f64) -> i32 {
    if range_prune > 0.0 && range_prune < 1.0 {
        ((range_prune * 1_000_000.0 + 0.5) as i32).max(1)
    } else {
        0
    }
}

/// Discounts deferred dead-dimension startup and total costs by the covered share.
#[inline]
pub fn single_adjust_dead_dim_cost(
    uncovered_share: f64,
    dead_startup: f64,
    dead_total: f64,
    extra_startup: f64,
    extra_total: f64,
) -> (f64, f64) {
    let skip = 1.0 - uncovered_share;
    let new_startup = (extra_startup - dead_startup * skip).max(0.0);
    let new_total = (extra_total - dead_total * skip).max(new_startup);
    (new_startup, new_total)
}
