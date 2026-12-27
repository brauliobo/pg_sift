use crate::guard::call_host;
use core::ffi::{c_int, c_void};
use sift_abi::{PgList, PgNode, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
pub type PgOpCb = unsafe extern "C" fn(
    ctx: *mut c_void,
    op: u32,
    a: u64,
    b: u64,
    c: i64,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[derive(Copy, Clone, Debug)]
pub struct PgHost {
    pub ctx: *mut c_void,
    pub cb: PgOpCb,
}
impl PgHost {
    #[inline]
    pub const fn new(ctx: *mut c_void, cb: PgOpCb) -> Self {
        Self { ctx, cb }
    }
    #[inline]
    pub fn call(&self, op: u32, a: u64, b: u64, c: i64) -> Result<u64, SiftError> {
        let mut out = 0u64;
        call_host(|eb| unsafe { (self.cb)(self.ctx, op, a, b, c, &mut out, eb) })?;
        Ok(out)
    }
    #[inline]
    pub fn call_bool(&self, op: u32, a: u64, b: u64, c: i64) -> Result<bool, SiftError> {
        Ok(self.call(op, a, b, c)? != 0)
    }
    #[inline]
    pub fn call_i64(&self, op: u32, a: u64, b: u64, c: i64) -> Result<i64, SiftError> {
        Ok(self.call(op, a, b, c)? as i64)
    }
}
unsafe extern "C" {
    fn sift_agg_node_list(
        nodes: *const u64,
        count: c_int,
        conjunction: bool,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_agg_pg_children(
        node: u64,
        kind: c_int,
        flags: c_int,
        skip_const_list: bool,
        out: *mut u64,
        cap: c_int,
        n_out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
unsafe extern "C" {
    fn sift_ast_length(node: *const PgList) -> u64;
    fn sift_ast_nth(node: *const PgList, index: c_int) -> u64;
    fn sift_ast_equal(
        node: *mut PgNode,
        other: *mut PgNode,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_ast_copy(node: *mut PgNode, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_strip(node: *mut PgNode) -> u64;
    fn sift_ast_type(node: *mut PgNode, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_typmod(node: *mut PgNode, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_collation(node: *mut PgNode, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_base_type(id: u32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_implicit(node: *mut PgNode, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_explicit(node: *mut PgList, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_conjunction(
        node: *mut PgNode,
        other: *mut PgNode,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_ast_clauses(node: *mut PgNode, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_volatile(node: *mut PgNode, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_mutable(node: *mut PgNode, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_subplans(node: *mut PgNode, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_raises(node: *mut PgNode, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_quiet(node: *mut PgNode, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_extern_param(node: *mut PgNode, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_tag(node: *mut PgNode) -> u64;
    fn sift_ast_var_info(node: *mut PgNode) -> u64;
    fn sift_ast_var_type(node: *mut PgNode) -> u64;
    fn sift_ast_var_collation(node: *mut PgNode) -> u64;
    fn sift_ast_const_info(node: *mut PgNode) -> u64;
    fn sift_ast_const_int(node: *mut PgNode) -> u64;
    fn sift_ast_operator(node: *mut PgNode) -> u64;
    fn sift_ast_op_args(node: *mut PgNode) -> u64;
    fn sift_ast_op_collation(node: *mut PgNode) -> u64;
    fn sift_ast_opcode(node: *mut PgNode, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_function(node: *mut PgNode) -> u64;
    fn sift_ast_func_args(node: *mut PgNode) -> u64;
    fn sift_ast_func_collation(node: *mut PgNode) -> u64;
    fn sift_ast_result_type(node: *mut PgNode) -> u64;
    fn sift_ast_bool_kind(node: *mut PgNode) -> u64;
    fn sift_ast_bool_args(node: *mut PgNode) -> u64;
    fn sift_ast_null_test(node: *mut PgNode) -> u64;
    fn sift_ast_null_arg(node: *mut PgNode) -> u64;
    fn sift_ast_agg_info(node: *mut PgNode) -> u64;
    fn sift_ast_agg_args(node: *mut PgNode) -> u64;
    fn sift_ast_agg_filter(node: *mut PgNode) -> u64;
    fn sift_ast_agg_flags(node: *mut PgNode) -> u64;
    fn sift_ast_case_arg(node: *mut PgNode) -> u64;
    fn sift_ast_case_arms(node: *mut PgNode) -> u64;
    fn sift_ast_case_default(node: *mut PgNode) -> u64;
    fn sift_ast_case_type(node: *mut PgNode) -> u64;
    fn sift_ast_when_expr(node: *mut PgNode) -> u64;
    fn sift_ast_when_result(node: *mut PgNode) -> u64;
    fn sift_ast_target_expr(node: *mut PgNode) -> u64;
    fn sift_ast_target_info(node: *mut PgNode) -> u64;
    fn sift_ast_param(node: *mut PgNode) -> u64;
    fn sift_ast_link_type(node: *mut PgNode) -> u64;
    fn sift_ast_subselect(node: *mut PgNode) -> u64;
    fn sift_ast_link_test(node: *mut PgNode) -> u64;
    fn sift_ast_rtable(node: *mut PgNode) -> u64;
    fn sift_ast_targets(node: *mut PgNode) -> u64;
    fn sift_ast_fromlist(node: *mut PgNode) -> u64;
    fn sift_ast_quals(node: *mut PgNode) -> u64;
    fn sift_ast_windows(node: *mut PgNode) -> u64;
    fn sift_ast_distinct(node: *mut PgNode) -> u64;
    fn sift_ast_sort(node: *mut PgNode) -> u64;
    fn sift_ast_groups(node: *mut PgNode) -> u64;
    fn sift_ast_limit(node: *mut PgNode) -> u64;
    fn sift_ast_query_flags(node: *mut PgNode) -> u64;
    fn sift_ast_rte(node: *mut PgNode, other: u32) -> u64;
    fn sift_ast_rte_flags(node: *mut PgNode, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_relid(node: *mut PgNode) -> u64;
    fn sift_ast_subquery(node: *mut PgNode) -> u64;
    fn sift_ast_rtindex(node: *mut PgNode) -> u64;
    fn sift_ast_join_type(node: *mut PgNode) -> u64;
    fn sift_ast_join_left(node: *mut PgNode) -> u64;
    fn sift_ast_join_right(node: *mut PgNode) -> u64;
    fn sift_ast_partition(node: *mut PgNode) -> u64;
    fn sift_ast_order(node: *mut PgNode) -> u64;
    fn sift_ast_frame(node: *mut PgNode) -> u64;
    fn sift_ast_sort_expr(
        node: *mut PgNode,
        other: *mut PgList,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_ast_has_sortref(id: u32, other: *mut PgList) -> u64;
    fn sift_ast_sortref(node: *mut PgNode) -> u64;
    fn sift_ast_window(node: *mut PgNode) -> u64;
    fn sift_ast_window_args(node: *mut PgNode) -> u64;
    fn sift_ast_builtin(id: u32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_aggregate_name(id: u32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_arithmetic(id: u32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_strict(id: u32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_mergeable(id: u32, other: u32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_typlen(id: u32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_array_type(id: u32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_type_flags(id: u32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_byte_equal(id: u32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_image_equal(id: u32, other: u32, out: *mut u64, err: *mut SiftErrBuf)
    -> SiftStatus;
    fn sift_ast_type_class(id: u32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_element_type(id: u32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_commutator(id: u32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_negator(id: u32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_strategy(id: u32, other: u32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_deterministic(id: u32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_coalesce_args(node: *mut PgNode) -> u64;
    fn sift_ast_coalesce_type(node: *mut PgNode) -> u64;
    fn sift_ast_scalar_op(node: *mut PgNode) -> u64;
    fn sift_ast_scalar_args(node: *mut PgNode) -> u64;
    fn sift_ast_scalar_collation(node: *mut PgNode) -> u64;
}
#[inline]
fn ast_result(
    call: impl FnOnce(*mut u64, &mut SiftErrBuf) -> SiftStatus,
) -> Result<u64, SiftError> {
    let mut out = 0;
    call_host(|eb| call(&mut out, eb))?;
    Ok(out)
}
#[inline]
pub fn length(list: *const PgList) -> u64 {
    unsafe { sift_ast_length(list) }
}
#[inline]
pub fn nth(list: *const PgList, index: i64) -> u64 {
    unsafe { sift_ast_nth(list, index as c_int) }
}
#[inline]
pub fn equal(node: *const PgNode, other: *const PgNode) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_equal(node.cast_mut(), other.cast_mut(), out, eb) })
}
#[inline]
pub fn copy(node: *const PgNode) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_copy(node.cast_mut(), out, eb) })
}
#[inline]
pub fn strip(node: *const PgNode) -> u64 {
    unsafe { sift_ast_strip(node.cast_mut()) }
}
#[inline]
pub fn expr_type(node: *const PgNode) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_type(node.cast_mut(), out, eb) })
}
#[inline]
pub fn typmod(node: *const PgNode) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_typmod(node.cast_mut(), out, eb) })
}
#[inline]
pub fn collation(node: *const PgNode) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_collation(node.cast_mut(), out, eb) })
}
#[inline]
pub fn base_type(id: u32) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_base_type(id, out, eb) })
}
#[inline]
pub fn implicit(node: *const PgNode) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_implicit(node.cast_mut(), out, eb) })
}
#[inline]
pub fn explicit(list: *const PgList) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_explicit(list.cast_mut(), out, eb) })
}
#[inline]
pub fn conjunction(node: *const PgNode, other: *const PgNode) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe {
        sift_ast_conjunction(node.cast_mut(), other.cast_mut(), out, eb)
    })
}
#[inline]
pub fn clauses(node: *const PgNode) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_clauses(node.cast_mut(), out, eb) })
}
#[inline]
pub fn volatile(node: *const PgNode) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_volatile(node.cast_mut(), out, eb) })
}
#[inline]
pub fn mutable(node: *const PgNode) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_mutable(node.cast_mut(), out, eb) })
}
#[inline]
pub fn subplans(node: *const PgNode) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_subplans(node.cast_mut(), out, eb) })
}
#[inline]
pub fn raises(node: *const PgNode) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_raises(node.cast_mut(), out, eb) })
}
#[inline]
pub fn quiet(node: *const PgNode) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_quiet(node.cast_mut(), out, eb) })
}
#[inline]
pub fn extern_param(node: *const PgNode) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_extern_param(node.cast_mut(), out, eb) })
}
#[inline]
pub fn tag(node: *const PgNode) -> u64 {
    unsafe { sift_ast_tag(node.cast_mut()) }
}
#[inline]
pub fn var_info(node: *const PgNode) -> u64 {
    unsafe { sift_ast_var_info(node.cast_mut()) }
}
#[inline]
pub fn var_type(node: *const PgNode) -> u64 {
    unsafe { sift_ast_var_type(node.cast_mut()) }
}
#[inline]
pub fn var_collation(node: *const PgNode) -> u64 {
    unsafe { sift_ast_var_collation(node.cast_mut()) }
}
#[inline]
pub fn const_info(node: *const PgNode) -> u64 {
    unsafe { sift_ast_const_info(node.cast_mut()) }
}
#[inline]
pub fn const_int(node: *const PgNode) -> u64 {
    unsafe { sift_ast_const_int(node.cast_mut()) }
}
#[inline]
pub fn operator(node: *const PgNode) -> u64 {
    unsafe { sift_ast_operator(node.cast_mut()) }
}
#[inline]
pub fn op_args(node: *const PgNode) -> u64 {
    unsafe { sift_ast_op_args(node.cast_mut()) }
}
#[inline]
pub fn op_collation(node: *const PgNode) -> u64 {
    unsafe { sift_ast_op_collation(node.cast_mut()) }
}
#[inline]
pub fn opcode(node: *const PgNode) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_opcode(node.cast_mut(), out, eb) })
}
#[inline]
pub fn function(node: *const PgNode) -> u64 {
    unsafe { sift_ast_function(node.cast_mut()) }
}
#[inline]
pub fn func_args(node: *const PgNode) -> u64 {
    unsafe { sift_ast_func_args(node.cast_mut()) }
}
#[inline]
pub fn func_collation(node: *const PgNode) -> u64 {
    unsafe { sift_ast_func_collation(node.cast_mut()) }
}
#[inline]
pub fn result_type(node: *const PgNode) -> u64 {
    unsafe { sift_ast_result_type(node.cast_mut()) }
}
#[inline]
pub fn bool_kind(node: *const PgNode) -> u64 {
    unsafe { sift_ast_bool_kind(node.cast_mut()) }
}
#[inline]
pub fn bool_args(node: *const PgNode) -> u64 {
    unsafe { sift_ast_bool_args(node.cast_mut()) }
}
#[inline]
pub fn null_test(node: *const PgNode) -> u64 {
    unsafe { sift_ast_null_test(node.cast_mut()) }
}
#[inline]
pub fn null_arg(node: *const PgNode) -> u64 {
    unsafe { sift_ast_null_arg(node.cast_mut()) }
}
#[inline]
pub fn agg_info(node: *const PgNode) -> u64 {
    unsafe { sift_ast_agg_info(node.cast_mut()) }
}
#[inline]
pub fn agg_args(node: *const PgNode) -> u64 {
    unsafe { sift_ast_agg_args(node.cast_mut()) }
}
#[inline]
pub fn agg_filter(node: *const PgNode) -> u64 {
    unsafe { sift_ast_agg_filter(node.cast_mut()) }
}
#[inline]
pub fn agg_flags(node: *const PgNode) -> u64 {
    unsafe { sift_ast_agg_flags(node.cast_mut()) }
}
#[inline]
pub fn case_arg(node: *const PgNode) -> u64 {
    unsafe { sift_ast_case_arg(node.cast_mut()) }
}
#[inline]
pub fn case_arms(node: *const PgNode) -> u64 {
    unsafe { sift_ast_case_arms(node.cast_mut()) }
}
#[inline]
pub fn case_default(node: *const PgNode) -> u64 {
    unsafe { sift_ast_case_default(node.cast_mut()) }
}
#[inline]
pub fn case_type(node: *const PgNode) -> u64 {
    unsafe { sift_ast_case_type(node.cast_mut()) }
}
#[inline]
pub fn when_expr(node: *const PgNode) -> u64 {
    unsafe { sift_ast_when_expr(node.cast_mut()) }
}
#[inline]
pub fn when_result(node: *const PgNode) -> u64 {
    unsafe { sift_ast_when_result(node.cast_mut()) }
}
#[inline]
pub fn target_expr(node: *const PgNode) -> u64 {
    unsafe { sift_ast_target_expr(node.cast_mut()) }
}
#[inline]
pub fn target_info(node: *const PgNode) -> u64 {
    unsafe { sift_ast_target_info(node.cast_mut()) }
}
#[inline]
pub fn param(node: *const PgNode) -> u64 {
    unsafe { sift_ast_param(node.cast_mut()) }
}
#[inline]
pub fn link_type(node: *const PgNode) -> u64 {
    unsafe { sift_ast_link_type(node.cast_mut()) }
}
#[inline]
pub fn subselect(node: *const PgNode) -> u64 {
    unsafe { sift_ast_subselect(node.cast_mut()) }
}
#[inline]
pub fn link_test(node: *const PgNode) -> u64 {
    unsafe { sift_ast_link_test(node.cast_mut()) }
}
#[inline]
pub fn rtable(node: *const PgNode) -> u64 {
    unsafe { sift_ast_rtable(node.cast_mut()) }
}
#[inline]
pub fn targets(node: *const PgNode) -> u64 {
    unsafe { sift_ast_targets(node.cast_mut()) }
}
#[inline]
pub fn fromlist(node: *const PgNode) -> u64 {
    unsafe { sift_ast_fromlist(node.cast_mut()) }
}
#[inline]
pub fn quals(node: *const PgNode) -> u64 {
    unsafe { sift_ast_quals(node.cast_mut()) }
}
#[inline]
pub fn windows(node: *const PgNode) -> u64 {
    unsafe { sift_ast_windows(node.cast_mut()) }
}
#[inline]
pub fn distinct(node: *const PgNode) -> u64 {
    unsafe { sift_ast_distinct(node.cast_mut()) }
}
#[inline]
pub fn sort(node: *const PgNode) -> u64 {
    unsafe { sift_ast_sort(node.cast_mut()) }
}
#[inline]
pub fn groups(node: *const PgNode) -> u64 {
    unsafe { sift_ast_groups(node.cast_mut()) }
}
#[inline]
pub fn limit(node: *const PgNode) -> u64 {
    unsafe { sift_ast_limit(node.cast_mut()) }
}
#[inline]
pub fn query_flags(node: *const PgNode) -> u64 {
    unsafe { sift_ast_query_flags(node.cast_mut()) }
}
#[inline]
pub fn rte(node: *const PgNode, other: u32) -> u64 {
    unsafe { sift_ast_rte(node.cast_mut(), other) }
}
#[inline]
pub fn rte_flags(node: *const PgNode) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_rte_flags(node.cast_mut(), out, eb) })
}
#[inline]
pub fn relid(node: *const PgNode) -> u64 {
    unsafe { sift_ast_relid(node.cast_mut()) }
}
#[inline]
pub fn subquery(node: *const PgNode) -> u64 {
    unsafe { sift_ast_subquery(node.cast_mut()) }
}
#[inline]
pub fn rtindex(node: *const PgNode) -> u64 {
    unsafe { sift_ast_rtindex(node.cast_mut()) }
}
#[inline]
pub fn join_type(node: *const PgNode) -> u64 {
    unsafe { sift_ast_join_type(node.cast_mut()) }
}
#[inline]
pub fn join_left(node: *const PgNode) -> u64 {
    unsafe { sift_ast_join_left(node.cast_mut()) }
}
#[inline]
pub fn join_right(node: *const PgNode) -> u64 {
    unsafe { sift_ast_join_right(node.cast_mut()) }
}
#[inline]
pub fn partition(node: *const PgNode) -> u64 {
    unsafe { sift_ast_partition(node.cast_mut()) }
}
#[inline]
pub fn order(node: *const PgNode) -> u64 {
    unsafe { sift_ast_order(node.cast_mut()) }
}
#[inline]
pub fn frame(node: *const PgNode) -> u64 {
    unsafe { sift_ast_frame(node.cast_mut()) }
}
#[inline]
pub fn sort_expr(node: *const PgNode, list: *const PgList) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_sort_expr(node.cast_mut(), list.cast_mut(), out, eb) })
}
#[inline]
pub fn has_sortref(id: u32, list: *const PgList) -> u64 {
    unsafe { sift_ast_has_sortref(id, list.cast_mut()) }
}
#[inline]
pub fn sortref(node: *const PgNode) -> u64 {
    unsafe { sift_ast_sortref(node.cast_mut()) }
}
#[inline]
pub fn window(node: *const PgNode) -> u64 {
    unsafe { sift_ast_window(node.cast_mut()) }
}
#[inline]
pub fn window_args(node: *const PgNode) -> u64 {
    unsafe { sift_ast_window_args(node.cast_mut()) }
}
#[inline]
pub fn builtin(id: u32) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_builtin(id, out, eb) })
}
#[inline]
pub fn aggregate_name(id: u32) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_aggregate_name(id, out, eb) })
}
#[inline]
pub fn arithmetic(id: u32) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_arithmetic(id, out, eb) })
}
#[inline]
pub fn strict(id: u32) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_strict(id, out, eb) })
}
#[inline]
pub fn mergeable(id: u32, other: u32) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_mergeable(id, other, out, eb) })
}
#[inline]
pub fn typlen(id: u32) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_typlen(id, out, eb) })
}
#[inline]
pub fn array_type(id: u32) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_array_type(id, out, eb) })
}
#[inline]
pub fn type_flags(id: u32) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_type_flags(id, out, eb) })
}
#[inline]
pub fn byte_equal(id: u32) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_byte_equal(id, out, eb) })
}
#[inline]
pub fn image_equal(id: u32, other: u32) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_image_equal(id, other, out, eb) })
}
#[inline]
pub fn type_class(id: u32) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_type_class(id, out, eb) })
}
#[inline]
pub fn element_type(id: u32) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_element_type(id, out, eb) })
}
#[inline]
pub fn commutator(id: u32) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_commutator(id, out, eb) })
}
#[inline]
pub fn negator(id: u32) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_negator(id, out, eb) })
}
#[inline]
pub fn strategy(id: u32, other: u32) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_strategy(id, other, out, eb) })
}
#[inline]
pub fn deterministic(id: u32) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_deterministic(id, out, eb) })
}
#[inline]
pub fn coalesce_args(node: *const PgNode) -> u64 {
    unsafe { sift_ast_coalesce_args(node.cast_mut()) }
}
#[inline]
pub fn coalesce_type(node: *const PgNode) -> u64 {
    unsafe { sift_ast_coalesce_type(node.cast_mut()) }
}
#[inline]
pub fn scalar_op(node: *const PgNode) -> u64 {
    unsafe { sift_ast_scalar_op(node.cast_mut()) }
}
#[inline]
pub fn scalar_args(node: *const PgNode) -> u64 {
    unsafe { sift_ast_scalar_args(node.cast_mut()) }
}
#[inline]
pub fn scalar_collation(node: *const PgNode) -> u64 {
    unsafe { sift_ast_scalar_collation(node.cast_mut()) }
}
#[inline]
pub fn pg_node_list(nodes: &[u64], conjunction: bool) -> Result<u64, SiftError> {
    let mut out = 0;
    call_host(|eb| unsafe {
        sift_agg_node_list(
            nodes.as_ptr(),
            nodes.len() as c_int,
            conjunction,
            &mut out,
            eb,
        )
    })?;
    Ok(out)
}
#[derive(Debug)]
pub struct PgChildrenIter {
    stack: [u64; 16],
    heap: Vec<u64>,
    len: usize,
    idx: usize,
}
impl Iterator for PgChildrenIter {
    type Item = u64;
    #[inline]
    fn next(&mut self) -> Option<u64> {
        if self.idx >= self.len {
            return None;
        }
        let item = if self.heap.is_empty() {
            self.stack[self.idx]
        } else {
            self.heap[self.idx]
        };
        self.idx += 1;
        Some(item)
    }
    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.len - self.idx;
        (rem, Some(rem))
    }
}
impl ExactSizeIterator for PgChildrenIter {}
#[inline]
pub fn pg_children_iter(
    node: u64,
    kind: i32,
    flags: i32,
    skip_const_list: bool,
) -> Result<PgChildrenIter, SiftError> {
    let mut stack = [0u64; 16];
    if node == 0 {
        return Ok(PgChildrenIter {
            stack,
            heap: Vec::new(),
            len: 0,
            idx: 0,
        });
    }
    let total = pg_children_into(node, kind, flags, skip_const_list, &mut stack)?;
    let mut heap = Vec::new();
    if total > stack.len() {
        heap.resize(total, 0);
        pg_children_into(node, kind, flags, skip_const_list, &mut heap)?;
    }
    Ok(PgChildrenIter {
        stack,
        heap,
        len: total,
        idx: 0,
    })
}
pub fn pg_children(
    node: u64,
    kind: i32,
    flags: i32,
    skip_const_list: bool,
) -> Result<Vec<u64>, SiftError> {
    with_pg_children(node, kind, flags, skip_const_list, |items| {
        Ok(items.to_vec())
    })
}
pub fn with_pg_children<T>(
    node: u64,
    kind: i32,
    flags: i32,
    skip_const_list: bool,
    visit: impl FnOnce(&[u64]) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    if node == 0 {
        return visit(&[]);
    }
    let mut stack = [0u64; 32];
    let collect = |buf: &mut [u64]| pg_children_into(node, kind, flags, skip_const_list, buf);
    let total = collect(&mut stack)?;
    if total <= stack.len() {
        return visit(&stack[..total]);
    }
    let mut buf = vec![0u64; total];
    collect(&mut buf)?;
    visit(&buf)
}
pub fn pg_children_into(
    node: u64,
    kind: i32,
    flags: i32,
    skip_const_list: bool,
    buf: &mut [u64],
) -> Result<usize, SiftError> {
    let mut n = 0;
    call_host(|eb| unsafe {
        sift_agg_pg_children(
            node,
            kind,
            flags,
            skip_const_list,
            buf.as_mut_ptr(),
            buf.len() as c_int,
            &mut n,
            eb,
        )
    })?;
    Ok(n as usize)
}
