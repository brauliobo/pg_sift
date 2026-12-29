#![cfg(feature = "host-pg")]
pub(crate) mod parallel;
use super::*;
use crate::ile::host_spec;
use crate::plan::host::client::{fd_get, fd_ptr, field_pointer};
use crate::plan::host::exec::hybrid;
use crate::plan::host::inlines::{host_op, pack};
use crate::plan::host::snapshot;
use crate::plan::host::{inspect, invoke, operations, pg};
use crate::plan::join::pg::p_u64;
use core::ffi::c_void;
use core::ptr;
pub use parallel::*;
pub fn store_open(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: u64,
) -> Result<
    (
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
    ),
    SiftError,
> {
    let mut out = [ptr::null_mut::<sift_abi::PgNode>(); 4];
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    out[0] = {
        pack!(ap, p = [a0], u[1] = [a1, a2], i = [2]);
        let r = op_e(operations::star_exec, 4, ap)?;
        out[1..3].copy_from_slice(&[
            r.input.cast(),
            (r.action as usize as *mut sift_abi::PgNode).cast(),
        ]);
        r.state.cast()
    };
    Ok((out[0].cast(), out[1].cast(), out[2].cast()))
}
pub fn table_open(a1: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    let opened = { pg::table_open(a1, sift_pg_base::pg::LockMode::ACCESS_SHARE)? };
    Ok(opened)
}
pub fn integer_value(
    a0: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgList,
    a3: *mut sift_abi::PgNode,
) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let ng = inspect::integer_value(a3);
        let td = pg::template_desc(ng as i64)?;
        out[1] = (td) as usize as u64;
        let es = fd_ptr(a0, FD_PLANSTATE_STATE);
        let pl = fd_ptr(es, FD_ESTATE_ES_PARAM_LIST_INFO);
        let sp = host_spec::spec_unpack_impl(a2, pl)?.cast::<c_void>();
        let rs = u64::from(crate::plan::host::inlines::sift_agg_spec_reads_score(
            sp.cast_const().cast(),
        ));
        let pw = fd_get(sp.cast_const().cast(), FD_SIFTAGGSPEC_PAR_WORKERS);
        let ps = fd_get(sp.cast_const().cast(), FD_SIFTAGGSPEC_PAR_STRATEGY);
        out[2] = rs | ((ng as u32 as u64) << 32);
        out[3] = (pw as u32 as u64) | ((ps as u32 as u64) << 32);
        (sp) as usize as u64
    };
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn copy_tuple_attribute(
    a0: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: u64,
) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(ap, p = [a0, a2], u[1] = [8, 10, 6, a3], i = [10]);
    op_e(operations::star_exec, 4, ap)?;
    Ok(())
}
pub fn scan_range_quals(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: *mut sift_abi::PgNode,
    a3: u64,
    a4: u64,
    a5: u64,
    i2: i64,
) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    out[0] = {
        pack!(
            ap,
            p = [
                (a0) as usize as u64,
                a1,
                (a2) as usize as u64,
                a3,
                a4,
                a5,
                i2 as u64
            ]
            .map(p_u64::<c_void>),
            u[1] = [3],
            i = [9]
        );
        let r = op_e(operations::star_exec, 4, ap)?;
        out[1] = (r.state) as usize as u64;
        r.action
    };
    Ok((out[0], out[1]))
}
pub fn slot_info(a2: *mut sift_abi::PgNode, a3: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let ap = pg::slot_info(a3, 0)?;
    invoke::bool_ptr_ptr_ptr(
        sift_agg_group_next as *mut sift_abi::PgNode,
        a2,
        ap.values,
        ap.nulls,
    )
}
pub fn add_scan_stats(a0: *mut sift_abi::PgNode, a2: u64) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    out[0] = {
        pack!(ap, p = [a0], u[1] = [8, 7, a2], i = [10]);
        let r = op_e(operations::star_exec, 4, ap)?;
        out[1] = r.value;
        r.action
    };
    Ok((out[0], out[1]))
}
pub fn scope_catalog(a2: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog {
        action: 6,
        kind: 5,
        flags: 27,
        object: a2.cast(),
        ..Default::default()
    };
    operations::scope_catalog(&mut ap)?;
    Ok(ap.action as usize as *mut sift_abi::PgNode)
}
pub fn explainstate_analyze_fields(a2: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let an = fd_get(a2, FD_EXPLAINSTATE_ANALYZE);
    let vb = fd_get(a2, FD_EXPLAINSTATE_VERBOSE);
    Ok(an | (vb << 1))
}
pub fn index_directory(a0: *mut sift_abi::PgNode, a2: u64) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    out[0] = {
        pack!(
            ap,
            p = [a0, p_u64::<sift_abi::PgNode>(a2).cast()],
            u[1] = [8, 5],
            i = [10]
        );
        let r = op_e(operations::star_exec, 4, ap)?;
        out[1] = r.action;
        (r.state) as usize as u64
    };
    Ok((out[0], out[1]))
}
pub fn index_quals(a0: *mut sift_abi::PgNode, a2: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(
        ap,
        p = [a0, p_u64::<sift_abi::PgNode>(a2).cast()],
        u[1] = [2, 2, a2],
        i = [9]
    );
    let r = op_e(operations::star_exec, 4, ap)?;
    Ok(r.state.cast())
}
pub fn begin_hybrid(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
    a5: u64,
) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(
        ap,
        p = [a0, p_u64::<sift_abi::PgNode>(a1).cast()],
        u[1] = [5, a2, a3, a4, a5],
        i = [10]
    );
    Ok((op_e(operations::star_exec, 4, ap)?.state) as usize as u64)
}
pub fn iter_begin(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(
        ap,
        p = [a0, p_u64::<sift_abi::PgNode>(a1).cast()],
        u[1] = [4, a2],
        i = [10]
    );
    Ok(op_e(operations::star_exec, 4, ap)?.state.cast())
}
pub fn emit_chunk(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(
        ap,
        p = [
            a0,
            a1 as usize as *mut sift_abi::PgNode,
            a3 as usize as *mut sift_abi::PgNode
        ]
        .map(|p| p.cast::<c_void>()),
        u[1] = [6, a2, a3, a4],
        i = [10, a4 as i64]
    );
    Ok(op_e(operations::star_exec, 4, ap)?.action)
}
pub fn bind_store_host(
    a0: *mut sift_abi::PgNode,
    a2: u64,
    a3: u64,
    a4: u64,
) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(ap, p = [a0], u[1] = [8, 8, a2, a3, a4], i = [10]);
    op_e(operations::star_exec, 4, ap)?;
    Ok(())
}
pub fn hybrid_fields(
    a0: *mut sift_abi::PgNode,
    a2: u64,
    a3: u64,
    a4: u64,
) -> Result<(), SiftError> {
    let snap = fd_ptr(field_pointer(a0, FD_PLANSTATE_STATE), FD_ESTATE_ES_SNAPSHOT);
    let fields = hybrid::hybrid_fields(a0);
    invoke::void_ptr_ptr_ptr_ptr_u32(
        sift_vis_begin as *mut sift_abi::PgNode,
        fields.vis.cast(),
        a2 as usize as *mut sift_abi::PgNode,
        snap,
        a3 as usize as *mut sift_abi::PgNode,
        a4,
    )?;
    Ok(())
}
pub fn hybrid_a_bridge(a1: *mut sift_abi::PgNode) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let br =
            invoke::ptr_ptr_bool_bool(sift_hybrid_a_bridge as *mut sift_abi::PgNode, a1, 0, 0)?;
        let st = invoke::hybrid_stats_flags(a1)?;
        out[1] = st;
        (br) as usize as u64
    };
    Ok((out[0], out[1]))
}
pub fn table_quals(a0: *mut sift_abi::PgNode, a2: u64) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(
        ap,
        p = [a0, p_u64::<sift_abi::PgNode>(a2).cast()],
        u[1] = [2, 1, a2],
        i = [9]
    );
    op_e(operations::star_exec, 4, ap)?;
    Ok(())
}
pub fn worker_count(a2: u64, a3: *mut sift_abi::PgNode) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];

    let value: Result<u64, SiftError> = {
        out[1] = if !a3.is_null() {
            invoke::worker_count(a3)?
        } else {
            0
        };
        invoke::u32_ptr(
            sift_vis_nblocks as *mut sift_abi::PgNode,
            a2 as usize as *mut sift_abi::PgNode,
        )
    };
    out[0] = value?;
    Ok((out[0], out[1]))
}
pub fn scan_quals(
    a0: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: u64,
) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    out[0] = {
        pack!(ap, p = [a0, a2], u[1] = [2, 0, a3], i = [9]);
        let r = op_e(operations::star_exec, 4, ap)?;
        out[1] = (r.state) as usize as u64;
        r.action
    };
    Ok((out[0], out[1]))
}
pub fn index_key_columns(a2: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(ap, p = [a2], i = [2]);
    Ok(op_e(operations::star_exec, 2, ap)?.state.cast())
}
pub fn scan_column_type(a0: *mut sift_abi::PgNode, a2: u64) -> Result<u64, SiftError> {
    let ap = crate::plan::host::operations::ApStarExec {
        state: a0.cast(),
        value: 8,
        flags: 10,
        count: 10,
        kind: 10,
        ..Default::default()
    };
    let hs = op_e(operations::star_exec, 4, ap)?.state;
    let sa = pg::slot_info(hs.cast(), 0)?;
    let tuple_attr = inspect::tuple_attr(sa.desc, a2 as i64 - 1);
    Ok(tuple_attr.ty)
}
pub fn fetch_visible(a0: *mut sift_abi::PgNode, a1: u64) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    out[0] = {
        pack!(ap, p = [a0], u[1] = [8, 9, a1, 0], i = [10]);
        let r = op_e(operations::star_exec, 4, ap)?;
        out[1] = r.value;
        r.action
    };
    Ok((out[0], out[1]))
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
pub fn index_scan_keys(
    a0: *mut sift_abi::PgNode,
    a2: u64,
    a3: *mut sift_abi::PgNode,
    a4: u64,
) -> Result<(*mut sift_abi::PgNode, *mut sift_abi::PgNode), SiftError> {
    let mut out = [ptr::null_mut::<sift_abi::PgNode>(); 4];
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    out[0] = {
        pack!(
            ap,
            p = [a0, a3, a3, ptr::null_mut(), ptr::null_mut()],
            u[1] = [0, a2, a4],
            i = [8]
        );
        let r = op_e(operations::star_exec, 4, ap)?;
        out[1] = r.input.cast();
        r.state.cast()
    };
    Ok((out[0].cast(), out[1].cast()))
}
pub fn array_query_step(
    a0: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
    a4: *mut sift_abi::PgNode,
    a5: *mut sift_abi::PgNode,
) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    out[0] = {
        pack!(
            ap,
            p = [a0, a2, a3, a4, a5],
            u[1] = [1, (a4) as usize as u64, (a4) as usize as u64],
            i = [8]
        );
        let r = op_e(operations::star_exec, 4, ap)?;
        out[1] = r.value;
        r.action
    };
    Ok((out[0], out[1]))
}
pub fn array_query_finish(
    a0: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
    a4: u64,
    a5: *mut sift_abi::PgNode,
) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    out[0] = {
        pack!(ap, p = [a0, a2, a3, a5, a5], u[1] = [2, a4, a4], i = [8]);
        let r = op_e(operations::star_exec, 4, ap)?;
        out[1..3].copy_from_slice(&[r.value, r.flags]);
        r.action
    };
    Ok((out[0], out[1], out[2]))
}
pub fn add_array_query(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: u64,
    a3: *mut sift_abi::PgNode,
    a4: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(
        ap,
        p = [a0, a3, a4].map(|p| p.cast::<c_void>()),
        u[1] = [a1, a2],
        i = [7]
    );
    op_e(operations::star_exec, 4, ap)?;
    Ok(())
}
pub fn index_open(a1: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    let opened = { pg::index_open(a1, sift_pg_base::pg::LockMode::ACCESS_SHARE)? };
    Ok(opened)
}
pub fn begin_contexts(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
) -> Result<
    (
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
    ),
    SiftError,
> {
    let mut out = [ptr::null_mut::<sift_abi::PgNode>(); 4];
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    out[0] = {
        pack!(ap, p = [a0, a1, a2].map(|p| p.cast::<c_void>()), i = [3]);
        let r = op_e(operations::star_exec, 4, ap)?;
        out[1..4].copy_from_slice(&[r.input.cast(), r.context.cast(), r.output.cast()]);
        r.state.cast()
    };
    Ok((out[0].cast(), out[1].cast(), out[2].cast(), out[3].cast()))
}
pub fn scan_catalog(a2: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();
    host_op!(ap, scope_catalog, p = [a2], i = [1], u = [1])?;
    let r2 = crate::plan::host::operations::ApScopeCatalog {
        object: a2.cast(),
        kind: 2,
        ..Default::default()
    };
    let _ = r2;
    invoke::index_attributes(a2)
}
pub fn column_definition(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: u64,
    a3: u64,
) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    out[0] = {
        pack!(ap, p = [a0, a1], u[1] = [a2, a3], i = [6]);
        let r = op_e(operations::star_exec, 4, ap)?;
        out[1] = r.value;
        r.action
    };
    Ok((out[0], out[1]))
}
pub fn scope_exec(
    a0: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
    a4: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeExec::default();
    let qcx = fd_ptr(
        field_pointer(a0, FD_PLANSTATE_STATE),
        FD_ESTATE_ES_QUERY_CXT,
    );
    let ins = [a3, a4, ptr::null_mut::<sift_abi::PgNode>().cast(), qcx];
    ap.action = 7;
    ap.mode = 14;
    ap.scope = a2.cast();
    ap.context = ins.as_ptr().cast_mut().cast();
    operations::scope_exec(&mut ap)?;
    Ok(ap.action)
}
pub fn init_scan_keys(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    out[0] = {
        pack!(ap, p = [a0, a1, a2].map(|p| p.cast::<c_void>()), i = [4]);
        let r = op_e(operations::star_exec, 4, ap)?;
        out[1..4].copy_from_slice(&[(r.input) as usize as u64, r.action, r.value]);
        (r.state) as usize as u64
    };
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn scan_key_info(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: u64,
    a3: *mut sift_abi::PgNode,
    a4: u64,
) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    out[0] = {
        pack!(
            ap,
            p = [a0, a1 as usize as *mut sift_abi::PgNode, a3].map(|p| p.cast::<c_void>()),
            u[1] = [a2],
            u[3] = [a4],
            i = [5]
        );
        let r = op_e(operations::star_exec, 4, ap)?;
        out[1..3].copy_from_slice(&[r.value, r.flags]);
        r.action
    };
    Ok((out[0], out[1], out[2]))
}
pub fn copy_scan_key(
    a0: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: u64,
    a4: u64,
    a5: u64,
) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(
        ap,
        p = [a0, a2, a4 as usize as *mut sift_abi::PgNode].map(|p| p.cast::<c_void>()),
        u[1] = [8, 10, 8, a3, a5],
        i = [10]
    );
    op_e(operations::star_exec, 4, ap)?;
    Ok(())
}
pub fn begin_or_rows(
    a0: *mut sift_abi::PgNode,
) -> Result<(*mut sift_abi::PgNode, *mut sift_abi::PgNode), SiftError> {
    let mut out = [ptr::null_mut::<sift_abi::PgNode>(); 4];
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    out[0] = {
        let sl = field_pointer(a0, FD_SCANSTATE_SS_SCANTUPLESLOT);
        let sa = pg::slot_info(sl, 0)?;
        let ms = pg::single_slot(sa.desc, 1)?;
        out[1] = ms.cast();
        pack!(ap, p = [a0], u[1] = [8, 10, 2], i = [10]);
        op_e(operations::star_exec, 4, ap)?.state.cast()
    };
    Ok((out[0].cast(), out[1].cast()))
}
pub fn set_output_tid(a0: *mut sift_abi::PgNode, a2: u64) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(ap, p = [a0], u[1] = [8, 9, a2, 2], i = [10]);
    op_e(operations::star_exec, 4, ap)?;
    Ok(())
}
pub fn view_value_datum(
    a0: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: u64,
    a4: u64,
    i2: i64,
) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    out[0] = {
        pack!(ap, p = [a0, a2], u[1] = [0, a3, a4], i = [10, i2]);
        let r = op_e(operations::star_exec, 4, ap)?;
        out[1..3].copy_from_slice(&[r.value, r.flags]);
        r.action
    };
    Ok((out[0], out[1], out[2]))
}
pub fn block_all_visible(
    a0: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: u64,
) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(ap, p = [a0, a2], u[1] = [8, 10, 0, a3], i = [10]);
    Ok(op_e(operations::star_exec, 4, ap)?.action)
}
pub fn shell_pointers(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(ap, p = [a0, a1], i = [0]);
    Ok(op_e(operations::star_exec, 4, ap)?.state.cast())
}
pub fn attach_state(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(
        ap,
        p = [a0, a1, a2, a3].map(|p| p.cast::<c_void>()),
        i = [1]
    );
    op_e(operations::star_exec, 4, ap)?;
    Ok(())
}
pub fn join_exec(
    a0: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
    a4: u64,
    a5: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApJoinExec::default();
    let ins = [a5, a4 as usize as *mut sift_abi::PgNode];
    host_op!(
        ap,
        join_exec,
        u = [7],
        p = [a0, a3, ins.as_ptr().cast_mut().cast()],
        i = [2]
    )?;
    Ok(())
}
pub fn put_group_value(
    a0: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
    a4: u64,
) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApJoinExec::default();
    let ins = [a4];
    host_op!(
        ap,
        join_exec,
        u = [7],
        p = [a0, a3, ins.as_ptr().cast_mut().cast()],
        i = [1]
    )?;
    Ok(())
}
pub fn plan_docs(a2: *mut sift_abi::PgNode, f: &mut [f64; 4]) -> Result<(), SiftError> {
    f[0] = f64::from_bits(invoke::f64_ptr(
        sift_plan_docs as *mut sift_abi::PgNode,
        a2,
    )?);
    f[1] = f64::from_bits(invoke::f64_ptr(
        sift_plan_est_postings as *mut sift_abi::PgNode,
        a2,
    )?);
    Ok(())
}
pub fn scan_store_quals(a0: *mut sift_abi::PgNode, a4: u64) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec {
        state: a0.cast(),
        input: ptr::null_mut(),
        context: ptr::null_mut(),
        output: p_u64::<sift_abi::PgNode>(a4).cast(),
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
    shell: *mut sift_abi::PgNode,
    second: *mut sift_abi::PgNode,
    third: *mut sift_abi::PgNode,
    action: u64,
) -> Result<crate::plan::host::operations::ApStarExec, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(ap, p = [shell, second, third], u[1] = [7, action], i = [10]);
    op_e(operations::star_exec, 4, ap)
}
pub fn lock_relation_predicate(
    a0: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(ap, p = [a0, a2], u[1] = [8, 10, 7], i = [10]);
    op_e(operations::star_exec, 4, ap)?;
    Ok(())
}
pub fn index_state_open(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: u64,
    a4: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(
        ap,
        p = [a0, a1, a2, a4].map(|p| p.cast::<c_void>()),
        u[1] = [2, a3],
        i = [10]
    );
    Ok(op_e(operations::star_exec, 4, ap)?.state.cast())
}
pub fn end_visibility(a0: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    let fields = hybrid::hybrid_fields(a0);
    invoke::void_ptr(sift_vis_end as *mut sift_abi::PgNode, fields.vis.cast())?;
    Ok(())
}
pub fn release_visibility_buffer(a0: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(ap, p = [a0], u[1] = [8, 10, 1], i = [10]);
    op_e(operations::star_exec, 4, ap)?;
    Ok(())
}
pub fn bound_selectivity(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    f: &mut [f64; 4],
) -> Result<(), SiftError> {
    let ap = crate::plan::host::operations::ApStarExec {
        state: a0.cast(),
        input: a1.cast(),
        context: a2.cast(),
        value: 0,
        kind: 9,
        ..Default::default()
    };
    f[0] = op_e(operations::star_exec, 4, ap)?.rows;
    Ok(())
}
pub fn recheck_row(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: u64,
    a3: u64,
    a4: u64,
) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(
        ap,
        p = [
            a0,
            a1,
            a2 as usize as *mut sift_abi::PgNode,
            a3 as usize as *mut sift_abi::PgNode
        ]
        .map(|p| p.cast::<c_void>()),
        u[1] = [1, a4, a3],
        i = [10]
    );
    Ok(op_e(operations::star_exec, 4, ap)?.action)
}
pub fn deparse_pushed_quals(
    a0: *mut sift_abi::PgNode,
    a3: u64,
    a4: u64,
    a5: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(
        ap,
        p = [(a0) as usize as u64, a3, a4, a5].map(p_u64::<c_void>),
        u[1] = [8, 10, 9],
        i = [10]
    );
    Ok(op_e(operations::star_exec, 4, ap)?.state.cast())
}
pub fn scan_store(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a4: u64,
    a5: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec {
        state: a0.cast(),
        input: a1.cast(),
        context: a2.cast(),
        output: p_u64::<sift_abi::PgNode>(a4).cast(),
        slot: a5.cast(),
        value: 7,
        flags: 5,
        ..Default::default()
    };
    pack!(ap, u[3] = [a4], i = [10]);
    op_e(operations::star_exec, 4, ap)?;

    Ok(())
}
pub fn iter_next(a2: u64, a3: u64) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr(
        sift_iter_next as *mut sift_abi::PgNode,
        a2 as usize as *mut sift_abi::PgNode,
        a3 as usize as *mut sift_abi::PgNode,
    )?)
}
pub fn plan_dir_version(a2: u64) -> Result<u64, SiftError> {
    Ok(invoke::u32_ptr(
        sift_plan_dir_version as *mut sift_abi::PgNode,
        a2 as usize as *mut sift_abi::PgNode,
    )?)
}
pub fn ctype_is_c(a2: u64) -> Result<u64, SiftError> {
    Ok(u64::from(!crate::plan::host::inlines::sift_ctype_is_c(a2)?))
}
pub fn par_estimate(a2: u64) -> Result<u64, SiftError> {
    Ok(invoke::u64_int(
        sift_par_estimate as *mut sift_abi::PgNode,
        a2,
    )?)
}
pub fn tupdesc_finalize(a2: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    crate::plan::host::inlines::sift_tupdesc_finalize(a2.cast())?;
    Ok(())
}
pub fn custom_rescan(a0: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    pg::custom_rescan(a0)?;
    Ok(())
}
pub fn table_close(a1: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    pg::table_close(a1, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    Ok(())
}
pub fn iter_end(a2: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    invoke::void_ptr(sift_iter_end as *mut sift_abi::PgNode, a2)?;
    Ok(())
}
pub fn hybrid_end(a2: u64) -> Result<(), SiftError> {
    invoke::void_ptr(
        sift_hybrid_end as *mut sift_abi::PgNode,
        a2 as usize as *mut sift_abi::PgNode,
    )?;
    Ok(())
}
pub fn vis_blocks_allvisible(
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
    a4: u64,
    a5: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    invoke::void_ptr_ptr_u32_ptr(
        sift_vis_blocks_allvisible as *mut sift_abi::PgNode,
        a2,
        a3,
        a4,
        a5,
    )?;
    Ok(())
}
pub fn accepts_key(a2: u64, a3: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr(p_u64::<sift_abi::PgNode>(a2).cast(), a3)?)
}
pub fn vis_filter_page(
    a2: *mut sift_abi::PgNode,
    a3: u64,
    a4: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    invoke::int_ptr_u32_ptr(sift_vis_filter_page as *mut sift_abi::PgNode, a2, a3, a4)?;
    Ok(())
}
pub fn col_rel(a2: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(fd_ptr(
        invoke::ptr_ptr(sift_col_rel as *mut sift_abi::PgNode, a2)?,
        FD_SIFTCOLREL_FIRST,
    ))
}
pub fn runtime_keys(a2: *mut sift_abi::PgNode, a3: u64, a4: u64) -> Result<(), SiftError> {
    pg::runtime_keys(a2, p_u64::<sift_abi::PgNode>(a3).cast(), a4 as i64)?;
    Ok(())
}
pub fn float4_datum(f: &mut [f64; 4]) -> Result<u64, SiftError> {
    pg::float4(f[0])
}
pub fn hybrid_stats(a2: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(invoke::hybrid_stats(a2)? as usize as *mut sift_abi::PgNode)
}
pub fn explain_text(
    a0: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
    a4: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    pg::explain_text(a0, a3, a4)?;
    Ok(())
}
pub fn index_close(a1: u64) -> Result<(), SiftError> {
    pg::index_close(
        p_u64::<sift_abi::PgNode>(a1).cast(),
        sift_pg_base::pg::LockMode::ACCESS_SHARE,
    )?;
    Ok(())
}
pub fn table_has_predicates(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(shell_operation(a0, a1, a2, 6)?.action)
}
pub fn survey_rows(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    f: &mut [f64; 4],
) -> Result<(), SiftError> {
    f[0] = shell_operation(a0, a1, a2, 4)?.rows;
    Ok(())
}
pub fn hybrid_a_accept(a2: *mut sift_abi::PgNode, a3: u64) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_u64(
        sift_hybrid_a_accept as *mut sift_abi::PgNode,
        a2,
        a3,
    )?)
}
