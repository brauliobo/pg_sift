#![cfg(feature = "host-pg")]
//! Flat PostgreSQL C-API leaf wrapper + Rust-owned planner state (`FoldedCache`,
//! `JoinOrigins`, `DeferredFence`, `ProbeOnce`, `AdaptiveRouting`) backed by
//! `sift_pg_pl_cte_leaf` in `src/host_pg/agg_plan_pg_pl_cte.c`.
use crate::pg::NodeOpt;
use crate::pg::borrow_node;
pub use sift_plan_ir::cte_leaf_consts::*;

use crate::plan::bridge::pg_ast::NodePtr;
use crate::plan::host::{pg, snapshot};
use core::ffi::c_char;
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::PgRef;
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString};

use sift_host::SiftError;

use crate::plan::host::client as ap_host;

pub use ap_host::{fd_get, fd_ptr, fd_set, fd_set_ptr};

/// Returns `(raw_node_tag, node_kind_ext, plan_kind)`.
#[inline]
pub fn node_tags(n: *mut PgNode) -> (u32, u8, u8) {
    let (raw, ast, plan, _, _) = ap_host::node_tags(n, false);
    (raw, ast, plan)
}

#[inline]
pub(crate) fn node_name(node: NodeOpt<'_>) -> Option<PgRef<'_, c_char>> {
    use sift_pg_sys::pg::NodeTag;
    let parent = node?;
    let tag = node_tags(parent.as_ptr()).0;
    let field = if tag == NodeTag::T_CommonTableExpr.0 as u32 {
        FD_CTE_NAME
    } else if tag == NodeTag::T_RangeTblEntry.0 as u32 {
        FD_RTE_CTENAME
    } else if tag == NodeTag::T_Alias.0 as u32 {
        FD_ALIAS_NAME
    } else {
        return None;
    };
    unsafe { PgRef::from_raw(fd_ptr(parent.as_ptr(), field).cast()) }
}

pub fn cstr_eq_ref(a: Option<PgRef<'_, c_char>>, b: Option<PgRef<'_, c_char>>) -> bool {
    if a == b {
        return true;
    }
    name_bytes(a) == name_bytes(b)
}

/// Compares a nullable NUL-terminated PG C string handle against a Rust `&str` without allocation.
#[inline]
pub fn cstr_eq_str(a: Option<PgRef<'_, c_char>>, b: &str) -> bool {
    name_bytes(a) == b.as_bytes()
}
fn name_bytes(p: Option<PgRef<'_, c_char>>) -> &[u8] {
    p.map_or(&[], |r| unsafe { sift_pg_base::cstr::cstr_bytes(r.as_ptr().cast_const()) })
}

/// Reads a nullable C string address into a stack-backed `SmallStr` (zero heap alloc for PG names).
#[inline]
pub fn small_cstr_u64(p: u64) -> sift_host::SmallStr {
    // SAFETY: `p` is 0 or a live NUL-terminated PG string pointer.
    small_cstr_ref(unsafe { PgRef::from_raw(crate::pg::u64_const::<c_char>(p)) })
}

/// Reads a nullable C string handle into a stack-backed `SmallStr` (zero heap alloc for PG names).
#[inline]
pub fn small_cstr_ref(p: Option<PgRef<'_, c_char>>) -> sift_host::SmallStr {
    sift_host::SmallStr::from_str_lossy_bytes(name_bytes(p))
}

/// Reads a nullable C string handle into an owned Rust `String`.
pub fn cstr_string(p: Option<PgRef<'_, c_char>>) -> String {
    String::from_utf8_lossy(name_bytes(p)).into_owned()
}

/// Runs a closure with a temporary NUL-terminated C string pointer.
pub fn with_cstr<T>(s: &str, f: impl FnOnce(&CStr) -> Result<T, SiftError>) -> Result<T, SiftError> {
    let bytes = s.as_bytes();
    if bytes.len() < 128 {
        let mut buf = [0u8; 128];
        buf[..bytes.len()].copy_from_slice(bytes);
        return f(CStr::from_bytes_with_nul(&buf[..=bytes.len()])
            .map_err(|_| SiftError::invalid("interior NUL in planner string"))?);
    }
    let cs = CString::new(s).map_err(|_| SiftError::invalid("interior NUL in planner string"))?;
    f(&cs)
}

/// Registers a boxed Rust object with PG `CurrentMemoryContext` via `sift_rs_own`.
fn own_in_pg_mcxt<'pg, T>(val: T) -> Result<NodeOpt<'pg>, SiftError> {
    // SAFETY: null context registers on CurrentMemoryContext.
    let (raw, _) = unsafe { sift_pg_base::pg::mcxt::pg_own_box(core::ptr::null_mut(), val) }?;
    Ok(unsafe { borrow_node(raw) })
}

// =========================================================================
// Rust-owned planner state (replaces C HTAB/struct/static globals)
// =========================================================================

pub static ADAPTIVE_ROUTING_ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Default)]
pub struct FoldedEntry<'pg> {
    pub folded: NodeOpt<'pg>,
    pub own_known: u8,
    pub own_raises: u8,
    pub own_pre_scan: u8,
}

#[derive(Debug, Default)]
pub struct FoldedCache<'pg> {
    pub entries: HashMap<NodeOpt<'pg>, FoldedEntry<'pg>>,
}

pub fn with_folded_cache_mut<'pg, R>(cache_ptr: NodeOpt<'pg>, f: impl FnOnce(&mut FoldedCache<'pg>) -> R) -> Option<R> {
    // SAFETY: `cache_ptr` was created by `folded_cache_new` in the active PG memory context.
    unsafe { cache_ptr.cast::<FoldedCache<'pg>>().as_mut() }.map(f)
}

#[derive(Debug)]
pub struct ScanOriginRs<'pg> {
    pub cte_id: i32,
    pub rte: NodeOpt<'pg>,
    pub cte: NodeOpt<'pg>,
    pub orig_alias: NodeOpt<'pg>,
}

#[derive(Debug, Default)]
pub struct JoinOriginsRs<'pg> {
    pub scans: Vec<ScanOriginRs<'pg>>,
    pub ctes: Vec<NodeOpt<'pg>>,
    pub queries: Vec<Vec<sift_plan_ir::cte::join_pin_driver::PinOriginSnap<NodeOpt<'pg>>>>,
    pub raising_ctes: HashSet<i32>,
    pub nonempty_quiet_ctes: HashSet<i32>,
    pub quiet_lookups: HashSet<i32>,
}

pub(super) fn with_join_origins<'pg, R>(ptr: NodeOpt<'pg>, f: impl FnOnce(&JoinOriginsRs<'pg>) -> R) -> Option<R> {
    // SAFETY: `ptr` was created by `join_origins_new` in the active PG memory context.
    unsafe { ptr.cast::<JoinOriginsRs<'pg>>().as_ref() }.map(f)
}

pub fn with_join_origins_mut<'pg, R>(ptr: NodeOpt<'pg>, f: impl FnOnce(&mut JoinOriginsRs<'pg>) -> R) -> Option<R> {
    // SAFETY: `ptr` was created by `join_origins_new` in the active PG memory context.
    unsafe { ptr.cast::<JoinOriginsRs<'pg>>().as_mut() }.map(f)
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
pub fn p_list_free(l: *mut PgNode) {
    if !l.is_null() {
        let _ = pg::free_list(l);
    }
}

#[inline]
pub fn p_bms_free(b: *mut PgNode) {
    if !b.is_null() {
        let _ = pg::bms_free(b);
    }
}

#[inline]
pub fn p_list_slice<'a>(l: *const PgNode) -> &'a [*mut PgNode] {
    ap_host::ptr_list_ptrs(l.cast())
}

pub fn child<'pg>(node: NodeOpt<'pg>, field: u16) -> NodeOpt<'pg> {
    unsafe { borrow_node(ap_host::field_pointer(node.node(), field)) }
}
pub fn is_adaptive_routing_active() -> bool {
    ADAPTIVE_ROUTING_ACTIVE.load(Ordering::Relaxed)
}
pub fn folded_cache_new<'pg>() -> Result<NodeOpt<'pg>, SiftError> {
    own_in_pg_mcxt(FoldedCache::default())
}
pub fn join_origins_new<'pg>() -> Result<NodeOpt<'pg>, SiftError> {
    own_in_pg_mcxt(JoinOriginsRs::default())
}
pub fn p_lappend(l: *mut PgNode, v: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    pg::append(l, v)
}
pub fn p_u64s_to_list(ptrs: &[u64]) -> Result<*mut PgNode, SiftError> {
    ptrs.iter().try_fold(ptr::null_mut(), |list, &elem| p_lappend(list, crate::pg::node_ptr(elem)))
}
pub fn p_i32s_to_bms<'pg>(xs: &[i32]) -> Result<NodeOpt<'pg>, SiftError> {
    xs.iter().try_fold(None, |bms, &x| crate::plan::host::cte::expressions::bitmap_add(bms, x as u64))
}
pub fn pg_is_18_plus() -> bool {
    snapshot::immutable_tags().pg_version >= 180_000
}
pub use ap_host::fd_addr;
pub fn arr_get(base: *mut PgNode, elem_sz: u64, idx: u64, signed: bool) -> u64 {
    ap_host::arr_rw(base, elem_sz, idx, false, u64::from(signed))
}
pub fn arr_set(base: *mut PgNode, elem_sz: u64, idx: u64, val: u64) -> Result<(), SiftError> {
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
pub fn p_list_member_ptr(l: NodeOpt<'_>, v: NodeOpt<'_>) -> bool {
    ap_host::contains_ptr(l.cast(), v.node()) != 0
}
pub fn p_bms_member(b: *const PgNode, x: i32) -> bool {
    x >= 0 && ap_host::bitmap(b.cast_mut().cast()).member(x)
}
pub fn p_bms_empty(b: *const PgNode) -> bool {
    b.is_null()
}
pub fn p_bms_add(b: *mut PgNode, x: i32) -> Result<*mut PgNode, SiftError> {
    pg::bms_add_member(b, i64::from(x))
}
pub use crate::plan::bridge::pg_ast::bms_members as p_bms_members;
pub(crate) fn node_list(node: NodeOpt<'_>) -> sift_pg_base::pg::borrow::PgListRef<'_, PgNode> {
    if let Some(list) = node {
        assert_eq!(node_tags(list.as_ptr()).0, sift_pg_sys::pg::NodeTag::T_List.0 as u32);
    }
    unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(node.cast()) }
}

pub fn p_list_vec<'pg>(l: NodeOpt<'pg>) -> Vec<NodeOpt<'pg>> {
    node_list(l).iter().collect()
}
