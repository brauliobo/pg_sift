use crate::guard::{opt_slice, opt_slice_mut};
use crate::plan::consts::SAGG_OUT_KEY;
use crate::plan::fuse::cohort::cohort_owner;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_agg_vexpr::exec::{
    AggFusableOkArgs, FoldStatsInput, agg_fusable_ok, arm_budget_share, compute_stat_deltas,
    exec_source_count, fusable_source_ok, partition_fused_arms, rank_star_arms, rows_skip_for_spec,
};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggScanStats, CSiftAggSpec};
use sift_pg_agg_abi::externs::sift_cpg_mcxt_switch as sift_r3_mcxt_switch;
pub use sift_pg_agg_exec::scan::stats::CSiftAggParSummary;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CExecArgs {
    pub st: *mut c_void,
    pub ptr_a: *mut c_void,
    pub ptr_b: *mut c_void,
    pub ptr_c: *mut c_void,
    pub u64_a: u64,
    pub u64_b: u64,
    pub i64_a: i64,
    pub i32_a: c_int,
    pub i32_b: c_int,
    pub u32_a: u32,
    pub u32_b: u32,
    pub flag_a: bool,
    pub flag_b: bool,
    pub flag_c: bool,
}
impl Default for CExecArgs {
    fn default() -> Self {
        Self {
            st: ptr::null_mut(),
            ptr_a: ptr::null_mut(),
            ptr_b: ptr::null_mut(),
            ptr_c: ptr::null_mut(),
            u64_a: 0,
            u64_b: 0,
            i64_a: 0,
            i32_a: 0,
            i32_b: 0,
            u32_a: 0,
            u32_b: 0,
            flag_a: false,
            flag_b: false,
            flag_c: false,
        }
    }
}
use crate::plan::node::scan::{
    exec_begin_after_formats, exec_begin_init, exec_begin_sources, exec_begin_star_and_tail,
    exec_bind_params, exec_check_fusable, exec_end_apply_stats, exec_end_stats_and_teardown,
    exec_fused_apply_keep, exec_fused_info, exec_fused_run_alone, exec_fused_scan_passes,
    exec_fused_try_arm, exec_fused_unnest, exec_pacer_begin, exec_pacer_end, exec_par_estimate,
    exec_register_arm, exec_rescan, exec_run_prep, exec_run_rows_finish, exec_run_rows_init,
    exec_run_rows_source, exec_run_single_and_topk,
};
#[inline]
unsafe fn spec_star_rank(spec: *const CSiftAggSpec, has_star: bool) -> i32 {
    unsafe {
        if !has_star || spec.is_null() {
            return -1;
        }
        let ext = (*spec).ext;
        if ext.is_null() {
            return -1;
        }
        let xr = &*ext;
        let ndims = (xr.ndims.max(0) as usize).min(xr.dim.len());
        let mut npay = 0i32;
        for d in &xr.dim[..ndims] {
            npay += d.npay;
        }
        npay
    }
}
pub unsafe fn exec_fusable_spec(
    spec: *const CSiftAggSpec,
    is_par_worker: bool,
    nsources: c_int,
    fuse_arm_ok: bool,
    has_unnest_arms: bool,
    has_star: bool,
) -> bool {
    unsafe {
        let Some(sp) = spec.as_ref() else {
            return false;
        };
        let has_ext = !sp.ext.is_null();
        let unnest = has_ext && (*sp.ext).unnest;
        let src_ok = fusable_source_ok(
            has_ext,
            unnest,
            sp.nparts,
            sp.is_table,
            has_unnest_arms,
            has_star,
        );
        agg_fusable_ok(AggFusableOkArgs {
            is_par_worker,
            nsources,
            part_finish: sp.part_finish,
            tid_range: sp.tid_range,
            has_scope_weights: !sp.scope_weights.is_null(),
            fuse_arm_ok,
            fusable_src: src_ok,
            has_text_index: sp.text_indexoid != 0,
            rows: sp.rows,
            topk: sp.topk,
        })
    }
}
pub unsafe fn exec_project_row_out(
    spec: *const CSiftAggSpec,
    rows: *const sift_abi::PgNode,
    totals: *const u64,
    totals_null: *const bool,
    values: *mut u64,
    isnull: *mut bool,
) {
    unsafe {
        let Some(sp) = spec.as_ref() else {
            return;
        };
        let nout = sp.nout.max(0) as usize;
        let (outs, vals, nulls) = (
            opt_slice(sp.out, nout),
            opt_slice_mut(values, nout),
            opt_slice_mut(isnull, nout),
        );
        for i in 0..nout {
            let o = outs[i];
            if o.from == SAGG_OUT_KEY {
                vals[i] = crate::hooks::sift_agg_rows_key(rows, o.at, &mut nulls[i]);
            } else {
                let at = o.at.max(0) as usize;
                vals[i] = *totals.add(at);
                nulls[i] = *totals_null.add(at);
            }
        }
    }
}
pub fn exec_begin_run(
    st: *mut sift_abi::PgNode,
    estate: *mut sift_abi::PgExecutorState,
    eflags: c_int,
) -> Result<(), SiftError> {
    let mut a = CExecArgs {
        st: st.cast(),
        ptr_a: estate.cast(),
        i32_a: eflags,
        ..CExecArgs::default()
    };
    exec_begin_init(&mut a)?;
    let sp = unsafe { &*a.ptr_b.cast::<CSiftAggSpec>() };
    let nsources = exec_source_count(sp.parts_none, sp.nparts);
    let mut s = CExecArgs {
        st: st.cast(),
        ptr_a: estate.cast(),
        i32_a: eflags,
        i32_b: nsources,
        ..CExecArgs::default()
    };
    exec_begin_sources(&mut s)?;
    let mut af = CExecArgs {
        st: st.cast(),
        ptr_a: estate.cast(),
        i32_a: eflags,
        ..CExecArgs::default()
    };
    exec_begin_after_formats(&mut af)?;
    if af.flag_a {
        return Ok(());
    }
    let mut tail = CExecArgs {
        st: st.cast(),
        ptr_a: estate.cast(),
        i32_a: eflags,
        flag_a: af.flag_b,
        ..CExecArgs::default()
    };
    exec_begin_star_and_tail(&mut tail)?;
    if tail.flag_a {
        let mut cf = CExecArgs {
            st: st.cast(),
            ..CExecArgs::default()
        };
        exec_check_fusable(&mut cf)?;
        if cf.flag_a {
            let mut ra = CExecArgs {
                st: st.cast(),
                ptr_a: estate.cast(),
                i32_a: eflags,
                u32_a: cf.u32_a,
                ..CExecArgs::default()
            };
            exec_register_arm(&mut ra)?;
        }
    }
    let mut fin = CExecArgs {
        st: st.cast(),
        ptr_a: estate.cast(),
        i32_a: eflags,
        flag_b: true,
        ..CExecArgs::default()
    };
    exec_begin_star_and_tail(&mut fin)
}
pub fn exec_bind_params_run(st: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    let mut a = CExecArgs {
        st: st.cast(),
        ..CExecArgs::default()
    };
    exec_bind_params(&mut a)
}
fn run_fused_inner(
    st: *mut sift_abi::PgNode,
    cohort: *mut sift_abi::PgNode,
    estate: *mut sift_abi::PgExecutorState,
) -> Result<(), SiftError> {
    let mut info = CExecArgs {
        st: st.cast(),
        ptr_a: cohort.cast(),
        ..CExecArgs::default()
    };
    exec_fused_info(&mut info)?;
    let narms = info.i32_a.max(0) as usize;
    let total_budget = info.u64_a;
    let is_unnest = info.flag_a;
    let mut ranks = vec![-1i32; narms];
    let mut detached = vec![false; narms];
    for i in 0..narms {
        let mut q = CExecArgs {
            st: st.cast(),
            ptr_a: cohort.cast(),
            i32_a: i as c_int,
            flag_a: true,
            ..CExecArgs::default()
        };
        exec_fused_info(&mut q)?;
        ranks[i] = unsafe { spec_star_rank(q.ptr_b.cast::<CSiftAggSpec>(), q.flag_c) };
        detached[i] = q.flag_b;
    }
    let order = rank_star_arms(&ranks);
    let mut kept_raw = vec![false; narms];
    let mut lead_kept: *mut sift_abi::PgNode = ptr::null_mut();
    for &i in &order {
        if detached[i] {
            continue;
        }
        let mut ta = CExecArgs {
            st: st.cast(),
            ptr_a: cohort.cast(),
            ptr_b: estate.cast(),
            ptr_c: lead_kept.cast(),
            i32_a: i as c_int,
            ..CExecArgs::default()
        };
        exec_fused_try_arm(&mut ta)?;
        if ta.flag_a {
            if lead_kept.is_null() {
                lead_kept = ta.ptr_c.cast();
            }
            kept_raw[i] = true;
        }
    }
    let (final_kept, alone, _multi) = partition_fused_arms(&kept_raw, &detached);
    let alone = alone
        .into_iter()
        .map(|i| cohort_owner(st, cohort, i as c_int))
        .collect::<Result<Vec<_>, _>>()?;
    let mut ka = CExecArgs {
        st: st.cast(),
        ptr_a: cohort.cast(),
        ptr_b: final_kept.as_ptr().cast_mut().cast(),
        i32_a: narms as c_int,
        ..CExecArgs::default()
    };
    exec_fused_apply_keep(&mut ka)?;
    let fused = ka.flag_a;
    for owner in alone {
        let mut al = CExecArgs {
            st: st.cast(),
            ptr_a: owner.cast(),
            ptr_b: estate.cast(),
            ..CExecArgs::default()
        };
        exec_fused_run_alone(&mut al)?;
    }
    if !fused {
        return Ok(());
    }
    let mut post = CExecArgs {
        st: st.cast(),
        ptr_a: cohort.cast(),
        ..CExecArgs::default()
    };
    exec_fused_info(&mut post)?;
    let share = arm_budget_share(total_budget, post.i32_a);
    let mut run_a = CExecArgs {
        st: st.cast(),
        ptr_a: cohort.cast(),
        ptr_b: estate.cast(),
        u64_a: total_budget,
        u64_b: share,
        ..CExecArgs::default()
    };
    if is_unnest {
        exec_fused_unnest(&mut run_a)
    } else {
        exec_fused_scan_passes(&mut run_a)
    }
}
fn run_rows_inner(
    st: *mut sift_abi::PgNode,
    estate: *mut sift_abi::PgExecutorState,
) -> Result<(), SiftError> {
    let mut rp = CExecArgs {
        st: st.cast(),
        ptr_a: estate.cast(),
        ..CExecArgs::default()
    };
    exec_run_rows_init(&mut rp)?;
    let skip = rp.i64_a;
    let skip_rows = rows_skip_for_spec(rp.i32_a, skip);
    let nsources = rp.i32_b;
    let mut init2 = CExecArgs {
        st: st.cast(),
        ptr_a: estate.cast(),
        u64_a: skip_rows,
        flag_a: true,
        ..CExecArgs::default()
    };
    exec_run_rows_init(&mut init2)?;
    for k in 0..nsources {
        let mut src = CExecArgs {
            st: st.cast(),
            ptr_a: estate.cast(),
            i32_a: k,
            ..CExecArgs::default()
        };
        exec_run_rows_source(&mut src)?;
    }
    let mut fin = CExecArgs {
        st: st.cast(),
        ptr_a: estate.cast(),
        i64_a: skip,
        ..CExecArgs::default()
    };
    exec_run_rows_finish(&mut fin)
}
pub fn exec_run_run(
    st: *mut sift_abi::PgNode,
    estate: *mut sift_abi::PgExecutorState,
) -> Result<(), SiftError> {
    let mut p0 = CExecArgs::default();
    exec_pacer_begin(&mut p0)?;
    let (sampled, t0) = (p0.flag_a, p0.i64_a);
    let mut prep = CExecArgs {
        st: st.cast(),
        ptr_a: estate.cast(),
        ..CExecArgs::default()
    };
    exec_run_prep(&mut prep)?;
    let scan_res = if prep.flag_a {
        Ok(())
    } else if prep.flag_b {
        run_rows_inner(st, estate)
    } else {
        let r = if !prep.ptr_c.is_null() {
            run_fused_inner(st, prep.ptr_c.cast(), estate)
        } else {
            let mut sg = CExecArgs {
                st: st.cast(),
                ptr_a: estate.cast(),
                flag_a: false,
                ..CExecArgs::default()
            };
            exec_run_single_and_topk(&mut sg)
        };
        r.and_then(|()| {
            let mut tk = CExecArgs {
                st: st.cast(),
                ptr_a: estate.cast(),
                flag_a: true,
                ..CExecArgs::default()
            };
            exec_run_single_and_topk(&mut tk)
        })
    };
    unsafe { sift_r3_mcxt_switch(prep.ptr_b.cast::<sift_abi::HostMemCtx>()) };
    scan_res?;
    if sampled {
        let mut p1 = CExecArgs {
            i64_a: t0,
            ..CExecArgs::default()
        };
        exec_pacer_end(&mut p1)?;
    }
    Ok(())
}
pub unsafe fn exec_end_run(
    st: *mut sift_abi::PgNode,
    stats: *const CSiftAggScanStats,
    ran: bool,
) -> Result<(), SiftError> {
    unsafe {
        let mut ps: CSiftAggParSummary = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut cs = CExecArgs {
            st: st.cast(),
            ptr_a: (&raw mut ps).cast(),
            flag_a: false,
            ..CExecArgs::default()
        };
        exec_end_stats_and_teardown(&mut cs)?;
        let s = &*stats;
        let inp = FoldStatsInput {
            ran,
            par_ran: ps.ran,
            spills: cs.u64_a,
            par_workers: ps.workers,
            grans: s.grans,
            par_grans_scanned: ps.grans_scanned,
            grans_preagg: s.grans_preagg,
            par_grans_preagg: ps.grans_preagg,
            grans_pruned_zone: s.grans_pruned_zone,
            par_grans_pruned_zone: ps.grans_pruned_zone,
            grans_pruned_skip: s.grans_pruned_skip,
            grans_pruned_bloom: s.grans_pruned_bloom,
            par_grans_pruned_skip: ps.grans_pruned_skip,
            par_grans_pruned_bloom: ps.grans_pruned_bloom,
            grans_pruned_search: s.grans_pruned_search,
            rows: s.rows,
            par_rows_scanned: ps.rows_scanned,
            heap_vet_rows: s.heap_vet_rows,
            par_heap_vet_rows: ps.heap_vet_rows,
            dirty_rows: s.dirty_rows,
            par_dirty_rows: ps.dirty_rows,
            dim_hits: cs.u32_a,
            dim_built: cs.u32_b,
        };
        if let Some(d) = compute_stat_deltas(&inp) {
            let vals: [i64; 13] = [
                d.group_spills,
                d.scans,
                d.workers,
                d.units,
                d.units_preagg,
                d.units_pruned_zone,
                d.units_pruned_set,
                d.units_pruned_search,
                d.rows_decoded,
                d.rows_vetted,
                d.rows_dirty,
                d.lookup_hits,
                d.lookup_misses,
            ];
            let mut ap = CExecArgs {
                st: st.cast(),
                ptr_a: vals.as_ptr().cast_mut().cast(),
                ..CExecArgs::default()
            };
            exec_end_apply_stats(&mut ap)?;
        }
        let mut td = CExecArgs {
            st: st.cast(),
            flag_a: true,
            ..CExecArgs::default()
        };
        exec_end_stats_and_teardown(&mut td)
    }
}
pub fn exec_rescan_run(st: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    let mut a = CExecArgs {
        st: st.cast(),
        ..CExecArgs::default()
    };
    exec_rescan(&mut a)
}
pub fn exec_par_estimate_run(
    st: *mut sift_abi::PgNode,
    pcxt: *mut sift_abi::PgNode,
) -> Result<usize, SiftError> {
    let mut a = CExecArgs {
        st: st.cast(),
        ptr_a: pcxt.cast(),
        ..CExecArgs::default()
    };
    exec_par_estimate(&mut a)?;
    Ok(a.u64_a as usize)
}
