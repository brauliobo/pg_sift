//! Calls into the operations of a column store.
use crate::plan::abi::scope::CSiftScopeOpsPrefix;
use crate::plan::host::invoke;
use core::ptr;
use core::ptr::NonNull;
use sift_abi::HostSnap;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggScanStats;
use sift_pg_agg_abi::group::CSiftAggGroup;
use sift_pg_agg_exec::abi::win_topn::{CSiftAggScanSrc, CSiftStoreOps, CSiftZoneOps};

use sift_abi::handles::SiftScopeRouter;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
pub type Router<'a> = Option<PgRef<'a, SiftScopeRouter>>;

fn scope_format(ops: &CSiftStoreOps) -> Option<&CSiftScopeOpsPrefix> {
    invoke::live!(ops.scope.cast::<CSiftScopeOpsPrefix>())
}
pub fn scope_ops(ops: Option<&CSiftStoreOps>) -> Result<&CSiftScopeOpsPrefix, SiftError> {
    ops.and_then(scope_format).ok_or_else(|| SiftError::invariant("store has no scope operations"))
}
/// Bit 0 says the store has a scope format, bits 1 to 9 which of `SCOPE_METHODS` it has, bits 10 to 12 what it reads
/// from documents, bit 13 whether it caches, and bit 14 whether it keeps rows in order. A null `ops` has none.
pub fn capabilities(ops: Option<&CSiftStoreOps>) -> u64 {
    let Some(ops) = ops else { return 0 };
    let mut bits = 0;
    if let Some(s) = scope_format(ops) {
        bits = 1;
        for (bit, present) in [
            s.build_router.is_some(),
            s.build_member_router.is_some(),
            s.router_counts.is_some(),
            s.router_intersect.is_some(),
            s.router_equal.is_some(),
            s.route_key.is_some(),
            s.route_member.is_some(),
            s.key_rows.is_some(),
            s.route_share_est.is_some(),
        ]
        .into_iter()
        .enumerate()
        {
            bits |= u64::from(present) << (bit + 1);
        }
    }
    if let Some(json) = invoke::live!(ops.jsonb) {
        bits |= u64::from(json.exact_values) << 10;
        bits |= u64::from(json.int_casts) << 11;
        bits |= u64::from(json.key_leaf.is_some()) << 12;
    }
    bits | (u64::from(ops.cached_open.is_some()) << 13) | (u64::from(!ops.order.is_null()) << 14)
}

/// The router of the parts that hold `keys`, or of the parts that hold them as members.
pub fn build_router<'cx>(
    ops: Option<&CSiftStoreOps>,
    members: bool,
    index: Option<&sift_abi::HostRel>,
    summary: &sift_abi::HostRel,
    ord: i32,
    snapshot: Option<&HostSnap>,
    keys: &[i64],
    memory: sift_pg_base::pg::McxtRef<'cx>,
) -> Result<Router<'cx>, SiftError> {
    let format = scope_ops(ops)?;
    let build = if members { format.build_member_router } else { format.build_router }
        .ok_or_else(|| SiftError::invariant("scope has no router builder"))?;
    let router = invoke::caught!(
        build,
        index.map_or(ptr::null_mut(), sift_abi::HostRel::as_ptr),
        summary.as_ptr(),
        ord,
        snapshot.map_or(ptr::null_mut(), HostSnap::as_ptr),
        keys.as_ptr(),
        keys.len() as i32,
        memory.as_ptr(),
    )?;
    Ok(unsafe { PgRef::from_raw(router.cast_mut()) })
}

pub fn intersect<'a>(
    ops: Option<&CSiftStoreOps>,
    left: Router<'a>,
    right: Router<'a>,
    memory: crate::pg::NodeOpt<'a>,
) -> Result<Router<'a>, SiftError> {
    let Some(left) = left else { return Ok(right) };
    let Some(intersect) = ops.and_then(scope_format).and_then(|s| s.router_intersect) else { return Ok(Some(left)) };
    let router = invoke::caught!(intersect, left.as_ptr(), right.as_ptr(), memory.as_ptr().cast())?;
    Ok(unsafe { PgRef::from_raw(router.cast_mut()) })
}

pub fn routers_equal(a: Option<&CSiftAggScanSrc>, b: Option<&CSiftAggScanSrc>) -> Result<bool, SiftError> {
    let left = a.and_then(|s| unsafe { PgRef::from_raw(s.router) });
    let right = b.and_then(|s| unsafe { PgRef::from_raw(s.router) });
    if left == right {
        return Ok(true);
    }
    let Some((left, right)) = left.zip(right) else { return Ok(false) };
    let ops = a.and_then(|s| invoke::live!(s.ops));
    let Some(equal) = ops.and_then(scope_format).and_then(|s| s.router_equal) else { return Ok(false) };
    Ok(invoke::caught!(equal, left.as_ptr(), right.as_ptr())?)
}
/// The parts that a router keeps, all its parts, and the number of parts it reads.
#[derive(Clone, Copy, Debug)]
pub struct RouterCounts {
    pub kept: i64,
    pub total: i64,
    pub parts: u32,
}

pub fn router_counts(ops: Option<&CSiftStoreOps>, router: &SiftScopeRouter) -> Result<RouterCounts, SiftError> {
    let scope = scope_ops(ops)?;
    let count = scope.router_counts.ok_or_else(|| SiftError::invariant("scope has no router counts"))?;
    let (mut kept, mut total) = (0, 0);
    invoke::caught!(count, router, &mut kept, &mut total)?;
    let parts = scope.router_nparts.map_or(Ok(0), |parts| invoke::caught!(parts, router))?;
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
    let known = invoke::caught!(estimate, summary_oid, ord, keys.as_ptr(), keys.len() as i32, &mut share)?;
    Ok(known.then_some(share))
}

/// The summary order, the key expression and the summary that route the scan of `fact` by a join with `dim`.
pub fn route_key<'a>(
    ops: Option<&CSiftStoreOps>,
    root: PgRef<'a, sift_pg_sys::pg::PlannerInfo>,
    fact: PgRef<'a, sift_pg_sys::pg::RelOptInfo>,
    dim: PgRef<'a, sift_pg_sys::pg::RelOptInfo>,
    index: Option<PgRef<'a, sift_pg_sys::pg::IndexOptInfo>>,
    fact_att: i16,
    dim_att: i16,
) -> Result<Option<(i32, Option<PgRef<'a, sift_pg_sys::pg::Expr>>, u32)>, SiftError> {
    let (mut ord, mut keys, mut summary) = (0, ptr::null_mut(), 0);
    let route = scope_ops(ops)?.route_key.ok_or_else(|| SiftError::invariant("scope has no key route"))?;
    let found = invoke::caught!(
        route,
        root.as_ptr(),
        fact.as_ptr(),
        dim.as_ptr(),
        index.as_ptr(),
        fact_att,
        dim_att,
        &mut ord,
        &mut keys,
        &mut summary,
    )?;
    Ok(found.then(|| (ord, unsafe { PgRef::from_raw(keys) }, summary)))
}

/// Whether the key index of `relid` holds column `col` of type class `class`.
pub fn leaf_holds(
    ops: Option<&CSiftStoreOps>,
    relid: u64,
    is_table: bool,
    col: i32,
    class: u64,
) -> Result<bool, SiftError> {
    let holds = invoke::need(ops.and_then(|o| o.leaf_holds), "store has no leaf holds")?;
    invoke::caught!(holds, relid as u32, is_table, col, class as i32)
}
pub fn cached_open(ops: Option<&CSiftStoreOps>, relid: u64) -> Result<bool, SiftError> {
    match ops.and_then(|o| o.cached_open) {
        Some(open) => invoke::caught!(open, relid as u32),
        None => Ok(false),
    }
}
pub fn lead_att(ops: Option<&CSiftStoreOps>, relid: u64, is_table: bool) -> Result<u64, SiftError> {
    let Some(lead) = ops.and_then(|s| invoke::live!(s.order)).and_then(|o| o.lead_att) else { return Ok(0) };
    Ok(invoke::caught!(lead, relid as u32, is_table)? as u64)
}

pub fn key_leaf(
    ops: Option<&CSiftStoreOps>,
    relid: u32,
    is_table: bool,
    col: i32,
    keys: sift_pg_base::pg::borrow::PgListRef<'_, sift_pg_sys::Node>,
) -> Result<u64, SiftError> {
    let leaf =
        invoke::need(ops.and_then(|s| invoke::live!(s.jsonb)).and_then(|j| j.key_leaf), "store has no key leaf")?;
    Ok(invoke::caught!(leaf, relid, is_table, col, keys.as_ptr().cast())? as u64)
}

fn zone(ops: &CSiftStoreOps) -> Result<&CSiftZoneOps, SiftError> {
    invoke::live!(ops.zone).ok_or_else(|| SiftError::invariant("missing store zone operations"))
}

/// Compiles the quals of a scan of `rel` in the current memory.
pub fn compile_quals(
    source: &mut CSiftAggScanSrc,
    spec: &sift_pg_agg_abi::agg::CSiftAggSpec,
    memory: sift_pg_base::pg::McxtRef<'_>,
) -> Result<(), SiftError> {
    source.quals = unsafe {
        compile_quals_in(
            invoke::live!(source.ops),
            PgRef::from_raw(source.heap),
            sift_pg_base::pg::borrow::PgListRef::from_raw(spec.indexqual.cast()),
            sift_pg_base::pg::borrow::PgListRef::from_raw(spec.jsonqual.cast()),
            memory,
        )?
        .as_ptr()
    };
    Ok(())
}

pub fn compile_quals_in<'a>(
    ops: Option<&CSiftStoreOps>,
    heap: Option<PgRef<'_, sift_abi::HostRel>>,
    index: sift_pg_base::pg::borrow::PgListRef<'_, sift_pg_sys::Node>,
    json: sift_pg_base::pg::borrow::PgListRef<'_, sift_pg_sys::Node>,
    memory: sift_pg_base::pg::McxtRef<'a>,
) -> Result<Option<PgRef<'a, sift_abi::handles::SiftStoreQuals>>, SiftError> {
    let ops = ops.ok_or_else(|| SiftError::invariant("missing scan store"))?;
    let method = zone(ops)?.compile_quals.ok_or_else(|| SiftError::invariant("missing store qual compiler"))?;
    let quals =
        invoke::caught!(method, heap.as_ptr().cast(), index.as_ptr().cast(), json.as_ptr().cast(), memory.as_ptr())?;
    Ok(unsafe { PgRef::from_raw(quals.cast()) })
}

pub fn bind_quals(
    source: &CSiftAggScanSrc,
    expressions: Option<PgRef<'_, sift_abi::PgExprContext>>,
) -> Result<(), SiftError> {
    let ops = invoke::live!(source.ops).ok_or_else(|| SiftError::invariant("missing scan store"))?;
    let bind = zone(ops)?.bind_quals.ok_or_else(|| SiftError::invariant("missing store qual binder"))?;
    Ok(invoke::caught!(bind, source.heap.cast(), source.quals.cast(), expressions.as_ptr().cast())?)
}

pub fn scan(
    source: &CSiftAggScanSrc,
    group: NonNull<CSiftAggGroup>,
    snapshot: &HostSnap,
    stats: &mut CSiftAggScanStats,
) -> Result<(), SiftError> {
    let zone = zone(invoke::live!(source.ops).ok_or_else(|| SiftError::invariant("missing scan store"))?)?;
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
    Ok(invoke::caught!(
        run,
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
    )?)
}
