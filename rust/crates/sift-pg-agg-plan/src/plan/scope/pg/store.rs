//! Calls into the operations of a column store.
use crate::plan::host::client::{fd_batch, fd_get, fd_ptr, field_pointer};
use crate::plan::host::fields::*;
use crate::plan::host::{invoke, snapshot};
use core::ffi::c_int;
use core::ptr;
use core::ptr::NonNull;
use sift_abi::HostSnap;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggScanStats;
use sift_pg_agg_abi::group::CSiftAggGroup;
use sift_pg_agg_exec::abi::win_topn::CSiftAggScanSrc;

const SCOPE_METHODS: [u16; 9] = [
    FD_SIFTSCOPEOPS_BUILD_ROUTER,
    FD_SIFTSCOPEOPS_BUILD_MEMBER_ROUTER,
    FD_SIFTSCOPEOPS_ROUTER_COUNTS,
    FD_SIFTSCOPEOPS_ROUTER_INTERSECT,
    FD_SIFTSCOPEOPS_ROUTER_EQUAL,
    FD_SIFTSCOPEOPS_ROUTE_KEY,
    FD_SIFTSCOPEOPS_ROUTE_MEMBER,
    FD_SIFTSCOPEOPS_KEY_ROWS,
    FD_SIFTSCOPEOPS_ROUTE_SHARE_EST,
];

/// The scope format of `ops`.
pub fn scope_format(ops: *const PgNode) -> *mut PgNode {
    fd_ptr(ops, FD_SIFTSTOREOPS_SCOPE)
}

pub fn scope_ops(ops: *const PgNode) -> Result<&'static crate::plan::abi::scope::CSiftScopeOpsPrefix, SiftError> {
    // SAFETY: registered formats provide a static table of scope operations.
    unsafe { scope_format(ops).cast::<crate::plan::abi::scope::CSiftScopeOpsPrefix>().as_ref() }
        .ok_or_else(|| SiftError::invariant("store has no scope operations"))
}

/// The methods of the custom scan that the scope format of `ops` runs.
pub fn scan_methods(ops: *const PgNode) -> *mut PgNode {
    crate::pg::node_ptr(fd_get(scope_format(ops), FD_SIFTSCOPEOPS_EXEC))
}

fn scope_method(ops: *const PgNode, method: u16) -> *mut PgNode {
    field_pointer(scope_format(ops), method)
}

fn group_method(ops: *const PgNode, group: u16, method: u16) -> *mut PgNode {
    field_pointer(field_pointer::<PgNode>(ops, group), method)
}

/// Bit 0 says the store has a scope format, bits 1 to 9 which of `SCOPE_METHODS` it has, bits 10 to 12 what it reads
/// from documents, bit 13 whether it caches, and bit 14 whether it keeps rows in order. A null `ops` has none.
pub fn capabilities(ops: *const PgNode) -> u64 {
    if ops.is_null() {
        return 0;
    }
    let [scope, json, cached, order] = fd_batch(
        ops,
        [FD_SIFTSTOREOPS_SCOPE, FD_SIFTSTOREOPS_JSONB, FD_SIFTSTOREOPS_CACHED_OPEN, FD_SIFTSTOREOPS_ORDER],
    );
    let mut bits = 0u64;
    if scope != 0 {
        bits |= 1;
        for (bit, method) in SCOPE_METHODS.into_iter().enumerate() {
            bits |= u64::from(fd_get(crate::pg::node_ptr(scope), method) != 0) << (bit + 1);
        }
    }
    if json != 0 {
        let json = crate::pg::node_ptr(json);
        bits |= u64::from(fd_get(json, FD_SIFTJSONBOPS_EXACT_VALUES) != 0) << 10;
        bits |= u64::from(fd_get(json, FD_SIFTJSONBOPS_INT_CASTS) != 0) << 11;
        bits |= u64::from(!fd_ptr(json, FD_SIFTJSONBOPS_KEY_LEAF).is_null()) << 12;
    }
    bits | (u64::from(cached != 0) << 13) | (u64::from(order != 0) << 14)
}

/// The router of the parts that hold `keys`, or of the parts that hold them as members.
pub fn build_router(
    ops: *const PgNode,
    members: bool,
    index: *mut PgNode,
    summary: *mut PgNode,
    ord: i32,
    snapshot: *mut PgNode,
    keys: &[i64],
    memory: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    let format = scope_ops(ops)?;
    let build = if members { format.build_member_router } else { format.build_router }
        .ok_or_else(|| SiftError::invariant("scope has no router builder"))?;
    Ok(sift_pg_base::pg::guard(|| unsafe {
        build(index.cast(), summary.cast(), ord, snapshot.cast(), keys.as_ptr(), keys.len() as i32, memory.cast())
    })?
    .cast_mut()
    .cast())
}

pub fn router_intersect(
    ops: *const PgNode,
    left: *mut PgNode,
    right: *mut PgNode,
    memory: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    invoke::ptr_ptr_ptr_ptr(scope_method(ops, FD_SIFTSCOPEOPS_ROUTER_INTERSECT), left, right, memory)
}

pub fn routers_equal(ops: *const PgNode, left: *mut PgNode, right: *mut PgNode) -> Result<bool, SiftError> {
    Ok(invoke::bool_ptr_ptr(scope_method(ops, FD_SIFTSCOPEOPS_ROUTER_EQUAL), left, right)? != 0)
}

/// The parts that a router keeps, all its parts, and the number of parts it reads.
#[derive(Clone, Copy, Debug)]
pub struct RouterCounts {
    pub kept: i64,
    pub total: i64,
    pub parts: u32,
}

pub fn router_counts(ops: *const PgNode, router: *mut PgNode) -> Result<RouterCounts, SiftError> {
    let (mut kept, mut total) = (0i64, 0i64);
    invoke::void_ptr_ptr_ptr(
        scope_method(ops, FD_SIFTSCOPEOPS_ROUTER_COUNTS),
        router,
        (&raw mut kept).cast(),
        (&raw mut total).cast(),
    )?;
    let count_parts = fd_ptr(scope_format(ops), FD_SIFTSCOPEOPS_ROUTER_NPARTS);
    let parts = if count_parts.is_null() { 0 } else { invoke::u32_ptr(count_parts, router)? as u32 };
    Ok(RouterCounts { kept, total, parts })
}

/// The share of the parts that a router of `keys` would keep, if the summary can tell without building it.
pub fn share_estimate(ops: *const PgNode, summary_oid: u32, ord: i32, keys: &[i64]) -> Result<Option<f64>, SiftError> {
    let Some(estimate) = scope_ops(ops)?.route_share_est else { return Ok(None) };
    let mut share = 1.0;
    let known = sift_pg_base::pg::guard(|| unsafe {
        estimate(summary_oid, ord, keys.as_ptr(), keys.len() as i32, &mut share)
    })?;
    Ok(known.then_some(share))
}

/// The summary order, the key expression and the summary that route the scan of `fact` by a join with `dim`.
pub fn route_key(
    ops: *const PgNode,
    root: *mut PgNode,
    fact: *mut PgNode,
    dim: *mut PgNode,
    index: *mut PgNode,
    fact_att: i16,
    dim_att: i16,
) -> Result<Option<(i32, *mut PgNode, u32)>, SiftError> {
    let (mut ord, mut keys, mut summary): (c_int, *mut PgNode, u32) = (0, ptr::null_mut(), 0);
    let found = invoke::bool_ptr_ptr_ptr_ptr_i16_i16_ptr_ptr_ptr(
        scope_method(ops, FD_SIFTSCOPEOPS_ROUTE_KEY),
        root,
        fact,
        dim,
        index,
        fact_att as u64,
        dim_att as u64,
        (&raw mut ord).cast(),
        (&raw mut keys).cast(),
        (&raw mut summary).cast(),
    )?;
    Ok((found != 0).then_some((ord, keys, summary)))
}

/// Whether the key index of `relid` holds column `col` of type class `class`.
pub fn leaf_holds(ops: *const PgNode, relid: u64, is_table: bool, col: i32, class: u64) -> Result<bool, SiftError> {
    let method = field_pointer(ops, FD_SIFTSTOREOPS_LEAF_HOLDS);
    Ok(invoke::bool_u32_bool_int_int(method, relid, is_table.into(), col as u64, class)? != 0)
}

pub fn cached_open(ops: *const PgNode, relid: u64) -> Result<bool, SiftError> {
    let method = fd_ptr(ops, FD_SIFTSTOREOPS_CACHED_OPEN);
    Ok(!method.is_null() && invoke::bool_u32(method, relid)? != 0)
}

/// The attribute that orders the rows of `relid`, or zero.
pub fn lead_att(ops: *const PgNode, relid: u64, is_table: bool) -> Result<u64, SiftError> {
    let order = fd_ptr(ops, FD_SIFTSTOREOPS_ORDER);
    if order.is_null() {
        return Ok(0);
    }
    invoke::int_u32_bool(field_pointer(order, FD_SIFTORDEROPS_LEAD_ATT), relid, is_table.into())
}

/// The document leaf that column `col` stores for the path `keys`, or a negative number.
pub fn key_leaf(ops: *const PgNode, relid: u32, is_table: bool, col: i32, keys: *mut PgNode) -> Result<u64, SiftError> {
    let method = group_method(ops, FD_SIFTSTOREOPS_JSONB, FD_SIFTJSONBOPS_KEY_LEAF);
    invoke::int_u32_bool_int_ptr(method, relid.into(), is_table.into(), col as u64, keys)
}

fn zone_method(ops: *const PgNode, method: u16) -> *mut PgNode {
    group_method(ops, FD_SIFTSTOREOPS_ZONE, method)
}

/// Compiles the quals of a scan of `rel` in the current memory.
pub fn compile_quals(
    ops: *const PgNode,
    rel: *mut PgNode,
    index_quals: *mut PgNode,
    json_quals: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    let context = snapshot::planner_settings().current_context;
    compile_quals_in(ops, rel, index_quals, json_quals, context.cast())
}

pub fn compile_quals_in(
    ops: *const PgNode,
    rel: *mut PgNode,
    index_quals: *mut PgNode,
    json_quals: *mut PgNode,
    memory: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    let method = zone_method(ops, FD_SIFTZONEOPS_COMPILE_QUALS);
    invoke::ptr_ptr_ptr_ptr_ptr(method, rel, index_quals, json_quals, memory)
}

pub fn bind_quals(
    ops: *const PgNode,
    rel: *mut PgNode,
    quals: *mut PgNode,
    expressions: *mut PgNode,
) -> Result<(), SiftError> {
    invoke::void_ptr_ptr_ptr(zone_method(ops, FD_SIFTZONEOPS_BIND_QUALS), rel, quals, expressions).map(drop)
}

pub fn scan(
    source: &CSiftAggScanSrc,
    group: NonNull<CSiftAggGroup>,
    snapshot: &HostSnap,
    stats: &mut CSiftAggScanStats,
) -> Result<(), SiftError> {
    let ops = source.ops.cast();
    let spec = source.spec.cast_mut().cast();
    let group = group.as_ptr().cast();
    let heap = source.heap.cast();
    let snapshot = snapshot.as_ptr().cast();
    let stats = ptr::from_mut(stats).cast();
    let none = ptr::null_mut();
    if source.index.is_null() {
        invoke::void_ptr_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr(
            zone_method(ops, FD_SIFTZONEOPS_SCAN_TABLE),
            spec,
            group,
            heap,
            source.quals.cast(),
            snapshot,
            none,
            0,
            stats,
            none,
            none,
            none,
        )?;
    } else {
        invoke::void_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_int_ptr_ptr_ptr_ptr_ptr(
            zone_method(ops, FD_SIFTZONEOPS_SCAN_RUN),
            spec,
            group,
            heap,
            source.index.cast(),
            source.keys.cast(),
            source.nkeys as u64,
            snapshot,
            none,
            0,
            source.router.cast_mut().cast(),
            stats,
            none,
            none,
            none,
        )?;
    }
    Ok(())
}

pub fn unnest_run(
    source: &CSiftAggScanSrc,
    group: NonNull<CSiftAggGroup>,
    snapshot: &HostSnap,
    stats: &mut CSiftAggScanStats,
) -> Result<(), SiftError> {
    // SAFETY: the registered store owns the operations and the running group holds every argument live.
    let run = unsafe { source.ops.as_ref().and_then(|ops| ops.jsonb.as_ref()) }
        .and_then(|json| json.unnest_run)
        .ok_or_else(|| SiftError::invariant("scope source has no unnest operation"))?;
    Ok(sift_pg_base::pg::guard(|| unsafe {
        run(
            source.spec.cast(),
            group.as_ptr().cast(),
            source.heap,
            source.index,
            source.keys,
            source.nkeys,
            snapshot.as_ptr(),
            source.router,
            ptr::from_mut(stats).cast(),
            ptr::null_mut(),
        )
    })?)
}
