use super::*;
use sift_abi::handles::{
    SiftAggBudget, SiftAggGroup, SiftAggOrder, SiftAggParNode, SiftAggRowBatch, SiftAggRows, SiftAggStarRun,
    SiftAggState, SiftAggSweep, SiftAggTopKRun,
};
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::group::CSiftAggGroup;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::borrow::PgRef;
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
    pub(super) safe fn sift_ca_execution<'a>(flag0: &mut bool, flag1: &mut bool, flag2: &mut bool, flag3: &mut bool, flag4: &mut bool, arg0: &mut &'a SiftAggState, arg1: &mut Option<PgRef<'a, CSiftAggSpec>>, arg2: &mut Option<PgRef<'a, PlanState>>, arg3: &mut Option<PgRef<'a, SiftAggParNode>>, arg4: &mut Option<PgRef<'a, SiftAggBudget>>, arg5: &mut Option<&'a SiftAggStarRun>, arg6: &mut Option<PgRef<'a, SiftAggSweep>>, arg7: &mut Option<PgRef<'a, PlanState>>, index0: &mut i32, index1: &mut i32, index2: &mut i32) -> SiftStatus;
    pub(super) safe fn sift_ca_outputs<'a>(arg0: &mut &'a SiftAggState, arg1: &mut Option<PgRef<'a, SiftAggParNode>>, arg2: &mut Option<PgRef<'a, SiftAggTopKRun>>, arg3: &mut Option<PgRef<'a, SiftAggRows>>, arg4: &mut Option<PgRef<'a, SiftAggOrder>>, arg5: &mut Option<PgRef<'a, SiftAggRowBatch>>, arg6: &mut Option<PgRef<'a, SiftAggGroup>>, index0: &mut i32, index1: &mut i32) -> SiftStatus;
    pub(super) safe fn sift_ca_release<'a>(arg0: &'a SiftAggState, arg1: &mut Option<PgRef<'a, sift_abi::HostMemCtx>>, arg2: &mut Option<PgRef<'a, sift_abi::HostMemCtx>>) -> SiftStatus;
    pub(super) safe fn sift_ca_keys<'a>(arg0: &mut &'a SiftAggState, arg1: &mut Option<PgRef<'a, CSiftAggSpec>>, arg2: &mut Option<McxtRef<'a>>, arg3: &mut Option<McxtRef<'a>>, index0: &mut i32, index1: &mut i32) -> SiftStatus;
    pub(super) safe fn sift_ca_source_info<'a>(arg0: &mut &'a SiftAggState, arg1: &mut Option<PgRef<'a, CSiftAggSpec>>, index0: &mut i32, index1: &mut i32, index2: &mut i32, input_s1: i32) -> SiftStatus;
    pub(super) safe fn sift_ca_sources<'a>(arg0: &'a SiftAggState, arg1: &mut Option<&'a CSiftAggSpec>, index1: i32, err: &mut SiftErrBuf) -> SiftStatus;
    pub(super) safe fn sift_ca_skipped<'a>(flag0: &mut bool, arg0: &mut &'a SiftAggState, arg1: &mut Option<PgRef<'a, CSiftAggGroup>>, arg2: &mut Option<PgRef<'a, CSiftAggSpec>>, arg3: &mut Option<McxtRef<'a>>, value0: &mut u64) -> SiftStatus;
    pub(super) safe fn sift_ca_done<'a>(flag0: &mut bool, arg0: &mut &'a SiftAggState, arg1: &mut Option<&'a sift_pg_agg_abi::agg::CSiftAggScanStats>) -> SiftStatus;
}
sift_pg_base::pg_extern! {
    pub(super) fn sift_ca_totals(arg0: *mut SiftAggState, arg1: *mut u64, arg2: *mut bool) -> SiftStatus;
    pub(super) fn sift_ca_values(arg0: &mut *mut SiftAggState, arg1: &mut *mut sift_abi::PgNode, arg2: &mut *mut u64, arg3: &mut *mut bool, arg4: &mut *mut SiftAggGroup, arg5: &mut *mut u64, arg6: &mut *mut bool, input_p1: *mut sift_abi::HostSlot) -> SiftStatus;
}
