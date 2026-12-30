#![cfg(feature = "host-pg")]
use super::u2p;
use crate::plan::host::client::{fd_get, fd_set};
use crate::plan::host::client::{fd_ptr, fd_set_ptr};
use crate::plan::host::fields::*;
use crate::plan::host::inlines::host_op;
use crate::plan::host::{pg, snapshot};
use core::ptr;
use sift_host::SiftError;
#[derive(Clone, Copy, Debug)]
#[repr(u64)]
pub enum HostOperation {
    Group = 3,
    Fold = 4,
    Cache = 5,
    Store = 6,
    Scope = 7,
}
fn padded<const N: usize>(values: [u64; N]) -> [u64; 16] {
    let mut args = [0; 16];
    args[..N].copy_from_slice(&values);
    args
}
pub fn host_pointer_operation<const N: usize>(
    operation: HostOperation,
    target: *const sift_abi::PgNode,
    action: u64,
    args: [*mut sift_abi::PgNode; N],
) -> Result<[u64; 4], SiftError> {
    host_operation(
        operation,
        target,
        action,
        args.map(crate::plan::join::pg::u64_pm),
    )
}
pub fn host_operation<const N: usize>(
    operation: HostOperation,
    target: *const sift_abi::PgNode,
    action: u64,
    values: [u64; N],
) -> Result<[u64; 4], SiftError> {
    let mut args = padded(values);
    let mut ap = crate::plan::host::operations::ApScopeExec {
        action: operation as u64,
        ..Default::default()
    };
    host_op!(
        ap,
        scope_exec,
        u[1] = [action],
        p = [target.cast_mut(), u2p(action), args.as_mut_ptr().cast()]
    )?;
    Ok([ap.action, ap.mode, ap.flags, ap.count])
}
fn explain<const N: usize>(
    state: *mut sift_abi::PgNode,
    is_union: bool,
    values: [u64; N],
) -> Result<(), SiftError> {
    let mut args = padded(values);
    let mut ap = crate::plan::host::operations::ApScopeExec::default();
    host_op!(
        ap,
        scope_exec,
        u = [0, u64::from(is_union)],
        p = [state, ptr::null_mut(), args.as_mut_ptr().cast()]
    )
}
fn union_memo<const N: usize>(
    memo: *mut sift_abi::PgNode,
    action: u64,
    values: [u64; N],
) -> Result<crate::plan::host::operations::ApScopeExec, SiftError> {
    let mut args = padded(values);
    let mut ap = crate::plan::host::operations::ApScopeExec {
        kind: memo as usize as i64,
        ..Default::default()
    };
    host_op!(
        ap,
        scope_exec,
        u = [2, action],
        p = [memo, ptr::null_mut(), args.as_mut_ptr().cast()]
    )?;
    Ok(ap)
}
pub fn eval_switch(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
) -> Result<(u64, u64, u64), SiftError> {
    let v = pg::eval_switch(a, b)?;
    Ok((v.value, v.is_null, v.ty))
}
pub fn route_callback(a: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    let ap = pg::route_callback()?;
    let cb = ap;
    pg::on_reset(a, cb, a)?;
    Ok(())
}
pub fn planstate_ps_exprcontext_fields(
    a: *mut sift_abi::PgNode,
) -> Result<
    (
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
    ),
    SiftError,
> {
    let ec = fd_ptr(a, FD_PLANSTATE_PS_EXPRCONTEXT);
    let st = fd_ptr(a, FD_PLANSTATE_STATE);
    let sn = fd_ptr(st, FD_ESTATE_ES_SNAPSHOT);
    let qc = fd_ptr(st, FD_ESTATE_ES_QUERY_CXT);
    Ok((ec, sn, qc))
}
pub fn exec_ap_scope_exec_2_24(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value1: u64,
    value2: u64,
    value3: u64,
    value4: u64,
    value5: u64,
    value6: u64,
    value7: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeExec::default();

    let mut args = [
        2,
        value1,
        value2,
        value3,
        value4,
        value5,
        value6,
        (value7) as usize as u64,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    ];
    {
        host_op!(
            ap,
            scope_exec,
            u = [1],
            p = [a, b, args.as_mut_ptr().cast()]
        )?;
        Ok(ap.action)
    }
}
pub fn exec_ap_scope_exec_1_24(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value1: u64,
    value2: u64,
    value3: u64,
    value7: *mut sift_abi::PgNode,
) -> Result<(*mut sift_abi::PgNode, *mut sift_abi::PgNode), SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeExec::default();

    let mut args = [
        1,
        value1,
        value2,
        value3,
        0,
        0,
        0,
        (value7) as usize as u64,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    ];
    host_op!(
        ap,
        scope_exec,
        u = [1],
        p = [a, b, args.as_mut_ptr().cast()]
    )?;
    Ok((ap.scope.cast(), ap.state.cast()))
}
pub fn exec_ap_scope_exec_0_24(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value7: u64,
) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeExec::default();

    let mut args = [0, 0, 0, 0, 0, 0, 0, value7, 0, 0, 0, 0, 0, 0, 0, 0];
    {
        host_op!(
            ap,
            scope_exec,
            u = [1],
            p = [a, b, args.as_mut_ptr().cast()]
        )?;
        Ok(ap.action)
    }
}
pub fn slot_attr(a: *mut sift_abi::PgNode, value0: u64) -> Result<(u64, u64), SiftError> {
    let ap = pg::slot_attr(a, value0 as i64)?;
    Ok((ap.value, ap.is_null))
}
pub fn planner_limits() -> Result<(u64, u64, u64, u64), SiftError> {
    let settings = snapshot::planner_settings();
    let fl = settings.flags;
    let pg_ver = settings.version & 0xFFFF_FFFF;
    let wm = settings.work_mem as u64;
    let mpw = settings.max_workers as u64;
    let g2 = snapshot::plan_limits();
    let rme = g2.memo_entries;
    let g3 = snapshot::planner_constants();
    let juo = g3.encoding & 0xFFFF;
    let bits = ((fl >> 2) & 1)
        | ((fl & 1) << 1)
        | (((fl >> 6) & 1) << 2)
        | (((fl >> 1) & 1) << 3)
        | (((fl >> 3) & 1) << 4)
        | (((fl >> 4) & 1) << 5)
        | (((fl >> 5) & 1) << 6)
        | (((fl >> 7) & 1) << 7)
        | (u64::from(pg_ver >= 190_000) << 8)
        | (juo << 16);
    Ok((bits, wm, mpw, rme))
}
pub fn scan_costs() -> Result<(u64, u64, u64, u64), SiftError> {
    let settings = snapshot::planner_settings();
    Ok((
        settings.operator_cost.to_bits(),
        settings.tuple_cost.to_bits(),
        settings.index_cost.to_bits(),
        settings.seq_cost.to_bits(),
    ))
}
pub fn setup_costs() -> Result<(u64, u64, u64, u64), SiftError> {
    let settings = snapshot::planner_settings();
    let rpc = settings.random_cost.to_bits();
    let psc = settings.setup_cost.to_bits();
    let csb = settings.cache_bytes;
    let g2 = snapshot::plan_limits();
    Ok((rpc, psc, g2.scope_members, csb))
}
pub fn current_context() -> Result<*mut sift_abi::PgNode, SiftError> {
    let settings = snapshot::planner_settings();
    Ok(settings.current_context.cast())
}
pub fn allocate(
    context: *mut sift_abi::PgNode,
    bytes: u64,
    zero: bool,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    if zero {
        pg::context_zero(context, bytes)
    } else {
        pg::context_alloc(context, bytes)
    }
}
pub fn clear_spec_relation(a: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    fd_set(a, FD_SIFTAGGSPEC_RELID, 0);
    fd_set(a, FD_SIFTAGGSPEC_IS_TABLE, 0);
    Ok(())
}
pub fn spec_unnest(a: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let ext = fd_ptr(a, FD_SIFTAGGSPEC_EXT);
    Ok(fd_get(ext, FD_SIFTAGGEXT_UNNEST))
}
pub fn parameters(a: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let st = fd_ptr(a, FD_PLANSTATE_STATE);
    Ok(fd_get(st, FD_ESTATE_ES_PARAM_LIST_INFO))
}
pub fn plan_state(
    a: *mut sift_abi::PgNode,
) -> Result<
    (
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
    ),
    SiftError,
> {
    let ec = fd_ptr(a, FD_PLANSTATE_PS_EXPRCONTEXT);
    let st = fd_ptr(a, FD_PLANSTATE_STATE);
    let pl = fd_ptr(a, FD_PLANSTATE_PLAN);
    let sn = fd_ptr(st, FD_ESTATE_ES_SNAPSHOT);
    let qc = fd_ptr(st, FD_ESTATE_ES_QUERY_CXT);
    Ok((ec, sn, qc, pl))
}
pub fn evaluate(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
) -> Result<(u64, u64, u64), SiftError> {
    let v = pg::eval_switch(a, b)?;
    Ok((v.value, v.is_null, v.ty))
}
pub fn scan_state(
    a: *mut sift_abi::PgNode,
) -> Result<
    (
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
    ),
    SiftError,
> {
    let cps = fd_ptr(a, FD_CUSTOMSCANSTATE_CUSTOM_PS);
    let pi = fd_ptr(a, FD_PLANSTATE_PS_PROJINFO);
    let ec = fd_ptr(a, FD_PLANSTATE_PS_EXPRCONTEXT);
    let pt = fd_ptr(ec, FD_EXPRCONTEXT_ECXT_PER_TUPLE_MEMORY);
    let sl = fd_ptr(a, FD_SCANSTATE_SS_SCANTUPLESLOT);
    Ok((sl, cps, pi, pt))
}
pub fn slot_desc(a: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut out = ptr::null_mut::<sift_abi::PgNode>();

    if !a.is_null() {
        let ap = pg::slot_info(a, 0)?;
        out = ap.desc.cast();
    }
    Ok(out.cast())
}
pub fn slot_cells(a: *mut sift_abi::PgNode) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    if a.is_null() {
        out[0] = 1;
    } else {
        let ap = pg::slot_info(a, 0)?;
        out = [
            ap.is_null,
            ap.natts,
            (ap.values) as usize as u64,
            (ap.nulls) as usize as u64,
        ];
    }
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn publish_union_memo(
    a: *mut sift_abi::PgNode,
    value0: u64,
    value1: u64,
    value2: u64,
    value3: *mut sift_abi::PgNode,
) -> Result<(u64, u64), SiftError> {
    let ap = union_memo(a, 2, [value0, value1, value2, value3 as usize as u64])?;
    Ok(((ap.scope) as usize as u64, ap.action))
}
pub fn open_union_memo(
    a: *mut sift_abi::PgNode,
) -> Result<(*mut sift_abi::PgNode, *mut sift_abi::PgNode), SiftError> {
    let ap = union_memo(a, 4, [])?;
    Ok((ap.scope.cast(), ap.state.cast()))
}
pub fn set_child_state(a: *mut sift_abi::PgNode, value1: u64) -> Result<(), SiftError> {
    fd_set_ptr(a, FD_CUSTOMSCANSTATE_CUSTOM_PS, 0 as *mut sift_abi::PgNode);
    if value1 != 0 {
        fd_set(a, FD_PLANSTATE_LEFTTREE, value1);
    }
    Ok(())
}
pub fn result_count(
    a: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    let mut out = [0u64; 4];

    if !a.is_null() {
        let ap = pg::slot_info(a, 0)?;
        out[0] = (ap.desc) as usize as u64;
    }
    if !value0.is_null() {
        let ap = pg::result_count(value0)?;
        out[1] = ap;
    }
    Ok(out[1])
}
pub fn set_expression_tuples(
    a: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    fd_set_ptr(a, FD_EXPRCONTEXT_ECXT_SCANTUPLE, value0);
    fd_set_ptr(a, FD_EXPRCONTEXT_ECXT_OUTERTUPLE, value1);
    Ok(())
}
pub fn set_aggspec_relid(a: *mut sift_abi::PgNode, value1: u64) -> Result<(), SiftError> {
    fd_set(a, FD_SIFTAGGSPEC_RELID, value1);
    Ok(())
}
pub fn pgstat_count_index_scan(a: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    crate::plan::host::inlines::pgstat_count_index_scan(a)?;
    Ok(())
}
pub fn init_expr(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::init_expr(a, b)
}
pub fn explainstate_analyze(a: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(fd_get(a, FD_EXPLAINSTATE_ANALYZE))
}
pub fn explain_text(
    a: *mut sift_abi::PgNode,
    value0: *const sift_abi::PgNode,
    value1: *const sift_abi::PgNode,
) -> Result<(), SiftError> {
    pg::explain_text(a, value0.cast_mut(), value1.cast_mut())?;
    Ok(())
}
pub fn explain_integer(
    a: *mut sift_abi::PgNode,
    value0: *const sift_abi::PgNode,
    value1: u64,
) -> Result<(), SiftError> {
    pg::explain_integer(a, value0.cast_mut(), value1 as i64)?;
    Ok(())
}
pub fn init_qual(a: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::init_qual(a, ptr::null_mut())
}
pub fn exec_qual(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    pg::exec_qual(a, b, value0)
}
pub fn create_context(
    a: *mut sift_abi::PgNode,
    value0: *const sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::create_context(a, value0.cast_mut())
}
pub fn delete_context(a: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    pg::delete_context(a)?;
    Ok(())
}
pub fn spec_index_qual(a: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(fd_ptr(a, FD_SIFTAGGSPEC_INDEXQUAL))
}
pub fn init_node(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: u64,
) -> Result<u64, SiftError> {
    Ok((pg::init_node(a, b, value0 as i64)?) as usize as u64)
}
pub fn set_child_states(
    a: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    fd_set_ptr(a, FD_CUSTOMSCANSTATE_CUSTOM_PS, value0);
    Ok(())
}
pub fn init_expression(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok((pg::init_expr(a, b)?) as usize as u64)
}
pub fn own(
    a: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    pg::own(a, value0, value1)?;
    Ok(())
}
pub fn scope_shell(
    a: *mut sift_abi::PgNode,
    value0: u64,
    value1: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::scope_shell(a, value1, i64::from(value0 != 0))
}
pub fn huge_zero(
    a: *mut sift_abi::PgNode,
    value0: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::huge_zero(a, value0)
}
pub fn set_aggspec_scope_weights(
    a: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    fd_set_ptr(a, FD_SIFTAGGSPEC_SCOPE_WEIGHTS, value1);
    Ok(())
}
pub fn context_alloc(
    a: *mut sift_abi::PgNode,
    value0: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::context_alloc(a, value0)
}
pub fn context_zero(
    a: *mut sift_abi::PgNode,
    value0: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::context_zero(a, value0)
}
pub fn runtime_keys(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: u64,
) -> Result<(), SiftError> {
    pg::runtime_keys(a, b, value0 as i64)?;
    Ok(())
}
pub fn clear_tuple(a: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    pg::clear_tuple(a)?;
    Ok(())
}
pub fn store_virtual(a: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::store_virtual(a)
}
pub fn end_node(a: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    pg::end_node(a)?;
    Ok(())
}
pub fn explain_label(
    a: *mut sift_abi::PgNode,
    value0: *const sift_abi::PgNode,
    value1: *const sift_abi::PgNode,
) -> Result<(), SiftError> {
    pg::explain_text(a, value0.cast_mut(), value1.cast_mut())?;
    Ok(())
}
pub fn explain_count(
    a: *mut sift_abi::PgNode,
    value0: *const sift_abi::PgNode,
    value1: u64,
) -> Result<(), SiftError> {
    pg::explain_integer(a, value0.cast_mut(), value1 as i64)?;
    Ok(())
}
pub fn explain_scan(
    a: *mut sift_abi::PgNode,
    value0: u64,
    value1: *mut sift_abi::PgNode,
    value2: u64,
    value3: u64,
    value4: *mut sift_abi::PgNode,
    value5: *mut sift_abi::PgNode,
    value6: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    explain(
        a,
        false,
        [
            value0,
            value1 as usize as u64,
            value2,
            value3,
            value4 as usize as u64,
            value5 as usize as u64,
            value6 as usize as u64,
        ],
    )
}
pub fn explain_union(
    a: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
    value1: u64,
    value2: *mut sift_abi::PgNode,
    value3: u64,
) -> Result<(), SiftError> {
    explain(
        a,
        true,
        [
            value0 as usize as u64,
            value1,
            value2 as usize as u64,
            value3,
        ],
    )
}
pub fn custom_rescan(a: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    pg::custom_rescan(a)?;
    Ok(())
}
pub fn union_member_memo(a: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(union_memo(a, 0, [])?.scope.cast())
}
pub fn union_memo_changed(
    a: *mut sift_abi::PgNode,
    value0: u64,
    value1: u64,
    value2: *mut sift_abi::PgNode,
    value3: *mut sift_abi::PgNode,
    value4: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(union_memo(
        a,
        1,
        [
            value0,
            value1,
            value2 as usize as u64,
            value3 as usize as u64,
            value4 as usize as u64,
        ],
    )?
    .action)
}
pub fn release_union_memo(
    a: *mut sift_abi::PgNode,
    value0: u64,
    value1: u64,
    value2: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(union_memo(a, 3, [value0, value1, value2 as usize as u64])?.action)
}
pub fn shared_shell(
    a: *mut sift_abi::PgNode,
    value0: u64,
    value1: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::scope_shell(a, value1, i64::from(value0 != 0))
}
pub fn next_slot(a: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::proc_node(a)?.slot)
}
pub fn deform_slot(a: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    pg::slot_info(a, 1)?;
    Ok(())
}
pub fn copy_slot(a: *mut sift_abi::PgNode, value0: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    (pg::copy_slot(a, value0)?);
    Ok(())
}
pub fn project(a: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::project(a)
}
pub fn rescan(a: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    pg::rescan(a)?;
    Ok(())
}
