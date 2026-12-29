use crate::common::{err_failed, finish_out};
use crate::guard::run_ffi;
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
    SiftF2pgTwoDerivedMetaArgs, SiftF2pgTwoQualRangeDaysArgs, sift_f2pg_two_agg_force,
    sift_f2pg_two_derived_meta, sift_f2pg_two_list_copy, sift_f2pg_two_list_free,
    sift_f2pg_two_qual_range_days, sift_f2pg_two_rel_close, sift_f2pg_two_rel_index_heap_oid,
    sift_f2pg_two_rel_nblocks, sift_f2pg_two_rel_open, sift_f2pg_two_rel_tuples,
    sift_f2pg_two_rstat_inc, sift_f2pg_two_stored_can_open, sift_f2pg_two_stored_candidates,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_agg::two_preagg::cohort::{
    cohort_star_sel_with_route_share, cohort_worth_stored_decision, eval_stored_arm_cubes,
    plan_kinds_month_only, whole_month_days,
};
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_agg_plan::plan::expr::lower::CSiftAggInput;
use sift_pg_base::pg::pg_special_vars;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedLinkHeader;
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
pub extern "C" fn sift_rs_two_whole_month_days(lo_day: f64, hi_day: f64) -> f64 {
    whole_month_days(lo_day, hi_day)
}
pub(crate) fn bounds_date_range(
    input: &CSiftAggInput,
    bounds: &[CSiftAggBound],
) -> Option<(f64, f64, i16)> {
    for (s, col) in input.col[..input.ncols as usize].iter().enumerate() {
        let (mut has_lo, mut has_hi, mut l, mut h) = (false, false, 0.0f64, 0.0f64);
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
pub unsafe extern "C" fn sift_preagg_plan_is_month_only(
    definition: *const CSiftPreaggIndexSpecPrefix,
) -> bool {
    if definition.is_null() {
        return false;
    }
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
pub unsafe extern "C" fn sift_rs_agg_spec_range_days(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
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
            unsafe {
                let (_, _, index_var) = pg_special_vars();
                let sp = &*spec;
                if sift_f2pg_two_qual_range_days(SiftF2pgTwoQualRangeDaysArgs {
                    root: ptr::null_mut(),
                    rel: ptr::null_mut(),
                    heap,
                    index,
                    spec: ptr::null(),
                    quals: sp.fact_quals.cast_const().cast(),
                    relid: 1,
                    fd: full_days,
                    wd: window_days,
                    sd: span_days,
                    err: &mut *err,
                }) || (!err_failed(err)
                    && sift_f2pg_two_qual_range_days(SiftF2pgTwoQualRangeDaysArgs {
                        root: ptr::null_mut(),
                        rel: ptr::null_mut(),
                        heap,
                        index,
                        spec: ptr::null(),
                        quals: sp.indexqual.cast_const().cast(),
                        relid: index_var,
                        fd: full_days,
                        wd: window_days,
                        sd: span_days,
                        err: &mut *err,
                    }))
                    || (!err_failed(err)
                        && !sp.ext.is_null()
                        && sift_f2pg_two_qual_range_days(SiftF2pgTwoQualRangeDaysArgs {
                            root: ptr::null_mut(),
                            rel: ptr::null_mut(),
                            heap,
                            index,
                            spec: ptr::null(),
                            quals: (*sp.ext).r#where.cast_const().cast(),
                            relid: index_var,
                            fd: full_days,
                            wd: window_days,
                            sd: span_days,
                            err: &mut *err,
                        }))
                    || (!err_failed(err)
                        && sift_f2pg_two_qual_range_days(SiftF2pgTwoQualRangeDaysArgs {
                            root,
                            rel,
                            heap,
                            index,
                            spec,
                            quals: ptr::null(),
                            relid: 0,
                            fd: full_days,
                            wd: window_days,
                            sd: span_days,
                            err: &mut *err,
                        }))
                {
                    ok = !err_failed(err);
                }
            }
            Ok(())
        };
        unsafe { run_ffi(err, _f) }
    };
    unsafe { finish_out(out, err, ok) }
}
struct ArmBestStoredCandidateArgs<'a0, 'a1, 'a2, 'a3> {
    drel: *mut c_void,
    star_sel: f64,
    month_share: f64,
    range_share: f64,
    arm_best: &'a0 mut f64,
    arm_work: &'a1 mut f64,
    arm_pages: &'a2 mut f64,
    arm_month_only: &'a3 mut bool,
    err: *mut SiftErrBuf,
}
unsafe fn arm_best_stored_candidate(
    ArmBestStoredCandidateArgs {
        drel,
        star_sel,
        month_share,
        range_share,
        arm_best,
        arm_work,
        arm_pages,
        arm_month_only,
        err,
    }: ArmBestStoredCandidateArgs<'_, '_, '_, '_>,
) -> bool {
    let mut meta = [0u8; 432];
    let mut syn = [0u8; 3176];
    let (mut has_syn, mut guarded, mut total_blocks) = (false, false, 0.0);
    let (mut meta_slab_end, mut compat_flags) = (0.0, 0u64);
    unsafe {
        sift_f2pg_two_derived_meta(SiftF2pgTwoDerivedMetaArgs {
            drel,
            meta_out: meta.as_mut_ptr().cast::<c_void>().cast(),
            syn_out: syn.as_mut_ptr().cast::<c_void>(),
            has_syn_out: &mut has_syn,
            guarded_out: &mut guarded,
            total_blocks_out: &mut total_blocks,
            meta_slab_end_out: &mut meta_slab_end,
            compat_flags_out: &mut compat_flags,
            err: &mut *err,
        });
        return_on_error!(err, false);
        let mut header = SiftDerivedLinkHeader::default();
        let mut cubes: CPreaggCubeStatsCache = core::mem::zeroed();
        let mut hit = false;
        let _ = run_ffi(err, || {
            sift_rs_agg_preagg_cached_header(
                drel.cast(),
                meta.as_ptr().cast(),
                if has_syn {
                    syn.as_ptr().cast()
                } else {
                    ptr::null()
                },
                (&raw mut header).cast(),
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
                    meta.as_ptr().cast(),
                    false,
                    (&raw mut fm).cast(),
                    &mut has_fm,
                )
            });
            if !err_failed(err) && has_fm {
                let (mut saw_m, mut has_d) = (false, false);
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
        let improved =
            eval_stored_arm_cubes(sift_f2_agg::two_preagg::cohort::EvalStoredArmCubesArgs {
                total_derived_bytes: header.total_derived_bytes as f64,
                sample_part_bytes: cubes.sample_part_bytes as f64,
                total_blocks,
                meta_slab_end,
                blcksz: TWO_PG_BLCKSZ as f64,
                star_sel,
                cov_share,
                cube_cells: &cubes.cube_cells[..nc],
                soa_blocks: &cubes.soa_blocks[..nc],
                lead_keys: &cubes.lead_keys[..nc],
                arm_best,
                arm_work,
                arm_pages,
            });
        if improved {
            *arm_month_only = month_only;
        }
        improved
    }
}
struct CohortEvalArmArgs<'a0, 'a1, 'a2, 'a3> {
    heap: *mut HostRel,
    base: *mut u8,
    sp: &'a0 CSiftAggSpec,
    star_sel: f64,
    month_share: f64,
    range_share: f64,
    arm_work: &'a1 mut f64,
    arm_pages: &'a2 mut f64,
    arm_month_only: &'a3 mut bool,
    err: *mut SiftErrBuf,
}
unsafe fn cohort_eval_arm(
    CohortEvalArmArgs {
        heap,
        base,
        sp,
        star_sel,
        month_share,
        range_share,
        arm_work,
        arm_pages,
        arm_month_only,
        err,
    }: CohortEvalArmArgs<'_, '_, '_, '_>,
) -> bool {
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
            sift_f2pg_two_stored_candidates(heap.cast(), pref, sp.derived_list_veto, &mut *err);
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
            let drel = sift_f2pg_two_rel_open(derived, &mut *err);
            return_on_error!(err, false);
            if !drel.is_null() {
                if sift_f2pg_two_stored_can_open(
                    heap.cast(),
                    base.cast(),
                    drel.cast(),
                    sp.fact_quals,
                    group_leaf,
                    &mut *err,
                ) && !err_failed(err)
                {
                    let _ = arm_best_stored_candidate(ArmBestStoredCandidateArgs {
                        drel: drel.cast(),
                        star_sel,
                        month_share,
                        range_share,
                        arm_best: &mut arm_best,
                        arm_work,
                        arm_pages,
                        arm_month_only,
                        err,
                    });
                }
                sift_f2pg_two_rel_close(drel, &mut *err);
                return_on_error!(err, false);
            }
        }
        arm_best >= 0.0
    }
}
pub unsafe extern "C" fn sift_rs_cohort_worth_stored(
    specs: *const *const CSiftAggSpec,
    nspecs: c_int,
    star_sel: f64,
    dead_probe_cost: f64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut worth = true;
        let _ = {
            let _f = || {
                {
                    if nspecs < 1 || specs.is_null() || sift_f2pg_two_agg_force() {
                        worth = true;
                        return Ok(());
                    }
                    let s0 = &**specs;
                    let base = sift_f2pg_two_rel_open(s0.relid, &mut *err);
                    if base.is_null() || err_failed(err) {
                        return Ok(());
                    }
                    let heap = if s0.is_table {
                        base
                    } else {
                        let h = sift_f2pg_two_rel_open(
                            sift_f2pg_two_rel_index_heap_oid(base),
                            &mut *err,
                        );
                        if h.is_null() || err_failed(err) {
                            sift_f2pg_two_rel_close(base, &mut *err);
                            return Ok(());
                        }
                        h
                    };
                    let index = if s0.is_table { ptr::null_mut() } else { base };
                    let base_rows = sift_f2pg_two_rel_tuples(heap).max(1.0);
                    let (mut full_days, mut window_days, mut span_days) = (0.0, 0.0, 0.0);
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
                    let (mut month_share, mut range_share) = (1.0, 1.0);
                    if !err_failed(err) && has_range && span_days > 0.0 {
                        month_share = (full_days / span_days).min(1.0);
                        range_share = (window_days / span_days).min(1.0);
                    }
                    let (mut pages, mut decode_work, mut n_unserved) = (0.0, 0.0, 0);
                    let mut n_month_only = 0;
                    let target_base = if !index.is_null() { index } else { heap };
                    for i in 0..(nspecs as usize) {
                        if err_failed(err) {
                            break;
                        }
                        let (mut arm_work, mut arm_pages) = (0.0, 0.0);
                        let mut arm_month_only = false;
                        if cohort_eval_arm(CohortEvalArmArgs {
                            heap,
                            base: target_base.cast(),
                            sp: &**specs.add(i),
                            star_sel,
                            month_share,
                            range_share,
                            arm_work: &mut arm_work,
                            arm_pages: &mut arm_pages,
                            arm_month_only: &mut arm_month_only,
                            err,
                        }) {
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
                        let mut stream_blocks = (sift_f2pg_two_rel_nblocks(target_base, &mut *err)
                            * range_share)
                            .max(1.0);
                        if !err_failed(err) && !index.is_null() {
                            let mut meta = [0u8; 432];
                            let (mut btotal, mut slab_end) = (0.0f64, 0.0f64);
                            sift_f2pg_two_derived_meta(SiftF2pgTwoDerivedMetaArgs {
                                drel: index.cast(),
                                meta_out: meta.as_mut_ptr().cast::<c_void>().cast(),
                                syn_out: ptr::null_mut(),
                                has_syn_out: ptr::null_mut(),
                                guarded_out: ptr::null_mut(),
                                total_blocks_out: &mut btotal,
                                meta_slab_end_out: &mut slab_end,
                                compat_flags_out: ptr::null_mut(),
                                err: &mut *err,
                            });
                            if !err_failed(err) {
                                let bfixed = slab_end.min(btotal);
                                stream_blocks = (bfixed + (btotal - bfixed) * range_share).max(1.0);
                            }
                        }
                        if !err_failed(err) {
                            let stream_star_sel = if !(*s0).route.is_null() {
                                let route_share = (*(*s0).route.cast::<
                                    sift_pg_agg_exec::shared::plan::scope_route_cache::CSiftAggScopeRoute,
                                >())
                                .share;
                                cohort_star_sel_with_route_share(star_sel, route_share)
                            } else {
                                star_sel
                            };
                            worth = cohort_worth_stored_decision(
                                sift_f2_agg::two_preagg::cohort::CohortWorthStoredDecisionArgs {
                                    base_rows,
                                    stream_blocks,
                                    star_sel: stream_star_sel,
                                    range_share,
                                    dead_probe_cost,
                                    pages,
                                    decode_work,
                                    window_days,
                                    full_days,
                                    n_unserved,
                                    n_month_only,
                                },
                            );
                            sift_f2pg_two_rstat_inc(3, 1);
                            sift_f2pg_two_rstat_inc(4, pages.round_ties_even() as u64);
                        }
                    }
                    if heap != base {
                        sift_f2pg_two_rel_close(heap, &mut *err);
                    }
                    sift_f2pg_two_rel_close(base, &mut *err);
                }
                Ok(())
            };
            run_ffi(err, _f)
        };
        finish_out(out, err, worth)
    }
}
mod rollup;
pub(crate) use rollup::{
    TwoPreaggPairVerifyNullSubArgs, two_preagg_filter_cells, two_preagg_pair_verify_null_sub,
};
