//! Adds the rows that the small side of a push join keeps to its groups.
use super::exec::PushState;
use crate::plan::host::client::field_pointer;
use crate::plan::host::fields::*;
use crate::plan::host::join as join_host;
use crate::plan::host::{invoke, snapshot};
use crate::plan::qual::exports::sift_agg_qual_scankeys;
use crate::plan::scope::route_plan::sift_agg_scope_router;
use core::ffi::c_int;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::externs::ExecIndexEvalRuntimeKeys;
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
    if spec.is_table {
        return add_table_rows(st, spec, ecxt, snap);
    }
    let (index_quals, json_quals) = (spec.indexqual, spec.jsonqual);
    let spec = ptr::from_mut(spec);
    let (mut keys, mut runtime_keys) = (ptr::null_mut::<PgNode>(), ptr::null_mut::<PgNode>());
    let (mut nkeys, mut nruntime): (c_int, c_int) = (0, 0);
    // SAFETY: the node, its quals and the open index are live, and the scan keys are written into locals.
    unsafe {
        pg_try_call(|| {
            sift_agg_qual_scankeys(
                node.as_ptr().cast(),
                json_quals.cast(),
                st.index.cast(),
                index_quals.cast(),
                0,
                (&raw mut keys).cast(),
                (&raw mut nkeys).cast(),
                (&raw mut runtime_keys).cast(),
                (&raw mut nruntime).cast(),
            )
        })
    }?;
    if nruntime > 0 {
        // SAFETY: the runtime keys were just built for the expression context of the node.
        unsafe { pg_try_call(|| ExecIndexEvalRuntimeKeys(ecxt.cast(), runtime_keys.cast(), nruntime)) }?;
    }
    // SAFETY: `spec` is a live aggregate plan.
    let router = unsafe { pg_try_call(|| sift_agg_scope_router(spec.cast()) as *mut PgNode) }?;
    invoke::void_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_int_ptr_ptr_ptr_ptr_ptr(
        zone_op(st.ops, FD_SIFTZONEOPS_SCAN_RUN),
        spec.cast(),
        st.group,
        st.heap,
        st.index,
        keys.cast(),
        nkeys as u64,
        snap,
        ptr::null_mut(),
        0,
        router,
        ptr::from_mut(&mut st.stats).cast(),
        ptr::null_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
    )
    .map(drop)
}

fn add_table_rows(
    st: &mut PushState,
    spec: &mut CSiftAggSpec,
    ecxt: *mut PgNode,
    snap: *mut PgNode,
) -> Result<(), SiftError> {
    let context = snapshot::planner_settings().current_context;
    let quals = invoke::ptr_ptr_ptr_ptr_ptr(
        zone_op(st.ops, FD_SIFTZONEOPS_COMPILE_QUALS),
        st.heap,
        spec.indexqual.cast(),
        spec.jsonqual.cast(),
        context.cast(),
    )?;
    invoke::void_ptr_ptr_ptr(zone_op(st.ops, FD_SIFTZONEOPS_BIND_QUALS), st.heap, quals, ecxt)?;
    invoke::void_ptr_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr(
        zone_op(st.ops, FD_SIFTZONEOPS_SCAN_TABLE),
        ptr::from_mut(spec).cast(),
        st.group,
        st.heap,
        quals,
        snap,
        ptr::null_mut(),
        0,
        ptr::from_mut(&mut st.stats).cast(),
        ptr::null_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
    )
    .map(drop)
}

fn zone_op(ops: *mut PgNode, method: u16) -> *mut PgNode {
    field_pointer(field_pointer(ops, FD_SIFTSTOREOPS_ZONE).cast_const().cast(), method)
}
