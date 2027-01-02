use super::*;
use crate::pg::{NodeOpt, node_ptr, opt_abi};
use crate::plan::fields::{Child, child, field, required, typed, write_fields};
use crate::plan::host::exec::leaf::lazy;
use crate::plan::host::inlines::pack;
use crate::plan::host::{inspect, operations, pg, snapshot};
use crate::plan::s1::{RelationKind, ScanRelation};
use crate::plan::star::run::CSiftAggStarRun;
use core::ffi::c_void;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_sys::pg as pg_type;
pub fn index_open(a0: u64) -> Result<(ScanRelation, bool), SiftError> {
    let ix = ScanRelation::open(a0, RelationKind::Index)?;
    let args = operations::ApStarExec { state: ix.node().as_ptr().cast(), kind: 2, ..Default::default() };
    Ok((ix, op_e(operations::star_exec, 2, args)?.flags != 0))
}
pub fn relation_info(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    let relation_info = inspect::relation_info(unsafe { sift_pg_base::pg::planner::live(a0.as_ptr())? });
    Ok(relation_info.oid)
}
pub fn store_ops_for_oid(a0: u64, a1: u64) -> Result<(u64, u64), SiftError> {
    let ops = crate::hooks::store_ops_for_oid(a0 as u32, a1 != 0)?.cast::<PgNode>();
    if ops.is_null() {
        return Ok((0, 0));
    }
    let nm = unsafe { (*ops.cast::<sift_pg_agg_exec::abi::win_topn::CSiftStoreOps>()).name };
    Ok((1, u64::from(!nm.is_null() && unsafe { CStr::from_ptr(nm.cast()) }.to_bytes() == b"f1")))
}
pub fn planstate_plan_fields(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(child!(child!(a0, PlanState, plan), Plan, qual).as_ptr() as u64)
}
pub fn bitmap_node_info(a0: NodeOpt<'_>) -> Result<(u64, u64, u64), SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [a0.as_ptr()], i = [1]);
    let r = op_e(operations::star_exec, 2, ap)?;
    Ok((r.action, (r.state) as usize as u64, r.value))
}
pub fn tuple_attr(
    input: &mut crate::plan::expr::lower::CSiftAggInput,
    a1: NodeOpt<'_>,
    i1: i64,
) -> Result<u64, SiftError> {
    let tuple_attr = inspect::tuple_attr(unsafe { sift_pg_base::pg::planner::live(a1.as_ptr())? }, i1 - 1);
    let v = pg::make_var(1, i1, tuple_attr.ty, tuple_attr.typmod as i64, tuple_attr.collation, 0)?;
    unsafe { sift_pg_base::pg::pg_try_call(|| sift_agg_input_add_value(input, v.cast())) }.map(|v| v as u64)
}
pub fn table_open<'pg>(
    a0: u64,
    a1: u64,
    a2: NodeOpt<'pg>,
    a3: NodeOpt<'_>,
    a4: NodeOpt<'_>,
) -> Result<(ScanRelation, NodeOpt<'pg>), SiftError> {
    let relation = ScanRelation::open(a0, if a1 != 0 { RelationKind::Table } else { RelationKind::Index })?;
    let snap = crate::plan::fields::required::<pg_type::EState>(a2)?.es_snapshot();
    unsafe { source_enter_impl(&*relation.node().as_ptr().cast(), a1 != 0, &*snap.cast())? };
    let reader = unsafe {
        opt_abi(rel_open_impl(
            sift_pg_base::pg::planner::live(a2.as_ptr())?,
            &*a3.as_ptr().cast(),
            PgRef::from_raw(a4.as_ptr().cast()),
            false,
        )?)
    };
    Ok((relation, reader))
}
pub fn heap_scan_parts<'pg>(a0: NodeOpt<'pg>) -> Result<(u64, NodeOpt<'pg>, NodeOpt<'pg>, NodeOpt<'pg>), SiftError> {
    let r = scan_state(a0, 0)?;
    Ok(unsafe {
        (r.action, PgRef::from_raw(r.state.cast()), PgRef::from_raw(r.input.cast()), PgRef::from_raw(r.context.cast()))
    })
}
pub fn star_leaves_planstate_plan_fields(state: NodeOpt<'_>, kind: i64) -> Result<(u64, u64, u64, u64), SiftError> {
    let plan = child!(state, PlanState, plan);
    let qual = child!(plan, Plan, qual).as_ptr() as u64;
    let rel = records::index_relation(state);
    Ok(match kind {
        2 if rel != 0 && child!(plan, IndexScan, indexorderby).is_none() => {
            (rel, child!(plan, IndexScan, indexqualorig).as_ptr() as u64, qual, field!(plan, IndexScan, indexid) as u64)
        }
        3 => (
            child!(state, PlanState, lefttree).as_ptr() as u64,
            child!(plan, BitmapHeapScan, bitmapqualorig).as_ptr() as u64,
            qual,
            0,
        ),
        4 if rel != 0 && child!(plan, IndexOnlyScan, indexorderby).is_none() => (
            rel,
            child!(plan, IndexOnlyScan, indextlist).as_ptr() as u64,
            child!(plan, IndexOnlyScan, indexqual).as_ptr() as u64,
            child!(plan, IndexOnlyScan, recheckqual).as_ptr() as u64,
        ),
        2 | 4 => (0, 0, 0, 0),
        _ => (qual, 0, 0, 0),
    })
}
pub fn star_leaves_varattnos<'pg>(a0: NodeOpt<'pg>, a1: u64, a2: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    let atts = pg::ast_varattnos(a0.as_ptr(), a1)?;
    Ok(unsafe { PgRef::from_raw(if a2.is_some() { pg::bms_add_members(a2.as_ptr(), atts)? } else { atts }) })
}
pub fn close_source(relation: NodeOpt<'_>, is_table: bool) -> Result<(), SiftError> {
    if is_table {
        pg::table_close(relation.as_ptr(), sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    } else {
        pg::index_close(relation.as_ptr(), sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    }
    Ok(())
}
pub fn scope_probe_members(
    a0: NodeOpt<'_>,
    a1: u64,
    a2: NodeOpt<'_>,
    a3: NodeOpt<'_>,
    a4: u64,
    a5: NodeOpt<'_>,
    i1: i64,
) -> Result<u64, SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(
        ap,
        p = [a0.as_ptr(), a2.as_ptr(), a3.as_ptr(), a5.as_ptr()].map(|p| p.cast::<c_void>()),
        u[1] = [a1, a4],
        i = [4, i1]
    );
    Ok(op_e(operations::star_exec, 2, ap)?.action)
}
fn star_run<'a>(node: NodeOpt<'a>) -> &'a CSiftAggStarRun {
    unsafe { &*node.as_ptr().cast::<CSiftAggStarRun>() }
}
pub fn list_ptr<'pg>(a0: NodeOpt<'pg>, a1: u64) -> Result<NodeOpt<'pg>, SiftError> {
    let run = star_run(a0);
    run.qcx_mcxt().switch(|| {
        let css = run.css_node();
        let css_plan_state = typed::<pg_type::PlanState>(css);
        let pl = css_plan_state.and_then(|v| Child::node_opt(v.plan()));
        let es = css_plan_state.and_then(|v| Child::node_opt(v.state())).as_ptr();
        let cp = crate::plan::host::client::list_ptr(child!(pl, CustomScan, custom_plans).as_ptr().cast(), a1 as i64)
            .cast::<c_void>();
        let ps = pg::init_node(cp.cast(), es, 0)?;
        let css_custom_scan_state = required::<pg_type::CustomScanState>(css)?;
        let cps = Child::node_opt(css_custom_scan_state.custom_ps()).as_ptr();
        let nw = pg::append(cps, ps)?;
        write_fields!(css_custom_scan_state, custom_ps = nw.cast());
        Ok(unsafe { PgRef::from_raw(ps) })
    })
}
pub fn first_row<'pg>(
    a0: NodeOpt<'pg>,
    a1: NodeOpt<'pg>,
) -> Result<(NodeOpt<'pg>, NodeOpt<'pg>, NodeOpt<'pg>, NodeOpt<'pg>), SiftError> {
    lazy::first_row(a0, a1)
}
pub fn scan_next_row(a0: NodeOpt<'_>, a1: NodeOpt<'_>) -> Result<u64, SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [a0.as_ptr(), a1.as_ptr()], i = [13, 1]);
    let r = op_e(operations::star_exec, 3, ap)?;
    Ok(r.action)
}
pub fn scan_end(a0: NodeOpt<'_>, a1: NodeOpt<'_>) -> Result<(), SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [a0.as_ptr(), a1.as_ptr()], i = [13, 2]);
    let r = op_e(operations::star_exec, 3, ap)?;
    r.state;
    Ok(())
}
pub fn aggstarrun_ps_fields(a0: NodeOpt<'_>, a1: u64) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let ps = dimension_state(a0, a1);
        if ps.is_none() {
            return {
                out[0] = 0;
                Ok((out[0], out[1]))
            };
        }
        let pl = child!(ps, PlanState, plan);
        if pl.is_none() {
            return {
                out[0] = 0;
                Ok((out[0], out[1]))
            };
        }
        let pw = field!(pl, Plan, plan_width) as u64;
        let pr = typed::<pg_type::Plan>(pl).map_or(0, |v| v.plan_rows().to_bits() as u64);
        out[1] = (pw as i64).max(0) as u64;
        pr
    };
    Ok((out[0], out[1]))
}
pub fn subplan_is_quiet(run: NodeOpt<'_>, dim: u64) -> Result<u64, SiftError> {
    let state = dimension_state(run, dim);
    if state.is_none() {
        return Ok(0);
    }
    let planned = child!(child!(state, PlanState, state), EState, es_plannedstmt);
    let plan = child!(state, PlanState, plan);
    let quiet = u64::from(crate::plan::fuse::exec_safety::subplan_is_quiet(planned, plan)?);
    Ok(u64::from(quiet == 0))
}
pub fn star_run_aggstarrun_ps_fields_2_2(a0: NodeOpt<'_>, a1: u64) -> Result<u64, SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let ps = dimension_state(a0, a1);
        if ps.is_none() {
            return {
                out[0] = 0;
                Ok(out[0])
            };
        }
        u64::from(!child!(ps, PlanState, chg_param).is_none())
    };
    Ok(out[0])
}
pub fn aggstarrun_css_fields<'pg>(a0: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    Ok(child!(star_run(a0).css_node(), CustomScanState, custom_ps))
}
pub fn star_intersect_pushes(
    a0: NodeOpt<'_>,
    a2: NodeOpt<'_>,
    a3: NodeOpt<'_>,
    a4: NodeOpt<'_>,
    a5: NodeOpt<'_>,
) -> Result<u64, SiftError> {
    let src = 2u64;
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            sift_star_intersect_pushes(&*a0.as_ptr().cast(), src as u32, false, a2, None, a3, a4, a5)
        })
    }
    .map(|v| v as u64)
}
pub fn mem_trim_os(a0: u64, a1: u64) -> Result<(), SiftError> {
    if a0 != 0 {
        sift_mem_trim_os();
    } else {
        sift_mem_release_os(a1 as usize);
    }
    Ok(())
}
pub fn intersect_pushes(
    a0: NodeOpt<'_>,
    a1: NodeOpt<'_>,
    a2: NodeOpt<'_>,
    a3: NodeOpt<'_>,
    a4: NodeOpt<'_>,
    a5: NodeOpt<'_>,
    i2: i64,
) -> Result<u64, SiftError> {
    if a1.is_some() {
        unsafe {
            sift_pg_base::pg::pg_try_call(|| {
                sift_star_intersect_pushes(
                    &*a0.as_ptr().cast(),
                    0,
                    true,
                    a2,
                    a3,
                    a4,
                    a5,
                    PgRef::from_raw(node_ptr(i2 as u64)),
                )
            })
        }
        .map(|v| v as u64)
    } else {
        star_intersect_pushes(a0, a2, a3, a4, a5)
    }
}
fn star_join_parts() -> u64 {
    snapshot::store_settings().block_limits >> 32
}
pub fn star_run_star_join_parts() -> Result<u64, SiftError> {
    Ok(star_join_parts())
}
pub(crate) use pg::hash_limit;
pub fn index_close(a2: NodeOpt<'_>) -> Result<(), SiftError> {
    pg::index_close(a2.as_ptr(), sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    Ok(())
}
pub(crate) use pg::relation_indexes;
pub fn estate_es_query_cxt<'pg>(a0: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    Ok(typed::<pg_type::EState>(a0).and_then(|es| unsafe { PgRef::from_raw(es.es_query_cxt().cast()) }))
}
pub fn planstate_state<'pg>(a0: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    Ok(child!(a0, PlanState, state))
}
pub(crate) use pg::index_predicate;
crate::plan::host::pg::pg_direct!(pub input_init_rel(a2: *mut PgNode, a3: *mut PgNode) -> () => sift_agg_input_init_rel(a2.cast(), a3.cast()));
crate::plan::host::pg::pg_direct!(pub input_init_table(a2: *mut PgNode, a3: *mut PgNode) -> () => sift_agg_input_init_table(a2.cast(), a3.cast()));
pub fn estate_es_param_list_info(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(field!(a0, EState, es_param_list_info) as u64)
}
pub fn star_leaves_planstate_plan_fields_17(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(typed::<pg_type::IndexOnlyScan>(child!(a0, PlanState, plan)).map_or(0, |v| v.indexid() as u64))
}
pub(crate) use pg::ast_varattnos as varattnos;
crate::plan::host::pg::pg_direct!(pub star_dim_finish(a0: *mut PgNode) -> () => sift_star_dim_finish(a0.cast()));
pub fn add_dimension_row(
    dim: &mut sift_pg_agg_abi::plan_star::CSiftStarDim,
    row: &crate::plan::abi::star::CSiftStarRow,
) -> Result<bool, SiftError> {
    // SAFETY: the dimension owns its storage and the row is read only during insertion.
    unsafe { sift_pg_base::pg::pg_try_call(|| sift_star_dim_add(dim, row)) }
}
crate::plan::host::pg::pg_direct!(pub star_dim_free(a0: *mut PgNode) -> () => sift_star_dim_free(a0.cast()));
pub fn star_dim_peak_extra(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(crate::plan::host::inlines::sift_star_dim_peak_extra(a0))
}
pub fn budget_update(a0: NodeOpt<'_>, a1: NodeOpt<'_>, a2: u64) -> Result<(), SiftError> {
    crate::plan::host::inlines::sift_agg_budget_update(a0, 2, unsafe { &mut *a1.as_ptr().cast() }, a2);
    Ok(())
}
fn dimension_state<'pg>(run: NodeOpt<'pg>, dim: u64) -> NodeOpt<'pg> {
    star_run(run).ps(dim as usize)
}
pub fn star_run_aggstarrun_ps_fields(run: NodeOpt<'_>, dim: u64) -> Result<u64, SiftError> {
    Ok(typed::<pg_type::Plan>(child!(dimension_state(run, dim), PlanState, plan))
        .map_or(0, |v| v.total_cost().to_bits() as u64))
}
pub fn star_dense_shape(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::host::inlines::sift_star_dense_shape(a0)))
}
pub fn budget_room(a0: NodeOpt<'_>, a1: u64) -> Result<u64, SiftError> {
    Ok(crate::plan::host::inlines::sift_agg_budget_room(a0, a1))
}
pub fn set_aggpipe_held(a1: NodeOpt<'_>, a2: u64) -> Result<(), SiftError> {
    unsafe { (*a1.as_ptr().cast::<sift_pg_agg_exec::abi::spec::CSiftAggPipe>()).held = a2 as u32 };
    Ok(())
}
pub fn bind_pipe(
    a0: NodeOpt<'_>,
    a1: u64,
    a2: NodeOpt<'_>,
    a3: NodeOpt<'_>,
    a4: u64,
    a5: u64,
) -> Result<(), SiftError> {
    lazy::bind_pipe(a0, a2, a3, a1, a4, a5)?;
    Ok(())
}
