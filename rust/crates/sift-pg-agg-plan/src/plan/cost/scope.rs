use core::ffi::c_char;
use core::slice;
use sift_abi::SIFT_RS_BLCKSZ;
use sift_cost::{PartitionLeafPrice, price_partitioned_scan};
use sift_plan_ir::{PgCostParams, RefusalSlug, ScopeReadiness, pg_oid};
use sift_scope_plan::readiness_refusal;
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
#[derive(Debug)]
pub struct SiftRsPricePartitionedScanArgs<'a0, 'a1> {
    pub leaves: &'a0 [SiftRsPartLeafPrice],
    pub nleaves: u32,
    pub all_alike: bool,
    pub has_start_prune: bool,
    pub start_prune_share: f64,
    pub cpu_operator_cost: f64,
    pub startup_out: *mut f64,
    pub total_out: *mut f64,
    pub rows_out: &'a1 mut f64,
}
pub unsafe fn sift_rs_price_partitioned_scan(
    SiftRsPricePartitionedScanArgs {
        leaves,
        nleaves,
        all_alike,
        has_start_prune,
        start_prune_share,
        cpu_operator_cost,
        startup_out,
        total_out,
        rows_out,
    }: SiftRsPricePartitionedScanArgs<'_, '_>,
) -> bool {
    unsafe {
        if leaves.is_empty() || nleaves == 0 || startup_out.is_null() || total_out.is_null() {
            return false;
        }
        let slice_in = leaves;
        let rust_leaves: Vec<PartitionLeafPrice> = slice_in.iter().map(leaf_price).collect();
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
        *startup_out = priced.startup;
        *total_out = priced.total;
        *rows_out = priced.rows;
        true
    }
}
pub unsafe fn sift_rs_star_str_bytes(
    kcls: *const u8,
    nkeys: u32,
    pcls: *const u8,
    npay: u32,
    row_width: f64,
    align_bytes: f64,
) -> f64 {
    unsafe {
        let mut nstr = 0usize;
        if !kcls.is_null() && nkeys > 0 {
            let ks = slice::from_raw_parts(kcls, nkeys as usize);
            nstr += ks.iter().filter(|&&c| c == 1).count();
        }
        if !pcls.is_null() && npay > 0 {
            let ps = slice::from_raw_parts(pcls, npay as usize);
            nstr += ps.iter().filter(|&&c| c == 1).count();
        }
        if nstr > 0 {
            row_width + align_bytes * (nstr as f64)
        } else {
            0.0
        }
    }
}
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct SiftRsStarDimPassIn {
    pub reads: f64,
    pub parts: f64,
    pub bytes: f64,
    pub reread_cost: f64,
}
pub unsafe fn sift_rs_star_pass_cost(
    dims: *const SiftRsStarDimPassIn,
    ndims: u32,
    fact_scan_cost: f64,
    seq_page_cost: f64,
    passes_out: *mut f64,
    cost_out: *mut f64,
) -> bool {
    unsafe {
        let (Some(p_out), Some(c_out)) = (passes_out.as_mut(), cost_out.as_mut()) else {
            return false;
        };
        let (mut passes, mut cost) = (1.0_f64, 0.0_f64);
        if !dims.is_null() && ndims > 0 {
            let ds = slice::from_raw_parts(dims, ndims as usize);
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
#[derive(Debug)]
pub struct SiftRsRefusalArmWhyArgs {
    pub used: bool,
    pub scan: f64,
    pub normal: f64,
    pub spill: f64,
    pub placed: bool,
    pub why_rows: f64,
    pub scan_rows: f64,
    pub raw_why: u32,
}
pub fn sift_rs_refusal_arm_why(
    SiftRsRefusalArmWhyArgs {
        used,
        scan,
        normal,
        spill,
        placed,
        why_rows,
        scan_rows,
        raw_why,
    }: SiftRsRefusalArmWhyArgs,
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
