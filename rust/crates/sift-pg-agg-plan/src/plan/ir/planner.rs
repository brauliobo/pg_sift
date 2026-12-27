pub use crate::plan::abi::ir::SiftRsQueryIr;
use crate::plan::common::{req_mut, req_ref};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_plan_ir::{PathCost, StoreCatalogSnapshot};
use sift_planner::{CteTrialDriver, CteVariantId, DriverStep, PlannedStmtSummary};
use std::ffi::CString;
#[derive(Debug)]
pub struct SiftRsStoreCatalog {
    inner: StoreCatalogSnapshot,
}
#[derive(Debug)]
pub struct CteDriverWithCsv {
    inner: CteTrialDriver,
    last_inline_csv: CString,
    last_keep_csv: CString,
}
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftRsPbStmtSummary {
    pub has_variant: bool,
    pub variant: u32,
    pub startup_cost: f64,
    pub total_cost: f64,
    pub has_equiv_plain_cost: bool,
    pub equiv_plain_cost: f64,
    pub runs_agg_scan: bool,
    pub has_scope: bool,
    pub has_parallel_append: bool,
    pub repeated_lateral_work: bool,
    pub union_scans_safe: bool,
    pub full_join_order_needed: bool,
}
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftRsPbCteStep {
    pub is_done: bool,
    pub variant: u32,
    pub startup_cost: f64,
    pub total_cost: f64,
    pub runs_agg_scan: bool,
    pub variants_evaluated: u32,
    pub pin_join_origins: bool,
    pub drop_redundant_lineage_quals: bool,
    pub scope_only_inline: bool,
    pub lateral_share: bool,
    pub union_buckets: bool,
    pub inline_ctes_csv: *const c_char,
    pub keep_ctes_csv: *const c_char,
}
#[inline]
const fn cte_variant_to_u32(v: CteVariantId) -> u32 {
    match v {
        CteVariantId::Original => 0,
        CteVariantId::DimInlined => 1,
        CteVariantId::KeptDimensions => 2,
        CteVariantId::CteInlined => 3,
        CteVariantId::LateralShared => 4,
        CteVariantId::UnionBuckets => 5,
    }
}
#[inline]
const fn cte_variant_from_u32(v: u32) -> CteVariantId {
    match v {
        0 => CteVariantId::Original,
        1 => CteVariantId::DimInlined,
        2 => CteVariantId::KeptDimensions,
        3 => CteVariantId::CteInlined,
        4 => CteVariantId::LateralShared,
        _ => CteVariantId::UnionBuckets,
    }
}
fn write_cte_step(drv: &mut CteDriverWithCsv, step: DriverStep, out: &mut SiftRsPbCteStep) {
    match step {
        DriverStep::PlanVariant(op) => {
            drv.last_inline_csv = CString::new(op.inline_ctes.join(",")).unwrap_or_default();
            drv.last_keep_csv = CString::new(op.keep_ctes.join(",")).unwrap_or_default();
            *out = SiftRsPbCteStep {
                is_done: false,
                variant: cte_variant_to_u32(op.variant),
                startup_cost: 0.0,
                total_cost: 0.0,
                runs_agg_scan: false,
                variants_evaluated: 0,
                pin_join_origins: op.pin_join_origins,
                drop_redundant_lineage_quals: op.drop_redundant_lineage_quals,
                scope_only_inline: op.scope_only_inline,
                lateral_share: op.lateral_share,
                union_buckets: op.union_buckets,
                inline_ctes_csv: drv.last_inline_csv.as_ptr(),
                keep_ctes_csv: drv.last_keep_csv.as_ptr(),
            };
        }
        DriverStep::Done(w) => {
            drv.last_inline_csv = CString::default();
            drv.last_keep_csv = CString::default();
            *out = SiftRsPbCteStep {
                is_done: true,
                variant: cte_variant_to_u32(w.variant),
                startup_cost: w.cost.startup,
                total_cost: w.cost.total,
                runs_agg_scan: w.runs_agg_scan,
                variants_evaluated: w.variants_evaluated,
                pin_join_origins: false,
                drop_redundant_lineage_quals: false,
                scope_only_inline: false,
                lateral_share: false,
                union_buckets: false,
                inline_ctes_csv: ptr::null(),
                keep_ctes_csv: ptr::null(),
            };
        }
    }
}
pub unsafe fn sift_rs_pb_cte_driver_drop(drv: *mut c_void) {
    if !drv.is_null() {
        unsafe { drop(Box::from_raw(drv.cast::<CteDriverWithCsv>())) };
    }
}
pub unsafe extern "C" fn sift_rs_pb_cte_driver_begin(
    drv: *mut CteDriverWithCsv,
    ir: *const SiftRsQueryIr,
    cat: *const SiftRsStoreCatalog,
    step_out: *mut SiftRsPbCteStep,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let d = req_mut(drv, "sift_rs_pb_cte_driver_begin driver")?;
            let q = req_ref(ir, "sift_rs_pb_cte_driver_begin ir")?;
            let c = req_ref(cat, "sift_rs_pb_cte_driver_begin catalog")?;
            let out = req_mut(step_out, "sift_rs_pb_cte_driver_begin step_out")?;
            let step = d.inner.begin(&q.inner, &c.inner);
            write_cte_step(d, step, out);
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe extern "C" fn sift_rs_pb_cte_driver_feed(
    drv: *mut CteDriverWithCsv,
    summary: *const SiftRsPbStmtSummary,
    step_out: *mut SiftRsPbCteStep,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let d = req_mut(drv, "sift_rs_pb_cte_driver_feed driver")?;
            let s = req_ref(summary, "sift_rs_pb_cte_driver_feed summary")?;
            let out = req_mut(step_out, "sift_rs_pb_cte_driver_feed step_out")?;
            let ps = PlannedStmtSummary {
                variant: if s.has_variant {
                    Some(cte_variant_from_u32(s.variant))
                } else {
                    None
                },
                cost: PathCost::new(s.startup_cost, s.total_cost),
                equiv_plain_cost: if s.has_equiv_plain_cost {
                    Some(s.equiv_plain_cost)
                } else {
                    None
                },
                runs_agg_scan: s.runs_agg_scan,
                has_scope: s.has_scope,
                has_parallel_append: s.has_parallel_append,
                repeated_lateral_work: s.repeated_lateral_work,
                union_scans_safe: s.union_scans_safe,
                full_join_order_needed: s.full_join_order_needed,
            };
            let step = d.inner.feed(ps);
            write_cte_step(d, step, out);
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
