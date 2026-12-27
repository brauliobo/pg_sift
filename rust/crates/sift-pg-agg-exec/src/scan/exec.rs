//! Direct Rust implementations replacing `src/host_pg/agg_exec_scan_col.c`:
//! - `exec_text_{begin,end}`, `exec_star_finish`, `exec_agg_path_avgs_ok`,
//!   `exec_agg_use_postgres`, `exec_agg_scan`, `exec_next_part`,
//!   `exec_agg_enter_sources`, `sift_agg_exec_detach_bypassed`,
//!   `exec_agg_par_{initialize,reinitialize,worker}`, `exec_agg_shutdown`
//! - `sift_agg_col_scan_rel_paths` + Sift Column Scan CustomScanMethods callbacks
//!   (with `ColScanStateRs` and `col_scan_add_attr`/`bq`/`covered`/`run` in Rust).

use crate::host::sift_agg_text_close;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use crate::abi::spec::{CSiftAggCall, CSiftAggScanStats, CSiftAggSpec};
use crate::group::cube_approx::sift_agg_path_avg_needs_check;
use crate::unnest::leaf::sift_agg_two_dim_deferred;
use crate::unnest::plan::{
    sift_rs_exec_has_count_rows, sift_rs_exec_init_path_avg_probe, sift_rs_exec_path_avg_bounds_ok,
    sift_rs_exec_rewrite_count_rows,
};

use crate::abi::core_args::{SiftCoreBArgs, cb_scan};
use crate::common::{pg_alloc_in, pg_run_void};
use crate::vexpr::ordered_set_scan::open_scan_run_inner;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum ScanExecOp {
    TextBegin = 10,
    StarFinish = 12,
    SourceScan = 13,
    PathAvgBoundProbe = 14,
    StateInfo = 16,
    StarOpen = 19,
    ExecPrepareGroup = 21,
    TryDistSweep = 22,
    GroupFinish = 23,
    NextPartStep = 24,
    EnterDetachShutdown = 25,
    ParHook = 27,
    SourceInfo = 29,
    McxtOp = 30,
}
unsafe extern "C" {
    fn sift_scan_pg_fallback(state: *mut c_void) -> ();
    fn sift_scan_pg_detach(ps: *mut c_void) -> ();
}

pub const SSO_DONE: i64 = 0;
pub use crate::consts::SSO_SCAN;

// ============================================================================
// 1. SiftAggState scan execution (`src/agg/exec/scan.c`)
// ============================================================================

pub unsafe extern "C" fn exec_text_begin(st: *const c_void) -> *mut c_void {
    let mut out = ptr::null_mut();
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| {
        let mut a = SiftCoreBArgs {
            p0: st.cast_mut(),
            ..SiftCoreBArgs::default()
        };
        cb_scan(ScanExecOp::TextBegin as u32, &mut a)?;
        out = a.p1;
        Ok(())
    });
    out
}

pub unsafe extern "C" fn exec_text_end(text: *mut c_void) {
    if !text.is_null() {
        // SAFETY: `sift_agg_text_close` is a non-throwing cleanup helper.
        unsafe { sift_agg_text_close(text) };
    }
}

unsafe fn exec_star_finish_inner(st: *mut c_void) -> Result<(), SiftError> {
    let mut a = SiftCoreBArgs {
        p0: st,
        ..SiftCoreBArgs::default()
    };
    cb_scan(ScanExecOp::StarFinish as u32, &mut a)
}

pub unsafe extern "C" fn exec_star_finish(st: *mut c_void) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe { exec_star_finish_inner(st) });
}

unsafe fn rewrite_count_rows_spec(
    src: &CSiftAggSpec,
    cx: *mut c_void,
) -> Result<*mut CSiftAggSpec, SiftError> {
    // SAFETY: allocates copies in `cx` and rewrites count_rows.
    unsafe {
        let copy = pg_alloc_in::<CSiftAggSpec>(cx, 1, 0, false)?;
        let naggs = src.naggs.max(1) as usize;
        let aggs = pg_alloc_in::<CSiftAggCall>(cx, naggs, 0, false)?;
        *copy = *src;
        ptr::copy_nonoverlapping(src.agg, aggs, naggs);
        sift_rs_exec_rewrite_count_rows(aggs, (*copy).naggs);
        (*copy).agg = aggs;
        Ok(copy)
    }
}

unsafe fn agg_scan_source_inner(
    st: *mut c_void,
    src_idx: c_int,
    snap: *mut sift_abi::HostSnap,
    count_distinct: bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut si = SiftCoreBArgs {
            p0: st,
            i0: i64::from(src_idx),
            ..SiftCoreBArgs::default()
        };
        cb_scan(ScanExecOp::SourceInfo as u32, &mut si)?;
        let src_spec = si.p0.cast::<CSiftAggSpec>();
        let cpu_rows = si.p1;
        let ops = si.p2;
        let heap = si.p3;
        let index = si.p4;
        let estate = si.u0 as usize as *mut c_void;
        let group = si.u1 as usize as *mut c_void;
        let stats = si.u2 as usize as *mut CSiftAggScanStats;
        let unnest = si.b0;
        let zone_is_null = si.b1;

        let mut mc = SiftCoreBArgs {
            p0: c"sift agg source".as_ptr().cast_mut().cast::<c_void>(),
            b0: false,
            ..SiftCoreBArgs::default()
        };
        cb_scan(ScanExecOp::McxtOp as u32, &mut mc)?;
        let (cx, old) = (mc.p0, mc.p1);

        let scan_res: Result<(), SiftError> = (|| {
            let mut eff_spec = src_spec;
            let needs_rw =
                !cpu_rows.is_null() || (count_distinct && sift_rs_exec_has_count_rows(src_spec));
            if needs_rw {
                let copy = if count_distinct {
                    rewrite_count_rows_spec(&*(src_spec), cx)?
                } else {
                    let p = pg_alloc_in::<CSiftAggSpec>(cx, 1, 0, false)?;
                    *p = *src_spec;
                    p
                };
                if !cpu_rows.is_null() {
                    (*copy).cpu_rows = cpu_rows;
                }
                eff_spec = copy;
            }
            if !unnest && zone_is_null {
                open_scan_run_inner(
                    eff_spec,
                    group,
                    ops,
                    estate.cast(),
                    heap.cast(),
                    index.cast(),
                    stats,
                )
            } else {
                let mut sa = SiftCoreBArgs {
                    p0: st,
                    p1: eff_spec.cast::<c_void>(),
                    p2: snap.cast(),
                    i0: i64::from(src_idx),
                    b0: unnest,
                    ..SiftCoreBArgs::default()
                };
                cb_scan(ScanExecOp::SourceScan as u32, &mut sa)
            }
        })();

        let mut rd = SiftCoreBArgs {
            p0: cx,
            p1: old,
            b0: true,
            ..SiftCoreBArgs::default()
        };
        let cleanup_res = cb_scan(ScanExecOp::McxtOp as u32, &mut rd);
        scan_res?;
        cleanup_res
    }
}

unsafe fn exec_agg_path_avgs_ok_inner(
    st: *mut c_void,
    snap: *mut sift_abi::HostSnap,
) -> Result<bool, SiftError> {
    let mut info = SiftCoreBArgs {
        p0: st,
        ..SiftCoreBArgs::default()
    };
    cb_scan(ScanExecOp::StateInfo as u32, &mut info)?;
    if info.b0 {
        return Ok(!info.b1);
    }
    let nsources = info.i0 as c_int;
    let path_avgs = info.i1 as c_int;
    let mut safe = true;
    for k in 0..nsources {
        if !safe {
            break;
        }
        let mut si = SiftCoreBArgs {
            p0: st,
            i0: i64::from(k),
            ..SiftCoreBArgs::default()
        };
        cb_scan(ScanExecOp::SourceInfo as u32, &mut si)?;
        let src_spec = si.p0.cast::<CSiftAggSpec>();
        // SAFETY: `src_spec` is valid.
        let sp = unsafe { &*src_spec };
        let mut leaf_ids: Vec<c_int> = Vec::new();
        for j in 0..(sp.naggs.max(0) as usize) {
            let agg_ptr = unsafe { sp.agg.add(j) };
            if unsafe { sift_agg_path_avg_needs_check(agg_ptr) } {
                leaf_ids.push(unsafe { (*agg_ptr).arg.jleaf - 1 });
            }
        }
        let mut ba = SiftCoreBArgs {
            p0: st,
            p1: leaf_ids.as_ptr().cast_mut().cast::<c_void>(),
            i0: i64::from(k),
            i1: leaf_ids.len() as i64,
            b0: false,
            ..SiftCoreBArgs::default()
        };
        cb_scan(ScanExecOp::PathAvgBoundProbe as u32, &mut ba)?;
        if ba.b0 {
            continue;
        }
        if !sp.ext.is_null() {
            safe = false;
            continue;
        }
        let mut probe: CSiftAggSpec = unsafe { core::mem::zeroed() };
        let mut aggs =
            vec![unsafe { core::mem::zeroed::<CSiftAggCall>() }; (2 * path_avgs.max(1)) as usize];
        let n =
            unsafe { sift_rs_exec_init_path_avg_probe(src_spec, &mut probe, aggs.as_mut_ptr()) };
        let nu = n.max(0) as usize;
        let mut nulls = vec![false; nu.max(1)];
        let mut fvals = vec![0.0f64; nu.max(1)];
        let mut pa = SiftCoreBArgs {
            p0: st,
            p1: (&raw mut probe).cast::<c_void>(),
            p2: snap.cast(),
            p3: nulls.as_mut_ptr().cast::<c_void>(),
            p4: fvals.as_mut_ptr().cast::<c_void>(),
            i0: i64::from(k),
            i1: i64::from(n),
            b0: true,
            ..SiftCoreBArgs::default()
        };
        cb_scan(ScanExecOp::PathAvgBoundProbe as u32, &mut pa)?;
        safe = unsafe { sift_rs_exec_path_avg_bounds_ok(n, nulls.as_ptr(), fvals.as_ptr()) };
    }
    let mut set_a = SiftCoreBArgs {
        p0: st,
        b0: true,
        b1: !safe,
        ..SiftCoreBArgs::default()
    };
    cb_scan(ScanExecOp::StateInfo as u32, &mut set_a)?;
    Ok(safe)
}

pub unsafe extern "C" fn exec_agg_path_avgs_ok(
    st: *mut c_void,
    snap: *mut sift_abi::HostSnap,
) -> bool {
    let mut ok = false;
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        ok = exec_agg_path_avgs_ok_inner(st, snap)?;
        Ok(())
    });
    ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn exec_agg_use_postgres(st: *mut c_void) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| {
        // SAFETY: st is a live aggregation state.
        unsafe { crate::abi::pg_leaves::c_try(|| sift_scan_pg_fallback(st)) }
    });
}

pub unsafe extern "C" fn exec_agg_scan(st: *mut c_void, snap: *mut sift_abi::HostSnap) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        let mut info = SiftCoreBArgs {
            p0: st,
            ..SiftCoreBArgs::default()
        };
        cb_scan(ScanExecOp::StateInfo as u32, &mut info)?;
        let orig_spec = info.p0.cast::<CSiftAggSpec>();
        let mut eff_spec = orig_spec;
        let has_star = !info.p1.is_null();
        let gcx = info.p2;
        let nsources = info.i0 as c_int;
        let sources_nonnull = info.u0 != 0;
        let mut pass0 = SSO_DONE;
        let sp = &*orig_spec;
        if !sp.ext.is_null() && has_star {
            let defer =
                sift_agg_two_dim_deferred(orig_spec, if sources_nonnull { nsources } else { 0 });
            let mut p0 = SiftCoreBArgs {
                p0: st,
                p1: snap.cast(),
                i0: i64::from(defer),
                b0: false,
                ..SiftCoreBArgs::default()
            };
            cb_scan(ScanExecOp::StarOpen as u32, &mut p0)?;
            pass0 = p0.i0;
            if p0.b0 && sift_rs_exec_has_count_rows(orig_spec) {
                eff_spec = rewrite_count_rows_spec(&*(orig_spec), gcx)?;
            }
        }
        let mut prep = SiftCoreBArgs {
            p0: st,
            p1: eff_spec.cast::<c_void>(),
            p2: snap.cast(),
            ..SiftCoreBArgs::default()
        };
        cb_scan(ScanExecOp::ExecPrepareGroup as u32, &mut prep)?;
        let gpu_partial = prep.b0;
        if !sp.ext.is_null() {
            let count_distinct = !ptr::eq(eff_spec, orig_spec);
            if (*sp.ext).unnest && !has_star {
                for k in 0..nsources {
                    agg_scan_source_inner(st, k, snap, false)?;
                }
            } else {
                let mut open = pass0;
                let mut pass: u64 = 1;
                while open != SSO_DONE {
                    if open == SSO_SCAN as i64 {
                        for k in 0..nsources {
                            agg_scan_source_inner(st, k, snap, count_distinct)?;
                        }
                    }
                    let mut nx = SiftCoreBArgs {
                        p0: st,
                        u0: pass,
                        b0: true,
                        ..SiftCoreBArgs::default()
                    };
                    cb_scan(ScanExecOp::StarOpen as u32, &mut nx)?;
                    open = nx.i0;
                    pass += 1;
                }
                exec_star_finish_inner(st)?;
            }
        } else {
            let mut swept = false;
            if !sp.part_finish && !gpu_partial {
                let mut sw = SiftCoreBArgs {
                    p0: st,
                    p1: snap.cast(),
                    ..SiftCoreBArgs::default()
                };
                cb_scan(ScanExecOp::TryDistSweep as u32, &mut sw)?;
                swept = sw.b0;
            }
            if !swept {
                let limit = if sp.part_finish {
                    nsources.min(1)
                } else {
                    nsources
                };
                for k in 0..limit {
                    agg_scan_source_inner(st, k, snap, false)?;
                }
            }
        }
        let mut gf = SiftCoreBArgs {
            p0: st,
            ..SiftCoreBArgs::default()
        };
        cb_scan(ScanExecOp::GroupFinish as u32, &mut gf)
    });
}

pub unsafe extern "C" fn exec_next_part(st: *mut c_void) -> bool {
    let mut ok = false;
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        let mut step = SiftCoreBArgs {
            p0: st,
            ..SiftCoreBArgs::default()
        };
        cb_scan(ScanExecOp::NextPartStep as u32, &mut step)?;
        if !step.b0 {
            return Ok(());
        }
        let scan_res = agg_scan_source_inner(st, step.i0 as c_int, step.p1.cast(), false);
        let mut fin = SiftCoreBArgs {
            p0: st,
            p1: step.p2,
            b0: true,
            ..SiftCoreBArgs::default()
        };
        let fin_res = cb_scan(ScanExecOp::GroupFinish as u32, &mut fin);
        scan_res?;
        fin_res?;
        ok = true;
        Ok(())
    });
    ok
}

pub unsafe extern "C" fn exec_agg_enter_sources(
    st: *mut c_void,
    estate: *mut sift_abi::PgExecutorState,
) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| {
        let mut a = SiftCoreBArgs {
            p0: st,
            p1: estate.cast(),
            u0: 1,
            ..SiftCoreBArgs::default()
        };
        cb_scan(ScanExecOp::EnterDetachShutdown as u32, &mut a)
    });
}

pub unsafe extern "C" fn sift_agg_exec_detach_bypassed(ps: *mut c_void) {
    if ps.is_null() {
        return;
    }
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| {
        // SAFETY: ps is the bypassed subtree.
        unsafe { sift_scan_pg_detach(ps) };
        Ok(())
    });
}

unsafe fn exec_agg_par_dispatch(
    kind: u64,
    node: *mut c_void,
    arg1: *mut c_void,
    coordinate: *mut c_void,
) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        if kind == 2 {
            let mut pre = SiftCoreBArgs {
                p0: node,
                u0: 4,
                ..SiftCoreBArgs::default()
            };
            cb_scan(ScanExecOp::ParHook as u32, &mut pre)?;
            if pre.b0 {
                let ok = exec_agg_path_avgs_ok_inner(node, pre.p1.cast())?;
                let mut set = SiftCoreBArgs {
                    p0: node,
                    u0: 5,
                    b0: !ok,
                    ..SiftCoreBArgs::default()
                };
                cb_scan(ScanExecOp::ParHook as u32, &mut set)?;
            }
        }
        let mut a = SiftCoreBArgs {
            p0: node,
            p1: arg1,
            p2: coordinate,
            u0: kind,
            ..SiftCoreBArgs::default()
        };
        cb_scan(ScanExecOp::ParHook as u32, &mut a)
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn exec_agg_par_initialize(
    node: *mut c_void,
    pcxt: *mut c_void,
    coordinate: *mut c_void,
) {
    // SAFETY: kind=1.
    unsafe { exec_agg_par_dispatch(1, node, pcxt, coordinate) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn exec_agg_par_reinitialize(
    node: *mut c_void,
    pcxt: *mut c_void,
    coordinate: *mut c_void,
) {
    // SAFETY: kind=2.
    unsafe { exec_agg_par_dispatch(2, node, pcxt, coordinate) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn exec_agg_par_worker(
    node: *mut c_void,
    toc: *mut c_void,
    coordinate: *mut c_void,
) {
    // SAFETY: kind=3.
    unsafe { exec_agg_par_dispatch(3, node, toc, coordinate) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn exec_agg_shutdown(node: *mut c_void) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| {
        let mut a = SiftCoreBArgs {
            p0: node,
            u0: 3,
            ..SiftCoreBArgs::default()
        };
        cb_scan(ScanExecOp::EnterDetachShutdown as u32, &mut a)
    });
}

#[repr(C)]
#[derive(Debug)]
pub struct SiftFnTbl10C([*const core::ffi::c_void; 7]);
unsafe impl Sync for SiftFnTbl10C {}

#[unsafe(no_mangle)]
pub static sift_fn_tbl_10_exec: SiftFnTbl10C = SiftFnTbl10C([
    exec_text_begin as *const core::ffi::c_void,
    exec_text_end as *const core::ffi::c_void,
    exec_star_finish as *const core::ffi::c_void,
    exec_agg_path_avgs_ok as *const core::ffi::c_void,
    exec_agg_scan as *const core::ffi::c_void,
    exec_next_part as *const core::ffi::c_void,
    exec_agg_enter_sources as *const core::ffi::c_void,
]);
