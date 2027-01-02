use super::*;
use sift_abi::handles::{
    SiftAggBudget, SiftAggGroup, SiftAggOrder, SiftAggParNode, SiftAggRowBatch, SiftAggRows, SiftAggScanStats,
    SiftAggSpec, SiftAggStarRun, SiftAggState, SiftAggSweep, SiftAggTopKRun,
};
use sift_pg_sys::pg::PlanState;
#[rustfmt::skip]
unsafe extern "C" {
    pub(super) safe fn sift_ca_set_keys(arg0: &SiftAggState, arg1: Option<&sift_abi::HostMemCtx>) -> SiftStatus;
    pub(super) safe fn sift_ca_entered(arg0: &SiftAggState) -> SiftStatus;
    pub(super) safe fn sift_ca_scan_route(enabled: bool, deferred: &mut bool, state: &SiftAggState) -> SiftStatus;
    pub(super) safe fn sift_ca_avgs(arg0: &SiftAggState, index1: i32) -> SiftStatus;
    pub(super) safe fn sift_ca_ran(arg0: &SiftAggState, arg1: &sift_abi::HostMemCtx, arg2: &sift_abi::HostMemCtx) -> SiftStatus;
    pub(super) safe fn sift_ca_keep_ctx(flag0: &mut bool, arg0: &SiftAggState, arg1: &sift_abi::PgExecutorState, index1: i32) -> SiftStatus;
    pub(super) safe fn sift_ca_deferred(arg0: &SiftAggState) -> SiftStatus;
}
sift_pg_base::pg_extern! {
    pub(super) fn sift_ca_execution(flag0: &mut bool, flag1: &mut bool, flag2: &mut bool, flag3: &mut bool, flag4: &mut bool, arg0: &mut *mut SiftAggState, arg1: &mut *mut SiftAggSpec, arg2: &mut *mut PlanState, arg3: &mut *mut SiftAggParNode, arg4: &mut *mut SiftAggBudget, arg5: &mut *mut SiftAggStarRun, arg6: &mut *mut SiftAggSweep, arg7: &mut *mut PlanState, index0: &mut i32, index1: &mut i32, index2: &mut i32) -> SiftStatus;
    pub(super) fn sift_ca_outputs(arg0: &mut *mut SiftAggState, arg1: &mut *mut SiftAggParNode, arg2: &mut *mut SiftAggTopKRun, arg3: &mut *mut SiftAggRows, arg4: &mut *mut SiftAggOrder, arg5: &mut *mut SiftAggRowBatch, arg6: &mut *mut SiftAggGroup, index0: &mut i32, index1: &mut i32) -> SiftStatus;
    pub(super) fn sift_ca_release(arg0: *mut SiftAggState, arg1: &mut *mut sift_abi::HostMemCtx, arg2: &mut *mut sift_abi::HostMemCtx) -> SiftStatus;
    pub(super) fn sift_ca_keys(arg0: &mut *mut SiftAggState, arg1: &mut *mut SiftAggSpec, arg2: &mut *mut sift_abi::HostMemCtx, arg3: &mut *mut sift_abi::HostMemCtx, index0: &mut i32, index1: &mut i32) -> SiftStatus;
    pub(super) fn sift_ca_source_info(arg0: &mut *mut SiftAggState, arg1: &mut *mut SiftAggSpec, index0: &mut i32, index1: &mut i32, index2: &mut i32, input_s1: i32) -> SiftStatus;
    pub(super) fn sift_ca_sources(arg0: *mut SiftAggState, arg1: &mut *mut SiftAggSpec, index1: i32, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_ca_skipped(flag0: &mut bool, arg0: &mut *mut SiftAggState, arg1: &mut *mut SiftAggGroup, arg2: &mut *mut SiftAggSpec, arg3: &mut *mut sift_abi::HostMemCtx, value0: &mut u64) -> SiftStatus;
    pub(super) fn sift_ca_totals(arg0: *mut SiftAggState, arg1: *mut u64, arg2: *mut bool) -> SiftStatus;
    pub(super) fn sift_ca_values(arg0: &mut *mut SiftAggState, arg1: &mut *mut sift_abi::PgNode, arg2: &mut *mut u64, arg3: &mut *mut bool, arg4: &mut *mut SiftAggGroup, arg5: &mut *mut u64, arg6: &mut *mut bool, input_p1: *mut sift_abi::HostSlot) -> SiftStatus;
    pub(super) fn sift_ca_done(flag0: &mut bool, arg0: &mut *mut SiftAggState, arg1: &mut *mut SiftAggScanStats) -> SiftStatus;
}
