use super::*;
use crate::plan::host::client::fd_get;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::fd_set;
use crate::plan::host::client::fd_set_ptr;
use crate::plan::host::client::field_pointer;
use crate::plan::host::exec::leaf::lazy;
use crate::plan::host::inlines::{host_op, pack};
use crate::plan::host::snapshot;
use crate::plan::host::{inspect, invoke, operations, pg};
use core::ffi::c_void;
use core::ptr;
fn star_join_parts() -> u64 {
    snapshot::store_settings().block_limits >> 32
}
pub fn index_open(a0: u64) -> Result<(*mut sift_abi::PgNode, *mut sift_abi::PgNode), SiftError> {
    let mut out = [ptr::null_mut::<sift_abi::PgNode>(); 4];

    out[0] = {
        let ap = pg::index_open(a0, 1)?;
        let ix = ap;
        let mut r2 = crate::plan::host::operations::ApStarExec::default();
        r2.state = ix.cast();
        r2.kind = 2;
        let r = op_e(operations::star_exec, 2, r2)?;
        out[1] = (r.flags as usize as *mut sift_abi::PgNode).cast();
        ix.cast()
    };
    Ok((out[0].cast(), out[1].cast()))
}
pub fn index_close(a2: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    pg::index_close(a2, 1)?;
    Ok(())
}
pub fn relation_info(a0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let relation_info = inspect::relation_info(a0);
    Ok(relation_info.oid)
}
pub fn relation_indexes(a0: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let ap = pg::relation_indexes(a0)?;
    Ok(ap)
}
pub fn index_oid_at(a0: *mut sift_abi::PgNode, i1: i64) -> Result<u64, SiftError> {
    Ok(crate::plan::host::client::list_oid(a0.cast(), i1))
}
pub fn store_ops_for_oid(a0: u64, a1: u64) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let ops = invoke::ptr_u32_bool(
            sift_store_ops_for_oid as *mut sift_abi::PgNode,
            a0,
            u64::from(a1 != 0),
        )?;
        if ops.is_null() {
            return {
                out[0] = 0;
                Ok((out[0], out[1]))
            };
        }
        let nm = fd_ptr(ops, FD_SIFTSTOREOPS_NAME);
        out[1] =
            u64::from(!nm.is_null() && unsafe { CStr::from_ptr(nm.cast()) }.to_bytes() == b"f1");
        1
    };
    Ok((out[0], out[1]))
}
pub fn estate_es_query_cxt(a0: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(fd_ptr(a0, FD_ESTATE_ES_QUERY_CXT))
}
pub fn planstate_state(a0: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(fd_ptr(a0, FD_PLANSTATE_STATE))
}
pub fn planstate_plan_fields(a0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let pl = field_pointer(a0, FD_PLANSTATE_PLAN);
    Ok(fd_get(pl, FD_PLAN_QUAL))
}
pub fn index_predicate(a0: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let ap = pg::index_predicate(a0)?;
    Ok(ap)
}
pub fn bitmap_node_info(a0: *mut sift_abi::PgNode) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    out[0] = {
        pack!(ap, p = [a0], i = [1]);
        let r = op_e(operations::star_exec, 2, ap)?;
        out[1..3].copy_from_slice(&[(r.state) as usize as u64, r.value]);
        r.action
    };
    Ok((out[0], out[1], out[2]))
}
pub fn tuple_attr(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    i1: i64,
) -> Result<u64, SiftError> {
    let tuple_attr = inspect::tuple_attr(a1, i1 - 1);
    let v = pg::make_var(
        1,
        i1,
        tuple_attr.ty,
        tuple_attr.typmod as i64,
        tuple_attr.collation,
        0,
    )?;
    invoke::int_ptr_ptr(sift_agg_input_add_value as *mut sift_abi::PgNode, a0, v)
}
pub fn input_init_rel(
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    invoke::void_ptr_ptr(sift_agg_input_init_rel as *mut sift_abi::PgNode, a2, a3)?;
    Ok(())
}
pub fn input_init_table(
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    invoke::void_ptr_ptr(sift_agg_input_init_table as *mut sift_abi::PgNode, a2, a3)?;
    Ok(())
}
pub fn input_bind(a0: *mut sift_abi::PgNode, a1: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    invoke::void_ptr_ptr(sift_agg_input_bind as *mut sift_abi::PgNode, a0, a1)?;
    Ok(())
}
pub fn estate_es_param_list_info(a0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(fd_get(a0, FD_ESTATE_ES_PARAM_LIST_INFO))
}
pub fn table_open(
    a0: u64,
    a1: u64,
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
    a4: *mut sift_abi::PgNode,
) -> Result<(*mut sift_abi::PgNode, *mut sift_abi::PgNode), SiftError> {
    let mut out = [ptr::null_mut::<sift_abi::PgNode>(); 4];

    out[0] = {
        let opened = if a1 != 0 {
            pg::table_open(a0, 1)?
        } else {
            pg::index_open(a0, 1)?
        };
        let r = opened;
        let snap = fd_ptr(a2, FD_ESTATE_ES_SNAPSHOT);
        invoke::void_ptr_bool_ptr(
            sift_agg_source_enter as *mut sift_abi::PgNode,
            r,
            u64::from(a1 != 0),
            snap,
        )?;
        out[1] = (invoke::ptr_ptr_ptr_ptr_bool(
            sift_agg_rel_open as *mut sift_abi::PgNode,
            a2,
            a3,
            a4,
            0,
        )?)
        .cast();
        r.cast()
    };
    Ok((out[0].cast(), out[1].cast()))
}
pub fn join_exec(a0: *mut sift_abi::PgNode, a1: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApJoinExec::default();
    host_op!(ap, join_exec, u = [14], p = [a0, a1])?;
    Ok(ap.action)
}
pub fn star_leaves_join_exec(a0: *mut sift_abi::PgNode, a1: u64, a2: u64) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApJoinExec::default();
    host_op!(ap, join_exec, u = [15, a1, a2], p = [a0], i = [1])?;
    Ok(())
}
pub fn heap_scan_parts(
    a0: *mut sift_abi::PgNode,
) -> Result<
    (
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
    ),
    SiftError,
> {
    let mut out = [ptr::null_mut(); 4];

    out[0] = scan_state(a0, 0)
        .map(|part| {
            out = part;
            part[0]
        })?
        .cast();
    Ok((
        out[0].cast::<sift_abi::PgNode>(),
        out[1].cast::<sift_abi::PgNode>(),
        out[2].cast::<sift_abi::PgNode>(),
        out[3].cast::<sift_abi::PgNode>(),
    ))
}
fn unordered_index_scan(
    plan: *mut sift_abi::PgNode,
    relation: u64,
    order: u16,
    fields: [u16; 3],
    out: &mut [u64; 4],
) -> u64 {
    if relation == 0 || fd_get(plan, order) != 0 {
        return 0;
    }
    out[1..].copy_from_slice(&fields.map(|field| fd_get(plan, field)));
    relation
}
pub fn star_leaves_planstate_plan_fields(
    a0: *mut sift_abi::PgNode,
    i1: i64,
) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    let value: Result<u64, SiftError> = {
        let pl = field_pointer(a0, FD_PLANSTATE_PLAN);
        match i1 {
            2 => {
                let relation = fd_get(a0, FD_INDEXSCANSTATE_ISS_RELATIONDESC);
                let fields = [
                    FD_INDEXSCAN_INDEXQUALORIG,
                    FD_PLAN_QUAL,
                    FD_INDEXSCAN_INDEXID,
                ];
                Ok(unordered_index_scan(
                    pl,
                    relation,
                    FD_INDEXSCAN_INDEXORDERBY,
                    fields,
                    &mut out,
                ))
            }
            3 => {
                let bmo = fd_get(pl, FD_BITMAPHEAPSCAN_BITMAPQUALORIG);
                let qual = fd_get(pl, FD_PLAN_QUAL);
                out[1..3].copy_from_slice(&[bmo, qual]);
                Ok(fd_get(a0, FD_PLANSTATE_LEFTTREE))
            }
            4 => {
                let relation = fd_get(a0, FD_INDEXONLYSCANSTATE_IOSS_RELATIONDESC);
                let fields = [
                    FD_INDEXONLYSCAN_INDEXTLIST,
                    FD_INDEXONLYSCAN_INDEXQUAL,
                    FD_INDEXONLYSCAN_RECHECKQUAL,
                ];
                Ok(unordered_index_scan(
                    pl,
                    relation,
                    FD_INDEXONLYSCAN_INDEXORDERBY,
                    fields,
                    &mut out,
                ))
            }
            _ => Ok(fd_get(pl, FD_PLAN_QUAL)),
        }
    };
    out[0] = value?;
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn star_leaves_planstate_plan_fields_17(a0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(fd_get(
        field_pointer(a0, FD_PLANSTATE_PLAN),
        FD_INDEXONLYSCAN_INDEXID,
    ))
}
pub fn varattnos(a0: *mut sift_abi::PgNode, a1: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    let atts = pg::ast_varattnos(a0, a1)?;
    Ok(atts)
}
pub fn star_leaves_varattnos(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let atts = pg::ast_varattnos(a0, a1)?;
    Ok(if !a2.is_null() {
        pg::bms_add_members(a2, atts)?
    } else {
        atts
    })
}
pub fn close_scan(a0: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApJoinExec::default();
    host_op!(ap, join_exec, u = [15], p = [a0])?;
    Ok(())
}
pub fn close_source(relation: *mut sift_abi::PgNode, is_table: bool) -> Result<(), SiftError> {
    if is_table {
        pg::table_close(relation, 1)?;
    } else {
        pg::index_close(relation, 1)?;
    }
    Ok(())
}
pub fn scope_probe_members(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
    a4: u64,
    a5: *mut sift_abi::PgNode,
    i1: i64,
) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(
        ap,
        p = [a0, a2, a3, a5].map(|p| p.cast::<c_void>()),
        u[1] = [a1, a4],
        i = [4, i1]
    );
    Ok(op_e(operations::star_exec, 2, ap)?.action)
}
pub fn star_shape_of(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: u64,
    a3: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    invoke::void_ptr_int_u64_ptr(sift_star_shape_of as *mut sift_abi::PgNode, a0, a1, a2, a3)?;
    Ok(())
}
pub fn star_dim_add_key(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    invoke::bool_ptr_ptr(sift_star_dim_add_key as *mut sift_abi::PgNode, a0, a1)?;
    Ok(())
}
pub fn star_dim_finish(a0: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    invoke::void_ptr(sift_star_dim_finish as *mut sift_abi::PgNode, a0)?;
    Ok(())
}
pub fn list_ptr(a0: *mut sift_abi::PgNode, a1: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    let qcx = fd_ptr(a0, FD_SIFTAGGSTARRUN_QCX);
    let css = fd_ptr(a0, FD_SIFTAGGSTARRUN_CSS);
    let old = pg::switch(qcx);
    let pl = field_pointer(css, FD_PLANSTATE_PLAN);
    let es = fd_ptr(css, FD_PLANSTATE_STATE);
    let cp = crate::plan::host::client::list_ptr(
        field_pointer(pl, FD_CUSTOMSCAN_CUSTOM_PLANS).cast(),
        a1 as i64,
    )
    .cast::<c_void>();
    let ap = pg::init_node(cp.cast(), es, 0)?;
    let ps = ap;
    let cps = field_pointer(css, FD_CUSTOMSCANSTATE_CUSTOM_PS);
    let nw = pg::append(cps, ps)?;
    fd_set_ptr(css, FD_CUSTOMSCANSTATE_CUSTOM_PS, nw);
    let _ = pg::switch(old);
    Ok(ps)
}
pub fn found_flat_map(
    a0: u64,
    a1: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(invoke::ptr_ptr_ptr(
        sift_agg_found_flat_map as *mut sift_abi::PgNode,
        a0 as usize as *mut sift_abi::PgNode,
        a1,
    )?)
}
pub fn star_dim_add(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr(
        sift_star_dim_add as *mut sift_abi::PgNode,
        a0,
        a1,
    )?)
}
pub fn first_row(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<
    (
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
    ),
    SiftError,
> {
    let [context, slot, copy, scan] = lazy::first_row(a0, a1)?;
    Ok((context, slot, copy, scan))
}
pub fn scan_next_row(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(ap, p = [a0, a1], i = [13, 1]);
    let r = op_e(operations::star_exec, 3, ap)?;
    Ok(r.action)
}
pub fn scan_end(a0: *mut sift_abi::PgNode, a1: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(ap, p = [a0, a1], i = [13, 2]);
    let r = op_e(operations::star_exec, 3, ap)?;
    r.state;
    Ok(())
}
pub fn star_radix_free(a0: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    invoke::void_ptr(sift_star_radix_free as *mut sift_abi::PgNode, a0)?;
    Ok(())
}
pub fn found_open(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: u64,
    a3: *mut sift_abi::PgNode,
    a4: *mut sift_abi::PgNode,
    a5: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(invoke::ptr_ptr_ptr_int_ptr_ptr_ptr(
        sift_agg_found_open as *mut sift_abi::PgNode,
        a0,
        a1,
        a2,
        a3,
        a4,
        a5,
    )?)
}
pub fn starradix_parts_fields(a0: *mut sift_abi::PgNode) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let ps = fd_get(a0, FD_SIFTSTARRADIX_PARTS);
        let nn = fd_get(a0, FD_SIFTSTARRADIX_NNULL);
        out[1] = u64::from(ps != 0);
        nn
    };
    Ok((out[0], out[1]))
}
pub fn dimcache_keyed_open(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(invoke::ptr_ptr_ptr(
        sift_dimcache_keyed_open as *mut sift_abi::PgNode,
        a0,
        a1,
    )?)
}
pub fn dimcache_try(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(invoke::ptr_ptr_ptr_ptr_ptr(
        sift_dimcache_try as *mut sift_abi::PgNode,
        a0,
        a1,
        a2,
        a3,
    )?)
}
pub fn dimcache_find(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_u64_ptr(
        sift_dimcache_find as *mut sift_abi::PgNode,
        a0,
        a1,
        a2,
    )?)
}
pub fn dimcache_stamped(a0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr(
        sift_dimcache_stamped as *mut sift_abi::PgNode,
        a0,
    )?)
}
pub fn shared_dim_open(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let mut ld = false;
        let r = invoke::ptr_ptr_ptr_ptr_ptr_ptr(
            sift_agg_shared_dim_open as *mut sift_abi::PgNode,
            a0,
            a1,
            a2,
            a3,
            (&raw mut ld).cast(),
        )?;
        out[1] = u64::from(ld);
        (r) as usize as u64
    };
    Ok((out[0], out[1]))
}
pub fn shared_dim_abort(a0: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    invoke::void_ptr(sift_agg_shared_dim_abort as *mut sift_abi::PgNode, a0)?;
    Ok(())
}
pub fn dimcache_read_cx(a0: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(invoke::ptr_ptr(
        sift_dimcache_read_cx as *mut sift_abi::PgNode,
        a0,
    )?)
}
pub fn shared_dim_cx(a0: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(invoke::ptr_ptr(
        sift_agg_shared_dim_cx as *mut sift_abi::PgNode,
        a0,
    )?)
}
pub fn star_take_row(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
    a4: u64,
    a5: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_int_ptr_ptr_bool_ptr(
        sift_star_take_row as *mut sift_abi::PgNode,
        a0,
        a1,
        a2,
        a3,
        u64::from(a4 != 0),
        a5,
    )?)
}
pub fn star_radix_new(a0: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(invoke::ptr_ptr(
        sift_star_radix_new as *mut sift_abi::PgNode,
        a0,
    )?)
}
pub fn add_dimension_row(
    dim: *mut sift_abi::PgNode,
    row: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    Ok(invoke::bool_ptr_ptr(sift_star_dim_add as *mut sift_abi::PgNode, dim, row)? != 0)
}
pub fn add_keyed_dimension_row(
    dim: *mut sift_abi::PgNode,
    row: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    Ok(invoke::bool_ptr_ptr(sift_star_dim_add_key as *mut sift_abi::PgNode, dim, row)? != 0)
}
pub fn aggstarrun_ps_fields(a0: *mut sift_abi::PgNode, a1: u64) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let pss = fd_addr(a0, FD_SIFTAGGSTARRUN_PS);
        let ps = arr_rw(pss, 8, a1, false, 0) as usize as *mut sift_abi::PgNode;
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
pub fn star_run_star_join_parts() -> Result<u64, SiftError> {
    Ok(star_join_parts())
}
pub fn star_radix_spill_dim(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: u64,
) -> Result<(), SiftError> {
    invoke::void_ptr_ptr_u32(
        sift_star_radix_spill_dim as *mut sift_abi::PgNode,
        a0,
        a1,
        a2,
    )?;
    Ok(())
}
pub fn star_dim_free(a0: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    invoke::void_ptr(sift_star_dim_free as *mut sift_abi::PgNode, a0)?;
    Ok(())
}
pub fn dimcache_keyed_close(a0: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    invoke::void_ptr(sift_dimcache_keyed_close as *mut sift_abi::PgNode, a0)?;
    Ok(())
}
pub fn dimcache_keep(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr(
        sift_dimcache_keep as *mut sift_abi::PgNode,
        a0,
        a1,
    )?)
}
pub fn shared_dim_publish(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    invoke::void_ptr_ptr(sift_agg_shared_dim_publish as *mut sift_abi::PgNode, a0, a1)?;
    Ok(())
}
pub fn star_dim_peak_extra(a0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(crate::plan::host::inlines::sift_star_dim_peak_extra(a0))
}
pub fn budget_update(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: u64,
) -> Result<(), SiftError> {
    crate::plan::host::inlines::sift_agg_budget_update(a0, 2, a1.cast(), a2);
    Ok(())
}
fn dimension_state(run: *mut sift_abi::PgNode, dim: u64) -> *mut sift_abi::PgNode {
    arr_rw(fd_addr(run, FD_SIFTAGGSTARRUN_PS), 8, dim, false, 0) as usize as *mut sift_abi::PgNode
}
pub fn subplan_is_quiet(run: *mut sift_abi::PgNode, dim: u64) -> Result<u64, SiftError> {
    let state = dimension_state(run, dim);
    if state.is_null() {
        return Ok(0);
    }
    let planned = fd_ptr(fd_ptr(state, FD_PLANSTATE_STATE), FD_ESTATE_ES_PLANNEDSTMT);
    let plan = fd_ptr(state, FD_PLANSTATE_PLAN);
    let quiet = invoke::bool_ptr_ptr(
        sift_agg_subplan_is_quiet as *mut sift_abi::PgNode,
        planned,
        plan,
    )?;
    Ok(u64::from(quiet == 0))
}
pub fn star_run_aggstarrun_ps_fields(
    run: *mut sift_abi::PgNode,
    dim: u64,
) -> Result<u64, SiftError> {
    Ok(fd_get(
        fd_ptr(dimension_state(run, dim), FD_PLANSTATE_PLAN),
        FD_PLAN_TOTAL_COST,
    ))
}
pub fn mem_used(a0: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    invoke::u64_ptr(sift_mem_used as *mut sift_abi::PgNode, a0)?;
    Ok(())
}
pub fn star_radix_load(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
    a4: u64,
) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let mut ok = false;
        let r = invoke::bool_ptr_u32_ptr_ptr_bool_bool_bool_ptr(
            sift_star_radix_load as *mut sift_abi::PgNode,
            a0,
            a1,
            a2,
            a3,
            u64::from((a4 & 1) != 0),
            u64::from((a4 & 2) != 0),
            u64::from((a4 & 4) != 0),
            (&raw mut ok).cast(),
        )?;
        out[1] = u64::from(ok);
        r
    };
    Ok((out[0], out[1]))
}
pub fn star_radix_put(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: u64,
) -> Result<(), SiftError> {
    invoke::void_ptr_ptr_ptr_bool(
        sift_star_radix_put as *mut sift_abi::PgNode,
        a0,
        a1,
        a2,
        u64::from(a3 != 0),
    )?;
    Ok(())
}
pub fn hash_limit() -> Result<u64, SiftError> {
    let ap = pg::hash_limit()?;
    Ok(ap)
}
pub fn star_dense_shape(a0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::plan::host::inlines::sift_star_dense_shape(a0),
    ))
}
pub fn budget_room(a0: *mut sift_abi::PgNode, a1: u64) -> Result<u64, SiftError> {
    Ok(crate::plan::host::inlines::sift_agg_budget_room(a0, a1))
}
pub fn star_radix_fit(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
    a4: u64,
    a5: *mut sift_abi::PgNode,
) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let mut ok = false;
        let r = invoke::bool_ptr_u32_ptr_ptr_u32_bool_ptr_ptr(
            sift_star_radix_fit as *mut sift_abi::PgNode,
            a0,
            a1,
            a2,
            a3,
            star_join_parts(),
            u64::from(a4 != 0),
            a5,
            (&raw mut ok).cast(),
        )?;
        out[1] = u64::from(ok);
        r
    };
    Ok((out[0], out[1]))
}
pub fn star_intersect_empty(a0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr(
        sift_star_intersect_empty as *mut sift_abi::PgNode,
        a0,
    )?)
}
pub fn mem_init(a0: *mut sift_abi::PgNode, a1: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    invoke::void_ptr_ptr_ptr_bool_u32_u32_u32(
        sift_mem_init as *mut sift_abi::PgNode,
        a0,
        c"agg_lookup".as_ptr().cast_mut().cast(),
        a1,
        0,
        1,
        1,
        2,
    )?;
    Ok(())
}
pub fn found_serves(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr(
        sift_agg_found_serves as *mut sift_abi::PgNode,
        a0,
        a1,
    )?)
}
pub fn heap_live_rows(a0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(ap, p = [a0], i = [2]);
    Ok(op_e(operations::star_exec, 2, ap)?.rows.to_bits())
}
pub fn star_run_aggstarrun_ps_fields_2_2(
    a0: *mut sift_abi::PgNode,
    a1: u64,
) -> Result<u64, SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let pss = fd_addr(a0, FD_SIFTAGGSTARRUN_PS);
        let ps = arr_rw(pss, 8, a1, false, 0) as usize as *mut sift_abi::PgNode;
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
pub fn found_column(a0: *mut sift_abi::PgNode, a1: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    invoke::found_column(a0, a1)?;
    Ok(())
}
pub fn aggstarrun_css_fields(
    a0: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let css = fd_ptr(a0, FD_SIFTAGGSTARRUN_CSS);
    Ok(fd_ptr(css, FD_CUSTOMSCANSTATE_CUSTOM_PS))
}
pub fn pipe_finish(a0: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    invoke::void_ptr(sift_agg_pipe_finish as *mut sift_abi::PgNode, a0)?;
    Ok(())
}
pub fn set_aggpipe_held(a1: *mut sift_abi::PgNode, a2: u64) -> Result<(), SiftError> {
    fd_set(a1, FD_SIFTAGGPIPE_HELD, a2 & 0xFFFF_FFFF);
    Ok(())
}
pub fn s1_cb(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: u64,
    a3: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let cb = unsafe { sift_ap_s1_cb(4) };
    invoke::void_ptr_ptr_int_ptr_ptr(
        sift_star_radix_stream_nulls as *mut sift_abi::PgNode,
        a0,
        a1,
        a2,
        cb,
        a3,
    )?;
    Ok(())
}
pub fn bind_pipe(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
    a4: u64,
    a5: u64,
) -> Result<(), SiftError> {
    lazy::bind_pipe(a0, a2, a3, a1, a4, a5)?;
    Ok(())
}
pub fn star_intersect_pushes(
    a0: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
    a4: *mut sift_abi::PgNode,
    a5: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    let src = { 2u64 };
    invoke::int_ptr_u32_bool_ptr_ptr_ptr_ptr_ptr(
        sift_star_intersect_pushes as *mut sift_abi::PgNode,
        a0,
        src,
        0,
        a2,
        ptr::null_mut(),
        a3,
        a4,
        a5,
    )
}
pub fn mem_trim_os(a0: u64, a1: u64) -> Result<(), SiftError> {
    if a0 != 0 {
        invoke::void(sift_mem_trim_os as *mut sift_abi::PgNode)?;
    } else {
        invoke::void_u64(sift_mem_release_os as *mut sift_abi::PgNode, a1)?;
    }
    Ok(())
}
pub fn intersect_pushes(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
    a4: *mut sift_abi::PgNode,
    a5: *mut sift_abi::PgNode,
    i2: i64,
) -> Result<u64, SiftError> {
    let src = if !a1.is_null() { 0u64 } else { 2u64 };
    if !a1.is_null() {
        invoke::int_ptr_u32_bool_ptr_ptr_ptr_ptr_ptr(
            sift_star_intersect_pushes as *mut sift_abi::PgNode,
            a0,
            src,
            1,
            a2,
            a3,
            a4,
            a5,
            (i2 as u64) as usize as *mut sift_abi::PgNode,
        )
    } else {
        invoke::int_ptr_u32_bool_ptr_ptr_ptr_ptr_ptr(
            sift_star_intersect_pushes as *mut sift_abi::PgNode,
            a0,
            src,
            0,
            a2,
            ptr::null_mut(),
            a3,
            a4,
            a5,
        )
    }
}
