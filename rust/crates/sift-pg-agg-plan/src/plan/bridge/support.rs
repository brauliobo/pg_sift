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
pub(crate) unsafe fn output_slots<'a, T>(
    ptr: *mut T,
    len: usize,
) -> &'a mut [core::mem::MaybeUninit<T>] {
    unsafe { crate::guard::opt_slice_mut(ptr.cast(), len) }
}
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
    SAGG_J_RANGE_ANTI, SAGG_J_RANGE_LEFT, SAGG_J_RANGE_SEMI, star_filters, star_keeps_fact,
    star_period,
};
use core::ffi::{c_char, c_int};
use sift_f2_agg::map_preagg::contract_emit::agg_class_for_oid;
use sift_host::SiftError;
use sift_pg_agg_abi::plan_star::CSiftStarShape;
use sift_pg_agg_abi::vector::CSiftBytes;
unsafe extern "C" {
    /* Non-throwing exported PG helpers and C runtime queries */
    pub fn sift_pg_plan_caps() -> ir::SiftRsPgCaps;
    pub fn sift_pg_cost_params() -> ir::SiftRsPgCostParams;
    pub fn sift_pg_planner_config() -> ir::SiftRsPlannerConfig;
    pub fn sift_pg_path_disabled_nodes(p: *const c_void) -> i32;
}
pub use crate::hooks::sift_store_ops_for_oid;
pub use crate::hooks::{sift_explain_wanted, sift_json_build_object_calls};
pub use crate::ile::keys_src::sift_agg_rel_scannable;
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
pub use self::strip_relabel_node as sift_strip_relabel_const;
#[inline]
pub fn sift_stat_add(stat: c_int, delta: i64) {
    let _ = add_statistic(
        crate::pg::u64_const::<sift_abi::PgNode>(stat as u64),
        crate::pg::u64_const::<sift_abi::PgNode>(delta as u64),
    );
}
#[inline]
pub fn sift_plan_disabled_rs(plan: *const sift_abi::PgNode) -> (i32, f64) {
    let mut out = [0u64; 2];
    let _ = plan_disabled_cost(plan, out.as_mut_ptr().cast());
    (out[0] as i64 as i32, f64::from_bits(out[1]))
}
#[inline]
pub fn sift_agg_key_bin(spec: *const sift_abi::PgNode, key_idx: c_int) -> Option<(i32, i64, bool)> {
    let mut out = [0u64; 4];
    if bin_fields(spec, out.as_mut_ptr().cast(), 10 + i64::from(key_idx)) == 0 {
        None
    } else {
        Some((out[0] as i32, out[1] as i64, out[2] != 0))
    }
}
#[inline]
pub fn sift_agg_spec_part_info(spec: *const sift_abi::PgNode, k: c_int) -> (u32, bool) {
    let v = unsafe { planner_reads::sift_pg_plan_read_spec_part_info(spec.cast(), k) };
    ((v >> 1) as u32, (v & 1) != 0)
}
#[inline]
pub fn pg_call(f: impl FnOnce() -> Result<(), SiftError>) {
    unsafe {
        pg_global::result(f);
    }
}
pub(crate) use planner_reads::{
    add_statistic, agg_plan_fields, agg_plan_seed_fields, aggref_fields, allow_batches,
    arm_has_marker, array_op_fields, bin_fields, bind_relation_leaves, bool_expr_fields,
    column_has_array_length, column_is_keymap_type, const_fields, cte_fields, current_context,
    estate_query_context, expression_kind, func_expr_fields, fuse_cohort_arms_offset,
    group_by_distinct, has_many_members, heap_vet_stats, in_parallel_worker, index_key_at,
    join_dsm_add_stats, join_dsm_add_worker, join_dsm_bytes, join_dsm_claim_build, join_dsm_fields,
    join_dsm_has_error, join_dsm_init, join_dsm_is_shared, join_dsm_publish, join_dsm_read_stats,
    join_dsm_set_error, null_test_fields, op_expr_fields, page_cost_or_alignment, param_fields,
    path_fields, plan_disabled_cost, plan_fields, planned_statement_fields, planner_fields,
    prunes_partitions_at_start, query_fields, range_table_fields, relabel_arg, relation_fields,
    relation_tuples_or_operator_cost, restrict_clause, restrict_fields, rte_inherits,
    scope_show_fields, set_left_plan, set_list_item, set_plan_tree, set_right_plan,
    set_subquery_plan, sort_group_fields, spec_part_source, starts_with_const, string_value,
    sublink_is_any_or_exists, target_entry_fields, two_input_states, var_fields,
};
#[inline]
pub fn node_kind(n: *const sift_abi::PgNode) -> u64 {
    if n.is_null() { 0 } else { expression_kind(n) }
}
#[inline]
pub fn strip_relabel_node(mut n: *const sift_abi::PgNode) -> *const sift_abi::PgNode {
    while !n.is_null() && node_kind(n) == 5 {
        n = crate::pg::u64_const::<sift_abi::PgNode>(relabel_arg(n));
    }
    n
}
#[inline]
pub fn pg_str_eq_ci(p: *const c_char, expected: &str) -> bool {
    if p.is_null() {
        return false;
    }
    let bytes = unsafe { core::ffi::CStr::from_ptr(p) }.to_bytes();
    bytes.eq_ignore_ascii_case(expected.as_bytes())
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
pub fn text_const_datum(node: *const sift_abi::PgNode) -> Option<u64> {
    if node.is_null() || node_kind(node) != 2 {
        return None;
    }
    let mut c = [0u64; 4];
    let _ = const_fields(node, c.as_mut_ptr().cast());
    if c[0] != 0 || (c[1] as u32) != sift_abi::pg::TEXTOID {
        return None;
    }
    Some(c[2])
}
#[inline]
pub fn leaf_expr_type(node: *const sift_abi::PgNode) -> Result<u32, SiftError> {
    crate::plan::bridge::pg::planner::expr_type(node.cast_mut())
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
pub fn walk_ast_sub(
    sub: i64,
    node: *mut sift_abi::PgNode,
    ctx: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let mut v = 0;
    crate::plan::bridge::pg::planner::call_host(|e| unsafe {
        match sub {
            0 => crate::plan::bridge::pg::planner::sift_pg_plan_expression_tree_walker(
                node, ctx, &raw mut v, e,
            ),
            2 => crate::plan::bridge::pg::planner::sift_pg_plan_query_tree_walker(
                node, ctx, &raw mut v, e,
            ),
            _ => sift_abi::SiftStatus::ErrInvalidParam,
        }
    })?;
    Ok(v != 0)
}
#[inline]
pub fn var_info(expr: *const sift_abi::PgNode) -> (u32, i16, u32, u32) {
    let mut vi = [0u64; 6];
    let _ = var_fields(expr, vi.as_mut_ptr().cast());
    (
        vi[0] as u32,
        vi[1] as i64 as i16,
        vi[2] as u32,
        vi[3] as u32,
    )
}
#[derive(Debug, Clone, Copy)]
pub struct BinaryOperator {
    pub opno: u32,
    pub function: u32,
    pub left: *const sift_abi::PgNode,
    pub right: *const sift_abi::PgNode,
}
pub fn binary_operator(op: *const sift_abi::PgNode) -> Option<BinaryOperator> {
    let mut fields = [0u64; 4];
    let _ = planner_reads::op_expr_fields(op, fields.as_mut_ptr().cast());
    let args = crate::plan::join::pg::p_u64::<sift_abi::PgList>(fields[3]);
    (list_len(args.cast()) == 2).then(|| BinaryOperator {
        opno: fields[0] as u32,
        function: fields[1] as u32,
        left: list_nth(args.cast(), 0),
        right: list_nth(args.cast(), 1),
    })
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
    SiftError::new(sift_host::SiftErrorKind::HostSqlState {
        sqlstate: pg_sqlstate(code),
        msg,
        detail: detail.to_owned(),
        hint: hint.to_owned(),
    })
}
pub unsafe fn sift_agg_rel_card_view(relid: u32, is_table: bool) -> *const CCardStatsView {
    unsafe { util::sift_agg_rel_card_view(relid, is_table) }.cast()
}
pub unsafe fn sift_agg_scope_route_same(
    a: *const sift_abi::PgNode,
    b: *const sift_abi::PgNode,
) -> bool {
    unsafe { crate::plan::scope::route_plan::sift_agg_scope_route_same(a.cast(), b.cast()) }
}
pub use super::host_alloc_in;
pub unsafe fn host_realloc_ptr(
    p: *mut sift_abi::PgNode,
    new_bytes: usize,
) -> *mut sift_abi::PgNode {
    unsafe {
        sift_host_realloc(p.cast(), ptr::null_mut(), new_bytes.max(1), ptr::null_mut()).cast()
    }
}
pub unsafe fn sift_agg_param_value(
    params: *const sift_abi::PgNode,
    p: *const sift_abi::PgNode,
    val: *mut usize,
    isnull: *mut bool,
) -> bool {
    unsafe { granule_bounds::sift_agg_param_value(params as *mut _, p.cast(), val, isnull) }
}
