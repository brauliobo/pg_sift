use super::*;
use crate::pg::NodeOpt;
use crate::plan::host::client::{fd_get, fd_ptr, fd_set, fd_set_ptr, field_pointer};
use crate::plan::host::exec::leaf::lazy;
use crate::plan::host::inlines::{host_op, pack};
use crate::plan::host::{inspect, invoke, operations, pg, snapshot};
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
pub fn index_open(a0: u64) -> Result<(*mut PgNode, *mut PgNode), SiftError> {
    let mut out = [ptr::null_mut::<PgNode>(); 4];

    out[0] = {
        let ap = pg::index_open(a0, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
        let ix = ap;
        let r2 = crate::plan::host::operations::ApStarExec { state: ix.cast(), kind: 2, ..Default::default() };
        let r = op_e(operations::star_exec, 2, r2)?;
        out[1] = crate::pg::node_ptr(r.flags).cast();
        ix.cast()
    };
    Ok((out[0].cast(), out[1].cast()))
}
pub fn relation_info(a0: *mut PgNode) -> Result<u64, SiftError> {
    let relation_info = inspect::relation_info(a0);
    Ok(relation_info.oid)
}
pub fn store_ops_for_oid(a0: u64, a1: u64) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let ops = crate::hooks::store_ops_for_oid(a0 as u32, a1 != 0)?.cast_mut().cast::<PgNode>();
        if ops.is_null() {
            return {
                out[0] = 0;
                Ok((out[0], out[1]))
            };
        }
        let nm = fd_ptr(ops, FD_SIFTSTOREOPS_NAME);
        out[1] = u64::from(!nm.is_null() && unsafe { CStr::from_ptr(nm.cast()) }.to_bytes() == b"f1");
        1
    };
    Ok((out[0], out[1]))
}
pub fn planstate_plan_fields(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    let pl = field_pointer(a0.as_ptr(), FD_PLANSTATE_PLAN);
    Ok(fd_get(pl, FD_PLAN_QUAL))
}
pub fn bitmap_node_info(a0: NodeOpt<'_>) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    out[0] = {
        pack!(ap, p = [a0.as_ptr()], i = [1]);
        let r = op_e(operations::star_exec, 2, ap)?;
        out[1..3].copy_from_slice(&[(r.state) as usize as u64, r.value]);
        r.action
    };
    Ok((out[0], out[1], out[2]))
}
pub fn tuple_attr(a0: *mut PgNode, a1: *mut PgNode, i1: i64) -> Result<u64, SiftError> {
    let tuple_attr = inspect::tuple_attr(a1, i1 - 1);
    let v = pg::make_var(1, i1, tuple_attr.ty, tuple_attr.typmod as i64, tuple_attr.collation, 0)?;
    invoke::int_ptr_ptr(sift_agg_input_add_value as *mut PgNode, a0, v)
}
pub fn table_open(
    a0: u64,
    a1: u64,
    a2: *mut PgNode,
    a3: *mut PgNode,
    a4: *mut PgNode,
) -> Result<(*mut PgNode, *mut PgNode), SiftError> {
    let mut out = [ptr::null_mut::<PgNode>(); 4];

    out[0] = {
        let opened = if a1 != 0 {
            pg::table_open(a0, sift_pg_base::pg::LockMode::ACCESS_SHARE)?
        } else {
            pg::index_open(a0, sift_pg_base::pg::LockMode::ACCESS_SHARE)?
        };
        let r = opened;
        let snap = fd_ptr(a2, FD_ESTATE_ES_SNAPSHOT);
        source_enter_impl(r.cast(), a1 != 0, snap.cast())?;
        out[1] = rel_open_impl(a2.cast(), unsafe { &*a3.cast() }, a4.cast(), false)?.cast();
        r.cast()
    };
    Ok((out[0].cast(), out[1].cast()))
}
pub fn join_exec(a0: *mut PgNode, a1: *mut PgNode) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApJoinExec::default();
    host_op!(ap, join_exec, u = [14], p = [a0, a1])?;
    Ok(ap.action)
}
pub fn star_leaves_join_exec(a0: NodeOpt<'_>, a1: u64, a2: u64) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApJoinExec::default();
    host_op!(ap, join_exec, u = [15, a1, a2], p = [a0.as_ptr()], i = [1])?;
    Ok(())
}
pub fn heap_scan_parts(a0: NodeOpt<'_>) -> Result<(*mut PgNode, *mut PgNode, *mut PgNode, *mut PgNode), SiftError> {
    let mut out = [ptr::null_mut(); 4];

    out[0] = scan_state(a0, 0)
        .map(|part| {
            out = part;
            part[0]
        })?
        .cast();
    Ok((out[0].cast::<PgNode>(), out[1].cast::<PgNode>(), out[2].cast::<PgNode>(), out[3].cast::<PgNode>()))
}
fn unordered_index_scan(plan: *mut PgNode, relation: u64, order: u16, fields: [u16; 3], out: &mut [u64; 4]) -> u64 {
    if relation == 0 || fd_get(plan, order) != 0 {
        return 0;
    }
    out[1..].copy_from_slice(&fields.map(|field| fd_get(plan, field)));
    relation
}
pub fn star_leaves_planstate_plan_fields(a0: NodeOpt<'_>, i1: i64) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    let value: Result<u64, SiftError> = {
        let pl = field_pointer(a0.as_ptr(), FD_PLANSTATE_PLAN);
        match i1 {
            2 => {
                let relation = fd_get(a0.as_ptr(), FD_INDEXSCANSTATE_ISS_RELATIONDESC);
                let fields = [FD_INDEXSCAN_INDEXQUALORIG, FD_PLAN_QUAL, FD_INDEXSCAN_INDEXID];
                Ok(unordered_index_scan(pl, relation, FD_INDEXSCAN_INDEXORDERBY, fields, &mut out))
            }
            3 => {
                let bmo = fd_get(pl, FD_BITMAPHEAPSCAN_BITMAPQUALORIG);
                let qual = fd_get(pl, FD_PLAN_QUAL);
                out[1..3].copy_from_slice(&[bmo, qual]);
                Ok(fd_get(a0.as_ptr(), FD_PLANSTATE_LEFTTREE))
            }
            4 => {
                let relation = fd_get(a0.as_ptr(), FD_INDEXONLYSCANSTATE_IOSS_RELATIONDESC);
                let fields = [FD_INDEXONLYSCAN_INDEXTLIST, FD_INDEXONLYSCAN_INDEXQUAL, FD_INDEXONLYSCAN_RECHECKQUAL];
                Ok(unordered_index_scan(pl, relation, FD_INDEXONLYSCAN_INDEXORDERBY, fields, &mut out))
            }
            _ => Ok(fd_get(pl, FD_PLAN_QUAL)),
        }
    };
    out[0] = value?;
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn star_leaves_varattnos(a0: *mut PgNode, a1: u64, a2: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    let atts = pg::ast_varattnos(a0, a1)?;
    Ok(if !a2.is_null() { pg::bms_add_members(a2, atts)? } else { atts })
}
pub fn close_scan(a0: *mut PgNode) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApJoinExec::default();
    host_op!(ap, join_exec, u = [15], p = [a0])?;
    Ok(())
}
pub fn close_source(relation: *mut PgNode, is_table: bool) -> Result<(), SiftError> {
    if is_table {
        pg::table_close(relation, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    } else {
        pg::index_close(relation, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    }
    Ok(())
}
pub fn scope_probe_members(
    a0: *mut PgNode,
    a1: u64,
    a2: *mut PgNode,
    a3: *mut PgNode,
    a4: u64,
    a5: *mut PgNode,
    i1: i64,
) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(ap, p = [a0, a2, a3, a5].map(|p| p.cast::<c_void>()), u[1] = [a1, a4], i = [4, i1]);
    Ok(op_e(operations::star_exec, 2, ap)?.action)
}
pub fn list_ptr(a0: NodeOpt<'_>, a1: u64) -> Result<*mut PgNode, SiftError> {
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
    Ok(ps)
}
pub fn first_row(
    a0: NodeOpt<'_>,
    a1: NodeOpt<'_>,
) -> Result<(*mut PgNode, *mut PgNode, *mut PgNode, *mut PgNode), SiftError> {
    let [context, slot, copy, scan] = lazy::first_row(a0, a1)?;
    Ok((context, slot, copy, scan))
}
pub fn scan_next_row(a0: *mut PgNode, a1: *mut PgNode) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(ap, p = [a0, a1], i = [13, 1]);
    let r = op_e(operations::star_exec, 3, ap)?;
    Ok(r.action)
}
pub fn scan_end(a0: *mut PgNode, a1: *mut PgNode) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(ap, p = [a0, a1], i = [13, 2]);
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
    if state.is_null() {
        return Ok(0);
    }
    let planned = fd_ptr(fd_ptr(state, FD_PLANSTATE_STATE), FD_ESTATE_ES_PLANNEDSTMT);
    let plan = fd_ptr(state, FD_PLANSTATE_PLAN);
    let quiet = u64::from(crate::plan::fuse::exec_safety::subplan_is_quiet(planned.cast(), plan.cast())?);
    Ok(u64::from(quiet == 0))
}
pub fn heap_live_rows(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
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
pub fn aggstarrun_css_fields(a0: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    let css = fd_ptr(a0.as_ptr(), FD_SIFTAGGSTARRUN_CSS);
    Ok(fd_ptr(css, FD_CUSTOMSCANSTATE_CUSTOM_PS))
}
pub fn star_intersect_pushes(
    a0: NodeOpt<'_>,
    a2: NodeOpt<'_>,
    a3: NodeOpt<'_>,
    a4: NodeOpt<'_>,
    a5: NodeOpt<'_>,
) -> Result<u64, SiftError> {
    let src = 2u64;
    invoke::int_ptr_u32_bool_ptr_ptr_ptr_ptr_ptr(
        sift_star_intersect_pushes as *mut PgNode,
        a0.as_ptr(),
        src,
        0,
        a2.as_ptr(),
        ptr::null_mut(),
        a3.as_ptr(),
        a4.as_ptr(),
        a5.as_ptr(),
    )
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
    let src = if a1.is_some() { 0u64 } else { 2u64 };
    if a1.is_some() {
        invoke::int_ptr_u32_bool_ptr_ptr_ptr_ptr_ptr(
            sift_star_intersect_pushes as *mut PgNode,
            a0.as_ptr(),
            src,
            1,
            a2.as_ptr(),
            a3.as_ptr(),
            a4.as_ptr(),
            a5.as_ptr(),
            crate::pg::node_ptr(i2 as u64),
        )
    } else {
        invoke::int_ptr_u32_bool_ptr_ptr_ptr_ptr_ptr(
            sift_star_intersect_pushes as *mut PgNode,
            a0.as_ptr(),
            src,
            0,
            a2.as_ptr(),
            ptr::null_mut(),
            a3.as_ptr(),
            a4.as_ptr(),
            a5.as_ptr(),
        )
    }
}
fn star_join_parts() -> u64 {
    snapshot::store_settings().block_limits >> 32
}
pub fn star_run_star_join_parts() -> Result<u64, SiftError> {
    Ok(star_join_parts())
}
pub(crate) use pg::hash_limit;
pub fn index_close(a2: *mut PgNode) -> Result<(), SiftError> {
    pg::index_close(a2, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    Ok(())
}
pub(crate) use pg::relation_indexes;
pub fn estate_es_query_cxt(a0: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    Ok(fd_ptr(a0.as_ptr(), FD_ESTATE_ES_QUERY_CXT))
}
pub fn planstate_state(a0: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    Ok(fd_ptr(a0.as_ptr(), FD_PLANSTATE_STATE))
}
pub(crate) use pg::index_predicate;
pub fn input_init_rel(a2: *mut PgNode, a3: *mut PgNode) -> Result<(), SiftError> {
    invoke::void_ptr_ptr(sift_agg_input_init_rel as *mut PgNode, a2, a3)?;
    Ok(())
}
pub fn input_init_table(a2: *mut PgNode, a3: *mut PgNode) -> Result<(), SiftError> {
    invoke::void_ptr_ptr(sift_agg_input_init_table as *mut PgNode, a2, a3)?;
    Ok(())
}
pub fn estate_es_param_list_info(a0: *mut PgNode) -> Result<u64, SiftError> {
    Ok(fd_get(a0, FD_ESTATE_ES_PARAM_LIST_INFO))
}
pub fn star_leaves_planstate_plan_fields_17(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(fd_get(field_pointer(a0.as_ptr(), FD_PLANSTATE_PLAN), FD_INDEXONLYSCAN_INDEXID))
}
pub(crate) use pg::ast_varattnos as varattnos;
pub fn star_dim_finish(a0: *mut PgNode) -> Result<(), SiftError> {
    invoke::void_ptr(sift_star_dim_finish as *mut PgNode, a0)?;
    Ok(())
}
pub fn star_dim_add(a0: *mut PgNode, a1: *mut PgNode) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr(sift_star_dim_add as *mut PgNode, a0, a1)?)
}
pub fn dimcache_try(
    a0: *mut PgNode,
    a1: *const PgNode,
    a2: *const PgNode,
    a3: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    Ok(unsafe { sift_dimcache_try(PgRef::from_raw(a0.cast()), a1.cast(), a2.cast(), a3.cast()) }?.cast())
}
pub fn add_dimension_row(dim: *mut PgNode, row: *mut PgNode) -> Result<bool, SiftError> {
    Ok(invoke::bool_ptr_ptr(sift_star_dim_add as *mut PgNode, dim, row)? != 0)
}
pub fn star_dim_free(a0: *mut PgNode) -> Result<(), SiftError> {
    invoke::void_ptr(sift_star_dim_free as *mut PgNode, a0)?;
    Ok(())
}
pub fn star_dim_peak_extra(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(crate::plan::host::inlines::sift_star_dim_peak_extra(a0))
}
pub fn budget_update(a0: *mut PgNode, a1: *mut PgNode, a2: u64) -> Result<(), SiftError> {
    crate::plan::host::inlines::sift_agg_budget_update(a0, 2, a1.cast(), a2);
    Ok(())
}
fn dimension_state(run: NodeOpt<'_>, dim: u64) -> *mut PgNode {
    crate::pg::node_ptr(arr_rw(fd_addr(run.as_ptr(), FD_SIFTAGGSTARRUN_PS), 8, dim, false, 0))
}
pub fn star_run_aggstarrun_ps_fields(run: NodeOpt<'_>, dim: u64) -> Result<u64, SiftError> {
    Ok(fd_get(fd_ptr(dimension_state(run, dim), FD_PLANSTATE_PLAN), FD_PLAN_TOTAL_COST))
}
pub fn star_dense_shape(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::host::inlines::sift_star_dense_shape(a0)))
}
pub fn budget_room(a0: NodeOpt<'_>, a1: u64) -> Result<u64, SiftError> {
    Ok(crate::plan::host::inlines::sift_agg_budget_room(a0, a1))
}
pub fn star_intersect_empty(a0: *mut PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(unsafe { sift_star_intersect_empty(&*a0.cast()) }))
}
pub fn found_column(a0: *mut PgNode, a1: *mut PgNode) -> Result<(), SiftError> {
    invoke::found_column(a0, a1)?;
    Ok(())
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
