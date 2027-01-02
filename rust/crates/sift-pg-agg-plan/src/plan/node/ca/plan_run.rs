use super::*;
use sift_abi::handles::{AggGen, AggGenAgg, AggSet, SiftAggFirstKeys, SiftAggGroup, SiftBlockSort};
use sift_abi::{HostPlannerInfo, HostRelOptInfo, PgList, PgNode};
use sift_pg_sys::pg::{CustomPath, GatherPath, Path, PathTarget, Plan, Query, ScanState};
#[rustfmt::skip]
unsafe extern "C" {
    pub(super) safe fn sift_ca_weighted(values: &[u64; 6], nulls: &[bool; 6], num0: i64, arg0: &AggGenAgg, oid1: u32, err: &mut SiftErrBuf) -> SiftStatus;
    pub(super) safe fn sift_ca_ownership(flag0: &mut bool, flag1: &mut bool, arg0: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::PlannerInfo>, index0: i32, input_s0: i32, err: &mut SiftErrBuf) -> SiftStatus;
    pub(super) safe fn sift_ca_overflow(flag0: bool, flag1: &mut bool, flag2: bool, arg0: &SiftAggGroup, arg1: Option<&AggSet>, arg2: Option<&sift_pg_agg_abi::vector::CSiftSaltedHT>, err: &mut SiftErrBuf) -> SiftStatus;
    pub(super) safe fn sift_ca_shape(arg0: &SiftAggGroup, arg1: &AggSet, err: &mut SiftErrBuf) -> SiftStatus;
    pub(super) safe fn sift_ca_first_plan<'a>(arg0: sift_pg_base::pg::borrow::PgRef<'a, CustomPath>, arg1: sift_pg_base::pg::borrow::PgListRef<'a, sift_pg_sys::pg::Node>, arg2: sift_pg_base::pg::borrow::PgListRef<'a, sift_pg_sys::pg::Node>, arg3: &mut Option<sift_pg_base::pg::borrow::PgRef<'a, Plan>>, err: &mut SiftErrBuf) -> SiftStatus;
    pub(super) safe fn sift_ca_keep(arg0: &AggGen, arg1: &AggGenAgg, arg2: &mut sift_abi::acc::Acc, value0: u64, err: &mut SiftErrBuf) -> SiftStatus;
    pub(super) safe fn sift_ca_first_path<'a>(flag0: bool, cost0: f64, cost1: f64, arg0: sift_pg_base::pg::borrow::PgRef<'a, sift_pg_sys::pg::PlannerInfo>, arg1: sift_pg_base::pg::borrow::PgRef<'a, sift_pg_sys::pg::RelOptInfo>, arg2: sift_pg_base::pg::borrow::PgRef<'a, Path>, arg3: &mut Option<sift_pg_base::pg::borrow::PgRef<'a, CustomPath>>, arg4: sift_pg_base::pg::borrow::PgIntList<'a>, index1: i32, err: &mut SiftErrBuf) -> SiftStatus;
    pub(super) safe fn sift_ca_gather<'a>(flag0: bool, cost0: &mut f64, arg0: sift_pg_base::pg::borrow::PgRef<'a, sift_pg_sys::pg::PlannerInfo>, arg1: sift_pg_base::pg::borrow::PgRef<'a, sift_pg_sys::pg::RelOptInfo>, arg2: sift_pg_base::pg::borrow::PgRef<'a, Path>, arg3: &mut Option<sift_pg_base::pg::borrow::PgRef<'a, GatherPath>>, err: &mut SiftErrBuf) -> SiftStatus;
    pub(super) safe fn sift_ca_scan<'a>(flag0: bool, arg0: *mut ScanState, arg1: &mut Option<sift_pg_base::pg::borrow::PgRef<'a, sift_abi::HostSlot>>, index0: i32, err: &mut SiftErrBuf) -> SiftStatus;
    pub(super) safe fn sift_ca_rescan<'a>(flag0: &mut bool, num0: i64, arg0: *mut sift_abi::PgCustomScanState, arg1: *mut sift_abi::PgTupleDesc, arg2: *mut SiftAggFirstKeys, arg3: &mut Option<sift_pg_base::pg::borrow::PgRef<'a, SiftBlockSort>>, index0: i32, value0: u64, err: &mut SiftErrBuf) -> SiftStatus;
    pub(super) safe fn sift_ca_fold(arg0: &SiftAggGroup, arg1: &mut sift_abi::acc::Acc, arg2: *const Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_agg_abi::vector::CSiftVec>>, arg3: *const u64, index0: i32, oid1: u32, err: &mut SiftErrBuf) -> SiftStatus;
}
sift_pg_base::pg_extern! {
    pub(super) fn sift_ca_paths(arg0: *mut *mut HostPlannerInfo, arg1: *mut *mut Query, arg2: *mut *mut Path, arg3: &mut *mut PgNode, arg4: *mut *mut HostRelOptInfo, arg5: *mut *mut Path, arg6: *mut *mut PgNode, arg7: *mut *mut PgNode, index0: &mut i32) -> SiftStatus;
}
sift_pg_base::pg_status! {
    pub(super) fn sift_ca_path_target(flag0: &mut bool, flag1: &mut bool, cost0: &mut f64, cost1: &mut f64, num0: &mut i64, arg0: *mut *mut Path, arg1: *mut *mut PathTarget, arg2: *mut *mut PgList, index0: &mut i32, index1: &mut i32, input_p3: *mut PgNode, input_p4: *mut PgNode);
}
