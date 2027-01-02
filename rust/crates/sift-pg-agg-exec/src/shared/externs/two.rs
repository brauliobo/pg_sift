pub(crate) use crate::two::topn_pg::{
    sift_two_pg_append, sift_two_pg_append_list, sift_two_pg_base_rel, sift_two_pg_columns, sift_two_pg_costs,
    sift_two_pg_dim, sift_two_pg_dim_vars, sift_two_pg_eligible, sift_two_pg_groups, sift_two_pg_hashable,
    sift_two_pg_independent, sift_two_pg_join, sift_two_pg_literal, sift_two_pg_notnull, sift_two_pg_parallel,
    sift_two_pg_path, sift_two_pg_placeholder, sift_two_pg_private, sift_two_pg_relkind, sift_two_pg_replace,
    sift_two_pg_safe, sift_two_pg_scan, sift_two_pg_strip, sift_two_pg_subquery, sift_two_pg_tle, sift_two_pg_unique,
};
use core::ffi::c_void;
use sift_abi::PgList;
use sift_abi::{SiftErrBuf, SiftStatus};
sift_pg_base::pg_extern! {
    pub(crate) fn sift_two_pg_pair_source(flag0: *mut bool, flag1: *mut bool, index1: *mut i64, index2: *mut i64, index3: *mut i64, index4: *mut i64, index5: *mut i64, arg0: *mut sift_abi::handles::SiftAggState, arg1: *mut sift_abi::handles::SiftAggState, arg2: *mut *mut c_void, arg3: *mut *mut c_void, arg4: *mut *mut c_void, arg5: *mut *mut c_void, value0: *mut u64, value1: *mut u64, value2: *mut u64, value3: *mut u64, value4: *mut u64, value5: *mut u64) -> SiftStatus;
    pub(crate) fn sift_two_pg_rewrite(flag0: *mut bool, index1: *mut i64, index2: *mut i64, arg0: *mut sift_abi::handles::SiftAggState, arg1: *mut sift_abi::handles::SiftAggState, arg2: *mut sift_abi::handles::SiftTwoExtPlan, arg3: *mut sift_abi::handles::SiftTwoExtPlan, arg4: *mut u64, arg5: *mut u64, value0: *mut u64, value1: *mut u64, value2: *mut u64) -> SiftStatus;
    pub(crate) fn sift_two_pg_key(flag0: *mut bool, flag1: *mut bool, index1: i64, index2: i64, index3: i64, index4: *mut i64, index5: *mut i64, arg0: *mut sift_abi::handles::SiftTwoExtPlan, value0: *mut u64, value1: *mut u64) -> SiftStatus;
    pub(crate) fn sift_two_pg_single(flag0: *mut bool, arg0: *mut sift_abi::PgCustomScanState, arg1: *mut sift_abi::handles::SiftAggState) -> SiftStatus;
    pub(crate) fn sift_two_pg_aggregate(flag0: *mut bool, flag1: *mut bool, flag2: *mut bool, index1: i64, index2: *mut i64, index3: *mut i64, arg0: *mut sift_abi::handles::SiftTwoExtPlan, arg1: *mut sift_abi::handles::SiftTwoExtPlan, value0: *mut u64, value1: *mut u64) -> SiftStatus;
    pub(crate) fn sift_two_pg_size(value0: *mut u64) -> SiftStatus;
    pub(crate) fn sift_two_pg_dist_id(arg0: *mut sift_abi::handles::SiftTwoExtPlan, value0: *mut u64) -> SiftStatus;
    pub(crate) fn sift_two_pg_disjoint(flag0: bool, index1: i64, arg0: *mut sift_abi::handles::SiftAggState, arg1: *mut sift_abi::handles::SiftTwoExtPlan, arg2: *mut sift_abi::handles::SiftTwoExtPlan, arg3: *mut sift_abi::HostMemCtx) -> SiftStatus;
    pub(crate) fn sift_two_pg_bind_star(flag0: bool, arg0: *mut sift_abi::handles::SiftTwoExtPlan) -> SiftStatus;
}
sift_pg_base::pg_status! {
    pub(crate) fn sift_two_pg_project(flag0: *mut bool, arg0: *mut sift_abi::handles::SiftAggGroup, arg1: *mut sift_abi::PgCustomScanState, arg2: *mut sift_pg_base::sys::pg::SubqueryScanState, arg3: *mut *mut sift_abi::HostSlot);
    pub(crate) fn sift_two_pg_fold(flag0: bool, flag1: bool, arg0: *mut sift_abi::handles::TwoState, arg1: *mut sift_abi::handles::SiftTwoExtPlan, arg2: *mut sift_abi::PgTupleDesc, arg3: *mut *mut sift_abi::handles::SiftAggSpec, arg4: *mut *mut sift_abi::handles::TwoFold);
    pub(crate) fn sift_two_pg_qual(flag0: *mut bool, arg0: *mut sift_pg_base::sys::pg::ExprState, arg1: *mut sift_abi::PgExprContext, arg2: *mut sift_abi::HostSlot, arg3: *mut sift_abi::HostSlot);
    pub(crate) fn sift_two_pg_null_slot(arg0: *mut sift_pg_base::sys::pg::PlanState, arg1: *mut *mut sift_abi::HostSlot);
    pub(crate) fn sift_two_pg_next(flag0: *mut bool, arg0: *mut sift_pg_base::sys::pg::PlanState, arg1: *mut *mut sift_abi::HostSlot);
    pub(crate) fn sift_two_pg_spill(arg0: *mut sift_abi::handles::TwoHash, arg1: *mut sift_pg_base::sys::pg::PlanState, arg2: *mut c_void, arg3: *mut c_void);
    pub(crate) fn sift_two_pg_probe(arg0: *mut sift_abi::PgExprContext, arg1: *mut sift_abi::HostSlot, arg2: *mut sift_abi::handles::TwoHash, arg3: *mut sift_abi::HostSlot);
    pub(crate) fn sift_two_pg_compatible(flag0: bool, flag1: *mut bool, index1: i64, index2: i64, arg0: *mut *mut c_void, arg1: *mut sift_abi::handles::SiftAggState, arg2: *mut sift_abi::handles::SiftAggState, arg3: *mut sift_abi::handles::SiftTwoExtPlan, arg4: *mut sift_abi::handles::SiftTwoExtPlan, arg5: *mut c_void, value0: u64, value1: u64, value2: *mut u64, value3: *mut u64, value4: *mut u64, value5: *mut u64);
    pub(crate) fn sift_two_pg_bind(flag0: *mut bool, index1: i64, index2: i64, arg0: *mut sift_abi::handles::TwoState, arg1: *mut sift_abi::PgExecutorState, arg2: *mut sift_pg_base::sys::pg::SubqueryScanState, arg3: *mut sift_abi::PgCustomScanState, arg4: *mut PgList, arg5: *mut PgList, value0: u64);
    pub(crate) fn sift_two_pg_same_dim(flag0: *mut bool, index1: i64, index2: i64, arg0: *mut sift_abi::PgExecutorState, arg1: *mut PgList, arg2: *mut PgList);
    pub(crate) fn sift_two_pg_bail(flag0: bool, flag1: *mut bool, index1: i64, arg0: *mut sift_abi::handles::TwoState, arg1: *mut sift_abi::handles::SiftAggState, arg2: *mut sift_abi::handles::SiftTwoExtPlan, arg3: *mut bool, arg4: *mut sift_abi::handles::TwoHash);
    pub(crate) fn sift_two_pg_agg_info(flag0: *mut bool, flag1: *mut bool, flag2: *mut bool, index1: *mut i64, arg0: *mut sift_pg_base::sys::pg::Aggref, value0: *mut u64, value1: *mut u64);
    pub(crate) fn sift_two_pg_agg_arg(arg0: *mut sift_pg_base::sys::pg::Aggref, arg1: *mut *mut sift_abi::PgNode, value0: *mut u64);
    pub(crate) fn sift_two_pg_genref(flag0: *mut bool, arg0: *mut sift_abi::handles::TwoPlan, arg1: *mut sift_pg_base::sys::pg::Aggref, arg2: *mut sift_abi::handles::SiftAggCall, arg3: *mut sift_pg_base::sys::pg::Expr);
    pub(crate) fn sift_two_pg_builtin(flag0: *mut bool, flag1: *mut bool, flag2: *mut bool, flag3: *mut bool, flag4: *mut bool, arg0: *mut sift_pg_base::sys::pg::Aggref, arg1: *mut *mut core::ffi::c_char);
    pub(crate) fn sift_two_pg_begin(index1: i64, arg0: *mut sift_abi::handles::TwoState, arg1: *mut sift_abi::PgExecutorState);
    pub(crate) fn sift_two_pg_exec(arg0: *mut sift_abi::handles::TwoState, arg1: *mut *mut sift_abi::HostSlot);
}
