#![cfg(feature = "host-pg")]
use sift_pg_base::pg::borrow::PgRef;
pub(crate) mod parallel;
use super::*;
use crate::ile::host_spec;
use crate::pg::{NodeOpt, node_ptr, planner_list, planner_node};
use crate::plan::host::client::{fd_get, fd_ptr, field_pointer};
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
pub fn store_open<'pg>(
    a0: &'pg HybShell<'_>,
    a1: u64,
    a2: u64,
) -> Result<(NodeOpt<'pg>, NodeOpt<'pg>, u64), SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [a0.node().as_ptr()], u[1] = [a1, a2], i = [2]);
    let r = op_e(operations::star_exec, 4, ap)?;
    Ok(unsafe { (PgRef::from_raw(r.state.cast()), PgRef::from_raw(r.input.cast()), r.action) })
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
                    let slot = field_pointer(a0.node().as_ptr(), FD_SCANSTATE_SS_SCANTUPLESLOT);
                    let desc = fd_ptr(slot.cast(), FD_TUPLETABLESLOT_TTS_TUPLEDESCRIPTOR);
                    for att in 1..=ng as i16 {
                        sift_pg_sys::pg::TupleDescCopyEntry(td, att, desc.cast(), att);
                    }
                })
            })?
        };
        out[1] = (td) as usize as u64;
        let es = fd_ptr(a0.node().as_ptr(), FD_PLANSTATE_STATE);
        let pl = fd_ptr(es, FD_ESTATE_ES_PARAM_LIST_INFO);
        let sp = host_spec::unpack_spec(planner_list(&a2.as_ptr().cast()), unsafe { PgRef::from_raw(pl.cast()) })?
            .as_ptr()
            .cast::<c_void>();
        let rs =
            u64::from(crate::plan::host::inlines::sift_agg_spec_reads_score(unsafe { PgRef::from_raw(sp.cast()) }));
        let pw = fd_get(sp.cast_const().cast(), FD_SIFTAGGSPEC_PAR_WORKERS);
        let ps = fd_get(sp.cast_const().cast(), FD_SIFTAGGSPEC_PAR_STRATEGY);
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
    let mut out = [0u64; 4];
    let mut ap = operations::ApStarExec::default();
    out[0] = {
        pack!(
            ap,
            p = [(a0.node().as_ptr()) as usize as u64, a1, (a2.as_ptr()) as usize as u64, a3, a4, a5, i2 as u64]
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
pub fn add_scan_stats(a0: HybShell<'_>, a2: u64) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = operations::ApStarExec::default();
    out[0] = {
        pack!(ap, p = [a0.node().as_ptr()], u[1] = [8, 7, a2], i = [10]);
        let r = op_e(operations::star_exec, 4, ap)?;
        out[1] = r.value;
        r.action
    };
    Ok((out[0], out[1]))
}
pub fn scope_catalog<'pg>(a2: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    let mut ap =
        operations::ApScopeCatalog { action: 6, kind: 5, flags: 27, object: a2.as_ptr().cast(), ..Default::default() };
    operations::scope_catalog(&mut ap)?;
    Ok(unsafe { PgRef::from_raw(crate::pg::node_ptr(ap.action)) })
}
pub fn explainstate_analyze_fields(a2: NodeOpt<'_>) -> Result<u64, SiftError> {
    let an = fd_get(a2.as_ptr(), FD_EXPLAINSTATE_ANALYZE);
    let vb = fd_get(a2.as_ptr(), FD_EXPLAINSTATE_VERBOSE);
    Ok(an | (vb << 1))
}
pub fn index_directory(a0: HybShell<'_>, a2: u64) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = operations::ApStarExec::default();
    out[0] = {
        pack!(ap, p = [a0.node().as_ptr(), p_u64::<PgNode>(a2).cast()], u[1] = [8, 5], i = [10]);
        let r = op_e(operations::star_exec, 4, ap)?;
        out[1] = r.action;
        (r.state) as usize as u64
    };
    Ok((out[0], out[1]))
}
pub fn index_quals<'pg>(a0: &'pg HybShell<'_>, a2: u64) -> Result<NodeOpt<'pg>, SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [a0.node().as_ptr(), p_u64::<PgNode>(a2).cast()], u[1] = [2, 2, a2], i = [9]);
    let r = op_e(operations::star_exec, 4, ap)?;
    Ok(unsafe { PgRef::from_raw(r.state.cast()) })
}
pub fn begin_hybrid(a0: HybShell<'_>, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> Result<u64, SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [a0.node().as_ptr(), p_u64::<PgNode>(a1).cast()], u[1] = [5, a2, a3, a4, a5], i = [10]);
    Ok((op_e(operations::star_exec, 4, ap)?.state) as usize as u64)
}
pub fn iter_begin<'pg>(a0: &'pg HybShell<'_>, a1: u64, a2: u64) -> Result<NodeOpt<'pg>, SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [a0.node().as_ptr(), p_u64::<PgNode>(a1).cast()], u[1] = [4, a2], i = [10]);
    Ok(unsafe { PgRef::from_raw(op_e(operations::star_exec, 4, ap)?.state.cast()) })
}
pub fn emit_chunk(a0: HybShell<'_>, a1: u64, a2: u64, a3: u64, a4: u64) -> Result<u64, SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(
        ap,
        p = [a0.node().as_ptr(), node_ptr(a1), node_ptr(a3)].map(|p| p.cast::<c_void>()),
        u[1] = [6, a2, a3, a4],
        i = [10, a4 as i64]
    );
    Ok(op_e(operations::star_exec, 4, ap)?.action)
}
pub fn bind_store_host(a0: HybShell<'_>, a2: u64, a3: u64, a4: u64) -> Result<(), SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [a0.node().as_ptr()], u[1] = [8, 8, a2, a3, a4], i = [10]);
    op_e(operations::star_exec, 4, ap)?;
    Ok(())
}
pub fn hybrid_fields(shell: HybShell<'_>, a2: u64, a3: u64, a4: u64) -> Result<(), SiftError> {
    let snap = fd_ptr(field_pointer(shell.node().as_ptr(), FD_PLANSTATE_STATE), FD_ESTATE_ES_SNAPSHOT);
    let [heap, index] = [a2, a3].map(|rel| node_ptr(rel).cast());
    unsafe { vis_begin(shell.fields().vis.as_ptr().cast(), heap, snap.cast(), index, a4 as u32) }
}
/// # Safety
/// `a1` is a run that was begun.
pub unsafe fn hybrid_a_bridge(a1: NodeOpt<'_>) -> Result<(u64, u64), SiftError> {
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
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [a0.node().as_ptr(), p_u64::<PgNode>(a2).cast()], u[1] = [2, 1, a2], i = [9]);
    op_e(operations::star_exec, 4, ap)?;
    Ok(())
}
pub fn worker_count(a2: u64, a3: NodeOpt<'_>) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];

    let value: Result<u64, SiftError> = {
        out[1] = if a3.is_some() { fd_get(a3.as_ptr(), FD_PARALLELCONTEXT_NWORKERS) } else { 0 };
        unsafe { pg_try_call(|| sift_vis_nblocks(node_ptr(a2).cast())) }.map(u64::from)
    };
    out[0] = value?;
    Ok((out[0], out[1]))
}
pub fn scan_quals(a0: HybShell<'_>, a2: NodeOpt<'_>, a3: u64) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = operations::ApStarExec::default();
    out[0] = {
        pack!(ap, p = [a0.node().as_ptr(), a2.as_ptr()], u[1] = [2, 0, a3], i = [9]);
        let r = op_e(operations::star_exec, 4, ap)?;
        out[1] = (r.state) as usize as u64;
        r.action
    };
    Ok((out[0], out[1]))
}
pub fn index_key_columns<'pg>(a2: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [a2.as_ptr()], i = [2]);
    Ok(unsafe { PgRef::from_raw(op_e(operations::star_exec, 2, ap)?.state.cast()) })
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
    let mut out = [0u64; 4];
    let mut ap = operations::ApStarExec::default();
    out[0] = {
        pack!(ap, p = [a0.node().as_ptr()], u[1] = [8, 9, a1, 0], i = [10]);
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
pub fn index_scan_keys<'pg>(
    a0: HybShell<'_>,
    a2: u64,
    a3: NodeOpt<'pg>,
    a4: u64,
) -> Result<(NodeOpt<'pg>, NodeOpt<'pg>), SiftError> {
    let mut out = [ptr::null_mut::<PgNode>(); 4];
    let mut ap = operations::ApStarExec::default();
    out[0] = {
        pack!(
            ap,
            p = [a0.node().as_ptr(), a3.as_ptr(), a3.as_ptr(), ptr::null_mut(), ptr::null_mut()],
            u[1] = [0, a2, a4],
            i = [8]
        );
        let r = op_e(operations::star_exec, 4, ap)?;
        out[1] = r.input.cast();
        r.state.cast()
    };
    Ok(unsafe { (PgRef::from_raw(out[0].cast()), PgRef::from_raw(out[1].cast())) })
}
pub fn array_query_step(
    a0: HybShell<'_>,
    a2: NodeOpt<'_>,
    a3: NodeOpt<'_>,
    a4: NodeOpt<'_>,
    a5: NodeOpt<'_>,
) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = operations::ApStarExec::default();
    out[0] = {
        pack!(
            ap,
            p = [a0.node().as_ptr(), a2.as_ptr(), a3.as_ptr(), a4.as_ptr(), a5.as_ptr()],
            u[1] = [1, (a4.as_ptr()) as usize as u64, (a4.as_ptr()) as usize as u64],
            i = [8]
        );
        let r = op_e(operations::star_exec, 4, ap)?;
        out[1] = r.value;
        r.action
    };
    Ok((out[0], out[1]))
}
pub fn array_query_finish(
    a0: HybShell<'_>,
    a2: NodeOpt<'_>,
    a3: NodeOpt<'_>,
    a4: u64,
    a5: NodeOpt<'_>,
) -> Result<(u64, u64, u64), SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(
        ap,
        p = [a0.node().as_ptr(), a2.as_ptr(), a3.as_ptr(), a5.as_ptr(), a5.as_ptr()],
        u[1] = [2, a4, a4],
        i = [8]
    );
    let r = op_e(operations::star_exec, 4, ap)?;
    Ok((r.action, r.value, r.flags))
}
pub fn add_array_query(a0: HybShell<'_>, a1: u64, a2: u64, a3: NodeOpt<'_>, a4: NodeOpt<'_>) -> Result<(), SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [a0.node().as_ptr(), a3.as_ptr(), a4.as_ptr()].map(|p| p.cast::<c_void>()), u[1] = [a1, a2], i = [7]);
    op_e(operations::star_exec, 4, ap)?;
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
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [a0.node().as_ptr(), a1.as_ptr(), a2.as_ptr()].map(|p| p.cast::<c_void>()), i = [3]);
    let r = op_e(operations::star_exec, 4, ap)?;
    Ok(unsafe {
        (
            PgRef::from_raw(r.state.cast()),
            PgRef::from_raw(r.input.cast()),
            PgRef::from_raw(r.context.cast()),
            PgRef::from_raw(r.output.cast()),
        )
    })
}
pub fn scan_catalog(a2: NodeOpt<'_>) -> Result<u64, SiftError> {
    let mut ap = operations::ApScopeCatalog::default();
    host_op!(ap, scope_catalog, p = [a2.as_ptr()], i = [1], u = [1])?;
    let r2 = operations::ApScopeCatalog { object: a2.as_ptr().cast(), kind: 2, ..Default::default() };
    let _ = r2;
    Ok(fd_get(fd_ptr(a2.as_ptr(), FD_RELATIONDATA_RD_INDEX), FD_FORMDATA_PG_INDEX_INDNATTS))
}
pub fn column_definition(a0: HybShell<'_>, a1: NodeOpt<'_>, a2: u64, a3: u64) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = operations::ApStarExec::default();
    out[0] = {
        pack!(ap, p = [a0.node().as_ptr(), a1.as_ptr()], u[1] = [a2, a3], i = [6]);
        let r = op_e(operations::star_exec, 4, ap)?;
        out[1] = r.value;
        r.action
    };
    Ok((out[0], out[1]))
}
pub fn init_scan_keys(a0: HybShell<'_>, a1: NodeOpt<'_>, a2: NodeOpt<'_>) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [a0.node().as_ptr(), a1.as_ptr(), a2.as_ptr()].map(|p| p.cast::<c_void>()), i = [4]);
    let r = op_e(operations::star_exec, 4, ap)?;
    Ok(((r.state) as usize as u64, (r.input) as usize as u64, r.action, r.value))
}
pub fn scan_key_info(
    a0: HybShell<'_>,
    a1: u64,
    a2: u64,
    a3: NodeOpt<'_>,
    a4: u64,
) -> Result<(u64, u64, u64), SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(
        ap,
        p = [a0.node().as_ptr(), node_ptr(a1), a3.as_ptr()].map(|p| p.cast::<c_void>()),
        u[1] = [a2],
        u[3] = [a4],
        i = [5]
    );
    let r = op_e(operations::star_exec, 4, ap)?;
    Ok((r.action, r.value, r.flags))
}
pub fn copy_scan_key(a0: HybShell<'_>, a2: NodeOpt<'_>, a3: u64, a4: u64, a5: u64) -> Result<(), SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(
        ap,
        p = [a0.node().as_ptr(), a2.as_ptr(), node_ptr(a4)].map(|p| p.cast::<c_void>()),
        u[1] = [8, 10, 8, a3, a5],
        i = [10]
    );
    op_e(operations::star_exec, 4, ap)?;
    Ok(())
}
pub fn begin_or_rows<'pg>(a0: &'pg HybShell<'_>) -> Result<(NodeOpt<'pg>, NodeOpt<'pg>), SiftError> {
    let mut out = [ptr::null_mut::<PgNode>(); 4];
    let mut ap = operations::ApStarExec::default();
    out[0] = {
        let sl = field_pointer(a0.node().as_ptr(), FD_SCANSTATE_SS_SCANTUPLESLOT);
        let sa = pg::slot_info(sl, 0)?;
        let ms = pg::single_slot(sa.desc, 1)?;
        out[1] = ms.cast();
        pack!(ap, p = [a0.node().as_ptr()], u[1] = [8, 10, 2], i = [10]);
        op_e(operations::star_exec, 4, ap)?.state.cast()
    };
    Ok(unsafe { (PgRef::from_raw(out[0].cast()), PgRef::from_raw(out[1].cast())) })
}
pub fn set_output_tid(a0: HybShell<'_>, a2: u64) -> Result<(), SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [a0.node().as_ptr()], u[1] = [8, 9, a2, 2], i = [10]);
    op_e(operations::star_exec, 4, ap)?;
    Ok(())
}
pub fn view_value_datum(
    a0: HybShell<'_>,
    a2: NodeOpt<'_>,
    a3: u64,
    a4: u64,
    i2: i64,
) -> Result<(u64, u64, u64), SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [a0.node().as_ptr(), a2.as_ptr()], u[1] = [0, a3, a4], i = [10, i2]);
    let r = op_e(operations::star_exec, 4, ap)?;
    Ok((r.action, r.value, r.flags))
}
pub fn block_all_visible(a0: HybShell<'_>, a2: NodeOpt<'_>, a3: u64) -> Result<u64, SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [a0.node().as_ptr(), a2.as_ptr()], u[1] = [8, 10, 0, a3], i = [10]);
    Ok(op_e(operations::star_exec, 4, ap)?.action)
}
pub fn shell_pointers<'pg>(a0: &'pg HybShell<'_>, a1: NodeOpt<'_>) -> Result<NodeOpt<'pg>, SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [a0.node().as_ptr(), a1.as_ptr()], i = [0]);
    Ok(unsafe { PgRef::from_raw(op_e(operations::star_exec, 4, ap)?.state.cast()) })
}
pub type StateDrop = unsafe extern "C" fn(*mut c_void);
pub fn attach_state(
    a0: HybShell<'_>,
    a1: NodeOpt<'_>,
    a2: NodeOpt<'_>,
    drop_state: Option<StateDrop>,
) -> Result<(), SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(
        ap,
        p = [
            a0.node().as_ptr(),
            a1.as_ptr(),
            a2.as_ptr(),
            drop_state.map_or(ptr::null_mut(), |drop| drop as *mut PgNode)
        ]
        .map(|p| p.cast::<c_void>()),
        i = [1]
    );
    op_e(operations::star_exec, 4, ap)?;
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
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [shell.node().as_ptr(), second.as_ptr(), third.as_ptr()], u[1] = [7, action], i = [10]);
    op_e(operations::star_exec, 4, ap)
}
pub fn lock_relation_predicate(a0: HybShell<'_>, a2: NodeOpt<'_>) -> Result<(), SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [a0.node().as_ptr(), a2.as_ptr()], u[1] = [8, 10, 7], i = [10]);
    op_e(operations::star_exec, 4, ap)?;
    Ok(())
}
pub fn index_state_open<'pg>(
    a0: HybShell<'_>,
    a1: NodeOpt<'_>,
    a2: NodeOpt<'pg>,
    a3: u64,
    a4: NodeOpt<'_>,
) -> Result<NodeOpt<'pg>, SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(
        ap,
        p = [a0.node().as_ptr(), a1.as_ptr(), a2.as_ptr(), a4.as_ptr()].map(|p| p.cast::<c_void>()),
        u[1] = [2, a3],
        i = [10]
    );
    Ok(unsafe { PgRef::from_raw(op_e(operations::star_exec, 4, ap)?.state.cast()) })
}
pub fn end_visibility(shell: HybShell<'_>) -> Result<(), SiftError> {
    unsafe { vis_end(shell.fields().vis.as_ptr().cast()) }
}
pub fn release_visibility_buffer(a0: HybShell<'_>) -> Result<(), SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [a0.node().as_ptr()], u[1] = [8, 10, 1], i = [10]);
    op_e(operations::star_exec, 4, ap)?;
    Ok(())
}
pub fn bound_selectivity(
    a0: HybShell<'_>,
    a1: NodeOpt<'_>,
    a2: NodeOpt<'_>,
    f: &mut [f64; 4],
) -> Result<(), SiftError> {
    let ap = operations::ApStarExec {
        state: a0.node().as_ptr().cast(),
        input: a1.as_ptr().cast(),
        context: a2.as_ptr().cast(),
        value: 0,
        kind: 9,
        ..Default::default()
    };
    f[0] = op_e(operations::star_exec, 4, ap)?.rows;
    Ok(())
}
pub fn recheck_row(a0: HybShell<'_>, a1: NodeOpt<'_>, a2: u64, a3: u64, a4: u64) -> Result<u64, SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(
        ap,
        p = [a0.node().as_ptr(), a1.as_ptr(), node_ptr(a2), node_ptr(a3)].map(|p| p.cast::<c_void>()),
        u[1] = [1, a4, a3],
        i = [10]
    );
    Ok(op_e(operations::star_exec, 4, ap)?.action)
}
pub fn deparse_pushed_quals<'pg>(a0: NodeOpt<'pg>, a3: u64, a4: u64, a5: u64) -> Result<NodeOpt<'pg>, SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [(a0.as_ptr()) as usize as u64, a3, a4, a5].map(p_u64::<c_void>), u[1] = [8, 10, 9], i = [10]);
    Ok(unsafe { PgRef::from_raw(op_e(operations::star_exec, 4, ap)?.state.cast()) })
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
    pg::custom_rescan(unsafe { PgRef::from_raw(a0.node().as_ptr()) })?;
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
pub unsafe fn col_rel<'pg>(a2: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    Ok(unsafe {
        PgRef::from_raw(fd_ptr(
            { pg_try_call(|| sift_col_rel(a2.as_ptr().cast())) }?.cast::<PgNode>(),
            FD_SIFTCOLREL_FIRST,
        ))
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
