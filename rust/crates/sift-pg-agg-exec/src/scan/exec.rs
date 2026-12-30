use crate::abi::core_args::SiftCoreBArgs;
use crate::abi::spec::{CSiftAggCall, CSiftAggScanStats, CSiftAggSpec};
use crate::common::{pg_alloc_in, pg_run_void};
use crate::group::cube_approx::sift_agg_path_avg_needs_check;
use crate::host::sift_agg_text_close;
use crate::scan::direct::{
    advance_partition, enter_sources, finish_group, finish_star, open_star, open_text_search,
    parallel_scan_step, prepare_group, probe_path_averages, run_state, scan_context_step,
    scan_source, shutdown_run, source_info, sweep_distinct,
};
use crate::unnest::leaf::sift_agg_two_dim_deferred;
use crate::unnest::plan::{
    sift_rs_exec_has_count_rows, sift_rs_exec_init_path_avg_probe, sift_rs_exec_path_avg_bounds_ok,
    sift_rs_exec_rewrite_count_rows,
};
use crate::vexpr::ordered_set_scan::open_scan_run_inner;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::handles::SiftAggState;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;
unsafe extern "C" {
    fn sift_scan_pg_fallback(state: *mut SiftAggState) -> ();
    fn sift_scan_pg_detach(ps: *mut sift_abi::handles::PlanState) -> ();
}
pub const SSO_DONE: i64 = 0;
pub use crate::consts::SSO_SCAN;
pub unsafe extern "C" fn exec_text_begin(st: *const c_void) -> *mut c_void {
    let mut out = ptr::null_mut();
    pg_run_void(|| {
        let mut a = SiftCoreBArgs {
            p0: st.cast_mut(),
            ..SiftCoreBArgs::default()
        };
        open_text_search(&mut a)?;
        out = a.p1;
        Ok(())
    });
    out
}
pub unsafe extern "C" fn exec_text_end(text: *mut c_void) {
    if !text.is_null() {
        unsafe { sift_agg_text_close(text) };
    }
}
unsafe fn exec_star_finish_inner(st: *mut c_void) -> Result<(), SiftError> {
    let mut a = SiftCoreBArgs {
        p0: st,
        ..SiftCoreBArgs::default()
    };
    finish_star(&mut a)
}
pub unsafe extern "C" fn exec_star_finish(st: *mut c_void) {
    pg_run_void(|| unsafe { exec_star_finish_inner(st) });
}
unsafe fn rewrite_count_rows_spec(
    src: &CSiftAggSpec,
    cx: *mut sift_abi::HostMemCtx,
) -> Result<*mut CSiftAggSpec, SiftError> {
    unsafe {
        let copy = pg_alloc_in::<CSiftAggSpec>(cx, 1, 0, false)?;
        let naggs = src.naggs.max(1) as usize;
        let aggs = pg_alloc_in::<CSiftAggCall>(cx, naggs, 0, false)?;
        *copy = *src;
        sift_pg_base::guard::copy_opt(src.agg, aggs, naggs);
        sift_rs_exec_rewrite_count_rows(
            opt_slice_mut(aggs, (*copy).naggs.max(0) as usize),
            (*copy).naggs,
        );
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
    unsafe {
        let mut si = SiftCoreBArgs {
            p0: st,
            i0: i64::from(src_idx),
            ..SiftCoreBArgs::default()
        };
        source_info(&mut si)?;
        let src_spec = si.p0.cast::<CSiftAggSpec>();
        let cpu_rows = si.p1;
        let ops = si.p2;
        let heap = si.p3;
        let index = si.p4;
        let estate = core::ptr::with_exposed_provenance_mut(si.u0 as usize);
        let group = core::ptr::with_exposed_provenance_mut(si.u1 as usize);
        let stats = si.u2 as usize as *mut CSiftAggScanStats;
        let unnest = si.b0;
        let zone_is_null = si.b1;
        let mut mc = SiftCoreBArgs {
            p0: c"sift agg source".as_ptr().cast_mut().cast(),
            b0: false,
            ..SiftCoreBArgs::default()
        };
        scan_context_step(&mut mc)?;
        let (cx, old) = (mc.p0, mc.p1);
        let scan_res: Result<(), SiftError> = (|| {
            let mut eff_spec = src_spec;
            let needs_rw =
                !cpu_rows.is_null() || (count_distinct && sift_rs_exec_has_count_rows(src_spec));
            if needs_rw {
                let copy = if count_distinct {
                    rewrite_count_rows_spec(&*(src_spec), cx.cast())?
                } else {
                    let p = pg_alloc_in::<CSiftAggSpec>(cx.cast(), 1, 0, false)?;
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
                    estate,
                    heap.cast(),
                    index.cast(),
                    stats,
                )
            } else {
                let mut sa = SiftCoreBArgs {
                    p0: st,
                    p1: eff_spec.cast(),
                    p2: snap.cast(),
                    i0: i64::from(src_idx),
                    b0: unnest,
                    ..SiftCoreBArgs::default()
                };
                scan_source(&mut sa)
            }
        })();
        let mut rd = SiftCoreBArgs {
            p0: cx,
            p1: old,
            b0: true,
            ..SiftCoreBArgs::default()
        };
        let cleanup_res = scan_context_step(&mut rd);
        scan_res?;
        cleanup_res
    }
}
unsafe fn exec_agg_path_avgs_ok_inner(
    st: *mut c_void,
    snap: *mut sift_abi::HostSnap,
) -> Result<bool, SiftError> {
    unsafe {
        let mut info = SiftCoreBArgs {
            p0: st,
            ..SiftCoreBArgs::default()
        };
        run_state(&mut info)?;
        if info.b0 {
            return Ok(!info.b1);
        }
        let nsources = info.i0 as i32;
        let path_avgs = info.i1 as i32;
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
            source_info(&mut si)?;
            let src_spec = si.p0.cast::<CSiftAggSpec>();
            let sp = &*src_spec;
            let mut leaf_ids: Vec<c_int> = Vec::new();
            for j in 0..(sp.naggs.max(0) as usize) {
                let agg_ptr = sp.agg.add(j);
                if sift_agg_path_avg_needs_check(agg_ptr) {
                    leaf_ids.push((*agg_ptr).arg.jleaf - 1);
                }
            }
            let mut ba = SiftCoreBArgs {
                p0: st,
                p1: leaf_ids.as_ptr().cast_mut().cast(),
                i0: i64::from(k),
                i1: leaf_ids.len() as i64,
                b0: false,
                ..SiftCoreBArgs::default()
            };
            probe_path_averages(&mut ba)?;
            if ba.b0 {
                continue;
            }
            if !sp.ext.is_null() {
                safe = false;
                continue;
            }
            let mut probe: CSiftAggSpec = FromZeros::new_zeroed();
            let mut aggs =
                vec![<CSiftAggCall as FromZeros>::new_zeroed(); (2 * path_avgs.max(1)) as usize];
            let n = sift_rs_exec_init_path_avg_probe(src_spec, &mut probe, aggs.as_mut_ptr());
            let nu = n.max(0) as usize;
            let mut nulls = vec![false; nu.max(1)];
            let mut fvals = vec![0.0f64; nu.max(1)];
            let mut pa = SiftCoreBArgs {
                p0: st,
                p1: (&raw mut probe).cast(),
                p2: snap.cast(),
                p3: nulls.as_mut_ptr().cast(),
                p4: fvals.as_mut_ptr().cast(),
                i0: i64::from(k),
                i1: i64::from(n),
                b0: true,
                ..SiftCoreBArgs::default()
            };
            probe_path_averages(&mut pa)?;
            safe = sift_rs_exec_path_avg_bounds_ok(
                n,
                opt_slice(nulls.as_ptr(), n.max(0) as usize),
                opt_slice(fvals.as_ptr(), n.max(0) as usize),
            );
        }
        let mut set_a = SiftCoreBArgs {
            p0: st,
            b0: true,
            b1: !safe,
            ..SiftCoreBArgs::default()
        };
        run_state(&mut set_a)?;
        Ok(safe)
    }
}
pub unsafe extern "C" fn exec_agg_path_avgs_ok(
    st: *mut c_void,
    snap: *mut sift_abi::HostSnap,
) -> bool {
    let mut ok = false;
    pg_run_void(|| unsafe {
        ok = exec_agg_path_avgs_ok_inner(st, snap)?;
        Ok(())
    });
    ok
}
pub unsafe extern "C" fn exec_agg_use_postgres(st: *mut sift_abi::handles::SiftAggState) {
    pg_run_void(|| unsafe { crate::abi::pg_leaves::c_try(|| sift_scan_pg_fallback(st.cast())) });
}
pub unsafe extern "C" fn exec_agg_scan(st: *mut c_void, snap: *mut sift_abi::HostSnap) {
    pg_run_void(|| unsafe {
        let mut info = SiftCoreBArgs {
            p0: st,
            ..SiftCoreBArgs::default()
        };
        run_state(&mut info)?;
        let orig_spec = info.p0.cast::<CSiftAggSpec>();
        let mut eff_spec = orig_spec;
        let has_star = !info.p1.is_null();
        let gcx = info.p2;
        let nsources = info.i0 as i32;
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
            open_star(&mut p0)?;
            pass0 = p0.i0;
            if p0.b0 && sift_rs_exec_has_count_rows(orig_spec) {
                eff_spec = rewrite_count_rows_spec(&*(orig_spec), gcx.cast())?;
            }
        }
        let mut prep = SiftCoreBArgs {
            p0: st,
            p1: eff_spec.cast(),
            p2: snap.cast(),
            ..SiftCoreBArgs::default()
        };
        prepare_group(&mut prep)?;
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
                    open_star(&mut nx)?;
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
                sweep_distinct(&mut sw)?;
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
        finish_group(&mut gf)
    });
}
pub unsafe extern "C" fn exec_next_part(st: *mut c_void) -> bool {
    let mut ok = false;
    pg_run_void(|| unsafe {
        let mut step = SiftCoreBArgs {
            p0: st,
            ..SiftCoreBArgs::default()
        };
        advance_partition(&mut step)?;
        if !step.b0 {
            return Ok(());
        }
        let scan_res = agg_scan_source_inner(st, step.i0 as i32, step.p1.cast(), false);
        let mut fin = SiftCoreBArgs {
            p0: st,
            p1: step.p2,
            b0: true,
            ..SiftCoreBArgs::default()
        };
        let fin_res = finish_group(&mut fin);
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
    pg_run_void(|| {
        let mut a = SiftCoreBArgs {
            p0: st,
            p1: estate.cast(),
            u0: 1,
            ..SiftCoreBArgs::default()
        };
        enter_sources(&mut a)
    });
}
pub unsafe extern "C" fn sift_agg_exec_detach_bypassed(ps: *mut sift_abi::handles::PlanState) {
    if ps.is_null() {
        return;
    }
    pg_run_void(|| {
        unsafe { sift_scan_pg_detach(ps.cast()) };
        Ok(())
    });
}
unsafe fn exec_agg_par_dispatch(
    kind: u64,
    node: *mut sift_abi::PgCustomScanState,
    arg1: *mut c_void,
    coordinate: *mut c_void,
) {
    pg_run_void(|| unsafe {
        if kind == 2 {
            let mut pre = SiftCoreBArgs {
                p0: node.cast(),
                u0: 4,
                ..SiftCoreBArgs::default()
            };
            parallel_scan_step(&mut pre)?;
            if pre.b0 {
                let ok = exec_agg_path_avgs_ok_inner(node.cast(), pre.p1.cast())?;
                let mut set = SiftCoreBArgs {
                    p0: node.cast(),
                    u0: 5,
                    b0: !ok,
                    ..SiftCoreBArgs::default()
                };
                parallel_scan_step(&mut set)?;
            }
        }
        let mut a = SiftCoreBArgs {
            p0: node.cast(),
            p1: arg1,
            p2: coordinate,
            u0: kind,
            ..SiftCoreBArgs::default()
        };
        parallel_scan_step(&mut a)
    });
}
pub unsafe extern "C" fn exec_agg_par_initialize(
    node: *mut sift_abi::PgCustomScanState,
    pcxt: *mut sift_abi::handles::ParallelContext,
    coordinate: *mut c_void,
) {
    unsafe { exec_agg_par_dispatch(1, node, pcxt.cast(), coordinate) };
}
pub unsafe extern "C" fn exec_agg_par_reinitialize(
    node: *mut sift_abi::PgCustomScanState,
    pcxt: *mut sift_abi::handles::ParallelContext,
    coordinate: *mut c_void,
) {
    unsafe { exec_agg_par_dispatch(2, node, pcxt.cast(), coordinate) };
}
pub unsafe extern "C" fn exec_agg_par_worker(
    node: *mut sift_abi::PgCustomScanState,
    toc: *mut c_void,
    coordinate: *mut c_void,
) {
    unsafe { exec_agg_par_dispatch(3, node, toc, coordinate) };
}
pub unsafe extern "C" fn exec_agg_shutdown(node: *mut sift_abi::PgCustomScanState) {
    pg_run_void(|| {
        let mut a = SiftCoreBArgs {
            p0: node.cast(),
            u0: 3,
            ..SiftCoreBArgs::default()
        };
        shutdown_run(&mut a)
    });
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
