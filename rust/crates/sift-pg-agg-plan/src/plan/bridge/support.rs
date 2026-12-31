use crate::c::{sift_host_free, sift_host_realloc};
use crate::ile::util;
use crate::plan::abi::ir;
use crate::plan::bridge::pg::planner_reads;
pub use crate::plan::cte::exports::{
    sift_cte_plan_has_repeated_lateral_work, sift_cte_probe_once_begin, sift_cte_probe_once_end,
};
use crate::plan::cte::leaf;
pub use crate::plan::pb::exports::card::cte_runs_agg_scan;
pub use crate::plan::pb::exports::join::sift_agg_utc_zone;
use crate::plan::qual::granule_bounds;
use core::ffi::c_void;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
#[inline]
pub(crate) unsafe fn initialized_slot<'a, T>(ptr: *const T, index: usize) -> &'a T {
    unsafe { &crate::guard::opt_slice(ptr.add(index), 1)[0] }
}
#[inline]
pub(crate) unsafe fn output_slots<'a, T>(ptr: *mut T, len: usize) -> &'a mut [core::mem::MaybeUninit<T>] {
    unsafe { crate::guard::opt_slice_mut(ptr.cast(), len) }
}
#[cfg_attr(feature = "testing", track_caller)]
pub unsafe fn opt_slice<'a, T>(p: *const T, len: usize) -> Option<&'a [T]> {
    if p.is_null() {
        None
    } else if len == 0 {
        Some(&[])
    } else {
        Some(unsafe { crate::guard::opt_slice(p, len) })
    }
}
#[inline]
#[cfg_attr(feature = "testing", track_caller)]
pub unsafe fn opt_slice_mut<'a, T>(p: *mut T, len: usize) -> Option<&'a mut [T]> {
    if p.is_null() {
        None
    } else if len == 0 {
        Some(&mut [])
    } else {
        Some(unsafe { crate::guard::opt_slice_mut(p, len) })
    }
}
pub use sift_abi::ffi::CSiftArrayLayout;
#[inline]
pub unsafe fn bit_at(m: *const u64, i: u32) -> bool {
    if m.is_null() {
        return true;
    }
    unsafe { sift_pg_agg_exec::win::stream::bit_at(m, i as usize) }
}
#[inline]
pub unsafe fn host_free_ptr<T>(p: *mut T) {
    if !p.is_null() {
        unsafe { sift_host_free(p) };
    }
}
use crate::plan::abi::star::{
    SAGG_J_RANGE_ANTI, SAGG_J_RANGE_LEFT, SAGG_J_RANGE_SEMI, star_filters, star_keeps_fact, star_period,
};
use core::ffi::{CStr, c_int};
use sift_f2_agg::map_preagg::contract_emit::agg_class_for_oid;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::plan_star::CSiftStarShape;
use sift_pg_agg_abi::vector::CSiftBytes;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_sys::pg as pg_sys;
unsafe extern "C" {
    /* Non-throwing exported PG helpers and C runtime queries */
    pub fn sift_pg_plan_caps() -> ir::SiftRsPgCaps;
    pub fn sift_pg_path_disabled_nodes(p: *const c_void) -> i32;
}
pub use crate::hooks::sift_store_ops_for_oid;
pub use crate::hooks::{sift_explain_wanted, sift_json_build_object_calls};
pub use crate::ile::safety::agg_query_reads_rls;
pub use crate::pg::externs::sift_rs_owned_drop;
pub use crate::plan::bridge::ast_helpers::sift_agg_query_has_or;
pub use crate::plan::fuse::api::sift_agg_fuse_cursor_exec;
pub use crate::plan::node::datum::sift_agg_type_native;
pub use crate::plan::rewrites::union_collapse::sift_agg_union_scans_safe;
pub use crate::plan::scope::route_plan::sift_agg_scope_planned;
pub use crate::plan::star::run_exports::sift_agg_star_budget;
/// Minimal prefix of `SiftCardStatsView` (`src/agg/ext.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CCardStatsView {
    pub live_rows: f64,
    pub total_granules: u64,
}
/* ---- Pure Rust equivalents of C `static inline` helpers ---- */
pub use crate::hooks::sift_r3_dist_hash_budget as sift_hash_budget;
#[inline]
pub unsafe fn sift_f2_tid(tid: *const sift_abi::PgNode) -> u64 {
    unsafe {
        let p = tid.cast::<u16>();
        let words = sift_pg_base::guard::opt_slice(p, 3);
        let blk = (u32::from(words[0]) << 16) | u32::from(words[1]);
        let off = u64::from(words[2]);
        (u64::from(blk) << 16) | off
    }
}
#[inline]
pub unsafe fn sift_bytes_free(b: *mut sift_abi::PgNode) {
    let bp = b.cast::<CSiftBytes>();
    unsafe {
        let bytes = &mut *bp;
        sift_pg_base::guard::free_opt(bytes.buf);
        *bytes = FromZeros::new_zeroed();
    }
}
#[inline]
pub fn sift_stat_add(stat: c_int, delta: i64) {
    add_statistic(stat, delta);
}
#[inline]
pub fn sift_plan_disabled_rs(plan: *const sift_abi::PgNode) -> (i32, f64) {
    let mut out = [0u64; 2];
    let _ = plan_disabled_cost(plan, out.as_mut_ptr().cast());
    (out[0] as i64 as i32, f64::from_bits(out[1]))
}
#[inline]
pub fn sift_agg_key_bin(spec: &CSiftAggSpec, key_idx: c_int) -> Option<(i32, i64, bool)> {
    bin_fields(spec, key_idx)
}
#[inline]
pub fn sift_agg_spec_part_info(spec: &CSiftAggSpec, k: c_int) -> (u32, bool) {
    let v = unsafe { planner_reads::sift_pg_plan_read_spec_part_info(ptr::from_ref(spec).cast(), k) };
    ((v >> 1) as u32, (v & 1) != 0)
}
#[inline]
pub fn pg_call(f: impl FnOnce() -> Result<(), SiftError>) {
    unsafe {
        pg_global::result(f);
    }
}
pub(crate) use planner_reads::{
    SiftColSchemaRef, SiftHeapVetStats, SiftJoinParDsm, SiftScopeShow, add_statistic, agg_gucs, agg_plan_fields,
    agg_plan_seed_fields, allow_batches, arm_has_marker, bin_fields, bind_relation_leaves, column_has_array_length,
    column_is_keymap_type, const_int_value, cpu_operator_cost, current_context, fuse_cohort_arms_offset,
    group_by_distinct, heap_vet_stats, in_parallel_worker, index_key_at, join_dsm_add_stats, join_dsm_add_worker,
    join_dsm_bytes, join_dsm_claim_build, join_dsm_fields, join_dsm_has_error, join_dsm_init, join_dsm_is_shared,
    join_dsm_publish, join_dsm_read_stats, join_dsm_set_error, max_align_f64, plan_disabled_cost,
    prunes_partitions_at_start, scope_show_fields, seq_page_cost, set_left_plan, set_list_item, set_plan_tree,
    set_right_plan, set_subquery_plan, spec_part_source, two_input_states,
};
#[inline]
pub fn strip_relabel_node(mut n: PgRef<'_, pg_sys::Node>) -> PgRef<'_, pg_sys::Node> {
    while let Some(arg) = n.cast::<pg_sys::RelabelType>().and_then(|r| r.arg()) {
        n = arg;
    }
    n
}
#[inline]
pub fn pg_str_eq_ci(s: &CStr, expected: &str) -> bool {
    s.to_bytes().eq_ignore_ascii_case(expected.as_bytes())
}
#[inline]
pub const fn pg_sqlstate(c: &[u8; 5]) -> u32 {
    (((c[0] - b'0') & 0x3f) as u32)
        | ((((c[1] - b'0') & 0x3f) as u32) << 6)
        | ((((c[2] - b'0') & 0x3f) as u32) << 12)
        | ((((c[3] - b'0') & 0x3f) as u32) << 18)
        | ((((c[4] - b'0') & 0x3f) as u32) << 24)
}
#[inline]
pub fn text_const_datum(node: PgRef<'_, pg_sys::Node>) -> Option<u64> {
    let c = node.cast::<pg_sys::Const>()?;
    (!c.constisnull() && c.consttype() == sift_abi::pg::TEXTOID).then(|| c.constvalue() as u64)
}
#[inline]
pub fn leaf_expr_type(node: PgRef<'_, pg_sys::Node>) -> Result<u32, SiftError> {
    node.expr_type().map_err(Into::into)
}
#[inline]
pub fn leaf_btree_opf(typid: u32) -> Result<u32, SiftError> {
    let mut v = u64::from(typid);
    crate::plan::bridge::pg::planner::call_host(|e| unsafe {
        crate::plan::bridge::pg::planner::sift_pg_plan_lookup_type_cache(&raw mut v, e)
    })?;
    Ok(v as u32)
}
#[inline]
pub fn walk_ast_sub<T>(sub: i64, node: PgRef<'_, pg_sys::Node>, ctx: &mut T) -> Result<bool, SiftError> {
    let mut v = 0;
    crate::plan::bridge::pg::planner::call_host(|e| unsafe {
        match sub {
            0 => crate::plan::bridge::pg::planner::sift_pg_plan_expression_tree_walker(
                node.as_ptr().cast(),
                ptr::from_mut(ctx).cast(),
                &raw mut v,
                e,
            ),
            2 => crate::plan::bridge::pg::planner::sift_pg_plan_query_tree_walker(
                node.as_ptr().cast(),
                ptr::from_mut(ctx).cast(),
                &raw mut v,
                e,
            ),
            _ => sift_abi::SiftStatus::ErrInvalidParam,
        }
    })?;
    Ok(v != 0)
}
#[derive(Debug, Clone, Copy)]
pub struct BinaryOperator<'a> {
    pub opno: u32,
    pub function: u32,
    pub left: PgRef<'a, pg_sys::Node>,
    pub right: PgRef<'a, pg_sys::Node>,
}
pub fn binary_operator(op: PgRef<'_, pg_sys::OpExpr>) -> Option<BinaryOperator<'_>> {
    let args = op.args();
    if args.len() != 2 {
        return None;
    }
    Some(BinaryOperator { opno: op.opno(), function: op.opfuncid(), left: args.get(0)?, right: args.get(1)? })
}
pub fn sift_agg_class(typid: u32) -> c_int {
    agg_class_for_oid(typid) as i32
}
pub fn sift_f4_datum_wide(d: usize) -> f64 {
    sift_pg_base::pg::float4::wide(f32::from_bits(d as u32))
}
pub fn sift_star_parts_split(sh: &CSiftStarShape) -> bool {
    !star_period(sh.mode) && sh.nkeys > 0
}
pub fn sift_star_chunks(mode: u32, on_pairs: bool) -> bool {
    mode != SAGG_J_RANGE_SEMI
        && mode != SAGG_J_RANGE_ANTI
        && mode != SAGG_J_RANGE_LEFT
        && !(on_pairs && (star_filters(mode) || star_keeps_fact(mode)))
}
pub fn cur_mcxt() -> *mut HostMemCtx {
    crate::pg::u64_ptr::<HostMemCtx>(current_context())
}
pub fn list_len(l: *const sift_abi::PgNode) -> c_int {
    leaf::p_list_len(l.cast_mut()) as i32
}
pub fn list_nth(l: *const sift_abi::PgNode, idx: c_int) -> *mut sift_abi::PgNode {
    leaf::p_list_nth(l, idx.max(0) as usize)
}
#[inline]
pub fn list_first(l: *const sift_abi::PgNode) -> *mut sift_abi::PgNode {
    list_nth(l, 0)
}
pub fn list_nth_oid(l: *const sift_abi::PgList, idx: c_int) -> u32 {
    leaf::p_list_nth_oid((l.cast_mut()).cast(), idx.max(0) as usize)
}
pub fn bms_member(bms: *const sift_abi::PgBitmapset, x: c_int) -> bool {
    leaf::p_bms_member((bms.cast_mut()).cast(), x)
}
pub fn err_limit(msg: &str, hint: &str) -> SiftError {
    SiftError::limit(msg.to_owned(), hint.to_owned())
}
pub fn err_internal(msg: &str) -> SiftError {
    SiftError::invariant(msg.to_owned())
}
pub fn err_sqlstate(code: &[u8; 5], msg: String, detail: &str, hint: &str) -> SiftError {
    SiftError::host_sqlstate(pg_sqlstate(code), msg).with_detail(detail).with_hint(hint)
}
pub unsafe fn sift_agg_rel_card_view(relid: u32, is_table: bool) -> *const CCardStatsView {
    unsafe { util::sift_agg_rel_card_view(relid, is_table) }.cast()
}
pub unsafe fn sift_agg_scope_route_same(a: *const sift_abi::PgNode, b: *const sift_abi::PgNode) -> bool {
    unsafe { crate::plan::scope::route_plan::sift_agg_scope_route_same(a.cast(), b.cast()) }
}
pub use super::host_alloc_in;
pub unsafe fn host_realloc_ptr(p: *mut sift_abi::PgNode, new_bytes: usize) -> *mut sift_abi::PgNode {
    unsafe { sift_host_realloc(p.cast(), ptr::null_mut(), new_bytes.max(1), ptr::null_mut()).cast() }
}
pub unsafe fn sift_agg_param_value(
    params: *const sift_abi::PgNode,
    p: *const sift_abi::PgNode,
    val: *mut usize,
    isnull: *mut bool,
) -> bool {
    unsafe { granule_bounds::sift_agg_param_value(params as *mut _, p.cast(), val, isnull) }
}
