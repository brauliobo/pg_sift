//! Calls into the operations of a column store.
use crate::plan::abi::scope::CSiftScopeOpsPrefix;
use crate::plan::host::client::{fd_batch, fd_get, fd_ptr};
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
use sift_pg_agg_exec::abi::win_topn::{CSiftAggScanSrc, CSiftStoreOps, CSiftZoneOps};

fn ops_of(ops: *const PgNode) -> Result<&'static CSiftStoreOps, SiftError> {
    invoke::live!(ops.cast::<CSiftStoreOps>()).ok_or_else(|| SiftError::invariant("store has no operations"))
}
fn scope_of(ops: *const PgNode) -> Result<&'static CSiftScopeOpsPrefix, SiftError> {
    scope_ops(ops_of(ops).ok().map(|o| o as &CSiftStoreOps))
}
fn zone_of(ops: *const PgNode) -> Result<&'static CSiftZoneOps, SiftError> {
    invoke::live!(ops_of(ops)?.zone).ok_or_else(|| SiftError::invariant("store has no zone operations"))
}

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

pub fn scope_ops(ops: Option<&CSiftStoreOps>) -> Result<&CSiftScopeOpsPrefix, SiftError> {
    ops.and_then(|ops| unsafe { ops.scope.cast::<CSiftScopeOpsPrefix>().as_ref() })
        .ok_or_else(|| SiftError::invariant("store has no scope operations"))
}

/// The methods of the custom scan that the scope format of `ops` runs.
pub fn scan_methods(ops: *const PgNode) -> *mut PgNode {
    crate::pg::node_ptr(fd_get(scope_format(ops), FD_SIFTSCOPEOPS_EXEC))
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
    ops: Option<&CSiftStoreOps>,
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
    match scope_of(ops)?.router_intersect {
        Some(intersect) => Ok(invoke::caught!(intersect, left.cast(), right.cast(), memory.cast())?.cast_mut().cast()),
        None => Err(SiftError::invariant("scope has no router intersect")),
    }
}

pub fn routers_equal(ops: *const PgNode, left: *mut PgNode, right: *mut PgNode) -> Result<bool, SiftError> {
    let equal = invoke::need(scope_of(ops)?.router_equal, "scope has no router equal")?;
    invoke::caught!(equal, left.cast(), right.cast())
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
    let counts = invoke::need(scope_of(ops)?.router_counts, "scope has no router counts")?;
    invoke::caught!(counts, router.cast(), &raw mut kept, &raw mut total)?;
    let parts = match scope_of(ops)?.router_nparts {
        Some(nparts) => invoke::caught!(nparts, router.cast())?,
        None => 0,
    };
    Ok(RouterCounts { kept, total, parts })
}

/// The share of the parts that a router of `keys` would keep, if the summary can tell without building it.
pub fn share_estimate(
    ops: Option<&CSiftStoreOps>,
    summary_oid: u32,
    ord: i32,
    keys: &[i64],
) -> Result<Option<f64>, SiftError> {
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
    let route = invoke::need(scope_of(ops)?.route_key, "scope has no route key")?;
    let found = invoke::caught!(
        route,
        root.cast(),
        fact.cast(),
        dim.cast(),
        index.cast(),
        fact_att,
        dim_att,
        &raw mut ord,
        (&raw mut keys).cast(),
        &raw mut summary
    )?;
    Ok(found.then_some((ord, keys, summary)))
}

/// Whether the key index of `relid` holds column `col` of type class `class`.
pub fn leaf_holds(ops: *const PgNode, relid: u64, is_table: bool, col: i32, class: u64) -> Result<bool, SiftError> {
    let holds = invoke::need(ops_of(ops)?.leaf_holds, "store has no leaf holds")?;
    invoke::caught!(holds, relid as u32, is_table, col, class as i32)
}

pub fn cached_open(ops: *const PgNode, relid: u64) -> Result<bool, SiftError> {
    Ok(match ops_of(ops)?.cached_open {
        Some(open) => invoke::caught!(open, relid as u32)?,
        None => false,
    })
}

/// The attribute that orders the rows of `relid`, or zero.
pub fn lead_att(ops: *const PgNode, relid: u64, is_table: bool) -> Result<u64, SiftError> {
    let Some(order) = invoke::live!(ops_of(ops)?.order) else { return Ok(0) };
    let Some(lead) = order.lead_att else { return Ok(0) };
    Ok(invoke::caught!(lead, relid as u32, is_table)? as u64)
}

/// The document leaf that column `col` stores for the path `keys`, or a negative number.
pub fn key_leaf(ops: *const PgNode, relid: u32, is_table: bool, col: i32, keys: *mut PgNode) -> Result<u64, SiftError> {
    let leaf = invoke::need(invoke::live!(ops_of(ops)?.jsonb).and_then(|j| j.key_leaf), "store has no key leaf")?;
    Ok(invoke::caught!(leaf, relid, is_table, col, keys.cast())? as u64)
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
    let compile = invoke::need(zone_of(ops)?.compile_quals, "store has no compile quals")?;
    Ok(invoke::caught!(compile, rel.cast(), index_quals.cast(), json_quals.cast(), memory.cast())?.cast())
}

pub fn bind_quals(
    ops: *const PgNode,
    rel: *mut PgNode,
    quals: *mut PgNode,
    expressions: *mut PgNode,
) -> Result<(), SiftError> {
    let Some(bind) = zone_of(ops)?.bind_quals else {
        return Err(SiftError::invariant("store has no bind quals"));
    };
    invoke::caught!(bind, rel.cast(), quals.cast(), expressions.cast())
}

pub fn scan(
    source: &CSiftAggScanSrc,
    group: NonNull<CSiftAggGroup>,
    snapshot: &HostSnap,
    stats: &mut CSiftAggScanStats,
) -> Result<(), SiftError> {
    let zone = zone_of(source.ops.cast())?;
    if source.index.is_null() {
        let scan = invoke::need(zone.scan_table, "store has no table scan")?;
        invoke::caught!(
            scan,
            source.spec,
            group.as_ptr(),
            source.heap,
            source.quals,
            snapshot.as_ptr(),
            ptr::null(),
            0,
            stats,
            ptr::null_mut(),
            ptr::null(),
            ptr::null_mut()
        )?;
    } else {
        let scan = invoke::need(zone.scan_run, "store has no index scan")?;
        invoke::caught!(
            scan,
            source.spec,
            group.as_ptr(),
            source.heap,
            source.index,
            source.keys,
            source.nkeys,
            snapshot.as_ptr(),
            ptr::null(),
            0,
            source.router,
            stats,
            ptr::null_mut(),
            ptr::null(),
            ptr::null_mut()
        )?;
    }
    Ok(())
}

pub fn unnest_run(
    run: sift_pg_agg_exec::abi::win_topn::UnnestRun,
    source: &CSiftAggScanSrc,
    group: NonNull<CSiftAggGroup>,
    snapshot: &HostSnap,
    stats: &mut CSiftAggScanStats,
) -> Result<(), SiftError> {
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
