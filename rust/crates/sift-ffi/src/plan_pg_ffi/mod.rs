//! Live PostgreSQL planner cutover (`plan_pg_ffi`) replacing the 7 planner C files:
//! `plan_agg2_{shells,spill_shells,qual_shells,scope_shells}.c`, `plan_emit.c`,
//! `plan_extract.c`, and `plan_fuse_scope.c`.
//!
//! Every PG C-API call that can `ereport(ERROR)` runs through `sift_plan_leaf_op`
//! (`SIFT_HOST_TRY`/`SIFT_HOST_CATCH` -> `SiftStatus`), and all entrypoints use
//! `pg_rs_call` with zero live `Drop` locals across the error boundary.

pub mod agg2_qual;
pub mod agg2_qual_bounds;
pub mod agg2_scope;
pub mod agg2_scope_keymap;
pub mod agg2_shells;
pub mod agg2_shells_spill;
pub mod plan_emit;
pub mod plan_emit_cost;
pub mod plan_extract;
pub mod plan_extract_grain;
pub mod plan_fuse_scope;
pub mod plan_fuse_show;

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::map_preagg::contract_emit::agg_class_for_oid;
use sift_host::SiftError;

use crate::agg2_planner_ffi::star_abi::{
    CSiftStarShape, SAGG_J_RANGE_ANTI, SAGG_J_RANGE_LEFT, SAGG_J_RANGE_SEMI, star_date_to_ts_key,
    star_keeps_fact, star_period,
};
use crate::c_host::sift_host_free;
use crate::flip5_agg_exec::CSiftBytes;
use crate::guard::host_try;

/// Unified argument carrier for `sift_plan_leaf_op` (`src/host_pg/plan_maint_pg.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPmLeafArgs {
    pub p: [*mut c_void; 10],
    pub u: [u64; 8],
    pub i: [i64; 4],
}

impl Default for SiftPmLeafArgs {
    fn default() -> Self {
        Self {
            p: [ptr::null_mut(); 10],
            u: [0; 8],
            i: [0; 4],
        }
    }
}

unsafe extern "C" {
    pub(crate) fn sift_plan_leaf_op(
        op: u32,
        a: *mut SiftPmLeafArgs,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_plan_leaf_query(
        op: u32,
        p0: *const c_void,
        p1: *const c_void,
        i0: i64,
    ) -> u64;

    /* Non-throwing exported PG helpers and C runtime queries */
    pub(crate) fn sift_pg_plan_caps() -> crate::planner_ir_ffi::SiftRsPgCaps;
    pub(crate) fn sift_pg_cost_params() -> crate::planner_ir_ffi::SiftRsPgCostParams;
    pub(crate) fn sift_pg_planner_config() -> crate::planner_ir_ffi::SiftRsPlannerConfig;
    pub(crate) fn sift_pg_path_disabled_nodes(p: *const c_void) -> i32;
    pub(crate) fn sift_agg_param_value(
        params: *const c_void,
        p: *const c_void,
        val: *mut usize,
        isnull: *mut bool,
    ) -> bool;
    pub(crate) fn sift_agg_utc_zone(node: *const c_void) -> bool;
    pub(crate) fn sift_agg_type_native(typid: u32) -> bool;
    pub(crate) fn sift_agg_star_budget(ndims: c_int) -> u64;
    pub(crate) fn sift_agg_part_prune_at_start(spec: *const c_void) -> bool;
    pub(crate) fn sift_agg_rel_card_view(relid: u32, is_table: bool) -> *const CCardStatsView;
    pub(crate) fn sift_store_ops_for_oid(relid: u32, is_table: bool) -> *const c_void;
    pub(crate) fn sift_agg_fuse_cursor_exec(estate: *const c_void, count: c_int) -> bool;
    pub(crate) fn sift_agg_scope_route_same(a: *const c_void, b: *const c_void) -> bool;
    pub(crate) fn sift_explain_wanted(es: *const c_void) -> bool;
    pub(crate) fn sift_agg_rel_scannable(relid: u32) -> bool;
    pub(crate) fn sift_agg_query_has_or(parse: *const c_void) -> bool;
    pub(crate) fn sift_json_build_object_calls(parse: *const c_void) -> bool;
    pub(crate) fn agg_query_reads_rls(parse: *const c_void) -> bool;
    pub(crate) fn sift_cte_probe_once_begin() -> bool;
    pub(crate) fn sift_cte_probe_once_end(active: bool);
    pub(crate) fn sift_agg_union_scans_safe(
        stmt: *const c_void,
        rels: *const c_void,
        strict: bool,
    ) -> bool;
    pub(crate) fn sift_cte_plan_has_repeated_lateral_work(
        stmt: *const c_void,
        memo: *const c_void,
    ) -> bool;
    pub(crate) fn cte_runs_agg_scan(stmt: *const c_void) -> bool;
    pub(crate) fn sift_agg_scope_planned(stmt: *const c_void) -> bool;
    pub(crate) fn sift_rs_owned_drop(slot: *mut c_void);
}

/// Minimal prefix of `SiftCardStatsView` (`src/agg/cost/card.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CCardStatsView {
    pub live_rows: f64,
    pub total_granules: u64,
}

/* ---- Pure Rust equivalents of C `static inline` helpers ---- */

#[inline]
pub(crate) unsafe fn sift_agg_class(typid: u32) -> c_int {
    agg_class_for_oid(typid) as c_int
}

#[inline]
pub(crate) unsafe fn sift_hash_budget() -> u64 {
    // SAFETY: delegates to existing Rust `r3_aex_ffi` hash-budget query.
    unsafe { crate::r3_aex_ffi::leaf::dist::sift_r3_dist_hash_budget() }
}

#[inline]
pub(crate) unsafe fn sift_f4_datum_wide(d: usize) -> f64 {
    let f = f32::from_bits(d as u32);
    if f.is_nan() { f64::NAN } else { f64::from(f) }
}

#[inline]
pub(crate) unsafe fn sift_f2_tid(tid: *const c_void) -> u64 {
    // SAFETY: PG `ItemPointerData` is three `u16`s: `(bi_hi, bi_lo, ip_posid)`.
    let p = tid.cast::<u16>();
    let blk = (u32::from(unsafe { *p }) << 16) | u32::from(unsafe { *p.add(1) });
    let off = u64::from(unsafe { *p.add(2) });
    (u64::from(blk) << 16) | off
}

#[inline]
pub(crate) fn sift_star_date_to_ts_key(d: i32) -> i64 {
    star_date_to_ts_key(d)
}

#[inline]
pub(crate) unsafe fn sift_calendar_stride_ok(stride: i64) -> bool {
    matches!(stride, 86_400_000_000 | -1 | -2 | -3 | -4)
}

#[inline]
pub(crate) unsafe fn sift_bytes_free(b: *mut c_void) {
    let bp = b.cast::<CSiftBytes>();
    // SAFETY: `bp` is a valid `SiftBytes`.
    unsafe {
        if !(*bp).buf.is_null() {
            sift_host_free((*bp).buf.cast());
        }
        *bp = core::mem::zeroed();
    }
}

#[inline]
pub(crate) fn sift_star_parts_split(sh: &CSiftStarShape) -> bool {
    !star_period(sh.mode) && sh.nkeys > 0
}

#[inline]
pub(crate) fn sift_star_chunks(mode: u32, on_pairs: bool) -> bool {
    let filters = matches!(mode, 1 | 3 | 4 | 5 | 8 | 9);
    mode != SAGG_J_RANGE_SEMI
        && mode != SAGG_J_RANGE_ANTI
        && mode != SAGG_J_RANGE_LEFT
        && !(on_pairs && (filters || star_keeps_fact(mode)))
}

#[inline]
pub(crate) unsafe fn sift_strip_relabel_const(n: *const c_void) -> *const c_void {
    strip_relabel_node(n)
}

#[inline]
pub(crate) unsafe fn sift_stat_add(stat: c_int, delta: i64) {
    let _ = leaf_q(
        3,
        stat as usize as *const c_void,
        delta as usize as *const c_void,
        11,
    );
}

#[inline]
pub(crate) fn sift_plan_disabled_rs(plan: *const c_void) -> (i32, f64) {
    let mut out = [0u64; 2];
    let _ = leaf_q(5, plan, out.as_mut_ptr().cast(), 7);
    (out[0] as i64 as i32, f64::from_bits(out[1]))
}

#[inline]
pub(crate) unsafe fn sift_agg_key_bin(
    spec: *const c_void,
    key_idx: c_int,
) -> Option<(i32, i64, bool)> {
    let mut out = [0u64; 4];
    if leaf_q(6, spec, out.as_mut_ptr().cast(), 10 + i64::from(key_idx)) == 0 {
        None
    } else {
        Some((out[0] as i32, out[1] as i64, out[2] != 0))
    }
}

#[inline]
pub(crate) fn sift_agg_spec_part_info(spec: *const c_void, k: c_int) -> (u32, bool) {
    let v = leaf_q(7, spec, ptr::null(), 1000 + i64::from(k));
    ((v >> 1) as u32, (v & 1) != 0)
}

#[inline]
pub(crate) fn pg_call(f: impl FnOnce() -> Result<(), SiftError>) {
    // SAFETY: `pg_rs_call` runs `f` inside `ffi_guard!`, drops all Rust locals
    // before raising any non-Ok `SiftStatus` into PostgreSQL.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(ptr::null_mut(), |eb| crate::ffi_guard!(eb, { f() }));
    }
}

#[inline]
pub(crate) fn leaf_op(op: u32, a: &mut SiftPmLeafArgs) -> Result<(), SiftError> {
    host_try(|eb| {
        // SAFETY: `sift_plan_leaf_op` guards all PG calls inside `SIFT_HOST_TRY`.
        unsafe { sift_plan_leaf_op(op, a, eb) }
    })
}

#[inline]
pub(crate) unsafe fn leaf_op_st(
    op: u32,
    a: &mut SiftPmLeafArgs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `sift_plan_leaf_op` guards all PG calls inside `SIFT_HOST_TRY`.
    unsafe { sift_plan_leaf_op(op, a, err) }
}

#[inline]
pub(crate) fn leaf_q(op: u32, p0: *const c_void, p1: *const c_void, i0: i64) -> u64 {
    // SAFETY: `sift_plan_leaf_query` performs only infallible reads/stores.
    unsafe { sift_plan_leaf_query(op, p0, p1, i0) }
}

#[inline]
pub(crate) fn cur_mcxt() -> *mut c_void {
    leaf_q(1, ptr::null(), ptr::null(), 0) as usize as *mut c_void
}

#[inline]
pub(crate) fn node_kind(n: *const c_void) -> u64 {
    if n.is_null() {
        0
    } else {
        leaf_q(1, n, ptr::null(), 5)
    }
}

#[inline]
pub(crate) fn strip_relabel_node(mut n: *const c_void) -> *const c_void {
    while !n.is_null() && node_kind(n) == 5 {
        n = leaf_q(1, n, ptr::null(), 1) as usize as *const c_void;
    }
    n
}

#[inline]
pub(crate) fn list_len(l: *const c_void) -> c_int {
    crate::planner_ir_ffi::pl_cte_leaf::p_list_len(l as usize as u64) as c_int
}

#[inline]
pub(crate) fn list_nth(l: *const c_void, idx: c_int) -> *mut c_void {
    crate::planner_ir_ffi::pl_cte_leaf::p_list_nth(l as usize as u64, idx.max(0) as usize) as usize
        as *mut c_void
}

#[inline]
pub(crate) fn list_nth_oid(l: *const c_void, idx: c_int) -> u32 {
    crate::planner_ir_ffi::pl_cte_leaf::p_list_nth_oid(l as usize as u64, idx.max(0) as usize)
}

#[inline]
pub(crate) fn bms_member(bms: *const c_void, x: c_int) -> bool {
    crate::planner_ir_ffi::pl_cte_leaf::p_bms_member(bms as usize as u64, x)
}

#[inline]
pub(crate) fn pg_str_eq_ci(p: *const c_char, expected: &str) -> bool {
    if p.is_null() {
        return false;
    }
    // SAFETY: `p` is a valid NUL-terminated C string.
    let bytes = unsafe { core::ffi::CStr::from_ptr(p) }.to_bytes();
    bytes.eq_ignore_ascii_case(expected.as_bytes())
}

#[inline]
pub(crate) const fn pg_sqlstate(c: &[u8; 5]) -> u32 {
    (((c[0] - b'0') & 0x3f) as u32)
        | ((((c[1] - b'0') & 0x3f) as u32) << 6)
        | ((((c[2] - b'0') & 0x3f) as u32) << 12)
        | ((((c[3] - b'0') & 0x3f) as u32) << 18)
        | ((((c[4] - b'0') & 0x3f) as u32) << 24)
}

#[inline]
pub(crate) fn err_limit(msg: &str, hint: &str) -> SiftError {
    SiftError::Limit {
        msg: msg.to_owned(),
        detail: String::new(),
        hint: hint.to_owned(),
    }
}

#[inline]
pub(crate) fn err_internal(msg: &str) -> SiftError {
    SiftError::Invariant {
        msg: msg.to_owned(),
    }
}

#[inline]
pub(crate) fn err_sqlstate(code: &[u8; 5], msg: String, detail: &str, hint: &str) -> SiftError {
    SiftError::HostSqlState {
        sqlstate: pg_sqlstate(code),
        msg,
        detail: detail.to_owned(),
        hint: hint.to_owned(),
    }
}

#[inline]
pub(crate) fn text_const_datum(node: *const c_void) -> Option<u64> {
    if node.is_null() || node_kind(node) != 2 {
        return None;
    }
    let mut c = [0u64; 4];
    let _ = leaf_q(2, node, c.as_mut_ptr().cast(), 0);
    if c[0] != 0 || (c[1] as u32) != sift_abi::pg::TEXTOID {
        return None;
    }
    Some(c[2])
}

#[inline]
pub(crate) fn leaf_expr_type(node: *const c_void) -> Result<u32, SiftError> {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 5;
    a.p[0] = node.cast_mut();
    leaf_op(6, &mut a)?;
    Ok(a.u[0] as u32)
}

#[inline]
pub(crate) fn leaf_btree_opf(typid: u32) -> Result<u32, SiftError> {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 3;
    a.u[0] = u64::from(typid);
    leaf_op(6, &mut a)?;
    Ok(a.u[0] as u32)
}

#[inline]
pub(crate) fn walk_ast_sub(
    sub: i64,
    node: *mut c_void,
    ctx: *mut c_void,
) -> Result<bool, SiftError> {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = sub;
    a.p[0] = node;
    a.p[1] = ctx;
    leaf_op(23, &mut a)?;
    Ok(a.u[0] != 0)
}

#[inline]
pub(crate) fn var_info(expr: *const c_void) -> (u32, i16, u32, u32) {
    let mut vi = [0u64; 6];
    let _ = leaf_q(2, expr, vi.as_mut_ptr().cast(), 3);
    (
        vi[0] as u32,
        vi[1] as i64 as i16,
        vi[2] as u32,
        vi[3] as u32,
    )
}
