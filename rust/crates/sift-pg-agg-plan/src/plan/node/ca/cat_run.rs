use crate::plan::node::ca::*;
use core::ffi::c_char;
use sift_abi::PgNode;
#[rustfmt::skip]
unsafe extern "C" {
    pub(super) safe fn sift_ca_catalogs(index0: &mut i32, index1: &mut i32, index2: &mut i32, index3: &mut i32, oid0: &mut u32, oid1: &mut u32, oid2: &mut u32, oid3: &mut u32, oid4: &mut u32) -> SiftStatus;
    pub(super) safe fn sift_ca_stats(arg0: &[i64; 13]) -> SiftStatus;
    pub(super) safe fn sift_ca_raw_size(value0: &mut u64, err: &mut SiftErrBuf) -> SiftStatus;
    pub(super) safe fn sift_ca_image_hash(flag0: bool, index0: i32, value0: &mut u64, oid1: u32, err: &mut SiftErrBuf) -> SiftStatus;
    pub(super) safe fn sift_ca_image_eq(flag0: bool, index0: i32, value0: &mut u64, value1: u64, err: &mut SiftErrBuf) -> SiftStatus;
    pub(super) safe fn sift_ca_compare(arg0: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::SortSupportData>, index0: &mut i32, value0: u64, value1: u64, err: &mut SiftErrBuf) -> SiftStatus;
    pub(super) safe fn sift_ca_desc_equal(flag0: &mut bool, arg0: &sift_abi::PgTupleDesc, arg1: &sift_abi::PgTupleDesc, err: &mut SiftErrBuf) -> SiftStatus;
    pub(super) safe fn sift_ca_covers(flag0: &mut bool, arg0: &sift_abi::HostRel, oid1: u32, err: &mut SiftErrBuf) -> SiftStatus;
    pub(super) safe fn sift_ca_attribute(flag0: &mut bool, index0: i32, oid1: u32, err: &mut SiftErrBuf) -> SiftStatus;
    pub(super) safe fn sift_ca_pacer(flag0: &mut bool, flag1: bool, num0: &mut i64, err: &mut SiftErrBuf) -> SiftStatus;
    pub(super) safe fn sift_ca_phase(index0: i32, err: &mut SiftErrBuf) -> SiftStatus;
    pub(super) safe fn sift_ca_reads(arg0: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::PlanState>, value0: &mut u64, value1: &mut u64, value2: &mut u64, value3: &mut u64, err: &mut SiftErrBuf) -> SiftStatus;
    pub(super) safe fn sift_ca_param(flag0: &mut bool, flag1: &mut bool, arg0: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::ParamListInfoData>, arg1: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Param>, value0: &mut u64, err: &mut SiftErrBuf) -> SiftStatus;
    pub(super) safe fn sift_ca_integer(num0: &mut i64, value0: u64, oid1: u32, err: &mut SiftErrBuf) -> SiftStatus;
    pub(super) safe fn sift_ca_add_var(arg0: &sift_abi::handles::SiftAggInput, arg1: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Var>, index0: &mut i32, index1: &mut i32, err: &mut SiftErrBuf) -> SiftStatus;
    pub(super) safe fn sift_ca_ranges(flag0: &mut bool, arg0: sift_pg_base::pg::McxtRef<'_>, arg1: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>, arg2: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::ParamListInfoData>>, arg3: &sift_abi::handles::SiftAggInput, arg4: &mut sift_pg_agg_abi::core_periodic::CSiftAggRangeSet, oid1: u32, err: &mut SiftErrBuf) -> SiftStatus;
    pub(super) safe fn sift_ca_session(flag0: &mut bool, flag1: &mut bool, flag2: &mut bool, flag3: &mut bool, flag4: &mut bool, flag5: &mut bool, input_p0: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>>, input_s0: i32, err: &mut SiftErrBuf) -> SiftStatus;
    pub(super) safe fn sift_ca_target(flag0: &mut bool, arg0: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Plan>, index1: i32, oid0: &mut u32, oid1: &mut u32, err: &mut SiftErrBuf) -> SiftStatus;
    pub(super) safe fn sift_ca_register(arg0: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::PlannerInfo>, arg1: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::RelOptInfo>, arg2: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Plan>, err: &mut SiftErrBuf) -> SiftStatus;
}
sift_pg_base::pg_extern! {
    pub(super) fn sift_ca_budgets(flag0: &mut bool, flag1: &mut bool, flag2: &mut bool, flag3: &mut bool, flag4: &mut bool, cost0: &mut f64, cost1: &mut f64, cost2: &mut f64, cost3: &mut f64, index0: &mut i32, index1: &mut i32, value0: &mut u64, value1: &mut u64, value2: &mut u64, value3: &mut u64, value4: &mut u64, value5: &mut u64) -> SiftStatus;
    pub(super) fn sift_ca_alias(arg0: &mut *mut PgNode, arg1: &mut *mut PgNode, arg2: &mut *mut PgNode, index0: i32, oid0: &mut u32, oid1: &mut u32) -> SiftStatus;
    pub(super) fn sift_ca_restriction(flag0: &mut bool, flag1: &mut bool, flag2: &mut bool, arg0: *mut *mut PgNode, arg1: &mut *mut PgNode, arg2: *mut *mut PgNode, value0: &mut u64, input_b0: bool) -> SiftStatus;
    pub(super) fn sift_ca_attr(flag0: &mut bool, flag1: &mut bool, flag2: &mut bool, flag3: &mut bool, arg0: *mut PgNode, index0: &mut i32, index1: &mut i32, oid0: &mut u32, oid1: &mut u32, oid2: &mut u32, oid3: &mut u32, oid4: &mut u32) -> SiftStatus;
    pub(super) fn sift_ca_plan(flag0: &mut bool, flag1: &mut bool, flag2: &mut bool, flag3: &mut bool, arg0: *mut *mut PgNode, arg1: *mut *mut PgNode, arg2: *mut *mut PgNode, arg3: *mut *mut PgNode, arg4: *mut *mut PgNode, arg5: *mut *mut PgNode, arg6: *mut *mut PgNode, arg7: &mut *mut PgNode, index0: &mut i32, input_p1: *mut PgNode) -> SiftStatus;
    pub(super) fn sift_ca_ordering(arg0: *mut *mut PgNode, arg1: &mut *mut PgNode, arg2: &mut *mut PgNode, arg3: *mut *mut PgNode, index0: &mut i32, input_b0: bool) -> SiftStatus;
    pub(super) fn sift_ca_statement(flag0: &mut bool, flag1: &mut bool, arg0: *mut *mut PgNode, arg1: *mut *mut PgNode, arg2: *mut *mut PgNode, arg3: *mut *mut PgNode, arg4: *mut *mut PgNode, arg5: *mut *mut PgNode, arg6: *mut *mut PgNode, index0: &mut i32, oid1: u32) -> SiftStatus;
    pub(super) fn sift_ca_gen_info(flag0: &mut bool, flag1: bool, arg0: &mut *mut PgNode, arg1: &mut *mut PgNode, arg2: &mut *mut PgNode, arg3: &mut *mut PgNode, index0: &mut i32, index1: &mut i32, oid0: &mut u32, oid1: &mut u32, oid2: &mut u32, oid3: &mut u32, oid4: &mut u32, oid5: &mut u32, input_p0: *mut PgNode) -> SiftStatus;
}
sift_pg_base::pg_status! {
    pub(super) fn sift_ca_numeric(arg0: *mut PgNode, index0: i32, value0: &mut u64, oid0: u32, oid1: u32, oid2: u32, oid3: u32);
    pub(super) fn sift_ca_text(arg0: &mut *mut PgNode, value0: u64, oid0: &mut u32);
    pub(super) fn sift_ca_serialize(flag0: bool, arg0: &mut *mut PgNode, index0: i32, value0: &mut u64, oid0: &mut u32);
    pub(super) fn sift_ca_type(flag0: &mut bool, flag1: &mut bool, flag2: &mut bool, arg0: *mut PgNode, arg1: *mut PgNode, index0: &mut i32, value0: &mut u64, oid0: &mut u32, oid1: &mut u32, oid2: &mut u32, oid3: &mut u32);
    pub(super) fn sift_ca_sort_support(arg0: *mut PgNode, arg1: &mut *mut PgNode, oid1: u32, oid2: u32);
    pub(super) fn sift_ca_relation(flag0: &mut bool, arg0: &mut *mut PgNode, arg1: &mut *mut PgNode, arg2: &mut *mut PgNode, arg3: &mut *mut PgNode, oid0: &mut u32, oid1: &mut u32, oid2: &mut u32, oid3: &mut u32);
    pub(super) fn sift_ca_locator(flag0: &mut bool, arg0: &mut *mut PgNode, arg1: *mut PgNode, arg2: *mut PgNode, oid0: u32, oid1: u32, oid2: &mut u32);
    pub(super) fn sift_ca_procedure(oid: u32, name: &mut *mut c_char, source: &mut *mut c_char, result: &mut u32, volatility: &mut i32, gives_set: &mut bool);
    pub(super) fn sift_ca_index(flag0: &mut bool, flag1: &mut bool, flag2: &mut bool, flag3: &mut bool, arg0: *mut PgNode, index0: &mut i32, index1: &mut i32, index2: &mut i32, oid0: &mut u32, oid1: &mut u32, oid2: &mut u32, input_b4: bool, input_w1: u32);
    pub(super) fn sift_ca_column(flag0: &mut bool, flag1: &mut bool, flag2: &mut bool, arg0: *mut *mut PgNode, arg1: *mut *mut PgNode, arg2: *mut *mut PgNode, index0: i32, oid0: &mut u32, oid1: &mut u32, oid2: &mut u32, oid3: &mut u32, oid4: &mut u32, input_w2: u32, input_w3: u32, input_w4: u32, input_w5: u32);
    pub(super) fn sift_ca_deparse(flag0: bool, arg0: *mut PgNode, arg1: *mut PgNode, arg2: &mut *mut PgNode);
    pub(super) fn sift_ca_context(flag0: bool, arg0: *mut PgNode, arg1: *mut PgNode, arg2: &mut *mut PgNode, oid1: u32);
    pub(super) fn sift_ca_rewrite(flag0: bool, flag1: bool, flag2: bool, flag3: bool, arg0: *mut PgNode, arg1: *mut PgNode, arg2: *mut PgNode, arg3: &mut *mut PgNode, oid1: u32, oid2: u32);
    pub(super) fn sift_ca_cut(arg0: *mut PgNode, arg1: *mut PgNode, arg2: &mut *mut PgNode);
    pub(super) fn sift_ca_step(flag0: bool, num0: &mut i64, arg0: &mut *mut PgNode, arg1: &mut *mut PgNode, arg2: &mut *mut PgNode);
    pub(super) fn sift_ca_walk(arg0: &mut *mut PgNode, arg1: &mut *mut PgNode, arg2: &mut *mut PgNode, value0: &mut u64, oid1: u32);
    pub(super) fn sift_ca_array(flag0: &mut bool, arg0: &mut *mut PgNode, arg1: &mut *mut PgNode, arg2: &mut *mut PgNode, arg3: &mut *mut PgNode, index0: &mut i32, oid1: u32);
    pub(super) fn sift_ca_planstate(flag0: &mut bool, flag1: &mut bool, flag2: &mut bool, flag3: &mut bool, flag4: &mut bool, cost0: &mut f64, arg0: *mut *mut PgNode, arg1: *mut *mut PgNode, arg2: *mut *mut PgNode, arg3: *mut *mut PgNode, arg4: *mut *mut PgNode, arg5: *mut *mut PgNode, arg6: *mut *mut PgNode, arg7: *mut *mut PgNode, index0: &mut i32);
    pub(super) fn sift_ca_children(flag0: &mut bool, flag1: &mut bool, flag2: &mut bool, flag3: &mut bool, arg0: *mut *mut PgNode, arg1: &mut *mut PgNode, arg2: *mut *mut PgNode, arg3: *mut *mut PgNode, arg4: &mut *mut PgNode, arg5: *mut *mut PgNode, index0: &mut i32, oid0: &mut u32, oid1: &mut u32, oid2: &mut u32, input_p6: *mut PgNode);
    pub(super) fn sift_ca_predicate(flag0: &mut bool, arg0: *mut *mut PgNode, arg1: *mut *mut PgNode, arg2: *mut *mut PgNode, arg3: *mut *mut PgNode, arg4: *mut *mut PgNode, arg5: *mut *mut PgNode, index0: &mut i32, index1: &mut i32, oid0: &mut u32, oid1: &mut u32, oid2: &mut u32);
    pub(super) fn sift_ca_join(flag0: &mut bool, flag1: &mut bool, flag2: &mut bool, flag3: &mut bool, flag4: &mut bool, arg0: *mut *mut PgNode, arg1: &mut *mut PgNode, arg2: &mut *mut PgNode, arg3: &mut *mut PgNode, arg4: *mut *mut PgNode, arg5: *mut *mut PgNode, arg6: &mut *mut PgNode, index0: &mut i32, index1: &mut i32, oid0: &mut u32, oid1: &mut u32, oid2: &mut u32, oid3: &mut u32, oid4: &mut u32);
    pub(super) fn sift_ca_append(flag0: *mut bool, flag1: *mut bool, flag2: *mut bool, arg0: *mut *mut PgNode, arg1: *mut *mut PgNode, arg2: *mut *mut PgNode, index0: *mut i32, oid0: *mut u32, oid1: *mut u32, oid2: *mut u32, input_p0: *mut PgNode, input_p3: *mut PgNode);
    pub(super) fn sift_ca_aggref(flag0: bool, arg0: *mut PgNode, arg1: *mut PgNode, arg2: *mut PgNode, arg3: *mut PgNode, arg4: &mut *mut PgNode, index0: i32, oid1: u32, oid2: u32, oid3: u32, oid4: u32);
    pub(super) fn sift_ca_custom(flag0: bool, flag1: bool, flag2: &mut bool, flag3: bool, flag4: bool, arg0: *mut *mut PgNode, arg1: *mut *mut PgNode, arg2: *mut *mut PgNode, arg3: *mut *mut PgNode, input_p0: *mut PgNode);
    pub(super) fn sift_ca_change_var(arg0: *mut PgNode, arg1: &mut *mut PgNode, index0: i32);
    pub(super) fn sift_ca_quals(arg0: *mut *mut PgNode, arg1: *mut *mut PgNode, arg2: *mut *mut PgNode, arg3: *mut *mut PgNode, arg4: *mut *mut PgNode, arg5: *mut *mut PgNode, arg6: *mut *mut PgNode, input_b0: bool);
    pub(super) fn sift_ca_expression(arg0: *mut PgNode, arg1: *mut PgNode, arg2: *mut PgNode, arg3: &mut *mut PgNode, index0: i32);
    pub(super) fn sift_ca_eval(flag0: &mut bool, arg0: *mut PgNode, arg1: *mut PgNode, arg2: *mut PgNode, arg3: *mut PgNode, arg4: &mut *mut PgNode, index0: i32);
}
