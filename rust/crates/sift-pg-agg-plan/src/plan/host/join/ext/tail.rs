use super::*;
use crate::plan::host::{operations, pg, snapshot};
use core::ffi::c_void;
use sift_abi::handles::SiftStoreOps;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::guard::call_host;
use sift_pg_base::host_result;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_sys::pg as sys;
unsafe extern "C" {
    safe fn sift_ap_small_side_visit(err: &mut SiftErrBuf) -> SiftStatus;
    fn sift_ap_join_explain(es: *mut c_void, stats: *const c_void, err: *mut SiftErrBuf) -> SiftStatus;
}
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
pub fn count_small_side_visit() -> Result<(), SiftError> {
    call_host(|err| sift_ap_small_side_visit(err))
}
pub fn explain_filter(
    es: PgRef<'_, sys::Node>,
    stats: &sift_pg_agg_abi::agg::CSiftAggExplainStats,
) -> Result<(), SiftError> {
    // SAFETY: `es` is the live state of the running EXPLAIN, and `stats` is read before the call returns.
    unsafe { host_result!(sift_ap_join_explain(es.as_ptr().cast(), ptr::from_ref(stats).cast())) }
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
    let ap = u64::from(crate::plan::pb::misc_plan::is_agg_path_rs(Some(path)));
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
