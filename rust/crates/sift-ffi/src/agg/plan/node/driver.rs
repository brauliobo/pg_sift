//! Thin C-ABI state-machine driver for `src/agg/exec.c`, backed by
//! `#![forbid(unsafe_code)]` `sift_agg_vexpr::exec_ops`.
//!
//! All PostgreSQL-throwing calls go through the C host switch (`SIFT_HOST_TRY` in
//! `src/agg/exec.c`) so zero `siglongjmp` unwinds ever cross a Rust stack frame.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_agg_vexpr::exec_ops::{
    FoldStatsInput, agg_fusable_ok, arm_budget_share, compute_stat_deltas, exec_source_count,
    fusable_source_ok, partition_fused_arms, rank_star_arms, rows_skip_for_spec,
};
use sift_host::SiftError;

use crate::agg::plan::fuse::cohort::cohort_owner;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::r3_aex_ffi::agg_abi::{
    CSiftAggScanStats, CSiftAggSpec, CSiftScanCacheStats, SIFT_VET_NWHY,
};
use crate::r3_aex_ffi::sift_r3_mcxt_switch;

use crate::agg::plan::consts::SAGG_OUT_KEY;

/// C-ABI mirror of `SiftAggParSummary` (`src/agg/par/node.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggParSummary {
    pub strategy: *const c_char,
    pub ran: bool,
    pub escalated: bool,
    pub morsels_stolen: u64,
    pub radix_parts: u64,
    pub partial_recs: u64,
    pub partial_bytes: u64,
    pub rows_scanned: u64,
    pub grans_scanned: u64,
    pub grans_pruned_zone: u64,
    pub grans_pruned_bloom: u64,
    pub grans_pruned_skip: u64,
    pub grans_pruned_search: u64,
    pub grans_pruned_dict: u64,
    pub grans_pruned_tid: u64,
    pub grans_pruned_router: u64,
    pub l0_slabs_read: u64,
    pub bytes_compressed: u64,
    pub bytes_decoded: u64,
    pub cache: CSiftScanCacheStats,
    pub coverage_direct: u64,
    pub coverage_parts: u64,
    pub coverage_granules: u64,
    pub coverage_residual: u64,
    pub grans_preagg: u64,
    pub grans_preagg_delta: u64,
    pub grans_preagg_super: u64,
    pub grans_preagg_net: u64,
    pub grans_except_read: u64,
    pub point_rows: u64,
    pub heap_reread_rows: u64,
    pub heap_vet_rows: u64,
    pub log_vet_rows: u64,
    pub heap_rows_dead: u64,
    pub heap_vet_blocks: u64,
    pub heap_vet_why: [u64; SIFT_VET_NWHY],
    pub aio_batches: u64,
    pub aio_blocks: u64,
    pub topk_dropped: u64,
    pub workers: u64,
    pub dirty_rows: u64,
}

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

const EOP_BEGIN_INIT: u32 = 1;
const EOP_BEGIN_SOURCES: u32 = 2;
const EOP_BEGIN_AFTER_FORMATS: u32 = 3;
const EOP_BEGIN_STAR_AND_TAIL: u32 = 4;
const EOP_CHECK_FUSABLE: u32 = 5;
const EOP_REGISTER_ARM: u32 = 6;
const EOP_BIND_PARAMS: u32 = 7;
const EOP_PACER_BEGIN: u32 = 8;
const EOP_PACER_END: u32 = 9;
const EOP_RUN_PREP: u32 = 10;
const EOP_RUN_ROWS_INIT: u32 = 11;
const EOP_RUN_ROWS_SOURCE: u32 = 12;
const EOP_RUN_ROWS_FINISH: u32 = 13;
const EOP_FUSED_INFO: u32 = 14;
const EOP_FUSED_TRY_ARM: u32 = 15;
const EOP_FUSED_APPLY_KEEP: u32 = 16;
const EOP_FUSED_RUN_ALONE: u32 = 17;
const EOP_FUSED_UNNEST: u32 = 18;
const EOP_FUSED_SCAN_PASSES: u32 = 19;
const EOP_RUN_SINGLE_AND_TOPK: u32 = 20;
const EOP_END_STATS_AND_TEARDOWN: u32 = 22;
const EOP_END_APPLY_STATS: u32 = 23;
const EOP_RESCAN: u32 = 24;
const EOP_PAR_ESTIMATE: u32 = 25;

use crate::agg::plan::node::scan::exec_host;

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
pub(crate) unsafe fn exec_fusable_spec(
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
pub(crate) unsafe fn exec_project_row_out(
    spec: *const CSiftAggSpec,
    rows: *const c_void,
    totals: *const u64,
    totals_null: *const bool,
    values: *mut u64,
    isnull: *mut bool,
) {
    // SAFETY: `spec` is null-checked; slices cover `nout` elements.
    let Some(sp) = (unsafe { spec.as_ref() }) else {
        return;
    };
    let nout = sp.nout.max(0) as usize;
    // SAFETY: caller guarantees `sp.out`, `values`, and `isnull` cover `nout` elements.
    let (outs, vals, nulls) = unsafe {
        (
            opt_slice(sp.out, nout),
            opt_slice_mut(values, nout),
            opt_slice_mut(isnull, nout),
        )
    };
    for i in 0..nout {
        let o = outs[i];
        if o.from == SAGG_OUT_KEY {
            // SAFETY: `sift_agg_rows_key` is a pure read of the current winner key.
            vals[i] = unsafe {
                crate::r3_aex_ffi::topn_rows::sift_agg_rows_key(rows.cast(), o.at, &mut nulls[i])
            };
        } else {
            let at = o.at.max(0) as usize;
            // SAFETY: `totals` and `totals_null` cover `at`.
            unsafe {
                vals[i] = *totals.add(at);
                nulls[i] = *totals_null.add(at);
            }
        }
    }
}

/// Drives `agg_begin` (`src/agg/exec.c`).
pub(crate) fn exec_begin_run(
    st: *mut c_void,
    estate: *mut c_void,
    eflags: c_int,
) -> Result<(), SiftError> {
    let mut a = CExecArgs {
        st,
        ptr_a: estate,
        i32_a: eflags,
        ..CExecArgs::default()
    };
    exec_op(EOP_BEGIN_INIT, &mut a)?;
    // SAFETY: `a.ptr_b` is the unpacked `CSiftAggSpec`.
    let sp = unsafe { &*a.ptr_b.cast::<CSiftAggSpec>() };
    let nsources = exec_source_count(sp.parts_none, sp.nparts);
    let mut s = CExecArgs {
        st,
        ptr_a: estate,
        i32_a: eflags,
        i32_b: nsources,
        ..CExecArgs::default()
    };
    exec_op(EOP_BEGIN_SOURCES, &mut s)?;
    let mut af = CExecArgs {
        st,
        ptr_a: estate,
        i32_a: eflags,
        ..CExecArgs::default()
    };
    exec_op(EOP_BEGIN_AFTER_FORMATS, &mut af)?;
    if af.flag_a {
        return Ok(());
    }
    let mut tail = CExecArgs {
        st,
        ptr_a: estate,
        i32_a: eflags,
        flag_a: af.flag_b,
        ..CExecArgs::default()
    };
    exec_op(EOP_BEGIN_STAR_AND_TAIL, &mut tail)?;
    if tail.flag_a {
        let mut cf = CExecArgs {
            st,
            ..CExecArgs::default()
        };
        exec_op(EOP_CHECK_FUSABLE, &mut cf)?;
        if cf.flag_a {
            let mut ra = CExecArgs {
                st,
                ptr_a: estate,
                i32_a: eflags,
                u32_a: cf.u32_a,
                ..CExecArgs::default()
            };
            exec_op(EOP_REGISTER_ARM, &mut ra)?;
        }
    }
    let mut fin = CExecArgs {
        st,
        ptr_a: estate,
        i32_a: eflags,
        flag_b: true,
        ..CExecArgs::default()
    };
    exec_op(EOP_BEGIN_STAR_AND_TAIL, &mut fin)
}

/// Drives `exec_agg_bind_params` (`src/agg/exec.c`).
pub(crate) fn exec_bind_params_run(st: *mut c_void) -> Result<(), SiftError> {
    let mut a = CExecArgs {
        st,
        ..CExecArgs::default()
    };
    exec_op(EOP_BIND_PARAMS, &mut a)
}

fn run_fused_inner(
    st: *mut c_void,
    cohort: *mut c_void,
    estate: *mut c_void,
) -> Result<(), SiftError> {
    let mut info = CExecArgs {
        st,
        ptr_a: cohort,
        ..CExecArgs::default()
    };
    exec_op(EOP_FUSED_INFO, &mut info)?;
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
        exec_op(EOP_FUSED_INFO, &mut q)?;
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
            ptr_b: estate,
            ptr_c: lead_kept,
            i32_a: i as c_int,
            ..CExecArgs::default()
        };
        exec_op(EOP_FUSED_TRY_ARM, &mut ta)?;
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
    exec_op(EOP_FUSED_APPLY_KEEP, &mut ka)?;
    let fused = ka.flag_a;
    for owner in alone {
        let mut al = CExecArgs {
            st,
            ptr_a: owner,
            ptr_b: estate,
            ..CExecArgs::default()
        };
        exec_op(EOP_FUSED_RUN_ALONE, &mut al)?;
    }
    if !fused {
        return Ok(());
    }
    let mut post = CExecArgs {
        st,
        ptr_a: cohort,
        ..CExecArgs::default()
    };
    exec_op(EOP_FUSED_INFO, &mut post)?;
    let share = arm_budget_share(total_budget, post.i32_a);
    let mut run_a = CExecArgs {
        st,
        ptr_a: cohort,
        ptr_b: estate,
        u64_a: total_budget,
        u64_b: share,
        ..CExecArgs::default()
    };
    exec_op(
        if is_unnest {
            EOP_FUSED_UNNEST
        } else {
            EOP_FUSED_SCAN_PASSES
        },
        &mut run_a,
    )
}

fn run_rows_inner(st: *mut c_void, estate: *mut c_void) -> Result<(), SiftError> {
    let mut rp = CExecArgs {
        st,
        ptr_a: estate,
        ..CExecArgs::default()
    };
    exec_op(EOP_RUN_ROWS_INIT, &mut rp)?;
    let skip = rp.i64_a;
    let skip_rows = rows_skip_for_spec(rp.i32_a, skip);
    let nsources = rp.i32_b;
    let mut init2 = CExecArgs {
        st,
        ptr_a: estate,
        u64_a: skip_rows,
        flag_a: true,
        ..CExecArgs::default()
    };
    exec_op(EOP_RUN_ROWS_INIT, &mut init2)?;
    for k in 0..nsources {
        let mut src = CExecArgs {
            st,
            ptr_a: estate,
            i32_a: k,
            ..CExecArgs::default()
        };
        exec_op(EOP_RUN_ROWS_SOURCE, &mut src)?;
    }
    let mut fin = CExecArgs {
        st,
        ptr_a: estate,
        i64_a: skip,
        ..CExecArgs::default()
    };
    exec_op(EOP_RUN_ROWS_FINISH, &mut fin)
}

/// Drives `agg_run` + `agg_run_scan` + `agg_run_fused` + `agg_run_rows` (`src/agg/exec.c`).
pub(crate) fn exec_run_run(st: *mut c_void, estate: *mut c_void) -> Result<(), SiftError> {
    let mut p0 = CExecArgs::default();
    exec_op(EOP_PACER_BEGIN, &mut p0)?;
    let (sampled, t0) = (p0.flag_a, p0.i64_a);

    let mut prep = CExecArgs {
        st,
        ptr_a: estate,
        ..CExecArgs::default()
    };
    exec_op(EOP_RUN_PREP, &mut prep)?;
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
                ptr_a: estate,
                flag_a: false,
                ..CExecArgs::default()
            };
            exec_op(EOP_RUN_SINGLE_AND_TOPK, &mut sg)
        };
        r.and_then(|()| {
            let mut tk = CExecArgs {
                st,
                ptr_a: estate,
                flag_a: true,
                ..CExecArgs::default()
            };
            exec_op(EOP_RUN_SINGLE_AND_TOPK, &mut tk)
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
        exec_op(EOP_PACER_END, &mut p1)?;
    }
    Ok(())
}

/// Drives `agg_end` + `agg_fold_stats` + `agg_run_end` (`src/agg/exec.c`).
pub(crate) unsafe fn exec_end_run(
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
    exec_op(EOP_END_STATS_AND_TEARDOWN, &mut cs)?;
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
        exec_op(EOP_END_APPLY_STATS, &mut ap)?;
    }
    let mut td = CExecArgs {
        st,
        flag_a: true,
        ..CExecArgs::default()
    };
    exec_op(EOP_END_STATS_AND_TEARDOWN, &mut td)
}

/// Drives `agg_rescan` (`src/agg/exec.c`).
pub(crate) fn exec_rescan_run(st: *mut c_void) -> Result<(), SiftError> {
    let mut a = CExecArgs {
        st,
        ..CExecArgs::default()
    };
    exec_op(EOP_RESCAN, &mut a)
}

/// Drives `agg_par_estimate` (`src/agg/exec.c`).
pub(crate) fn exec_par_estimate_run(
    st: *mut c_void,
    pcxt: *mut c_void,
) -> Result<usize, SiftError> {
    let mut a = CExecArgs {
        st,
        ptr_a: pcxt,
        ..CExecArgs::default()
    };
    exec_op(EOP_PAR_ESTIMATE, &mut a)?;
    Ok(a.u64_a as usize)
}
