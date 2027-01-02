use crate::abi::pg_leaves::c_try;
use crate::abi::spec::CSiftAggSpec;
use crate::common::{pg_alloc_in, pg_run_void};
use crate::group::cube_approx::sift_agg_path_avg_needs_check;
use crate::host::sift_agg_text_close;
use crate::scan::direct::{AggScanRun, ScanMcxt};
use crate::unnest::leaf::sift_agg_two_dim_deferred;
use crate::unnest::plan::{
    sift_rs_exec_has_count_rows, sift_rs_exec_path_avg_bounds_ok, sift_rs_exec_path_avg_probe,
    sift_rs_exec_rewrite_count_rows,
};
use crate::vexpr::ordered_set_scan::open_scan_run_inner;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostSnap;
use sift_abi::handles::SiftAggState;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::planner::live;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::sys::pg::PlanState;
unsafe extern "C" {
    fn sift_scan_pg_fallback(state: *mut SiftAggState) -> ();
    fn sift_scan_pg_detach(ps: *mut PlanState) -> ();
}
pub const SSO_DONE: i64 = 0;
pub use crate::consts::SSO_SCAN;
pub extern "C" fn exec_text_begin(st: Option<PgRef<'_, c_void>>) -> *mut c_void {
    crate::common::pg_run(ptr::null_mut(), || unsafe {
        AggScanRun(live(st.as_ptr())?)
            .open_text_search()
            .map(|t| t.map_or(ptr::null_mut(), |text| text.as_ptr().cast()))
    })
}
pub extern "C" fn exec_text_end(text: Option<PgRef<'_, c_void>>) {
    if let Some(text) = text {
        unsafe { sift_agg_text_close(text.as_ptr()) };
    }
}
pub extern "C" fn exec_star_finish(st: Option<PgRef<'_, c_void>>) {
    pg_run_void(|| unsafe { AggScanRun(live(st.as_ptr())?).finish_star() });
}
fn rewrite_count_rows_spec<'a>(src: &CSiftAggSpec, cx: McxtRef<'a>) -> Result<&'a mut CSiftAggSpec, SiftError> {
    unsafe {
        let copy = pg_alloc_in::<CSiftAggSpec>(cx.as_ptr(), 1, 0, false)?;
        let calls = cx.alloc_slice(&src.calls)?;
        sift_rs_exec_rewrite_count_rows(calls);
        *copy = *src;
        (*copy).calls = sift_pg_base::abi::counted::CountedArray::from_raw(calls.as_ptr(), calls.len())?;
        Ok(&mut *copy)
    }
}
fn agg_scan_source_inner(
    run: AggScanRun<'_>,
    src_idx: c_int,
    snap: &HostSnap,
    count_distinct: bool,
) -> Result<(), SiftError> {
    unsafe {
        let si = run.source_info(src_idx)?;
        let cx = ScanMcxt::create(c"sift agg source")?;
        let scan_res: Result<(), SiftError> = (|| {
            let _mcxt = cx.switch();
            let mut eff_spec = si.spec;
            let needs_rw = !si.cpu_rows.is_null() || (count_distinct && sift_rs_exec_has_count_rows(si.spec));
            if needs_rw {
                let copy = if count_distinct {
                    rewrite_count_rows_spec(si.spec, cx.mcxt())?
                } else {
                    let p = pg_alloc_in::<CSiftAggSpec>(cx.mcxt().as_ptr(), 1, 0, false)?;
                    *p = *si.spec;
                    &mut *p
                };
                if !si.cpu_rows.is_null() {
                    copy.cpu_rows = si.cpu_rows;
                }
                eff_spec = copy;
            }
            if !si.unnest && si.zone_is_null {
                let stats = { &mut *si.stats };
                open_scan_run_inner(eff_spec, si.group, si.ops, si.estate, si.heap, si.index, stats)
            } else {
                run.scan_source(src_idx, eff_spec, snap, si.unnest)
            }
        })();
        let cleanup_res = cx.delete();
        scan_res?;
        cleanup_res
    }
}
fn exec_agg_path_avgs_ok_inner(run: AggScanRun<'_>, snap: &HostSnap) -> Result<bool, SiftError> {
    unsafe {
        let info = run.run_state()?;
        if info.path_avgs_checked {
            return Ok(!info.path_avgs_unsafe);
        }
        let mut safe = true;
        for k in 0..info.nsources {
            if !safe {
                break;
            }
            let sp = run.source_info(k)?.spec;
            let mut leaf_ids = Vec::new();
            for agg in sp.calls.iter() {
                if sift_agg_path_avg_needs_check(Some(agg)) {
                    leaf_ids.push(agg.arg.jleaf - 1);
                }
            }
            if run.probe_path_avg_bounded(k, &leaf_ids)? {
                continue;
            }
            if !sp.ext.is_null() {
                safe = false;
                continue;
            }
            let (mut probe, calls) = sift_rs_exec_path_avg_probe(sp);
            probe.calls = sift_pg_base::abi::counted::BorrowedCountedArray::from_slice(&calls)?.into_raw();
            let n = probe.calls.count();
            let nu = calls.len();
            let mut nulls = vec![false; nu.max(1)];
            let mut fvals = vec![0.0f64; nu.max(1)];
            run.probe_path_avg_scan(k, &probe, snap, &mut nulls[..nu], &mut fvals[..nu])?;
            safe = sift_rs_exec_path_avg_bounds_ok(n, &nulls[..nu], &fvals[..nu]);
        }
        run.set_path_avgs_result(!safe);
        Ok(safe)
    }
}
pub extern "C" fn exec_agg_path_avgs_ok(st: Option<PgRef<'_, c_void>>, snap: Option<&HostSnap>) -> bool {
    crate::common::pg_run(false, || unsafe {
        let run = AggScanRun(live(st.as_ptr())?);
        let snap = snap.ok_or_else(|| SiftError::invariant("missing snapshot"))?;
        exec_agg_path_avgs_ok_inner(run, snap)
    })
}
pub extern "C" fn exec_agg_use_postgres(st: Option<PgRef<'_, SiftAggState>>) {
    pg_run_void(|| unsafe { c_try(|| sift_scan_pg_fallback(st.as_ptr().cast())) });
}
pub extern "C" fn exec_agg_scan(st: Option<PgRef<'_, c_void>>, snap: Option<&HostSnap>) {
    pg_run_void(|| unsafe {
        let run = AggScanRun(live(st.as_ptr())?);
        let snap = snap.ok_or_else(|| SiftError::invariant("missing snapshot"))?;
        let info = run.run_state()?;
        let orig_spec = info.spec;
        let mut eff_spec: &CSiftAggSpec = orig_spec;
        let mut pass0 = SSO_DONE;
        if !orig_spec.ext.is_null() && info.has_star {
            let defer = sift_agg_two_dim_deferred(orig_spec, if info.sources_nonnull { info.nsources } else { 0 });
            let (p0, mp) = run.open_star_initial(snap, defer)?;
            pass0 = p0;
            if mp && sift_rs_exec_has_count_rows(orig_spec) {
                eff_spec = rewrite_count_rows_spec(orig_spec, info.gcx)?;
            }
        }
        let gpu_partial = run.prepare_group(eff_spec, snap)?;
        if let Some(ext) = orig_spec.ext.as_ref() {
            let count_distinct = !ptr::eq(eff_spec, orig_spec);
            if ext.unnest && !info.has_star {
                for k in 0..info.nsources {
                    agg_scan_source_inner(run, k, snap, false)?;
                }
            } else {
                let mut open = pass0;
                let mut pass: u32 = 1;
                while open != SSO_DONE {
                    if open == SSO_SCAN as i64 {
                        for k in 0..info.nsources {
                            agg_scan_source_inner(run, k, snap, count_distinct)?;
                        }
                    }
                    open = run.open_star_next(pass)?;
                    pass += 1;
                }
                run.finish_star()?;
            }
        } else {
            let swept = if !orig_spec.part_finish && !gpu_partial { run.sweep_distinct(snap)? } else { false };
            if !swept {
                let limit = if orig_spec.part_finish { info.nsources.min(1) } else { info.nsources };
                for k in 0..limit {
                    agg_scan_source_inner(run, k, snap, false)?;
                }
            }
        }
        run.finish_group()
    });
}
pub extern "C" fn exec_next_part(st: Option<PgRef<'_, c_void>>) -> bool {
    crate::common::pg_run(false, || unsafe {
        let run = AggScanRun(live(st.as_ptr())?);
        let Some((part_at, snap, _part_mcxt)) = run.advance_partition()? else {
            return Ok(false);
        };
        let scan_res = agg_scan_source_inner(run, part_at, snap, false);
        let fin_res = run.finish_group();
        drop(_part_mcxt);
        scan_res?;
        fin_res?;
        Ok(true)
    })
}
pub extern "C" fn exec_agg_enter_sources(
    st: Option<PgRef<'_, c_void>>,
    estate: Option<PgRef<'_, sift_abi::PgExecutorState>>,
) {
    pg_run_void(|| unsafe {
        let estate = estate.ok_or_else(|| SiftError::invariant("missing executor state"))?;
        AggScanRun(live(st.as_ptr())?).enter_sources(estate)
    });
}
/// Frees what a plan node holds that a scan of the index replaced.
pub fn sift_agg_exec_detach_bypassed(ps: Option<PgRef<'_, PlanState>>) -> Result<(), SiftError> {
    let Some(ps) = ps else { return Ok(()) };
    unsafe { c_try(|| sift_scan_pg_detach(ps.as_ptr())) }
}
fn exec_agg_par_dispatch(
    kind: u64,
    run: AggScanRun<'_>,
    arg1: Option<PgRef<'_, c_void>>,
    coordinate: Option<PgRef<'_, c_void>>,
) -> Result<(), SiftError> {
    if kind == 2
        && let Some(snap) = run.par_path_avgs_snap()
    {
        let ok = exec_agg_path_avgs_ok_inner(run, snap)?;
        run.par_set_alone(!ok)?;
    }
    run.par_step(kind, arg1, coordinate)
}
pub unsafe extern "C" fn exec_agg_par_initialize(
    node: *mut sift_abi::PgCustomScanState,
    pcxt: *mut sift_pg_base::sys::pg::ParallelContext,
    coordinate: *mut c_void,
) {
    pg_run_void(|| unsafe {
        exec_agg_par_dispatch(1, AggScanRun(live(node)?), PgRef::from_raw(pcxt.cast()), PgRef::from_raw(coordinate))
    });
}
pub unsafe extern "C" fn exec_agg_par_reinitialize(
    node: *mut sift_abi::PgCustomScanState,
    pcxt: *mut sift_pg_base::sys::pg::ParallelContext,
    coordinate: *mut c_void,
) {
    pg_run_void(|| unsafe {
        exec_agg_par_dispatch(2, AggScanRun(live(node)?), PgRef::from_raw(pcxt.cast()), PgRef::from_raw(coordinate))
    });
}
pub unsafe extern "C" fn exec_agg_par_worker(
    node: *mut sift_abi::PgCustomScanState,
    toc: *mut c_void,
    coordinate: *mut c_void,
) {
    pg_run_void(|| unsafe {
        exec_agg_par_dispatch(3, AggScanRun(live(node)?), PgRef::from_raw(toc), PgRef::from_raw(coordinate))
    });
}
pub unsafe extern "C" fn exec_agg_shutdown(node: *mut sift_abi::PgCustomScanState) {
    pg_run_void(|| unsafe { AggScanRun(live(node)?).shutdown_run() });
}
#[unsafe(no_mangle)]
pub static sift_fn_tbl_10_exec: sift_pg_base::FnTable<7> = sift_pg_base::FnTable([
    exec_text_begin as *const (),
    exec_text_end as *const (),
    exec_star_finish as *const (),
    exec_agg_path_avgs_ok as *const (),
    exec_agg_scan as *const (),
    exec_next_part as *const (),
    exec_agg_enter_sources as *const (),
]);
