#![cfg(feature = "host-pg")]
use sift_pg_base::pg::borrow::PgRef;
pub(crate) mod parallel;
use super::*;
use crate::ile::host_spec;
use crate::pg::{NodeOpt, node_ptr, planner_list, planner_node};
use crate::plan::fields::{child, field, typed};
use crate::plan::host::inlines::{host_op, pack};
use crate::plan::host::{inspect, invoke, operations, pg, snapshot};
use crate::plan::hybrid::state::HybShell;
use crate::plan::join::pg::p_u64;
use crate::plan::s1::{RelationKind, ScanRelation};
use core::ffi::c_void;
use core::ptr;
pub use parallel::*;
use sift_abi::{PgList, PgNode};
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::pg_try_call;
use sift_pg_sys::pg as pg_type;
fn hyb_op(
    shell: HybShell<'_>,
    kind: i64,
    index: i64,
    ptrs: &[NodeOpt<'_>],
    u: &[u64],
) -> Result<operations::ApStarExec, SiftError> {
    let mut ap = operations::ApStarExec { state: shell.node().as_ptr().cast(), kind, index, ..Default::default() };
    if let Some(&p) = ptrs.first() { ap.input = p.as_ptr().cast(); }
    if let Some(&p) = ptrs.get(1) { ap.context = p.as_ptr().cast(); }
    if let Some(&p) = ptrs.get(2) { ap.output = p.as_ptr().cast(); }
    if let Some(&p) = ptrs.get(3) { ap.slot = p.as_ptr().cast(); }
    if let Some(&p) = ptrs.get(4) { ap.plan = p.as_ptr().cast(); }
    if let Some(&p) = ptrs.get(5) { ap.keys = p.as_ptr().cast(); }
    if let Some(&v) = u.first() { ap.value = v; }
    if let Some(&v) = u.get(1) { ap.flags = v; }
    if let Some(&v) = u.get(2) { ap.count = v; }
    if let Some(&v) = u.get(3) { ap.size = v; }
    if let Some(&v) = u.get(4) { ap.limit = v; }
    op_e(operations::star_exec, 4, ap)
}
pub fn store_open<'pg>(
    a0: &'pg HybShell<'_>,
    a1: u64,
    a2: u64,
) -> Result<(NodeOpt<'pg>, NodeOpt<'pg>, u64), SiftError> {
    let r = hyb_op(*a0, 2, 0, &[], &[a1, a2])?;
    let [s, i] = super::super::opt_nodes!(r.state.cast(), r.input.cast());
    Ok((s, i, r.action))
}
pub fn table_open(oid: u64) -> Result<ScanRelation, SiftError> {
    ScanRelation::open(oid, RelationKind::Table)
}
pub fn integer_value(
    a0: HybShell<'_>,
    a2: Option<PgRef<'_, PgList>>,
    a3: NodeOpt<'_>,
) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let ng = inspect::integer_value(planner_node(&a3.as_ptr().cast()));
        // SAFETY: the group keys are the leading attributes of the scan slot.
        let td = unsafe {
            pg_try_call(|| {
                sift_pg_sys::pg::tuple_desc(ng as i32, |td| {
                    let slot = child!(Some(a0.node()), ScanState, ss_scan_tuple_slot);
                    let desc = field!(slot, TupleTableSlot, tts_tuple_descriptor);
                    for att in 1..=ng as i16 {
                        sift_pg_sys::pg::TupleDescCopyEntry(td, att, desc.cast(), att);
                    }
                })
            })?
        };
        out[1] = (td) as usize as u64;
        let es = child!(Some(a0.node()), PlanState, state);
        let pl =
            typed::<pg_type::EState>(es).and_then(|estate| unsafe { PgRef::from_raw(estate.es_param_list_info()) });
        let sp = host_spec::unpack_spec(planner_list(&a2.as_ptr().cast()), pl)?.as_ptr().cast::<c_void>();
        let rs =
            u64::from(crate::plan::host::inlines::sift_agg_spec_reads_score(unsafe { PgRef::from_raw(sp.cast()) }));
        let spec = unsafe { &*sp.cast::<sift_pg_base::abi::agg_types::CSiftAggSpec>() };
        let pw = spec.par_workers;
        let ps = spec.par_strategy;
        out[2] = rs | ((ng as u32 as u64) << 32);
        out[3] = (pw as u32 as u64) | ((ps as u32 as u64) << 32);
        (sp) as usize as u64
    };
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn scan_range_quals(
    a0: HybShell<'_>,
    a1: u64,
    a2: NodeOpt<'_>,
    a3: u64,
    a4: u64,
    a5: u64,
    i2: i64,
) -> Result<(u64, u64), SiftError> {
    let r = hyb_op(
        a0,
        9,
        0,
        &[
            super::super::ast::node_u64(a1),
            a2,
            super::super::ast::node_u64(a3),
            super::super::ast::node_u64(a4),
            super::super::ast::node_u64(a5),
            super::super::ast::node_u64(i2 as u64),
        ],
        &[3],
    )?;
    Ok((r.action, r.state as usize as u64))
}
pub fn add_scan_stats(a0: HybShell<'_>, a2: u64) -> Result<(u64, u64), SiftError> {
    let r = hyb_op(a0, 10, 0, &[], &[8, 7, a2])?;
    Ok((r.action, r.value))
}
fn star_node<'pg>(sub: u64, ap: operations::ApStarExec) -> Result<NodeOpt<'pg>, SiftError> {
    Ok(unsafe { PgRef::from_raw(op_e(operations::star_exec, sub, ap)?.state.cast()) })
}
pub fn scope_catalog<'pg>(a2: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    let mut ap =
        operations::ApScopeCatalog { action: 6, kind: 5, flags: 27, object: a2.as_ptr().cast(), ..Default::default() };
    operations::scope_catalog(&mut ap)?;
    Ok(super::super::ast::node_u64(ap.action))
}
pub fn explainstate_analyze_fields(a2: NodeOpt<'_>) -> Result<u64, SiftError> {
    let es = unsafe { &*a2.as_ptr().cast::<pg_type::ExplainState>() };
    Ok(u64::from(es.analyze) | (u64::from(es.verbose) << 1))
}
pub fn index_directory(a0: HybShell<'_>, a2: u64) -> Result<(u64, u64), SiftError> {
    let r = hyb_op(a0, 10, 0, &[super::super::ast::node_u64(a2)], &[8, 5])?;
    Ok((r.state as usize as u64, r.action))
}
pub fn index_quals<'pg>(a0: &'pg HybShell<'_>, a2: u64) -> Result<NodeOpt<'pg>, SiftError> {
    Ok(super::super::opt_nodes!(hyb_op(*a0, 9, 0, &[super::super::ast::node_u64(a2)], &[2, 2, a2])?.state.cast())[0])
}
pub fn begin_hybrid(a0: HybShell<'_>, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> Result<u64, SiftError> {
    Ok(hyb_op(a0, 10, 0, &[super::super::ast::node_u64(a1)], &[5, a2, a3, a4, a5])?.state as usize as u64)
}
pub fn iter_begin<'pg>(a0: &'pg HybShell<'_>, a1: u64, a2: u64) -> Result<NodeOpt<'pg>, SiftError> {
    Ok(super::super::opt_nodes!(hyb_op(*a0, 10, 0, &[super::super::ast::node_u64(a1)], &[4, a2])?.state.cast())[0])
}
pub fn emit_chunk(a0: HybShell<'_>, a1: u64, a2: u64, a3: u64, a4: u64) -> Result<u64, SiftError> {
    Ok(hyb_op(a0, 10, a4 as i64, &[super::super::ast::node_u64(a1), super::super::ast::node_u64(a3)], &[6, a2, a3, a4])?.action)
}
pub fn bind_store_host(a0: HybShell<'_>, a2: u64, a3: u64, a4: u64) -> Result<(), SiftError> {
    hyb_op(a0, 10, 0, &[], &[8, 8, a2, a3, a4])?;
    Ok(())
}
pub fn hybrid_fields(shell: HybShell<'_>, a2: u64, a3: u64, a4: u64) -> Result<(), SiftError> {
    let snap = crate::plan::fields::field!(child!(Some(shell.node()), PlanState, state), EState, es_snapshot);
    let [heap, index] = [a2, a3].map(|rel| node_ptr(rel).cast());
    unsafe { vis_begin(shell.fields().vis.as_ptr().cast(), heap, snap.cast(), index, a4 as u32) }
}
pub fn hybrid_a_bridge(a1: NodeOpt<'_>) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let br = unsafe { crate::hooks::hybrid_a_bridge(a1.as_ptr().cast(), false, false) }?;
        let stats = invoke::live!(a1.as_ptr().cast::<crate::plan::hybrid::state::HybridRun>())
            .map(|r| r.stats)
            .unwrap_or_default();
        let st = u64::from(stats.empty) | (u64::from(stats.point) << 1);
        out[1] = st;
        (br) as usize as u64
    };
    Ok((out[0], out[1]))
}
pub fn table_quals(a0: HybShell<'_>, a2: u64) -> Result<(), SiftError> {
    hyb_op(a0, 9, 0, &[super::super::ast::node_u64(a2)], &[2, 1, a2])?;
    Ok(())
}
pub fn worker_count(a2: u64, a3: NodeOpt<'_>) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];

    let value: Result<u64, SiftError> = {
        out[1] = a3.map_or(0, |pc| unsafe { (*pc.as_ptr().cast::<pg_type::ParallelContext>()).nworkers as u64 });
        unsafe { pg_try_call(|| sift_vis_nblocks(node_ptr(a2).cast())) }.map(u64::from)
    };
    out[0] = value?;
    Ok((out[0], out[1]))
}
pub fn scan_quals(a0: HybShell<'_>, a2: NodeOpt<'_>, a3: u64) -> Result<(u64, u64), SiftError> {
    let r = hyb_op(a0, 9, 0, &[a2], &[2, 0, a3])?;
    Ok((r.action, r.state as usize as u64))
}
pub fn index_key_columns<'pg>(a2: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [a2.as_ptr()], i = [2]);
    star_node(2, ap)
}
pub fn scan_column_type(a0: HybShell<'_>, a2: u64) -> Result<u64, SiftError> {
    let ap = operations::ApStarExec {
        state: a0.node().as_ptr().cast(),
        value: 8,
        flags: 10,
        count: 10,
        kind: 10,
        ..Default::default()
    };
    let hs = op_e(operations::star_exec, 4, ap)?.state;
    let sa = pg::slot_info(hs.cast(), 0)?;
    let tuple_attr = inspect::tuple_attr(unsafe { sift_pg_base::pg::planner::live(sa.desc)? }, a2 as i64 - 1);
    Ok(tuple_attr.ty)
}
pub fn fetch_visible(a0: HybShell<'_>, a1: u64) -> Result<(u64, u64), SiftError> {
    let r = hyb_op(a0, 10, 0, &[], &[8, 9, a1, 0])?;
    Ok((r.action, r.value))
}
pub fn numeric_key(a3: u64, a4: u64) -> Result<u64, SiftError> {
    let ap = pg::numeric_key(a3, 1, a4 as i64)?;
    Ok(ap.key)
}
pub fn float4(a2: u64, a3: u64, f: &mut [f64; 4]) -> Result<(), SiftError> {
    match a2 {
        0 => {
            let ap = pg::float4(f[0])?;
            Ok::<_, SiftError>(ap)
        }
        1 => {
            let ap = pg::widen(a3)?;
            f[0] = ap;
            Ok(0)
        }
        2 => {
            let ap = pg::numeric_key(a3, 1, 0)?;
            Ok(ap.key)
        }
        _ => {
            f[0] = f64::from_bits(a3);
            Ok(0)
        }
    }?;
    Ok(())
}
pub fn index_scan_keys<'pg>(
    a0: HybShell<'_>,
    a2: u64,
    a3: NodeOpt<'pg>,
    a4: u64,
) -> Result<(NodeOpt<'pg>, NodeOpt<'pg>), SiftError> {
    let r = hyb_op(a0, 8, 0, &[a3, a3], &[0, a2, a4])?;
    let [s, i] = super::super::opt_nodes!(r.state.cast(), r.input.cast());
    Ok((s, i))
}
pub fn array_query_step(
    a0: HybShell<'_>,
    a2: NodeOpt<'_>,
    a3: NodeOpt<'_>,
    a4: NodeOpt<'_>,
    a5: NodeOpt<'_>,
) -> Result<(u64, u64), SiftError> {
    let a4p = a4.as_ptr() as usize as u64;
    let r = hyb_op(a0, 8, 0, &[a2, a3, a4, a5], &[1, a4p, a4p])?;
    Ok((r.action, r.value))
}
pub fn array_query_finish(
    a0: HybShell<'_>,
    a2: NodeOpt<'_>,
    a3: NodeOpt<'_>,
    a4: u64,
    a5: NodeOpt<'_>,
) -> Result<(u64, u64, u64), SiftError> {
    let r = hyb_op(a0, 8, 0, &[a2, a3, a5, a5], &[2, a4, a4])?;
    Ok((r.action, r.value, r.flags))
}
pub fn add_array_query(a0: HybShell<'_>, a1: u64, a2: u64, a3: NodeOpt<'_>, a4: NodeOpt<'_>) -> Result<(), SiftError> {
    hyb_op(a0, 7, 0, &[a3, a4], &[a1, a2])?;
    Ok(())
}
pub fn index_open(oid: u64) -> Result<ScanRelation, SiftError> {
    ScanRelation::open(oid, RelationKind::Index)
}
pub fn begin_contexts<'pg>(
    a0: &'pg HybShell<'_>,
    a1: NodeOpt<'_>,
    a2: NodeOpt<'_>,
) -> Result<(NodeOpt<'pg>, NodeOpt<'pg>, NodeOpt<'pg>, NodeOpt<'pg>), SiftError> {
    let r = hyb_op(*a0, 3, 0, &[a1, a2], &[])?;
    let [s, i, c, o] = super::super::opt_nodes!(r.state.cast(), r.input.cast(), r.context.cast(), r.output.cast());
    Ok((s, i, c, o))
}
pub fn scan_catalog(a2: NodeOpt<'_>) -> Result<u64, SiftError> {
    let mut ap = operations::ApScopeCatalog::default();
    host_op!(ap, scope_catalog, p = [a2.as_ptr()], i = [1], u = [1])?;
    let relation = a2.as_ptr().cast::<pg_type::RelationData>();
    Ok(unsafe { (*(*relation).rd_index).indnatts as u64 })
}
pub fn column_definition(a0: HybShell<'_>, a1: NodeOpt<'_>, a2: u64, a3: u64) -> Result<(u64, u64), SiftError> {
    let r = hyb_op(a0, 6, 0, &[a1], &[a2, a3])?;
    Ok((r.action, r.value))
}
pub fn init_scan_keys(a0: HybShell<'_>, a1: NodeOpt<'_>, a2: NodeOpt<'_>) -> Result<(u64, u64, u64, u64), SiftError> {
    let r = hyb_op(a0, 4, 0, &[a1, a2], &[])?;
    Ok((r.state as usize as u64, r.input as usize as u64, r.action, r.value))
}
pub fn scan_key_info(
    a0: HybShell<'_>,
    a1: u64,
    a2: u64,
    a3: NodeOpt<'_>,
    a4: u64,
) -> Result<(u64, u64, u64), SiftError> {
    let r = hyb_op(a0, 5, 0, &[super::super::ast::node_u64(a1), a3], &[a2, 0, a4])?;
    Ok((r.action, r.value, r.flags))
}
pub fn copy_scan_key(a0: HybShell<'_>, a2: NodeOpt<'_>, a3: u64, a4: u64, a5: u64) -> Result<(), SiftError> {
    hyb_op(a0, 10, 0, &[a2, super::super::ast::node_u64(a4)], &[8, 10, 8, a3, a5])?;
    Ok(())
}
pub fn begin_or_rows<'pg>(a0: &'pg HybShell<'_>) -> Result<(NodeOpt<'pg>, NodeOpt<'pg>), SiftError> {
    let sl = child!(Some(a0.node()), ScanState, ss_scan_tuple_slot).as_ptr();
    let sa = pg::slot_info(sl, 0)?;
    let ms = pg::single_slot(sa.desc, 1)?;
    let st = hyb_op(*a0, 10, 0, &[], &[8, 10, 2])?.state;
    let [a, b] = super::super::opt_nodes!(st.cast(), ms.cast());
    Ok((a, b))
}
pub fn set_output_tid(a0: HybShell<'_>, a2: u64) -> Result<(), SiftError> {
    hyb_op(a0, 10, 0, &[], &[8, 9, a2, 2])?;
    Ok(())
}
pub fn view_value_datum(
    a0: HybShell<'_>,
    a2: NodeOpt<'_>,
    a3: u64,
    a4: u64,
    i2: i64,
) -> Result<(u64, u64, u64), SiftError> {
    let r = hyb_op(a0, 10, i2, &[a2], &[0, a3, a4])?;
    Ok((r.action, r.value, r.flags))
}
pub fn block_all_visible(a0: HybShell<'_>, a2: NodeOpt<'_>, a3: u64) -> Result<u64, SiftError> {
    Ok(hyb_op(a0, 10, 0, &[a2], &[8, 10, 0, a3])?.action)
}
pub fn shell_pointers<'pg>(a0: &'pg HybShell<'_>, a1: NodeOpt<'_>) -> Result<NodeOpt<'pg>, SiftError> {
    Ok(super::super::opt_nodes!(hyb_op(*a0, 0, 0, &[a1], &[])?.state.cast())[0])
}
pub type StateDrop = unsafe extern "C" fn(*mut c_void);
pub fn attach_state(
    a0: HybShell<'_>,
    a1: NodeOpt<'_>,
    a2: NodeOpt<'_>,
    drop_state: Option<StateDrop>,
) -> Result<(), SiftError> {
    let drop_node = super::super::opt_nodes!(drop_state.map_or(ptr::null_mut(), |drop| drop as *mut PgNode))[0];
    hyb_op(a0, 1, 0, &[a1, a2, drop_node], &[])?;
    Ok(())
}
pub fn plan_docs(a2: NodeOpt<'_>, f: &mut [f64; 4]) -> Result<(), SiftError> {
    f[0] = invoke::caught!(sift_plan_docs, a2.as_ptr().cast())?;
    f[1] = invoke::caught!(sift_plan_est_postings, a2.as_ptr().cast())?;
    Ok(())
}
pub fn scan_store_quals(a0: HybShell<'_>, a4: u64) -> Result<(), SiftError> {
    let mut ap = operations::ApStarExec {
        state: a0.node().as_ptr().cast(),
        input: ptr::null_mut(),
        context: ptr::null_mut(),
        output: p_u64::<PgNode>(a4).cast(),
        slot: ptr::null_mut(),
        value: 7,
        flags: 7,
        ..Default::default()
    };
    pack!(ap, u[3] = [a4], i = [10]);
    op_e(operations::star_exec, 4, ap)?;

    Ok(())
}
fn shell_operation(
    shell: HybShell<'_>,
    second: NodeOpt<'_>,
    third: NodeOpt<'_>,
    action: u64,
) -> Result<operations::ApStarExec, SiftError> {
    hyb_op(shell, 10, 0, &[second, third], &[7, action])
}
pub fn lock_relation_predicate(a0: HybShell<'_>, a2: NodeOpt<'_>) -> Result<(), SiftError> {
    hyb_op(a0, 10, 0, &[a2], &[8, 10, 7])?;
    Ok(())
}
pub fn index_state_open<'pg>(
    a0: HybShell<'_>,
    a1: NodeOpt<'_>,
    a2: NodeOpt<'pg>,
    a3: u64,
    a4: NodeOpt<'_>,
) -> Result<NodeOpt<'pg>, SiftError> {
    Ok(super::super::opt_nodes!(hyb_op(a0, 10, 0, &[a1, a2, a4], &[2, a3])?.state.cast())[0])
}
pub fn end_visibility(shell: HybShell<'_>) -> Result<(), SiftError> {
    unsafe { vis_end(shell.fields().vis.as_ptr().cast()) }
}
pub fn release_visibility_buffer(a0: HybShell<'_>) -> Result<(), SiftError> {
    hyb_op(a0, 10, 0, &[], &[8, 10, 1])?;
    Ok(())
}
pub fn bound_selectivity(
    a0: HybShell<'_>,
    a1: NodeOpt<'_>,
    a2: NodeOpt<'_>,
    f: &mut [f64; 4],
) -> Result<(), SiftError> {
    f[0] = hyb_op(a0, 9, 0, &[a1, a2], &[0])?.rows;
    Ok(())
}
pub fn recheck_row(a0: HybShell<'_>, a1: NodeOpt<'_>, a2: u64, a3: u64, a4: u64) -> Result<u64, SiftError> {
    Ok(hyb_op(a0, 10, 0, &[a1, super::super::ast::node_u64(a2), super::super::ast::node_u64(a3)], &[1, a4, a3])?.action)
}
pub fn deparse_pushed_quals<'pg>(a0: NodeOpt<'pg>, a3: u64, a4: u64, a5: u64) -> Result<NodeOpt<'pg>, SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [(a0.as_ptr()) as usize as u64, a3, a4, a5].map(p_u64::<c_void>), u[1] = [8, 10, 9], i = [10]);
    star_node(4, ap)
}
pub fn scan_store(
    a0: HybShell<'_>,
    a1: NodeOpt<'_>,
    a2: NodeOpt<'_>,
    a4: u64,
    a5: NodeOpt<'_>,
) -> Result<(), SiftError> {
    let mut ap = operations::ApStarExec {
        state: a0.node().as_ptr().cast(),
        input: a1.as_ptr().cast(),
        context: a2.as_ptr().cast(),
        output: p_u64::<PgNode>(a4).cast(),
        slot: a5.as_ptr().cast(),
        value: 7,
        flags: 5,
        ..Default::default()
    };
    pack!(ap, u[3] = [a4], i = [10]);
    op_e(operations::star_exec, 4, ap)?;

    Ok(())
}
pub fn iter_next(a2: u64, a3: u64) -> Result<u64, SiftError> {
    Ok(u64::from(invoke::caught!(sift_iter_next, node_ptr(a2).cast(), node_ptr(a3).cast(),)?))
}
pub fn plan_dir_version(a2: u64) -> Result<u64, SiftError> {
    Ok(u64::from(invoke::caught!(sift_plan_dir_version, node_ptr(a2).cast())?))
}
pub fn ctype_is_c(a2: u64) -> Result<u64, SiftError> {
    Ok(u64::from(!crate::plan::host::inlines::sift_ctype_is_c(a2)?))
}
pub fn par_estimate(a2: u64) -> Result<u64, SiftError> {
    Ok(sift_par_estimate(a2 as i32) as u64)
}
pub fn custom_rescan(a0: HybShell<'_>) -> Result<(), SiftError> {
    pg::custom_rescan(Some(a0.node()))?;
    Ok(())
}
pub fn table_close(a1: NodeOpt<'_>) -> Result<(), SiftError> {
    pg::table_close(a1.as_ptr(), sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    Ok(())
}
pub fn iter_end(a2: NodeOpt<'_>) -> Result<(), SiftError> {
    invoke::caught!(sift_iter_end, a2.as_ptr().cast())?;
    Ok(())
}
pub fn accepts_key(trusted: sift_pg_agg_exec::abi::spec::HybridTrusted, arg: NodeOpt<'_>) -> Result<u64, SiftError> {
    let Some(trusted) = trusted else { return Ok(1) };
    Ok(u64::from(invoke::caught!(trusted, arg.as_ptr().cast())?))
}
pub fn col_rel<'pg>(a2: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    Ok(unsafe {
        let col =
            pg_try_call(|| sift_col_rel(a2.as_ptr().cast()))?.cast::<sift_pg_col::am::index_options::CSiftColRel>();
        PgRef::from_raw((*col).first.cast())
    })
}
pub fn runtime_keys(a2: NodeOpt<'_>, a3: u64, a4: u64) -> Result<(), SiftError> {
    pg::runtime_keys(a2.as_ptr(), p_u64::<PgNode>(a3).cast(), a4 as i64)?;
    Ok(())
}
pub fn float4_datum(f: &mut [f64; 4]) -> Result<u64, SiftError> {
    pg::float4(f[0])
}
pub fn hybrid_run_stats(run: NodeOpt<'_>) -> sift_plan_ir::hybrid_state_abi_types::CSiftHybridStats {
    invoke::live!(run.as_ptr().cast::<crate::plan::hybrid::state::HybridRun>()).map(|r| r.stats).unwrap_or_default()
}
pub fn explain_text(a0: NodeOpt<'_>, a3: NodeOpt<'_>, a4: NodeOpt<'_>) -> Result<(), SiftError> {
    pg::explain_text(a0.as_ptr(), a3.as_ptr(), a4.as_ptr())?;
    Ok(())
}
pub fn index_close(a1: u64) -> Result<(), SiftError> {
    pg::index_close(p_u64::<PgNode>(a1).cast(), sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    Ok(())
}
pub fn table_has_predicates(a0: HybShell<'_>, a1: NodeOpt<'_>, a2: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(shell_operation(a0, a1, a2, 6)?.action)
}
pub fn survey_rows(a0: HybShell<'_>, a1: NodeOpt<'_>, a2: NodeOpt<'_>, f: &mut [f64; 4]) -> Result<(), SiftError> {
    f[0] = shell_operation(a0, a1, a2, 4)?.rows;
    Ok(())
}
