use core::ffi::CStr;
use sift_abi::SIFT_RS_BLCKSZ;
use sift_cost::{PartitionLeafPrice, price_partitioned_scan};
use sift_plan_ir::refusal_tracker::slug_to_c_enum;
use sift_plan_ir::{PgCostParams, ScopeReadiness, pg_oid};
pub use sift_scope_plan::cost_scope_abi_types::{SiftRsPartLeafPrice, SiftRsStarDimPassIn};
use sift_scope_plan::readiness_refusal;
pub fn sift_rs_price_partitioned_scan(
    leaves: &[SiftRsPartLeafPrice],
    all_alike: bool,
    start_prune_share: Option<f64>,
    cpu_operator_cost: f64,
) -> Option<(f64, f64, f64)> {
    if leaves.is_empty() {
        return None;
    }
    let rust_leaves: Vec<PartitionLeafPrice> = leaves.iter().map(leaf_price).collect();
    let params = PgCostParams { cpu_operator_cost, ..PgCostParams::default() };
    let priced = price_partitioned_scan(&rust_leaves, all_alike, start_prune_share, &params);
    Some((priced.startup, priced.total, priced.rows))
}
pub fn sift_rs_star_str_bytes(keys: &[u8], pay: &[u8], row_width: f64, align_bytes: f64) -> f64 {
    let nstr = keys.iter().chain(pay).filter(|&&c| c == 1).count();
    if nstr > 0 { row_width + align_bytes * nstr as f64 } else { 0.0 }
}
pub fn sift_rs_star_pass_cost(ds: &[SiftRsStarDimPassIn], fact_scan_cost: f64, seq_page_cost: f64) -> (f64, f64) {
    let (mut passes, mut cost) = (1.0_f64, 0.0_f64);
    for d in ds.iter().rev() {
        if passes > 1.0 && d.parts > 1.0 {
            return (passes, -1.0);
        }
        cost += (d.reads * passes - 1.0) * d.reread_cost;
        if d.parts > 1.0 && d.bytes > 0.0 {
            cost += 2.0 * (d.bytes / (SIFT_RS_BLCKSZ as f64)).ceil() * seq_page_cost;
        }
        passes *= d.parts;
    }
    (passes, cost + (passes - 1.0) * fact_scan_cost)
}
pub fn sift_rs_scope_readiness_refusal(readiness: u8) -> u32 {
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
pub fn sift_rs_scope_repair_reason(distinct: bool, minmax: bool, updated: bool) -> &'static CStr {
    if distinct {
        c"distinct values cannot be repaired"
    } else if minmax {
        if updated {
            c"minimum or maximum cannot be repaired after column updates"
        } else {
            c"minimum or maximum cannot be repaired after pair edits"
        }
    } else {
        c"aggregate values cannot be represented exactly"
    }
}
pub fn sift_rs_scope_dim_set_elem_ok(dim_kind: u8, elem_typid: u32, coll_valid: bool, coll_det: bool) -> bool {
    if dim_kind == 0 {
        matches!(elem_typid, pg_oid::INT2 | pg_oid::INT4 | pg_oid::INT8)
    } else if dim_kind == 1 {
        elem_typid == pg_oid::TEXT && (!coll_valid || coll_det)
    } else {
        false
    }
}
fn leaf_price(l: &SiftRsPartLeafPrice) -> PartitionLeafPrice {
    PartitionLeafPrice {
        fixed: l.fixed,
        open: l.open,
        run: l.run,
        emit: l.emit,
        alone: l.alone,
        rows: l.rows,
        tuples: l.tuples,
    }
}
