//! Thin C-ABI state-machine driver for `src/agg/exec.c`, backed by
//! `#![forbid(unsafe_code)]` `sift_agg_vexpr::exec_ops`.
//!
//! All PostgreSQL-throwing calls go through the C host switch (`SIFT_HOST_TRY` in
//! `src/agg/exec.c`) so zero `siglongjmp` unwinds ever cross a Rust stack frame.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_agg_vexpr::exec::FoldStatsInput;
use sift_agg_vexpr::exec::agg_fusable_ok;
use sift_agg_vexpr::exec::arm_budget_share;
use sift_agg_vexpr::exec::compute_stat_deltas;
use sift_agg_vexpr::exec::exec_source_count;
use sift_agg_vexpr::exec::fusable_source_ok;
use sift_agg_vexpr::exec::partition_fused_arms;
use sift_agg_vexpr::exec::rank_star_arms;
use sift_agg_vexpr::exec::rows_skip_for_spec;
use sift_host::SiftError;

use crate::guard::{opt_slice, opt_slice_mut};
use crate::plan::fuse::cohort::cohort_owner;
use sift_pg_agg_abi::agg::{CSiftAggScanStats, CSiftAggSpec};
use sift_pg_agg_abi::externs::sift_cpg_mcxt_switch as sift_r3_mcxt_switch;

use crate::plan::consts::SAGG_OUT_KEY;

pub use sift_pg_agg_exec::scan::stats::CSiftAggParSummary;

/// C-ABI argument block for the C host switch (`SIFT_HOST_TRY` in `src/agg/exec.c`).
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

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum ExecNodeOp {
    BeginInit = 1,
    BeginSources = 2,
    BeginAfterFormats = 3,
    BeginStarAndTail = 4,
    CheckFusable = 5,
    RegisterArm = 6,
    BindParams = 7,
    PacerBegin = 8,
    PacerEnd = 9,
    RunPrep = 10,
    RunRowsInit = 11,
    RunRowsSource = 12,
    RunRowsFinish = 13,
    FusedInfo = 14,
    FusedTryArm = 15,
    FusedApplyKeep = 16,
    FusedRunAlone = 17,
    FusedUnnest = 18,
    FusedScanPasses = 19,
    RunSingleAndTopk = 20,
    EndStatsAndTeardown = 22,
    EndApplyStats = 23,
    Rescan = 24,
    ParEstimate = 25,
}

use crate::plan::node::scan::exec_host;

#[inline]
fn exec_op(op: u32, a: &mut CExecArgs) -> Result<(), SiftError> {
    exec_host(op, a)
}

/// Computes `star_open_rank` directly from `CSiftAggSpec`.
#[inline]
unsafe fn spec_star_rank(spec: *const CSiftAggSpec, has_star: bool) -> i32 {
    if !has_star || spec.is_null() {
        return -1;
    }
    // SAFETY: `spec` is valid when non-null.
    let ext = unsafe { (*spec).ext };
    if ext.is_null() {
        return -1;
    }
    // SAFETY: `ext` is valid when non-null; `ndims <= SIFT_STAR_MAX_DIMS`.
    let xr = unsafe { &*ext };
    let ndims = (xr.ndims.max(0) as usize).min(xr.dim.len());
    let mut npay = 0i32;
    for d in &xr.dim[..ndims] {
        npay += d.npay;
    }
    npay
}

/// Pure eligibility helper reading `CSiftAggSpec` directly (`agg_fusable` + `fusable_source`).
#[allow(clippy::too_many_arguments)]
pub unsafe fn exec_fusable_spec(
    spec: *const CSiftAggSpec,
    is_par_worker: bool,
    nsources: c_int,
    fuse_arm_ok: bool,
    has_unnest_arms: bool,
    has_star: bool,
) -> bool {
    // SAFETY: `spec` is null-checked before reading.
    let Some(sp) = (unsafe { spec.as_ref() }) else {
        return false;
    };
    let has_ext = !sp.ext.is_null();
    // SAFETY: `sp.ext` is valid when non-null.
    let unnest = has_ext && unsafe { (*sp.ext).unnest };
    let src_ok = fusable_source_ok(
        has_ext,
        unnest,
        sp.nparts,
        sp.is_table,
        has_unnest_arms,
        has_star,
    );
    agg_fusable_ok(
        is_par_worker,
        nsources,
        sp.part_finish,
        sp.tid_range,
        !sp.scope_weights.is_null(),
        fuse_arm_ok,
        src_ok,
        sp.text_indexoid != 0,
        sp.rows,
        sp.topk,
    )
}

/// Projects row Top-N output columns (`agg_next_row` non-batch path).
pub unsafe fn exec_project_row_out(
    spec: *const CSiftAggSpec,
    rows: *const c_void,
    totals: *const u64,
    totals_null: *const bool,
    values: *mut u64,
    isnull: *mut bool,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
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

/// Drives `agg_begin` (`src/agg/exec.c`).
pub fn exec_begin_run(
    st: *mut c_void,
    estate: *mut sift_abi::PgExecutorState,
    eflags: c_int,
) -> Result<(), SiftError> {
    let mut a = CExecArgs {
        st,
        ptr_a: estate.cast(),
        i32_a: eflags,
        ..CExecArgs::default()
    };
    exec_op(ExecNodeOp::BeginInit as u32, &mut a)?;
    // SAFETY: `a.ptr_b` is the unpacked `CSiftAggSpec`.
    let sp = unsafe { &*a.ptr_b.cast::<CSiftAggSpec>() };
    let nsources = exec_source_count(sp.parts_none, sp.nparts);
    let mut s = CExecArgs {
        st,
        ptr_a: estate.cast(),
        i32_a: eflags,
        i32_b: nsources,
        ..CExecArgs::default()
    };
    exec_op(ExecNodeOp::BeginSources as u32, &mut s)?;
    let mut af = CExecArgs {
        st,
        ptr_a: estate.cast(),
        i32_a: eflags,
        ..CExecArgs::default()
    };
    exec_op(ExecNodeOp::BeginAfterFormats as u32, &mut af)?;
    if af.flag_a {
        return Ok(());
    }
    let mut tail = CExecArgs {
        st,
        ptr_a: estate.cast(),
        i32_a: eflags,
        flag_a: af.flag_b,
        ..CExecArgs::default()
    };
    exec_op(ExecNodeOp::BeginStarAndTail as u32, &mut tail)?;
    if tail.flag_a {
        let mut cf = CExecArgs {
            st,
            ..CExecArgs::default()
        };
        exec_op(ExecNodeOp::CheckFusable as u32, &mut cf)?;
        if cf.flag_a {
            let mut ra = CExecArgs {
                st,
                ptr_a: estate.cast(),
                i32_a: eflags,
                u32_a: cf.u32_a,
                ..CExecArgs::default()
            };
            exec_op(ExecNodeOp::RegisterArm as u32, &mut ra)?;
        }
    }
    let mut fin = CExecArgs {
        st,
        ptr_a: estate.cast(),
        i32_a: eflags,
        flag_b: true,
        ..CExecArgs::default()
    };
    exec_op(ExecNodeOp::BeginStarAndTail as u32, &mut fin)
}

/// Drives `exec_agg_bind_params` (`src/agg/exec.c`).
pub fn exec_bind_params_run(st: *mut c_void) -> Result<(), SiftError> {
    let mut a = CExecArgs {
        st,
        ..CExecArgs::default()
    };
    exec_op(ExecNodeOp::BindParams as u32, &mut a)
}

fn run_fused_inner(
    st: *mut c_void,
    cohort: *mut c_void,
    estate: *mut sift_abi::PgExecutorState,
) -> Result<(), SiftError> {
    let mut info = CExecArgs {
        st,
        ptr_a: cohort,
        ..CExecArgs::default()
    };
    exec_op(ExecNodeOp::FusedInfo as u32, &mut info)?;
    let narms = info.i32_a.max(0) as usize;
    let total_budget = info.u64_a;
    let is_unnest = info.flag_a;
    let mut ranks = vec![-1i32; narms];
    let mut detached = vec![false; narms];
    for i in 0..narms {
        let mut q = CExecArgs {
            st,
            ptr_a: cohort,
            i32_a: i as c_int,
            flag_a: true,
            ..CExecArgs::default()
        };
        exec_op(ExecNodeOp::FusedInfo as u32, &mut q)?;
        // SAFETY: `q.ptr_b` is `owner->spec` (`*const CSiftAggSpec`).
        ranks[i] = unsafe { spec_star_rank(q.ptr_b.cast::<CSiftAggSpec>(), q.flag_c) };
        detached[i] = q.flag_b;
    }
    let order = rank_star_arms(&ranks);
    let mut kept_raw = vec![false; narms];
    let mut lead_kept: *mut c_void = ptr::null_mut();
    for &i in &order {
        if detached[i] {
            continue;
        }
        let mut ta = CExecArgs {
            st,
            ptr_a: cohort,
            ptr_b: estate.cast(),
            ptr_c: lead_kept,
            i32_a: i as c_int,
            ..CExecArgs::default()
        };
        exec_op(ExecNodeOp::FusedTryArm as u32, &mut ta)?;
        if ta.flag_a {
            if lead_kept.is_null() {
                lead_kept = ta.ptr_c;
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
        st,
        ptr_a: cohort,
        ptr_b: final_kept.as_ptr().cast_mut().cast(),
        i32_a: narms as c_int,
        ..CExecArgs::default()
    };
    exec_op(ExecNodeOp::FusedApplyKeep as u32, &mut ka)?;
    let fused = ka.flag_a;
    for owner in alone {
        let mut al = CExecArgs {
            st,
            ptr_a: owner,
            ptr_b: estate.cast(),
            ..CExecArgs::default()
        };
        exec_op(ExecNodeOp::FusedRunAlone as u32, &mut al)?;
    }
    if !fused {
        return Ok(());
    }
    let mut post = CExecArgs {
        st,
        ptr_a: cohort,
        ..CExecArgs::default()
    };
    exec_op(ExecNodeOp::FusedInfo as u32, &mut post)?;
    let share = arm_budget_share(total_budget, post.i32_a);
    let mut run_a = CExecArgs {
        st,
        ptr_a: cohort,
        ptr_b: estate.cast(),
        u64_a: total_budget,
        u64_b: share,
        ..CExecArgs::default()
    };
    exec_op(
        if is_unnest {
            ExecNodeOp::FusedUnnest as u32
        } else {
            ExecNodeOp::FusedScanPasses as u32
        },
        &mut run_a,
    )
}

fn run_rows_inner(
    st: *mut c_void,
    estate: *mut sift_abi::PgExecutorState,
) -> Result<(), SiftError> {
    let mut rp = CExecArgs {
        st,
        ptr_a: estate.cast(),
        ..CExecArgs::default()
    };
    exec_op(ExecNodeOp::RunRowsInit as u32, &mut rp)?;
    let skip = rp.i64_a;
    let skip_rows = rows_skip_for_spec(rp.i32_a, skip);
    let nsources = rp.i32_b;
    let mut init2 = CExecArgs {
        st,
        ptr_a: estate.cast(),
        u64_a: skip_rows,
        flag_a: true,
        ..CExecArgs::default()
    };
    exec_op(ExecNodeOp::RunRowsInit as u32, &mut init2)?;
    for k in 0..nsources {
        let mut src = CExecArgs {
            st,
            ptr_a: estate.cast(),
            i32_a: k,
            ..CExecArgs::default()
        };
        exec_op(ExecNodeOp::RunRowsSource as u32, &mut src)?;
    }
    let mut fin = CExecArgs {
        st,
        ptr_a: estate.cast(),
        i64_a: skip,
        ..CExecArgs::default()
    };
    exec_op(ExecNodeOp::RunRowsFinish as u32, &mut fin)
}

/// Drives `agg_run` + `agg_run_scan` + `agg_run_fused` + `agg_run_rows` (`src/agg/exec.c`).
pub fn exec_run_run(
    st: *mut c_void,
    estate: *mut sift_abi::PgExecutorState,
) -> Result<(), SiftError> {
    let mut p0 = CExecArgs::default();
    exec_op(ExecNodeOp::PacerBegin as u32, &mut p0)?;
    let (sampled, t0) = (p0.flag_a, p0.i64_a);

    let mut prep = CExecArgs {
        st,
        ptr_a: estate.cast(),
        ..CExecArgs::default()
    };
    exec_op(ExecNodeOp::RunPrep as u32, &mut prep)?;
    let scan_res = if prep.flag_a {
        Ok(())
    } else if prep.flag_b {
        run_rows_inner(st, estate)
    } else {
        let r = if !prep.ptr_c.is_null() {
            run_fused_inner(st, prep.ptr_c, estate)
        } else {
            let mut sg = CExecArgs {
                st,
                ptr_a: estate.cast(),
                flag_a: false,
                ..CExecArgs::default()
            };
            exec_op(ExecNodeOp::RunSingleAndTopk as u32, &mut sg)
        };
        r.and_then(|()| {
            let mut tk = CExecArgs {
                st,
                ptr_a: estate.cast(),
                flag_a: true,
                ..CExecArgs::default()
            };
            exec_op(ExecNodeOp::RunSingleAndTopk as u32, &mut tk)
        })
    };

    // SAFETY: `prep.ptr_b` is the saved PG MemoryContext.
    unsafe { sift_r3_mcxt_switch(prep.ptr_b.cast::<sift_abi::HostMemCtx>()) };
    scan_res?;
    if sampled {
        let mut p1 = CExecArgs {
            i64_a: t0,
            ..CExecArgs::default()
        };
        exec_op(ExecNodeOp::PacerEnd as u32, &mut p1)?;
    }
    Ok(())
}

/// Drives `agg_end` + `agg_fold_stats` + `agg_run_end` (`src/agg/exec.c`).
pub unsafe fn exec_end_run(
    st: *mut c_void,
    stats: *const CSiftAggScanStats,
    ran: bool,
) -> Result<(), SiftError> {
    // SAFETY: `ps` is zero-initialized POD matching `SiftAggParSummary`.
    let mut ps: CSiftAggParSummary = unsafe { core::mem::zeroed() };
    let mut cs = CExecArgs {
        st,
        ptr_a: (&raw mut ps).cast(),
        flag_a: false,
        ..CExecArgs::default()
    };
    exec_op(ExecNodeOp::EndStatsAndTeardown as u32, &mut cs)?;
    // SAFETY: `stats` is a valid readable `CSiftAggScanStats`.
    let s = unsafe { &*stats };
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
            st,
            ptr_a: vals.as_ptr().cast_mut().cast(),
            ..CExecArgs::default()
        };
        exec_op(ExecNodeOp::EndApplyStats as u32, &mut ap)?;
    }
    let mut td = CExecArgs {
        st,
        flag_a: true,
        ..CExecArgs::default()
    };
    exec_op(ExecNodeOp::EndStatsAndTeardown as u32, &mut td)
}

/// Drives `agg_rescan` (`src/agg/exec.c`).
pub fn exec_rescan_run(st: *mut c_void) -> Result<(), SiftError> {
    let mut a = CExecArgs {
        st,
        ..CExecArgs::default()
    };
    exec_op(ExecNodeOp::Rescan as u32, &mut a)
}

/// Drives `agg_par_estimate` (`src/agg/exec.c`).
pub fn exec_par_estimate_run(st: *mut c_void, pcxt: *mut c_void) -> Result<usize, SiftError> {
    let mut a = CExecArgs {
        st,
        ptr_a: pcxt,
        ..CExecArgs::default()
    };
    exec_op(ExecNodeOp::ParEstimate as u32, &mut a)?;
    Ok(a.u64_a as usize)
}
