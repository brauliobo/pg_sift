use super::*;
use crate::plan::host::inlines::scalar_op;
use crate::plan::host::{operations, pg, snapshot};
use sift_abi::handles::{SiftAggSource, SiftStoreOps};
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_sys::pg as sys;
pub fn scope_route_explain_choice(ops: &SiftStoreOps, oid: u64, table: bool, col: i32) -> Result<bool, SiftError> {
    let args = [oid, u64::from(table), col as i64 as u64, 2];
    let mut ap = operations::ApScopeExec {
        action: 7,
        mode: 10,
        scope: ops.as_ptr().cast(),
        context: args.as_ptr() as *mut _,
        ..Default::default()
    };
    operations::scope_exec(&mut ap)?;
    Ok(ap.action != 0)
}
pub fn scope_route_probe<'a>(
    ops: &SiftStoreOps,
    root: PgRef<'a, sys::PlannerInfo>,
    fact: PgRef<'a, sys::RelOptInfo>,
    dim: PgRef<'a, sys::RelOptInfo>,
    index: PgRef<'a, sift_abi::HostIndexOptInfo>,
    fact_att: i16,
    dim_att: i16,
) -> Result<Option<(i32, Option<PgRef<'a, sys::Expr>>, u32)>, SiftError> {
    let args = [
        root.as_ptr().cast::<PgNode>(),
        fact.as_ptr().cast::<PgNode>(),
        dim.as_ptr().cast::<PgNode>(),
        index.as_ptr().cast::<PgNode>(),
        crate::pg::node_ptr(fact_att as i64 as u64),
        crate::pg::node_ptr(dim_att as i64 as u64),
    ];
    let mut ap = operations::ApScopeExec {
        action: 6,
        mode: 7,
        scope: ops.as_ptr().cast(),
        context: args.as_ptr() as *mut _,
        ..Default::default()
    };
    operations::scope_exec(&mut ap)?;
    Ok((ap.action != 0)
        .then(|| (ap.mode as i32, unsafe { PgRef::from_raw(crate::pg::u64_ptr(ap.flags)) }, ap.count as u32)))
}
pub fn close_source(source: &SiftAggSource) -> Result<(), SiftError> {
    let mut ap = operations::ApJoinExec::default();
    host_op!(ap, join_exec, u = [15], p = [source.as_ptr().cast::<PgNode>()])
}
pub fn check_interrupts() -> Result<u64, SiftError> {
    scalar_op(operations::join_exec, &[16])?;
    Ok(0)
}
pub fn explain_filter(
    es: PgRef<'_, sys::Node>,
    stats: &sift_pg_agg_abi::agg::CSiftAggExplainStats,
) -> Result<(), SiftError> {
    let mut ap = operations::ApJoinExec::default();
    host_op!(
        ap,
        join_exec,
        u = [17],
        p = [es.as_ptr().cast::<PgNode>(), ptr::from_ref(stats).cast_mut().cast::<PgNode>()]
    )
}
pub fn custom_path(node: PgRef<'_, sys::Node>) -> Result<(u64, PgRef<'_, sys::CustomPath>), SiftError> {
    let path = node.cast::<sys::CustomPath>().ok_or_else(|| SiftError::invariant("expected a custom path"))?;
    let m = path.methods().cast_mut().cast::<PgNode>();
    let g5 = snapshot::plan_methods();
    let is_grp = m == g5.group.cast();
    let is_bagg = m == join_cb(19)?;
    let is_join = m == join_cb(17)?;
    let is_sip = m == join_cb(25)?;
    let is_tt = m == join_cb(26)? || m == join_cb(27)?;
    let ap = pg::is_aggregate(path.as_ptr().cast())?;
    Ok((
        u64::from(is_grp)
            | (u64::from(is_bagg) << 1)
            | (u64::from(is_join) << 2)
            | (u64::from(is_sip) << 3)
            | (u64::from(is_tt) << 4)
            | (u64::from(ap != 0) << 5),
        path,
    ))
}
pub fn count(a: u64) -> Result<[u64; 4], SiftError> {
    let out = [0u64; 4];
    if a == 2 {
        pg::count_join()?;
    } else {
        pg::ast_check_stack()?;
    };
    Ok(out)
}
pub fn join_fact_probe_quals(a: u64, b: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(unsafe {
        sift_agg_join_fact_probe_quals(
            PgRef::from_raw(crate::pg::node_ptr(a).cast()),
            PgRef::from_raw(crate::pg::node_ptr(b).cast()),
        )
    }
    .map(|p| p.cast::<sift_abi::PgNode>())?)
}
