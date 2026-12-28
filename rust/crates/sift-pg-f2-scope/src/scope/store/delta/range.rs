use crate::scope::store::caches::CSiftScopeSpan;
use crate::scope::store::delta::rt::{
    SiftF2bHookDeltaEmDayPresenceArgs, SiftF2bHookDeltaRangeMetaInfoArgs,
    SiftF2bHookDeltaReadPeriodCubeArgs, sift_f2b_hook_delta_dset_cand_ids,
    sift_f2b_hook_delta_em_day_presence, sift_f2b_hook_delta_find_root_ord,
    sift_f2b_hook_delta_range_meta_info, sift_f2b_hook_delta_read_period_cube,
};
use crate::scope::store::delta::serve::{
    CSiftScopeQueryNeeds, CubeBuf, RangeBoundsArgs, RangeCubeDimsArgs, fold_into, key_cube_impl,
    query_need_mask, range_bounds, range_cube_dims, sift_f2b_hook_delta_added_cube_span,
    sift_f2b_hook_delta_take_out, sift_f2b_hook_scube_flatten_leaves, sift_f2b_hook_scube_merge,
    slice_cube_impl,
};
use crate::scope::store::hot_cache::CSiftScopeNeedMask;
use crate::scope::store::over::core::{CSiftMeasMask, sift_f2b_hook_scube_free};
use crate::scope::store::over::dv::{
    SIFT_GONE_ABORT, SIFT_GONE_MANY, SIFT_GONE_ROWS, sift_f2b_hook_sc_parts,
    sift_f2b_hook_scube_row_count, sift_rs_f2b_gone_span_cube,
};
use crate::scope::store::query_rt::sift_f2b_hook_scube_dset_append;
use crate::scope::store::status_to_err;
use crate::scope::store::unnamed::{sift_scope_xs, xs_on};
use core::ffi::c_void;
use core::ptr;
use sift_abi::{HostScope, SiftErrBuf, SiftStatus};
use sift_f2_scope_store::delta_plan::{
    RangeDayBounds, RangePeriodStep, decompose_range_periods, distinct_candidate_months,
};
struct RangeFillDsetsArgs {
    sc: *mut HostScope,
    root_buf: *const c_void,
    found_root: bool,
    key_ord: u32,
    has_excl: bool,
    unfiltered_excl: bool,
    w_dlo: i32,
    w_dhi: i32,
    out: *mut c_void,
}
fn range_fill_dsets(
    RangeFillDsetsArgs {
        sc,
        root_buf,
        found_root,
        key_ord,
        has_excl,
        unfiltered_excl,
        w_dlo,
        w_dhi,
        out,
    }: RangeFillDsetsArgs,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if !found_root {
            return Ok(false);
        }
        let dneed = CSiftScopeNeedMask {
            dset_mask: 1,
            distinct: true,
            ..CSiftScopeNeedMask::default()
        };
        let mut cand = CubeBuf::default();
        let mut have_cand = false;
        let mut eb = SiftErrBuf::default();
        let months = distinct_candidate_months(w_dlo, w_dhi);
        for &mo in &months {
            let mut c = CubeBuf::default();
            let mut has_c = false;
            let st = sift_f2b_hook_delta_read_period_cube(SiftF2bHookDeltaReadPeriodCubeArgs {
                sc_ptr: sc.cast(),
                kind: 1,
                rb: root_buf.cast(),
                ord: key_ord,
                a: mo,
                b: 0,
                need: dneed,
                ue: unfiltered_excl,
                hex: has_excl,
                out_ptr: (c.as_mut_ptr()).cast(),
                have: &mut has_c,
                err: &mut eb,
            });
            if st != SiftStatus::Ok {
                if have_cand {
                    sift_f2b_hook_scube_free(cand.as_mut_ptr());
                }
                status_to_err(st, &eb)?;
            }
            if !has_c {
                continue;
            }
            if !have_cand {
                cand = c;
                have_cand = true;
            } else {
                let stm =
                    sift_f2b_hook_scube_merge(cand.as_mut_ptr().cast(), c.as_ptr().cast(), &mut eb);
                sift_f2b_hook_scube_free(c.as_mut_ptr());
                if stm != SiftStatus::Ok {
                    sift_f2b_hook_scube_free(cand.as_mut_ptr());
                    status_to_err(stm, &eb)?;
                }
            }
        }
        if !have_cand {
            return Ok(false);
        }
        let mut ids = ptr::null();
        let mut nent = 0u32;
        let mut d1m = -1i32;
        let mut cand_ok = false;
        sift_f2b_hook_delta_dset_cand_ids(
            sc.cast(),
            (cand.as_ptr()).cast(),
            out.cast(),
            &mut ids,
            &mut nent,
            &mut d1m,
            &mut cand_ok,
        );
        if !cand_ok {
            sift_f2b_hook_scube_free(cand.as_mut_ptr());
            return Ok(false);
        }
        let meas_mask = if d1m >= 0 {
            CSiftMeasMask::bit(d1m as u32)
        } else {
            CSiftMeasMask::ZERO
        };
        for ei in 0..(nent as usize) {
            let ci = crate::c::sift_host_check_interrupts(&mut eb);
            if ci != SiftStatus::Ok {
                sift_f2b_hook_scube_free(cand.as_mut_ptr());
                status_to_err(ci, &eb)?;
            }
            let ent_id = *ids.add(ei);
            let (mut any_row, mut unknown) = (false, false);
            let (mut present, mut skip) = (CSiftMeasMask::ZERO, CSiftMeasMask::ZERO);
            let stp = sift_f2b_hook_delta_em_day_presence(SiftF2bHookDeltaEmDayPresenceArgs {
                sc_ptr: sc.cast(),
                eid: ent_id,
                d0: w_dlo,
                d1: w_dhi,
                ue: unfiltered_excl,
                mm: meas_mask,
                ar: &mut any_row,
                pr: &mut present,
                sk: &mut skip,
                un: &mut unknown,
                err: &mut eb,
            });
            if stp != SiftStatus::Ok {
                sift_f2b_hook_scube_free(cand.as_mut_ptr());
                status_to_err(stp, &eb)?;
            }
            if unknown || skip.and(meas_mask).any() {
                sift_f2b_hook_scube_free(cand.as_mut_ptr());
                return Ok(false);
            }
            if any_row {
                let sta0 = sift_f2b_hook_scube_dset_append(out, 0, ent_id, &mut eb);
                if sta0 != SiftStatus::Ok {
                    sift_f2b_hook_scube_free(cand.as_mut_ptr());
                    status_to_err(sta0, &eb)?;
                }
                if d1m >= 0 && present.test(d1m as u32) {
                    let sta1 = sift_f2b_hook_scube_dset_append(out, 1, ent_id, &mut eb);
                    if sta1 != SiftStatus::Ok {
                        sift_f2b_hook_scube_free(cand.as_mut_ptr());
                        status_to_err(sta1, &eb)?;
                    }
                }
            }
        }
        sift_f2b_hook_scube_free(cand.as_mut_ptr());
        Ok(true)
    }
}
pub(crate) fn fold_checked(
    out: *mut c_void,
    have: &mut bool,
    res: Result<(), sift_host::SiftError>,
    has: bool,
    src: &mut CubeBuf,
) -> Result<(), sift_host::SiftError> {
    if let Err(e) = res {
        if *have {
            unsafe { sift_f2b_hook_scube_free(out) };
        }
        return Err(e);
    }
    if has {
        fold_into(out.cast(), have, src)?;
    }
    Ok(())
}
pub(crate) struct RangeCubeImplArgs<'a0, 'a1> {
    pub(crate) sc: *mut HostScope,
    pub(crate) key: i64,
    pub(crate) q: &'a0 CSiftScopeQueryNeeds,
    pub(crate) ranged: bool,
    pub(crate) has_lo: bool,
    pub(crate) hi_max: bool,
    pub(crate) lo: i64,
    pub(crate) hi: i64,
    pub(crate) out: *mut c_void,
    pub(crate) served: &'a1 mut bool,
}
pub(crate) fn range_cube_impl(
    RangeCubeImplArgs {
        sc,
        key,
        q,
        ranged,
        has_lo,
        hi_max,
        lo,
        hi,
        out,
        served,
    }: RangeCubeImplArgs<'_, '_>,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let mut unfiltered_excl = false;
        let mut time_leaf = -1i32;
        let mut has_dayblocks = false;
        let mut want_dist_days_elig = false;
        let mut nchanged = 0u32;
        let mut need_summary_excl = false;
        let mut any_dirty = false;
        let mut has_l2_year = false;
        let mut has_excl = false;
        let mut has_added_cb = false;
        sift_f2b_hook_delta_range_meta_info(SiftF2bHookDeltaRangeMetaInfoArgs {
            sc_ptr: sc.cast(),
            ue: &mut unfiltered_excl,
            tl: &mut time_leaf,
            hdb: &mut has_dayblocks,
            wdd: &mut want_dist_days_elig,
            nch: &mut nchanged,
            nse: &mut need_summary_excl,
            ad: &mut any_dirty,
            hly: &mut has_l2_year,
            hex: &mut has_excl,
            ha: &mut has_added_cb,
        });
        let mut qq = *q;
        qq.unfiltered_excl = unfiltered_excl;
        if !ranged {
            let mut exact = true;
            let res = key_cube_impl(sc, key, &qq, out, &mut exact)?;
            *served = exact;
            return Ok(res);
        }
        if q.has_need && q.need.dim_mask != 0 {
            if q.distinct || time_leaf < 0 {
                *served = false;
                return Ok(false);
            }
            return range_cube_dims(RangeCubeDimsArgs {
                sc,
                key,
                qq,
                has_lo,
                hi_max,
                lo,
                hi,
                out,
                served,
            });
        }
        let want_dist_days = q.distinct && want_dist_days_elig;
        if (q.distinct && !want_dist_days)
            || nchanged > 0
            || need_summary_excl
            || time_leaf < 0
            || !has_dayblocks
        {
            if xs_on() {
                {
                    let xs = sift_scope_xs.as_ptr();
                    if (*xs).range_why.is_null() {
                        (*xs).range_why = if q.distinct {
                            c"distinct".as_ptr()
                        } else if nchanged > 0 {
                            c"changed_pairs".as_ptr()
                        } else if need_summary_excl {
                            c"null_filter".as_ptr()
                        } else {
                            c"no_dayblocks".as_ptr()
                        };
                    }
                }
            }
            *served = false;
            return Ok(false);
        }
        let mut root_buf = [0u64; 16];
        let (found_root, key_ord) =
            sift_pg_base::guard::host_out((false, 0u32), |(found_root, key_ord), eb| {
                sift_f2b_hook_delta_find_root_ord(
                    sc.cast(),
                    key,
                    found_root,
                    key_ord,
                    root_buf.as_mut_ptr().cast(),
                    eb,
                )
            })?;
        let (mut c_lo, mut c_hi) = (lo, hi);
        if !range_bounds(RangeBoundsArgs {
            sc,
            key,
            qq,
            has_lo,
            hi_max,
            months: false,
            lo: &mut c_lo,
            hi: &mut c_hi,
            served,
        })? {
            return Ok(false);
        }
        let bounds = RangeDayBounds::from_timestamps(c_lo, c_hi);
        let RangeDayBounds {
            w_dlo,
            w_dhi,
            whole_lo,
            whole_hi,
            ..
        } = bounds;
        if want_dist_days && !bounds.is_whole_days() {
            if xs_on() {
                {
                    let xs = sift_scope_xs.as_ptr();
                    if (*xs).range_why.is_null() {
                        (*xs).range_why = c"distinct".as_ptr();
                    }
                }
            }
            *served = false;
            return Ok(false);
        }
        let mut have = false;
        if w_dlo <= w_dhi {
            if found_root {
                let mut mqq = qq;
                if want_dist_days {
                    mqq.distinct = false;
                    mqq.need.distinct = false;
                    mqq.need.dset_mask = 0;
                }
                let need = query_need_mask(&mqq);
                for step in decompose_range_periods(w_dlo, w_dhi, has_l2_year) {
                    let (kind, a, b) = match step {
                        RangePeriodStep::Year(yr) => {
                            if xs_on() {
                                (*sift_scope_xs.as_ptr()).years += 1;
                            }
                            (0i32, yr, 0i32)
                        }
                        RangePeriodStep::Month(m_id) => {
                            if xs_on() {
                                (*sift_scope_xs.as_ptr()).months += 1;
                            }
                            (1i32, m_id, 0i32)
                        }
                        RangePeriodStep::DayBlock { lo_day, hi_day } => {
                            if xs_on() {
                                (*sift_scope_xs.as_ptr()).dayblocks += 1;
                            }
                            (2i32, lo_day, hi_day)
                        }
                    };
                    let mut c = CubeBuf::default();
                    let mut has_c = false;
                    let res = crate::scope::store::call_eb(|eb| {
                        sift_f2b_hook_delta_read_period_cube(SiftF2bHookDeltaReadPeriodCubeArgs {
                            sc_ptr: sc.cast(),
                            kind,
                            rb: root_buf.as_ptr().cast(),
                            ord: key_ord,
                            a,
                            b,
                            need,
                            ue: qq.unfiltered_excl,
                            hex: has_excl,
                            out_ptr: (c.as_mut_ptr()).cast(),
                            have: &mut has_c,
                            err: eb,
                        })
                    });
                    fold_checked(out, &mut have, res, has_c, &mut c)?;
                }
            }
            if have && any_dirty {
                let mut gone = CubeBuf::default();
                let wspan = CSiftScopeSpan {
                    lo: whole_lo,
                    hi: whole_hi,
                    all: false,
                    hi_open: false,
                    pad: [0; 6],
                };
                let p = sift_f2b_hook_sc_parts(sc.cast());
                let mut wg = 0i32;
                let r_g = sift_rs_f2b_gone_span_cube(p, key, wspan, gone.as_mut_ptr(), &mut wg);
                if let Err(e) = r_g {
                    sift_f2b_hook_scube_free(out);
                    return Err(e);
                }
                if wg == SIFT_GONE_ABORT as i32 || wg == SIFT_GONE_MANY {
                    sift_f2b_hook_scube_free(out);
                    *served = false;
                    return Ok(false);
                }
                if wg == SIFT_GONE_ROWS {
                    sift_f2b_hook_scube_flatten_leaves(gone.as_mut_ptr());
                    let mut ok = false;
                    let r_sub = sift_pg_base::host_result!(sift_f2b_hook_delta_take_out(
                        out,
                        gone.as_ptr(),
                        &qq,
                        &mut ok
                    ));
                    sift_f2b_hook_scube_free(gone.as_mut_ptr());
                    r_sub?;
                    if !ok {
                        sift_f2b_hook_scube_free(out);
                        *served = false;
                        return Ok(false);
                    }
                }
            }
            if has_added_cb {
                let mut added = CubeBuf::default();
                let wspan = CSiftScopeSpan {
                    lo: whole_lo,
                    hi: whole_hi,
                    all: false,
                    hi_open: false,
                    pad: [0; 6],
                };
                let mut has_a = false;
                let res_a = crate::scope::store::call_eb(|eb| {
                    sift_f2b_hook_delta_added_cube_span(
                        sc.cast(),
                        key,
                        wspan,
                        added.as_mut_ptr(),
                        &mut has_a,
                        eb,
                    )
                });
                fold_checked(out, &mut have, res_a, has_a, &mut added)?;
            }
        }
        if let Some((e_lo, e_hi)) = bounds.leading_edge_slice(c_lo, c_hi) {
            let mut c = CubeBuf::default();
            if slice_cube_impl(sc, key, &qq, e_lo, e_hi, c.as_mut_ptr())? {
                fold_into(out.cast(), &mut have, &mut c)?;
            }
        }
        if let Some((e_lo, e_hi)) = bounds.trailing_edge_slice(c_lo, c_hi) {
            let mut c = CubeBuf::default();
            if slice_cube_impl(sc, key, &qq, e_lo, e_hi, c.as_mut_ptr())? {
                fold_into(out.cast(), &mut have, &mut c)?;
            }
        }
        if have {
            if sift_f2b_hook_scube_row_count(out.cast()) > 0 {
                if want_dist_days
                    && !range_fill_dsets(RangeFillDsetsArgs {
                        sc,
                        root_buf: root_buf.as_ptr().cast(),
                        found_root,
                        key_ord,
                        has_excl,
                        unfiltered_excl: qq.unfiltered_excl,
                        w_dlo,
                        w_dhi,
                        out,
                    })?
                {
                    sift_f2b_hook_scube_free(out);
                    *served = false;
                    return Ok(false);
                }
                *served = true;
                return Ok(true);
            }
            sift_f2b_hook_scube_free(out);
        }
        *served = true;
        Ok(false)
    }
}
#[derive(Debug)]
pub struct SiftRsF2bScopeRangeCubeArgs<'a0, 'a1, 'a2> {
    pub sc: *mut HostScope,
    pub key: i64,
    pub qv: &'a0 CSiftScopeQueryNeeds,
    pub ranged: bool,
    pub has_lo: bool,
    pub hi_max: bool,
    pub lo: i64,
    pub hi: i64,
    pub out: *mut c_void,
    pub served: &'a1 mut bool,
    pub has_out: &'a2 mut bool,
}
pub fn sift_rs_f2b_scope_range_cube(
    SiftRsF2bScopeRangeCubeArgs {
        sc,
        key,
        qv,
        ranged,
        has_lo,
        hi_max,
        lo,
        hi,
        out,
        served,
        has_out,
    }: SiftRsF2bScopeRangeCubeArgs<'_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    let mut sv = false;
    let has = range_cube_impl(RangeCubeImplArgs {
        sc,
        key,
        q: qv,
        ranged,
        has_lo,
        hi_max,
        lo,
        hi,
        out,
        served: &mut sv,
    })?;
    *served = sv;
    *has_out = has;
    Ok(())
}
