//! Two-level preagg cohort costing, pair null-sub verification (preserving `RollupCellIndex`),
//! cell pass evaluation (`two_preagg_cohort.c`), plus retained `source.c` FFI helpers.

use crate::guard::run_ffi;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_agg::two_preagg::cohort::{
    cohort_worth_stored_decision, eval_stored_arm_cubes, plan_kinds_month_only, whole_month_days,
};

use crate::common::{err_failed, finish_out};
use crate::preagg::cost_hdr::{
    CPreaggCubeStatsCache, sift_rs_agg_preagg_cached_family_meta, sift_rs_agg_preagg_cached_header,
};
use crate::preagg::elem_month::SIFT_PREAGG_MAX_DIMS;
use crate::two::core::abi::{
    CSiftAggBound, CSiftPreaggFamilyMeta, CSiftPreaggIndexSpecPrefix, TWO_CFAM_CAL_DAY,
    TWO_CFAM_CAL_MONTH, TWO_F24_CUBE_FAMILY_META, TWO_MAX_CUBES, TWO_PG_BLCKSZ, TWO_PG_DATEOID,
    TWO_PG_TIMESTAMPOID, TWO_PG_TIMESTAMPTZOID,
};
use crate::two::core::pg::{
    sift_f2pg_two_agg_force, sift_f2pg_two_derived_meta, sift_f2pg_two_list_copy,
    sift_f2pg_two_list_free, sift_f2pg_two_qual_range_days, sift_f2pg_two_rel_close,
    sift_f2pg_two_rel_index_heap_oid, sift_f2pg_two_rel_nblocks, sift_f2pg_two_rel_open,
    sift_f2pg_two_rel_tuples, sift_f2pg_two_rstat_inc, sift_f2pg_two_stored_can_open,
    sift_f2pg_two_stored_candidates,
};
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_agg_plan::plan::expr::lower::CSiftAggInput;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedLinkHeader;

use sift_pg_base::pg::pg_special_vars;

#[inline]
fn datum_day_i64(typid: u32, v: i64) -> Option<f64> {
    match typid {
        TWO_PG_DATEOID => Some((v as i32) as f64),
        TWO_PG_TIMESTAMPOID | TWO_PG_TIMESTAMPTZOID => {
            Some(((v as f64) / (sift_abi::pg::USECS_PER_DAY as f64)).floor())
        }
        _ => None,
    }
}

/// Pure whole-month day count callback invoked by `f2_agg_pg_two_preagg.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_two_whole_month_days(lo_day: f64, hi_day: f64) -> f64 {
    whole_month_days(lo_day, hi_day)
}

pub(crate) fn bounds_date_range(
    input: &CSiftAggInput,
    bounds: &[CSiftAggBound],
) -> Option<(f64, f64, i16)> {
    for (s, col) in input.col[..input.ncols as usize].iter().enumerate() {
        let mut has_lo = false;
        let mut has_hi = false;
        let mut l = 0.0f64;
        let mut h = 0.0f64;
        for b in bounds {
            if b.isnull || b.slot != (s as c_int) {
                continue;
            }
            if b.has_lo
                && let Some(v) = datum_day_i64(col.typid, b.lo)
            {
                l = if has_lo { l.max(v) } else { v };
                has_lo = true;
            }
            if b.has_hi
                && let Some(v) = datum_day_i64(col.typid, b.hi)
            {
                h = if has_hi { h.min(v) } else { v };
                has_hi = true;
            }
        }
        if has_lo && has_hi && h >= l {
            return Some((l, h, col.attno));
        }
    }
    None
}

/// Checks whether a preagg index plan only has month-grain calendar dims (`sift_preagg_plan_is_month_only`).
///
/// # Safety
/// `definition` must be null or a valid `SiftPreaggIndexSpec *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_plan_is_month_only(
    definition: *const CSiftPreaggIndexSpecPrefix,
) -> bool {
    if definition.is_null() {
        return false;
    }
    // SAFETY: `definition` checked non-null.
    let def = unsafe { &*definition };
    let nc = def.plan.ncubes.clamp(0, TWO_MAX_CUBES as c_int) as usize;
    let mut kinds = [0u8; TWO_MAX_CUBES * SIFT_PREAGG_MAX_DIMS];
    let mut nk = 0usize;
    for k in 0..nc {
        let cd = &def.plan.cube[k];
        let nd = usize::from(cd.ndims).min(SIFT_PREAGG_MAX_DIMS);
        kinds[nk..nk + nd].copy_from_slice(&cd.dim_kind[..nd]);
        nk += nd;
    }
    plan_kinds_month_only(&kinds[..nk])
}

/// Computes date range days (`full_days`, `window_days`, `span_days`) for `spec` (`sift_agg_spec_range_days`).
///
/// # Safety
/// Pointers follow the PostgreSQL planner contract for `sift_agg_spec_range_days`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_agg_spec_range_days(
    root: *mut c_void,
    rel: *mut sift_abi::HostRel,
    heap: *mut HostRel,
    index: *mut HostRel,
    spec: *const CSiftAggSpec,
    full_days: *mut f64,
    window_days: *mut f64,
    span_days: *mut f64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ok = false;
    let _ = {
        let _f = || {
            if spec.is_null() {
                return Ok(());
            }
            // SAFETY: `spec` checked non-null; `sift_f2pg_two_qual_range_days` is `F2AGG_TRY`-guarded.
            unsafe {
                let (_, _, index_var) = pg_special_vars();
                let sp = &*spec;
                if sift_f2pg_two_qual_range_days(
                    ptr::null_mut(),
                    ptr::null_mut(),
                    heap,
                    index,
                    ptr::null(),
                    sp.fact_quals,
                    1,
                    full_days,
                    window_days,
                    span_days,
                    err,
                ) || (!err_failed(err)
                    && sift_f2pg_two_qual_range_days(
                        ptr::null_mut(),
                        ptr::null_mut(),
                        heap,
                        index,
                        ptr::null(),
                        sp.indexqual,
                        index_var,
                        full_days,
                        window_days,
                        span_days,
                        err,
                    ))
                    || (!err_failed(err)
                        && !sp.ext.is_null()
                        && sift_f2pg_two_qual_range_days(
                            ptr::null_mut(),
                            ptr::null_mut(),
                            heap,
                            index,
                            ptr::null(),
                            (*sp.ext).r#where,
                            index_var,
                            full_days,
                            window_days,
                            span_days,
                            err,
                        ))
                    || (!err_failed(err)
                        && sift_f2pg_two_qual_range_days(
                            root,
                            rel,
                            heap,
                            index,
                            spec,
                            ptr::null(),
                            0,
                            full_days,
                            window_days,
                            span_days,
                            err,
                        ))
                {
                    ok = !err_failed(err);
                }
            }
            Ok(())
        };
        unsafe { run_ffi(err, _f) }
    };
    // SAFETY: `out` and `err` are valid.
    unsafe { finish_out(out, err, ok) }
}

#[allow(clippy::too_many_arguments)]
unsafe fn arm_best_stored_candidate(
    drel: *mut c_void,
    star_sel: f64,
    month_share: f64,
    range_share: f64,
    arm_best: &mut f64,
    arm_work: &mut f64,
    arm_pages: &mut f64,
    arm_month_only: &mut bool,
    err: *mut SiftErrBuf,
) -> bool {
    let mut meta = [0u8; 432];
    let mut syn = [0u8; 3176];
    let mut has_syn = false;
    let mut guarded = false;
    let mut total_blocks = 0.0;
    let mut meta_slab_end = 0.0;
    let mut compat_flags = 0u64;
    // SAFETY: buffer sizes match `sizeof(SiftColMetaPageData)` (432) and `sizeof(SiftPreaggCostSynopsis)` (3176).
    unsafe {
        sift_f2pg_two_derived_meta(
            drel,
            meta.as_mut_ptr().cast::<c_void>(),
            syn.as_mut_ptr().cast::<c_void>(),
            &mut has_syn,
            &mut guarded,
            &mut total_blocks,
            &mut meta_slab_end,
            &mut compat_flags,
            err,
        );
        return_on_error!(err, false);
        let mut header: SiftDerivedLinkHeader = core::mem::zeroed();
        let mut cubes: CPreaggCubeStatsCache = core::mem::zeroed();
        let mut hit = false;
        let _ = run_ffi(err, || {
            sift_rs_agg_preagg_cached_header(
                drel.cast(),
                meta.as_ptr().cast::<c_void>(),
                if has_syn {
                    syn.as_ptr().cast::<c_void>()
                } else {
                    ptr::null()
                },
                (&raw mut header).cast::<c_void>(),
                &mut cubes,
                &mut hit,
            )
        });
        let mut month_only = false;
        if !err_failed(err) && (compat_flags & TWO_F24_CUBE_FAMILY_META) != 0 {
            let mut fm: CSiftPreaggFamilyMeta = core::mem::zeroed();
            let mut has_fm = false;
            let _ = run_ffi(err, || {
                sift_rs_agg_preagg_cached_family_meta(
                    drel.cast(),
                    meta.as_ptr().cast::<c_void>(),
                    false,
                    (&raw mut fm).cast::<c_void>(),
                    &mut has_fm,
                )
            });
            if !err_failed(err) && has_fm {
                let mut saw_m = false;
                let mut has_d = false;
                let nc = usize::from(fm.ncubes).min(TWO_MAX_CUBES);
                for k in 0..nc {
                    if (fm.cube[k].cal_transforms & TWO_CFAM_CAL_DAY) != 0 {
                        has_d = true;
                        break;
                    }
                    if (fm.cube[k].cal_transforms & TWO_CFAM_CAL_MONTH) != 0 {
                        saw_m = true;
                    }
                }
                month_only = saw_m && !has_d;
            }
        }
        (crate::host().sift_horizon_read_unguard)(drel.cast(), guarded);
        if err_failed(err) || !cubes.valid || cubes.sample_part_bytes == 0 {
            return false;
        }
        let cov_share = if month_only { month_share } else { range_share };
        let nc = cubes.ncubes.clamp(0, TWO_MAX_CUBES as c_int) as usize;
        let improved = eval_stored_arm_cubes(
            header.total_derived_bytes as f64,
            cubes.sample_part_bytes as f64,
            total_blocks,
            meta_slab_end,
            TWO_PG_BLCKSZ as f64,
            star_sel,
            cov_share,
            &cubes.cube_cells[..nc],
            &cubes.soa_blocks[..nc],
            &cubes.lead_keys[..nc],
            arm_best,
            arm_work,
            arm_pages,
        );
        if improved {
            *arm_month_only = month_only;
        }
        improved
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn cohort_eval_arm(
    heap: *mut HostRel,
    base: *mut c_void,
    sp: &CSiftAggSpec,
    star_sel: f64,
    month_share: f64,
    range_share: f64,
    arm_work: &mut f64,
    arm_pages: &mut f64,
    arm_month_only: &mut bool,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *arm_work = 0.0;
        *arm_pages = 0.0;
        *arm_month_only = false;
        let group_leaf = if sp.ext.is_null() {
            -1
        } else {
            (*sp.ext).elem.group_leaf
        };
        if group_leaf < 0 {
            return false;
        }
        let pref = if sp.derived_list_preagg != 0 {
            sp.derived_list_preagg
        } else {
            sp.derived_preagg
        };

        let oids_list =
            sift_f2pg_two_stored_candidates(heap.cast(), pref, sp.derived_list_veto, err);
        if oids_list.is_null() || err_failed(err) {
            return false;
        }
        let mut oids = vec![0u32; 64];
        let total = sift_f2pg_two_list_copy(oids_list, true, oids.as_mut_ptr().cast(), 64);
        if total > 64 {
            oids.resize(total as usize, 0u32);
            sift_f2pg_two_list_copy(oids_list, true, oids.as_mut_ptr().cast(), total);
        } else {
            oids.truncate(total.max(0) as usize);
        }
        sift_f2pg_two_list_free(oids_list);
        let mut arm_best = -1.0f64;
        for derived in oids {
            let drel = sift_f2pg_two_rel_open(derived, err);
            return_on_error!(err, false);
            if !drel.is_null() {
                if sift_f2pg_two_stored_can_open(
                    heap.cast(),
                    base,
                    drel.cast(),
                    sp.fact_quals,
                    group_leaf,
                    err,
                ) && !err_failed(err)
                {
                    let _ = arm_best_stored_candidate(
                        drel.cast(),
                        star_sel,
                        month_share,
                        range_share,
                        &mut arm_best,
                        arm_work,
                        arm_pages,
                        arm_month_only,
                        err,
                    );
                }
                sift_f2pg_two_rel_close(drel, err);
                return_on_error!(err, false);
            }
        }
        arm_best >= 0.0
    }
}

/// Plan-time stored-vs-stream decision for a cohort of arms (`sift_f2_preagg_cohort_worth_stored`).
///
/// # Safety
/// `specs` covers `nspecs` valid `SiftAggSpec *` pointers; `out` and `err` are valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cohort_worth_stored(
    specs: *const *const CSiftAggSpec,
    nspecs: c_int,
    star_sel: f64,
    dead_probe_cost: f64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut worth = true;
    let _ = {
        let _f = || {
            // SAFETY: `specs` covers `nspecs` pointers.
            unsafe {
                if nspecs < 1 || specs.is_null() || sift_f2pg_two_agg_force() {
                    worth = true;
                    return Ok(());
                }
                let s0 = &**specs;
                let base = sift_f2pg_two_rel_open(s0.relid, err);
                if base.is_null() || err_failed(err) {
                    return Ok(());
                }
                let heap = if s0.is_table {
                    base
                } else {
                    let h = sift_f2pg_two_rel_open(sift_f2pg_two_rel_index_heap_oid(base), err);
                    if h.is_null() || err_failed(err) {
                        sift_f2pg_two_rel_close(base, err);
                        return Ok(());
                    }
                    h
                };
                let index = if s0.is_table { ptr::null_mut() } else { base };
                let base_rows = sift_f2pg_two_rel_tuples(heap).max(1.0);
                let mut full_days = 0.0;
                let mut window_days = 0.0;
                let mut span_days = 0.0;
                let mut has_range = false;
                let _ = sift_rs_agg_spec_range_days(
                    ptr::null_mut(),
                    ptr::null_mut(),
                    heap,
                    index,
                    s0,
                    &mut full_days,
                    &mut window_days,
                    &mut span_days,
                    &mut has_range,
                    err,
                );
                let mut month_share = 1.0;
                let mut range_share = 1.0;
                if !err_failed(err) && has_range && span_days > 0.0 {
                    month_share = (full_days / span_days).min(1.0);
                    range_share = (window_days / span_days).min(1.0);
                }
                let mut pages = 0.0;
                let mut decode_work = 0.0;
                let mut n_unserved = 0;
                let mut n_month_only = 0;
                let target_base = if !index.is_null() { index } else { heap };
                for i in 0..(nspecs as usize) {
                    if err_failed(err) {
                        break;
                    }
                    let mut arm_work = 0.0;
                    let mut arm_pages = 0.0;
                    let mut arm_month_only = false;
                    if cohort_eval_arm(
                        heap,
                        target_base.cast(),
                        &**specs.add(i),
                        star_sel,
                        month_share,
                        range_share,
                        &mut arm_work,
                        &mut arm_pages,
                        &mut arm_month_only,
                        err,
                    ) {
                        if arm_pages > pages {
                            pages = arm_pages;
                        }
                        decode_work += arm_work;
                        if arm_month_only {
                            n_month_only += 1;
                        }
                    } else {
                        n_unserved += 1;
                    }
                }
                if !err_failed(err) {
                    let mut stream_blocks =
                        (sift_f2pg_two_rel_nblocks(target_base, err) * range_share).max(1.0);
                    if !err_failed(err) && !index.is_null() {
                        let mut meta = [0u8; 432];
                        let mut btotal = 0.0f64;
                        let mut slab_end = 0.0f64;
                        sift_f2pg_two_derived_meta(
                            index.cast(),
                            meta.as_mut_ptr().cast::<c_void>(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            &mut btotal,
                            &mut slab_end,
                            ptr::null_mut(),
                            err,
                        );
                        if !err_failed(err) {
                            let bfixed = slab_end.min(btotal);
                            stream_blocks = (bfixed + (btotal - bfixed) * range_share).max(1.0);
                        }
                    }
                    if !err_failed(err) {
                        worth = cohort_worth_stored_decision(
                            base_rows,
                            stream_blocks,
                            star_sel,
                            range_share,
                            dead_probe_cost,
                            pages,
                            decode_work,
                            window_days,
                            full_days,
                            n_unserved,
                            n_month_only,
                        );
                        sift_f2pg_two_rstat_inc(3, 1);
                        sift_f2pg_two_rstat_inc(4, pages.round_ties_even() as u64);
                    }
                }
                if heap != base {
                    sift_f2pg_two_rel_close(heap, err);
                }
                sift_f2pg_two_rel_close(base, err);
            }
            Ok(())
        };
        unsafe { run_ffi(err, _f) }
    };
    // SAFETY: `out` and `err` are valid.
    unsafe { finish_out(out, err, worth) }
}

mod rollup;
pub(crate) use rollup::{two_preagg_filter_cells, two_preagg_pair_verify_null_sub};

// ---- Retained source.c FFI exports (still called by src/col/f2/agg/source.c) ----
