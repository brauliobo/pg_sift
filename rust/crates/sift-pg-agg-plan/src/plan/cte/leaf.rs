#![cfg(feature = "host-pg")]
//! Flat PostgreSQL C-API leaf wrapper + Rust-owned planner state (`FoldedCache`,
//! `JoinOrigins`, `DeferredFence`, `ProbeOnce`, `AdaptiveRouting`) backed by
//! `sift_pg_pl_cte_leaf` in `src/host_pg/agg_plan_pg_pl_cte.c`.
use crate::pg::{NodeOpt, borrow_node, planner_list, planner_node};
pub use sift_plan_ir::cte_leaf_consts::*;

use crate::plan::host::snapshot;
use core::ffi::c_char;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString};

use sift_host::SiftError;

use crate::plan::host::client as ap_host;

pub use ap_host::{fd_get, fd_ptr, fd_set, fd_set_ptr};

/// Returns `(raw_node_tag, node_kind_ext, plan_kind)`.
#[inline]
pub fn node_tags(n: NodeOpt<'_>) -> (u32, u8, u8) {
    let (raw, ast, plan, _, _) = ap_host::node_tags(n.as_ptr(), false);
    (raw, ast, plan)
}

#[inline]
pub(crate) fn node_name(node: NodeOpt<'_>) -> Option<PgRef<'_, c_char>> {
    use sift_pg_sys::pg::NodeTag;
    use sift_pg_sys::pg::{Alias, CommonTableExpr, RangeTblEntry};
    let parent = crate::pg::tagged(node)?;
    let name = match parent.tag() {
        NodeTag::T_CommonTableExpr => parent.cast::<CommonTableExpr>()?.ctename(),
        NodeTag::T_RangeTblEntry => parent.cast::<RangeTblEntry>()?.ctename(),
        NodeTag::T_Alias => parent.cast::<Alias>()?.aliasname(),
        _ => None,
    }?;
    unsafe { PgRef::from_raw(name.as_ptr()) }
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
    unsafe { cache_ptr.as_ptr().cast::<FoldedCache<'pg>>().as_mut() }.map(f)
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
    unsafe { ptr.as_ptr().cast::<JoinOriginsRs<'pg>>().as_ref() }.map(f)
}

pub fn with_join_origins_mut<'pg, R>(ptr: NodeOpt<'pg>, f: impl FnOnce(&mut JoinOriginsRs<'pg>) -> R) -> Option<R> {
    // SAFETY: `ptr` was created by `join_origins_new` in the active PG memory context.
    unsafe { ptr.as_ptr().cast::<JoinOriginsRs<'pg>>().as_mut() }.map(f)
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
pub fn p_list_free(list: NodeOpt<'_>) {
    if let Some(list) = list {
        unsafe { sift_pg_base::pg::externs::list_free(list.as_ptr().cast()) };
    }
}
#[inline]
pub fn p_bms_free(set: NodeOpt<'_>) {
    if let Some(set) = set {
        unsafe { sift_pg_base::pg::externs::bms_free(set.as_ptr().cast()) };
    }
}

pub use ap_host::child;
pub fn is_adaptive_routing_active() -> bool {
    ADAPTIVE_ROUTING_ACTIVE.load(Ordering::Relaxed)
}
pub fn folded_cache_new<'pg>() -> Result<NodeOpt<'pg>, SiftError> {
    own_in_pg_mcxt(FoldedCache::default())
}
pub fn join_origins_new<'pg>() -> Result<NodeOpt<'pg>, SiftError> {
    own_in_pg_mcxt(JoinOriginsRs::default())
}
pub(crate) use crate::plan::host::cte::expressions::append as p_lappend;
pub fn p_i32s_to_bms<'pg>(xs: &[i32]) -> Result<NodeOpt<'pg>, SiftError> {
    xs.iter().try_fold(None, |bms, &x| crate::plan::host::cte::expressions::bitmap_add(bms, x as u64))
}
pub fn pg_is_18_plus() -> bool {
    snapshot::immutable_tags().pg_version >= 180_000
}
pub use ap_host::fd_addr;
pub fn p_list_len(l: NodeOpt<'_>) -> usize {
    ap_host::list_length(l.as_ptr().cast()) as usize
}
pub fn p_list_nth(l: NodeOpt<'_>, i: usize) -> NodeOpt<'_> {
    node_list(l).get(i)
}
pub fn p_list_nth_oid(l: NodeOpt<'_>, i: usize) -> u32 {
    crate::pg::tagged(l).and_then(PgRef::cells::<u32>).and_then(|list| list.get(i)).unwrap_or_default()
}
pub fn p_list_member_ptr(l: NodeOpt<'_>, v: NodeOpt<'_>) -> bool {
    ap_host::contains_ptr(planner_list(&(l.as_ptr() as *mut PgNode)), planner_node(&(v.as_ptr() as *mut PgNode))) != 0
}
pub fn bitmap_members(b: NodeOpt<'_>) -> sift_pg_base::pg::borrow::PgSet<'_> {
    unsafe { sift_pg_base::pg::borrow::PgSet::from_raw(b.as_ptr().cast()) }
}
pub fn p_bms_member(b: NodeOpt<'_>, x: i32) -> bool {
    x >= 0 && bitmap_members(b).contains(x as u32)
}
pub fn p_bms_empty(b: NodeOpt<'_>) -> bool {
    b.is_none()
}
pub fn p_bms_add(b: NodeOpt<'_>, x: i32) -> Result<NodeOpt<'_>, SiftError> {
    crate::plan::host::cte::expressions::bitmap_add(b, x as u64)
}
pub use crate::plan::bridge::pg_ast::bms_members as p_bms_members;
pub(crate) fn node_list(node: NodeOpt<'_>) -> PgListRef<'_, PgNode> {
    if let Some(list) = node {
        assert_eq!(node_tags(Some(list)).0, sift_pg_sys::pg::NodeTag::T_List.0 as u32);
    }
    unsafe { PgListRef::from_raw(node.as_ptr().cast()) }
}

pub fn p_list_vec<'pg>(l: NodeOpt<'pg>) -> Vec<NodeOpt<'pg>> {
    node_list(l).iter().collect()
}
