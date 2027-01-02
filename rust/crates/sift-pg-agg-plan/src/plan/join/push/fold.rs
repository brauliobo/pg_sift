//! Adds the rows that the small side of a push join keeps to its groups.
use super::exec::PushState;
use crate::plan::host::join as join_host;
use crate::plan::qual::batch::qual_scankeys;
use crate::plan::scope::pg::store;
use crate::plan::scope::route_plan::sift_agg_scope_router;
use core::ptr::NonNull;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::externs::ExecIndexEvalRuntimeKeys;
use sift_pg_agg_exec::abi::win_topn::CSiftAggScanSrc;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::pg_try_call;
use sift_pg_sys::pg as sys;

pub(super) fn add_rows(
    st: &mut PushState,
    spec: &mut CSiftAggSpec,
    node: PgRef<'_, sys::Node>,
    snapshot: &sift_abi::HostSnap,
) -> Result<(), SiftError> {
    let ecxt = join_host::structs::tail::plan_state(crate::pg::planner_node(&node.as_ptr().cast()))?.3.as_ptr();
    let mut source = CSiftAggScanSrc::default();
    source.spec = spec;
    source.ops = st.ops.cast();
    source.heap = st.heap.cast();
    if spec.is_table {
        sift_pg_base::pg::mcxt::with_current(|memory| store::compile_quals(&mut source, spec, memory))?;
        store::bind_quals(&source, unsafe { PgRef::from_raw(ecxt.cast()) })?;
    } else {
        source.index = st.index.cast();
        // SAFETY: the executor owns the open index and the keys for this scan.
        unsafe {
            let (keys, nkeys, runtime, nrt) = qual_scankeys(
                crate::pg::opt_abi(Some(node)),
                PgListRef::from_raw(spec.jsonqual.cast()),
                PgRef::from_raw(st.index),
                PgListRef::from_raw(spec.indexqual.cast()),
                0,
            )?;
            if nrt > 0 {
                pg_try_call(|| ExecIndexEvalRuntimeKeys(ecxt.cast(), runtime.as_ptr().cast(), nrt))?;
            }
            source.keys = keys.as_ptr().cast();
            source.nkeys = nkeys;
            source.router = pg_try_call(|| sift_agg_scope_router(source.spec.cast()))?.cast();
        }
    }
    let group = NonNull::new(st.group.cast()).ok_or_else(|| SiftError::invariant("push join has no group"))?;
    store::scan(&source, group, snapshot, &mut st.stats)
}
