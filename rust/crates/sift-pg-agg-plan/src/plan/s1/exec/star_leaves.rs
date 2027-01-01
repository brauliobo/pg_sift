use super::*;
use crate::pg::NodeOpt;
use crate::plan::host::client::{fd_get, fd_ptr, fd_set, fd_set_ptr, field_pointer};
use crate::plan::host::exec::leaf::lazy;
use crate::plan::host::inlines::pack;
use crate::plan::host::{inspect, operations, pg, snapshot};
use crate::plan::s1::{RelationKind, ScanRelation};
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
pub fn index_open(a0: u64) -> Result<(ScanRelation, bool), SiftError> {
    let ix = ScanRelation::open(a0, RelationKind::Index)?;
    let args = operations::ApStarExec { state: ix.node().as_ptr().cast(), kind: 2, ..Default::default() };
    Ok((ix, op_e(operations::star_exec, 2, args)?.flags != 0))
}
pub fn relation_info(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    let relation_info = inspect::relation_info(a0.as_ptr());
    Ok(relation_info.oid)
}
pub fn store_ops_for_oid(a0: u64, a1: u64) -> Result<(u64, u64), SiftError> {
    let ops = crate::hooks::store_ops_for_oid(a0 as u32, a1 != 0)?.cast::<PgNode>();
    if ops.is_null() {
        return Ok((0, 0));
    }
    let nm = fd_ptr(ops, FD_SIFTSTOREOPS_NAME);
    Ok((1, u64::from(!nm.is_null() && unsafe { CStr::from_ptr(nm.cast()) }.to_bytes() == b"f1")))
}
pub fn planstate_plan_fields(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    let pl = field_pointer(a0.as_ptr(), FD_PLANSTATE_PLAN);
    Ok(fd_get(pl, FD_PLAN_QUAL))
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
    let tuple_attr = inspect::tuple_attr(a1.as_ptr(), i1 - 1);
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
    let snap = fd_ptr(a2.as_ptr(), FD_ESTATE_ES_SNAPSHOT);
    source_enter_impl(relation.node().as_ptr().cast(), a1 != 0, snap.cast())?;
    let reader = unsafe {
        crate::pg::opt_abi(rel_open_impl(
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
    let plan = field_pointer(state.as_ptr(), FD_PLANSTATE_PLAN);
    let field = |id| fd_get(plan, id);
    let index = |rel, order, first, second, third| {
        let relation = fd_get(state.as_ptr(), rel);
        if relation == 0 || field(order) != 0 {
            (0, 0, 0, 0)
        } else {
            (relation, field(first), field(second), field(third))
        }
    };
    Ok(match kind {
        2 => index(
            FD_INDEXSCANSTATE_ISS_RELATIONDESC,
            FD_INDEXSCAN_INDEXORDERBY,
            FD_INDEXSCAN_INDEXQUALORIG,
            FD_PLAN_QUAL,
            FD_INDEXSCAN_INDEXID,
        ),
        3 => (
            fd_get(state.as_ptr(), FD_PLANSTATE_LEFTTREE),
            field(FD_BITMAPHEAPSCAN_BITMAPQUALORIG),
            field(FD_PLAN_QUAL),
            0,
        ),
        4 => index(
            FD_INDEXONLYSCANSTATE_IOSS_RELATIONDESC,
            FD_INDEXONLYSCAN_INDEXORDERBY,
            FD_INDEXONLYSCAN_INDEXTLIST,
            FD_INDEXONLYSCAN_INDEXQUAL,
            FD_INDEXONLYSCAN_RECHECKQUAL,
        ),
        _ => (field(FD_PLAN_QUAL), 0, 0, 0),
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
pub fn list_ptr<'pg>(a0: NodeOpt<'pg>, a1: u64) -> Result<NodeOpt<'pg>, SiftError> {
    let qcx = fd_ptr(a0.as_ptr(), FD_SIFTAGGSTARRUN_QCX);
    let css = fd_ptr(a0.as_ptr(), FD_SIFTAGGSTARRUN_CSS);
    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(qcx.cast()) };
    let pl = field_pointer(css, FD_PLANSTATE_PLAN);
    let es = fd_ptr(css, FD_PLANSTATE_STATE);
    let cp = crate::plan::host::client::list_ptr(field_pointer(pl, FD_CUSTOMSCAN_CUSTOM_PLANS).cast(), a1 as i64)
        .cast::<c_void>();
    let ap = pg::init_node(cp.cast(), es, 0)?;
    let ps = ap;
    let cps = field_pointer(css, FD_CUSTOMSCANSTATE_CUSTOM_PS);
    let nw = pg::append(cps, ps)?;
    fd_set_ptr(css, FD_CUSTOMSCANSTATE_CUSTOM_PS, nw);
    Ok(unsafe { PgRef::from_raw(ps) })
}
pub fn first_row<'pg>(
    a0: NodeOpt<'pg>,
    a1: NodeOpt<'pg>,
) -> Result<(NodeOpt<'pg>, NodeOpt<'pg>, NodeOpt<'pg>, NodeOpt<'pg>), SiftError> {
    let [context, slot, copy, scan] = lazy::first_row(a0, a1)?;
    Ok(unsafe { (PgRef::from_raw(context), PgRef::from_raw(slot), PgRef::from_raw(copy), PgRef::from_raw(scan)) })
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
        let pss = fd_addr(a0.as_ptr(), FD_SIFTAGGSTARRUN_PS);
        let ps = crate::pg::node_ptr(arr_rw(pss, 8, a1, false, 0));
        if ps.is_null() {
            return {
                out[0] = 0;
                Ok((out[0], out[1]))
            };
        }
        let pl = fd_ptr(ps, FD_PLANSTATE_PLAN);
        if pl.is_null() {
            return {
                out[0] = 0;
                Ok((out[0], out[1]))
            };
        }
        let pw = fd_get(pl, FD_PLAN_PLAN_WIDTH);
        let pr = fd_get(pl, FD_PLAN_PLAN_ROWS);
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
    let planned = fd_ptr(fd_ptr(state.as_ptr(), FD_PLANSTATE_STATE), FD_ESTATE_ES_PLANNEDSTMT);
    let plan = fd_ptr(state.as_ptr(), FD_PLANSTATE_PLAN);
    let quiet = u64::from(crate::plan::fuse::exec_safety::subplan_is_quiet(
        unsafe { crate::pg::borrow_node(planned) },
        unsafe { crate::pg::borrow_node(plan) },
    )?);
    Ok(u64::from(quiet == 0))
}
pub fn heap_live_rows(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [a0.as_ptr()], i = [2]);
    Ok(op_e(operations::star_exec, 2, ap)?.rows.to_bits())
}
pub fn star_run_aggstarrun_ps_fields_2_2(a0: NodeOpt<'_>, a1: u64) -> Result<u64, SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let pss = fd_addr(a0.as_ptr(), FD_SIFTAGGSTARRUN_PS);
        let ps = crate::pg::node_ptr(arr_rw(pss, 8, a1, false, 0));
        if ps.is_null() {
            return {
                out[0] = 0;
                Ok(out[0])
            };
        }
        u64::from(!fd_ptr(ps, FD_PLANSTATE_CHGPARAM).is_null())
    };
    Ok(out[0])
}
pub fn aggstarrun_css_fields<'pg>(a0: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    let css = fd_ptr(a0.as_ptr(), FD_SIFTAGGSTARRUN_CSS);
    Ok(unsafe { PgRef::from_raw(fd_ptr(css, FD_CUSTOMSCANSTATE_CUSTOM_PS)) })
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
            sift_star_intersect_pushes(
                a0.as_ptr().cast(),
                src as u32,
                false,
                a2.as_ptr().cast(),
                ptr::null_mut(),
                a3.as_ptr().cast(),
                a4.as_ptr().cast(),
                a5.as_ptr().cast(),
            )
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
                    a0.as_ptr().cast(),
                    0,
                    true,
                    a2.as_ptr().cast(),
                    a3.as_ptr().cast(),
                    a4.as_ptr().cast(),
                    a5.as_ptr().cast(),
                    crate::pg::node_ptr(i2 as u64).cast(),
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
    Ok(unsafe { PgRef::from_raw(fd_ptr(a0.as_ptr(), FD_ESTATE_ES_QUERY_CXT)) })
}
pub fn planstate_state<'pg>(a0: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    Ok(unsafe { PgRef::from_raw(fd_ptr(a0.as_ptr(), FD_PLANSTATE_STATE)) })
}
pub(crate) use pg::index_predicate;
crate::plan::host::pg::pg_direct!(pub input_init_rel(a2: *mut PgNode, a3: *mut PgNode) -> () => sift_agg_input_init_rel(a2.cast(), a3.cast()));
crate::plan::host::pg::pg_direct!(pub input_init_table(a2: *mut PgNode, a3: *mut PgNode) -> () => sift_agg_input_init_table(a2.cast(), a3.cast()));
pub fn estate_es_param_list_info(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(fd_get(a0.as_ptr(), FD_ESTATE_ES_PARAM_LIST_INFO))
}
pub fn star_leaves_planstate_plan_fields_17(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(fd_get(field_pointer(a0.as_ptr(), FD_PLANSTATE_PLAN), FD_INDEXONLYSCAN_INDEXID))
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
    crate::plan::host::inlines::sift_agg_budget_update(a0.as_ptr(), 2, a1.as_ptr().cast(), a2);
    Ok(())
}
fn dimension_state<'pg>(run: NodeOpt<'pg>, dim: u64) -> NodeOpt<'pg> {
    unsafe {
        PgRef::from_raw(crate::pg::node_ptr(arr_rw(fd_addr(run.as_ptr(), FD_SIFTAGGSTARRUN_PS), 8, dim, false, 0)))
    }
}
pub fn star_run_aggstarrun_ps_fields(run: NodeOpt<'_>, dim: u64) -> Result<u64, SiftError> {
    Ok(fd_get(fd_ptr(dimension_state(run, dim).as_ptr(), FD_PLANSTATE_PLAN), FD_PLAN_TOTAL_COST))
}
pub fn star_dense_shape(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::host::inlines::sift_star_dense_shape(a0)))
}
pub fn budget_room(a0: NodeOpt<'_>, a1: u64) -> Result<u64, SiftError> {
    Ok(crate::plan::host::inlines::sift_agg_budget_room(a0, a1))
}
pub fn set_aggpipe_held(a1: NodeOpt<'_>, a2: u64) -> Result<(), SiftError> {
    fd_set(a1.as_ptr(), FD_SIFTAGGPIPE_HELD, a2 & 0xFFFF_FFFF);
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
