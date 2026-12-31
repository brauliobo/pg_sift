#![cfg(feature = "host-pg")]
//! Flat PostgreSQL C-API leaf wrapper + Rust-owned planner state (`FoldedCache`,
//! `JoinOrigins`, `DeferredFence`, `ProbeOnce`, `AdaptiveRouting`) backed by
//! `sift_pg_pl_cte_leaf` in `src/host_pg/agg_plan_pg_pl_cte.c`.
pub use sift_plan_ir::cte_leaf_consts::*;

use crate::plan::bridge::pg_ast::NodePtr;
use crate::plan::cte::stats_slot::StatsSlot;
use crate::plan::host::cte::expressions;
use crate::plan::host::{pg, snapshot};
use core::cell::RefCell;
use core::ffi::{CStr, c_char};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::PgNode;
use std::collections::{HashMap, HashSet};
use std::ffi::CString;

use sift_host::SiftError;
use sift_plan_ir::pg_ast::PgPtr;

use crate::plan::host::client as ap_host;

#[inline]
pub fn fd_ptr<T>(p: *const T, id: u16) -> *mut sift_abi::PgNode {
    ap_host::fd_ptr(p.cast(), id)
}

#[inline]
pub fn fd_set_ptr<T, U>(p: *mut T, id: u16, v: *mut U) {
    ap_host::fd_set_ptr(p.cast(), id, v);
}

#[inline]
pub fn fd_get<T>(p: *const T, id: u16) -> u64 {
    ap_host::fd_get(p.cast(), id)
}

#[inline]
pub fn fd_set<T>(p: *mut T, id: u16, v: u64) {
    ap_host::fd_set(p.cast(), id, v);
}

/// Returns `(raw_node_tag, node_kind_ext, plan_kind)`.
#[inline]
pub fn node_tags(n: *mut sift_abi::PgNode) -> (u32, u8, u8) {
    let (raw, ast, plan, _, _) = ap_host::node_tags(n, false);
    (raw, ast, plan)
}

/// Compares two nullable NUL-terminated PG C string handles without heap allocation.
#[inline]
pub fn cstr_eq_ref(
    a: Option<sift_pg_base::pg::borrow::PgRef<'_, c_char>>,
    b: Option<sift_pg_base::pg::borrow::PgRef<'_, c_char>>,
) -> bool {
    if a == b {
        return true;
    }
    let bytes = |p: Option<sift_pg_base::pg::borrow::PgRef<'_, c_char>>| match p {
        None => &[][..],
        // SAFETY: `PgRef<'_, c_char>` borrows a live NUL-terminated PG C string.
        Some(r) => unsafe { sift_pg_base::cstr::cstr_bytes(r.as_ptr().cast_const()) },
    };
    bytes(a) == bytes(b)
}

/// Compares a nullable NUL-terminated PG C string handle against a Rust `&str` without allocation.
#[inline]
pub fn cstr_eq_str(a: Option<sift_pg_base::pg::borrow::PgRef<'_, c_char>>, b: &str) -> bool {
    match a {
        None => b.is_empty(),
        // SAFETY: `PgRef<'_, c_char>` borrows a live NUL-terminated PG C string.
        Some(r) => unsafe { sift_pg_base::cstr::cstr_bytes(r.as_ptr().cast_const()) == b.as_bytes() },
    }
}

/// Reads a nullable C string address into a stack-backed `SmallStr` (zero heap alloc for PG names).
#[inline]
pub fn small_cstr_u64(p: u64) -> sift_host::SmallStr {
    // SAFETY: `p` is 0 or a live NUL-terminated PG string pointer.
    small_cstr_ref(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(crate::pg::u64_const::<c_char>(p)) })
}

/// Reads a nullable C string handle into a stack-backed `SmallStr` (zero heap alloc for PG names).
#[inline]
pub fn small_cstr_ref(p: Option<sift_pg_base::pg::borrow::PgRef<'_, c_char>>) -> sift_host::SmallStr {
    let Some(r) = p else {
        return sift_host::SmallStr::new();
    };
    // SAFETY: `PgRef<'_, c_char>` borrows a live NUL-terminated PG C string.
    let bytes = unsafe { sift_pg_base::cstr::cstr_bytes(r.as_ptr().cast_const()) };
    sift_host::SmallStr::from_str_lossy_bytes(bytes)
}

/// Reads a nullable C string handle into an owned Rust `String`.
pub fn cstr_string(p: Option<sift_pg_base::pg::borrow::PgRef<'_, c_char>>) -> String {
    let Some(r) = p else {
        return String::new();
    };
    // SAFETY: `PgRef<'_, c_char>` borrows a live NUL-terminated PG C string.
    let cstr = unsafe { CStr::from_ptr(r.as_ptr().cast_const()) };
    match cstr.to_str() {
        Ok(s) => s.to_owned(),
        Err(_) => cstr.to_string_lossy().into_owned(),
    }
}

/// Runs a closure with a temporary NUL-terminated C string pointer.
pub fn with_cstr<T>(s: &str, f: impl FnOnce(*mut PgNode) -> Result<T, SiftError>) -> Result<T, SiftError> {
    let bytes = s.as_bytes();
    if bytes.len() < 128 && !bytes.contains(&0) {
        let mut buf = [0u8; 128];
        buf[..bytes.len()].copy_from_slice(bytes);
        return f(buf.as_ptr() as *mut sift_abi::PgNode);
    }
    let cs = CString::new(s).map_err(|_| SiftError::invalid("interior NUL in planner string"))?;
    f(cs.as_ptr() as *mut sift_abi::PgNode)
}

/// Registers a boxed Rust object with PG `CurrentMemoryContext` via `sift_rs_own`.
fn own_in_pg_mcxt<T>(val: T) -> Result<PgPtr, SiftError> {
    // SAFETY: null context registers on CurrentMemoryContext.
    let (raw, _) = unsafe { sift_pg_base::pg::mcxt::pg_own_box(core::ptr::null_mut(), val) }?;
    Ok(PgPtr::new(raw))
}

// =========================================================================
// Rust-owned planner state (replaces C HTAB/struct/static globals)
// =========================================================================

pub static ADAPTIVE_ROUTING_ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Default)]
pub struct FoldedEntry {
    pub folded: PgPtr,
    pub own_known: u8,
    pub own_raises: u8,
    pub own_pre_scan: u8,
}

#[derive(Debug, Default)]
pub struct FoldedCache {
    pub entries: HashMap<PgPtr, FoldedEntry>,
}

pub fn with_folded_cache_mut<R>(cache_ptr: PgPtr, f: impl FnOnce(&mut FoldedCache) -> R) -> Option<R> {
    // SAFETY: `cache_ptr` was created by `folded_cache_new` in the active PG memory context.
    unsafe { cache_ptr.cast::<FoldedCache>().as_mut() }.map(f)
}

#[derive(Debug)]
pub struct ScanOriginRs {
    pub id: i32,
    pub cte_id: i32,
    pub rte: PgPtr,
    pub cte: PgPtr,
    pub cte_owner: PgPtr,
    pub cte_ancestors: Vec<PgPtr>,
    pub orig_alias: PgPtr,
}

#[derive(Debug, Default)]
pub struct JoinOriginsRs {
    pub scans: Vec<Box<ScanOriginRs>>,
    pub ctes: Vec<PgPtr>,
    pub queries: Vec<Vec<PgPtr>>,
    pub raising_ctes: HashSet<i32>,
    pub nonempty_quiet_ctes: HashSet<i32>,
    pub quiet_lookups: HashSet<i32>,
}

pub fn join_origins_ref(ptr: PgPtr) -> Option<&'static JoinOriginsRs> {
    // SAFETY: `ptr` was created by `join_origins_new` in the active PG memory context.
    unsafe { ptr.cast::<JoinOriginsRs>().as_ref() }
}

pub fn with_join_origins_mut<R>(ptr: PgPtr, f: impl FnOnce(&mut JoinOriginsRs) -> R) -> Option<R> {
    // SAFETY: `ptr` was created by `join_origins_new` in the active PG memory context.
    unsafe { ptr.cast::<JoinOriginsRs>().as_mut() }.map(f)
}

#[derive(Debug)]
pub struct DeferredFenceRs {
    pub fence_rtes: PgPtr,
    pub func_exprs: PgPtr,
    pub orig_locs: PgPtr,
}

pub fn deferred_fence_ref(ptr: PgPtr) -> Option<&'static DeferredFenceRs> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: `ptr` was created by `deferred_fence_new` in the active PG memory context.
    unsafe { (ptr.cast::<DeferredFenceRs>().cast_const()).as_ref() }
}

#[derive(Debug)]
pub struct ProbedRelRs {
    pub first_rel: *mut PgNode,
    pub shadows: Vec<(*mut PgNode, *mut PgNode, *mut PgNode)>, // (root, rel, shadow)
}

#[derive(Debug)]
pub struct ProbeOnceState {
    pub active: bool,
    pub prev_hook: *mut PgNode,
    pub mcxt: *mut PgNode,
    pub subquery_vardata: StatsSlot,
    pub subquery_root: *mut PgNode,
    pub probed: Vec<(u32, ProbedRelRs)>,
}

impl Default for ProbeOnceState {
    fn default() -> Self {
        Self {
            active: false,
            prev_hook: ptr::null_mut(),
            mcxt: ptr::null_mut(),
            subquery_vardata: StatsSlot::NONE,
            subquery_root: ptr::null_mut(),
            probed: Vec::new(),
        }
    }
}

sift_pg_base::pg_backend_local! {
    pub static PROBE_ONCE: RefCell<ProbeOnceState> = RefCell::new(ProbeOnceState::default());
}

// =========================================================================
// Compact FieldDesc indices (must match `fds[]` in `agg_plan_pg_pl_cte.c`)
// =========================================================================

// Extended node_kind constants (match `node_tags[]`)

// PG enum constants (verified against PG 17/18/19 headers)
pub use sift_pg_agg_exec::abi::par::PG_RTE_CTE;
pub use sift_pg_agg_exec::abi::par::PG_RTE_FUNCTION;
pub use sift_pg_agg_exec::abi::par::{PG_CMD_SELECT, PG_RTE_RELATION};

pub use crate::plan::consts::PG_LIMIT_COUNT_WORD as PG_LIMIT_COUNT;
pub use sift_pg_agg_exec::abi::par::PG_AGGKIND_NORMAL;

pub use crate::plan::consts::{
    QTW_EXAMINE_RTES_BEFORE_WORD as QTW_EXAMINE_RTES_BEFORE, QTW_IGNORE_CTE_SUBQUERIES, QTW_IGNORE_JOINALIASES,
    QTW_IGNORE_RANGE_TABLE, QTW_IGNORE_RT_SUBQUERIES,
};

// PG fmgroids constants (verified against PG utils/fmgroids.h)
pub use crate::abi::consts::{F_DATE_TIMESTAMP, F_DATE_TIMESTAMPTZ, F_TIMESTAMP_DATE, F_TIMESTAMPTZ_DATE};
pub use crate::abi::consts::{F_DATE_TRUNC_TEXT_TIMESTAMP, F_DATE_TRUNC_TEXT_TIMESTAMPTZ};
pub use crate::plan::consts::F_DATE_PL_INTERVAL;
pub use crate::plan::consts::{F_INT2_JSONB, F_INT4_JSONB, F_INT8_JSONB, F_UNNEST_ANYARRAY};
pub use crate::plan::consts::{
    F_INTERVAL_PL_DATE, F_INTERVAL_PL_TIMESTAMPTZ, F_TIMESTAMPTZ_MI_INTERVAL, F_TIMESTAMPTZ_PL_INTERVAL,
};

// Sift agg virtual attribute / derive constants

#[inline]
pub fn p_list_free(l: *mut sift_abi::PgNode) {
    if !l.is_null() {
        let _ = pg::free_list(l);
    }
}

#[inline]
pub fn p_bms_free(b: *mut sift_abi::PgNode) {
    if !b.is_null() {
        let _ = pg::bms_free(b);
    }
}

#[inline]
pub fn p_list_slice<'a>(l: *const PgNode) -> &'a [*mut PgNode] {
    ap_host::ptr_list_ptrs(l.cast())
}

pub fn child(node: PgPtr, field: u16) -> PgPtr {
    PgPtr::new(ap_host::field_pointer(node.node(), field))
}
pub fn is_adaptive_routing_active() -> bool {
    ADAPTIVE_ROUTING_ACTIVE.load(Ordering::Relaxed)
}
pub fn folded_cache_new() -> Result<PgPtr, SiftError> {
    own_in_pg_mcxt(FoldedCache::default())
}
pub fn join_origins_new() -> Result<PgPtr, SiftError> {
    own_in_pg_mcxt(JoinOriginsRs::default())
}
pub fn deferred_fence_new(rtes: PgPtr, fes: PgPtr, locs: PgPtr) -> Result<PgPtr, SiftError> {
    own_in_pg_mcxt(DeferredFenceRs { fence_rtes: rtes, func_exprs: fes, orig_locs: locs })
}
pub fn p_lappend(l: *mut PgNode, v: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    expressions::append(PgPtr::new(l), PgPtr::new(v)).map(|p| p.node())
}
pub fn p_ptrs_to_list(ptrs: &[*mut PgNode]) -> Result<*mut PgNode, SiftError> {
    ptrs.iter().try_fold(ptr::null_mut(), |list, &elem| p_lappend(list, elem))
}
pub fn p_u64s_to_list(ptrs: &[u64]) -> Result<*mut PgNode, SiftError> {
    ptrs.iter().try_fold(ptr::null_mut(), |list, &elem| p_lappend(list, crate::pg::node_ptr(elem)))
}
pub fn p_i32s_to_bms(xs: &[i32]) -> Result<*mut PgNode, SiftError> {
    xs.iter().try_fold(ptr::null_mut(), |bms, &x| p_bms_add(bms, x))
}
pub fn pg_is_18_plus() -> bool {
    snapshot::immutable_tags().pg_version >= 180_000
}
pub use ap_host::fd_addr;
pub fn arr_get(base: *mut sift_abi::PgNode, elem_sz: u64, idx: u64, signed: bool) -> u64 {
    ap_host::arr_rw(base, elem_sz, idx, false, u64::from(signed))
}
pub fn arr_set(base: *mut sift_abi::PgNode, elem_sz: u64, idx: u64, val: u64) -> Result<(), SiftError> {
    ap_host::arr_rw(base, elem_sz, idx, true, val);
    Ok(())
}
pub fn p_list_len(l: *const PgNode) -> usize {
    ap_host::list_length(l.cast()) as usize
}
pub fn p_list_nth(l: *const PgNode, i: usize) -> *mut PgNode {
    ap_host::list_ptr(l.cast(), i as i64).cast::<PgNode>()
}
pub fn p_list_nth_int(l: *const PgNode, i: usize) -> i32 {
    crate::plan::host::client::list_int(l.cast(), i as i64) as i32
}
pub fn p_list_nth_oid(l: *const PgNode, i: usize) -> u32 {
    crate::plan::host::client::list_oid(l.cast(), i as i64) as u32
}
pub fn p_list_append_unique_ptr(l: *mut PgNode, v: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    expressions::append_unique(PgPtr::new(l), PgPtr::new(v)).map(|p| p.node())
}
pub fn p_list_member_ptr(l: *const PgNode, v: *const PgNode) -> bool {
    ap_host::contains_ptr(l.cast(), v) != 0
}
pub fn p_bms_member(b: *const PgNode, x: i32) -> bool {
    crate::plan::bridge::pg_ast::bms_member(PgPtr::new(b.cast_mut()), x)
}
pub fn p_bms_empty(b: *const PgNode) -> bool {
    b.is_null()
}
pub fn p_bms_add(b: *mut PgNode, x: i32) -> Result<*mut PgNode, SiftError> {
    expressions::bitmap_add(PgPtr::new(b), x as u64).map(|p| p.node())
}
pub fn p_bms_members(b: *const PgNode) -> Vec<u32> {
    crate::plan::bridge::pg_ast::bms_members(PgPtr::new(b.cast_mut()))
}
pub fn p_list_vec(l: *const PgNode) -> Vec<*mut PgNode> {
    p_list_slice(l).to_vec()
}
pub fn p_list_make2(a: *mut PgNode, b: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    p_ptrs_to_list(&[a, b])
}
pub fn p_list_make3(a: *mut PgNode, b: *mut PgNode, c: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    p_ptrs_to_list(&[a, b, c])
}
pub fn p_list_make4(a: *mut PgNode, b: *mut PgNode, c: *mut PgNode, d: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    p_ptrs_to_list(&[a, b, c, d])
}
pub fn p_list_make5(
    a: *mut PgNode,
    b: *mut PgNode,
    c: *mut PgNode,
    d: *mut PgNode,
    e: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    p_ptrs_to_list(&[a, b, c, d, e])
}
