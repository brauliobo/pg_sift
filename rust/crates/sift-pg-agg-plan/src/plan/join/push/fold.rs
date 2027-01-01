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
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::pg_try_call;
use sift_pg_sys::pg as sys;

pub(super) fn add_rows(
    st: &mut PushState,
    spec: &mut CSiftAggSpec,
    node: PgRef<'_, sys::Node>,
    estate: PgRef<'_, sys::Node>,
) -> Result<(), SiftError> {
    let ecxt = join_host::structs::tail::plan_state(node.as_ptr().cast())?.3;
    let snap = join_host::structs::tail::executor(estate.as_ptr().cast(), 0)?.1;
    let mut source = CSiftAggScanSrc::default();
    source.spec = spec;
    source.ops = st.ops.cast();
    source.heap = st.heap.cast();
    if spec.is_table {
        let quals = store::compile_quals(st.ops, st.heap, spec.indexqual.cast(), spec.jsonqual.cast())?;
        store::bind_quals(st.ops, st.heap, quals, ecxt)?;
        source.quals = quals.cast();
    } else {
        source.index = st.index.cast();
        // SAFETY: the executor owns the open index and the keys for this scan.
        let (keys, nkeys, runtime, nrt) = unsafe {
            qual_scankeys(
                crate::pg::opt_abi(Some(node)),
                spec.jsonqual.cast(),
                PgRef::from_raw(st.index),
                spec.indexqual.cast(),
                0,
            )
        }?;
        if nrt > 0 {
            unsafe { pg_try_call(|| ExecIndexEvalRuntimeKeys(ecxt.cast(), runtime.cast(), nrt)) }?;
        }
        source.keys = keys.cast();
        source.nkeys = nkeys;
        source.router = unsafe { pg_try_call(|| sift_agg_scope_router(source.spec.cast())) }?.cast();
    }
    let group = NonNull::new(st.group.cast()).ok_or_else(|| SiftError::invariant("push join has no group"))?;
    let snapshot = unsafe { snap.cast::<sift_abi::HostSnap>().as_ref() }
        .ok_or_else(|| SiftError::invariant("push join has no snapshot"))?;
    store::scan(&source, group, snapshot, &mut st.stats)
}
