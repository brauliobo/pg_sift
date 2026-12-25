//! Live Rust FFI implementation replacing `src/col/f2/scope/delta.c` (part 2:
//! `sift_f2_scope_range_cube` and `range_fill_dsets`).

use core::ffi::c_void;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::delta_plan::{
    RangeDayBounds, RangePeriodStep, decompose_range_periods, distinct_candidate_months,
};

use super::delta_serve::{
    CSiftScopeQueryNeeds, CubeBuf, fold_into, key_cube_impl, query_need_mask, range_bounds,
    range_cube_dims, sift_f2b_hook_delta_added_cube_span, sift_f2b_hook_delta_take_out,
    sift_f2b_hook_scube_flatten_leaves, sift_f2b_hook_scube_merge, slice_cube_impl,
};
use super::hot_cache_ffi::CSiftScopeNeedMask;
use super::misc_utils::{sift_scope_xs, xs_on};
use super::over_core::{CSiftMeasMask, sift_f2b_hook_scube_free};
use super::over_dv::{
    SIFT_GONE_ABORT, SIFT_GONE_MANY, SIFT_GONE_ROWS, sift_f2b_hook_sc_parts,
    sift_f2b_hook_scube_row_count, sift_rs_f2b_gone_span_cube,
};
use super::scope_caches::CSiftScopeSpan;
use super::status_to_err;
use crate::ffi_guard;

use super::delta_rt::sift_f2b_hook_delta_dset_cand_ids;
use super::delta_rt::sift_f2b_hook_delta_em_day_presence;
use super::delta_rt::sift_f2b_hook_delta_find_root_ord;
use super::delta_rt::sift_f2b_hook_delta_range_meta_info;
use super::delta_rt::sift_f2b_hook_delta_read_period_cube;
use super::query_rt::sift_f2b_hook_scube_dset_append;

fn range_fill_dsets(
    sc: *mut c_void,
    root_buf: *const c_void,
    found_root: bool,
    key_ord: u32,
    has_excl: bool,
    unfiltered_excl: bool,
    w_dlo: i32,
    w_dhi: i32,
    out: *mut c_void,
) -> Result<bool, sift_host::SiftError> {
    if !found_root {
        return Ok(false);
    }
    let dneed = CSiftScopeNeedMask {
        dset_mask: 1,
        distinct: true,
        ..CSiftScopeNeedMask::default()
    };
    let mut cand = CubeBuf::zeroed();
    let mut have_cand = false;
    let mut eb = SiftErrBuf::zeroed();
    let months = distinct_candidate_months(w_dlo, w_dhi);
    for &mo in &months {
        let mut c = CubeBuf::zeroed();
        let mut has_c = false;
        // SAFETY: reads key + optional excl cube for month `mo` with `dneed`.
        let st = unsafe {
            sift_f2b_hook_delta_read_period_cube(
                sc,
                1,
                root_buf,
                key_ord,
                mo,
                0,
                dneed,
                unfiltered_excl,
                has_excl,
                c.as_mut_ptr(),
                &mut has_c,
                &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            if have_cand {
                // SAFETY: frees partial candidate cube.
                unsafe { sift_f2b_hook_scube_free(cand.as_mut_ptr()) };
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
            // SAFETY: merges `c` into `cand`.
            let stm = unsafe { sift_f2b_hook_scube_merge(cand.as_mut_ptr(), c.as_ptr(), &mut eb) };
            // SAFETY: frees `c`.
            unsafe { sift_f2b_hook_scube_free(c.as_mut_ptr()) };
            if stm != SiftStatus::Ok {
                // SAFETY: frees `cand`.
                unsafe { sift_f2b_hook_scube_free(cand.as_mut_ptr()) };
                status_to_err(stm, &eb)?;
            }
        }
    }
    if !have_cand {
        return Ok(false);
    }
    let mut ids: *const i64 = ptr::null();
    let mut nent = 0u32;
    let mut d1m = -1i32;
    let mut cand_ok = false;
    // SAFETY: checks candidate overflow/size limit, sets `out->shape.ndsets`, extracts ids.
    unsafe {
        sift_f2b_hook_delta_dset_cand_ids(
            sc,
            cand.as_ptr(),
            out,
            &mut ids,
            &mut nent,
            &mut d1m,
            &mut cand_ok,
        );
    }
    if !cand_ok {
        // SAFETY: frees `cand`.
        unsafe { sift_f2b_hook_scube_free(cand.as_mut_ptr()) };
        return Ok(false);
    }
    let meas_mask = if d1m >= 0 {
        CSiftMeasMask::bit(d1m as u32)
    } else {
        CSiftMeasMask::ZERO
    };
    for ei in 0..(nent as usize) {
        // SAFETY: checks PG interrupts.
        let ci = unsafe { crate::c_host::sift_host_check_interrupts(&mut eb) };
        if ci != SiftStatus::Ok {
            // SAFETY: frees `cand`.
            unsafe { sift_f2b_hook_scube_free(cand.as_mut_ptr()) };
            status_to_err(ci, &eb)?;
        }
        // SAFETY: `ei < nent`.
        let ent_id = unsafe { *ids.add(ei) };
        let (mut any_row, mut unknown) = (false, false);
        let (mut present, mut skip) = (CSiftMeasMask::ZERO, CSiftMeasMask::ZERO);
        // SAFETY: queries entity-month day presence bitmasks.
        let stp = unsafe {
            sift_f2b_hook_delta_em_day_presence(
                sc,
                ent_id,
                w_dlo,
                w_dhi,
                unfiltered_excl,
                meas_mask,
                &mut any_row,
                &mut present,
                &mut skip,
                &mut unknown,
                &mut eb,
            )
        };
        if stp != SiftStatus::Ok {
            // SAFETY: frees `cand`.
            unsafe { sift_f2b_hook_scube_free(cand.as_mut_ptr()) };
            status_to_err(stp, &eb)?;
        }
        if unknown || skip.and(meas_mask).any() {
            // SAFETY: frees `cand`.
            unsafe { sift_f2b_hook_scube_free(cand.as_mut_ptr()) };
            return Ok(false);
        }
        if any_row {
            // SAFETY: appends entity id to dset 0.
            let sta0 = unsafe { sift_f2b_hook_scube_dset_append(out, 0, ent_id, &mut eb) };
            if sta0 != SiftStatus::Ok {
                // SAFETY: frees `cand`.
                unsafe { sift_f2b_hook_scube_free(cand.as_mut_ptr()) };
                status_to_err(sta0, &eb)?;
            }
            if d1m >= 0 && present.test(d1m as u32) {
                // SAFETY: appends entity id to dset 1.
                let sta1 = unsafe { sift_f2b_hook_scube_dset_append(out, 1, ent_id, &mut eb) };
                if sta1 != SiftStatus::Ok {
                    // SAFETY: frees `cand`.
                    unsafe { sift_f2b_hook_scube_free(cand.as_mut_ptr()) };
                    status_to_err(sta1, &eb)?;
                }
            }
        }
    }
    // SAFETY: frees `cand`.
    unsafe { sift_f2b_hook_scube_free(cand.as_mut_ptr()) };
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn fold_checked(
    out: *mut c_void,
    have: &mut bool,
    res: Result<(), sift_host::SiftError>,
    has: bool,
    src: &mut CubeBuf,
) -> Result<(), sift_host::SiftError> {
    if let Err(e) = res {
        if *have {
            // SAFETY: frees partial cube on error.
            unsafe { sift_f2b_hook_scube_free(out) };
        }
        return Err(e);
    }
    if has {
        fold_into(out, have, src)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn range_cube_impl(
    sc: *mut c_void,
    key: i64,
    q: &CSiftScopeQueryNeeds,
    ranged: bool,
    has_lo: bool,
    hi_max: bool,
    lo: i64,
    hi: i64,
    out: *mut c_void,
    served: &mut bool,
) -> Result<bool, sift_host::SiftError> {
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
    // SAFETY: reads range metadata flags from `sc`.
    unsafe {
        sift_f2b_hook_delta_range_meta_info(
            sc,
            &mut unfiltered_excl,
            &mut time_leaf,
            &mut has_dayblocks,
            &mut want_dist_days_elig,
            &mut nchanged,
            &mut need_summary_excl,
            &mut any_dirty,
            &mut has_l2_year,
            &mut has_excl,
            &mut has_added_cb,
        );
    }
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
        return range_cube_dims(sc, key, qq, has_lo, hi_max, lo, hi, out, served);
    }
    let want_dist_days = q.distinct && want_dist_days_elig;
    if (q.distinct && !want_dist_days)
        || nchanged > 0
        || need_summary_excl
        || time_leaf < 0
        || !has_dayblocks
    {
        if xs_on() {
            // SAFETY: records diagnostic reason.
            unsafe {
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
    let mut found_root = false;
    let mut key_ord = 0u32;
    let mut root_buf = [0u64; 16];
    crate::guard::host_try(|eb| {
        // SAFETY: finds L2 root for `key`.
        unsafe {
            sift_f2b_hook_delta_find_root_ord(
                sc,
                key,
                &mut found_root,
                &mut key_ord,
                root_buf.as_mut_ptr() as *mut c_void,
                eb,
            )
        }
    })?;
    let (mut c_lo, mut c_hi) = (lo, hi);
    if !range_bounds(
        sc, key, qq, has_lo, hi_max, false, &mut c_lo, &mut c_hi, served,
    )? {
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
            // SAFETY: records diagnostic reason.
            unsafe {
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
                            // SAFETY: stats increment.
                            unsafe { (*sift_scope_xs.as_ptr()).years += 1 };
                        }
                        (0i32, yr, 0i32)
                    }
                    RangePeriodStep::Month(m_id) => {
                        if xs_on() {
                            // SAFETY: stats increment.
                            unsafe { (*sift_scope_xs.as_ptr()).months += 1 };
                        }
                        (1i32, m_id, 0i32)
                    }
                    RangePeriodStep::DayBlock { lo_day, hi_day } => {
                        if xs_on() {
                            // SAFETY: stats increment.
                            unsafe { (*sift_scope_xs.as_ptr()).dayblocks += 1 };
                        }
                        (2i32, lo_day, hi_day)
                    }
                };
                let mut c = CubeBuf::zeroed();
                let mut has_c = false;
                let res = super::call_eb(|eb| {
                    // SAFETY: reads year/month/dayrange cube.
                    unsafe {
                        sift_f2b_hook_delta_read_period_cube(
                            sc,
                            kind,
                            root_buf.as_ptr() as *const c_void,
                            key_ord,
                            a,
                            b,
                            need,
                            qq.unfiltered_excl,
                            has_excl,
                            c.as_mut_ptr(),
                            &mut has_c,
                            eb,
                        )
                    }
                });
                fold_checked(out, &mut have, res, has_c, &mut c)?;
            }
        }
        if have && any_dirty {
            let mut gone = CubeBuf::zeroed();
            let wspan = CSiftScopeSpan {
                lo: whole_lo,
                hi: whole_hi,
                all: false,
                hi_open: false,
                pad: [0; 6],
            };
            // SAFETY: gets `p`.
            let p = unsafe { sift_f2b_hook_sc_parts(sc) };
            let mut wg = 0i32;
            let r_g = crate::guard::host_try(|eb| {
                // SAFETY: computes gone cube over `wspan`.
                unsafe { sift_rs_f2b_gone_span_cube(p, key, wspan, gone.as_mut_ptr(), &mut wg, eb) }
            });
            if let Err(e) = r_g {
                // SAFETY: frees `out`.
                unsafe { sift_f2b_hook_scube_free(out) };
                return Err(e);
            }
            if wg == SIFT_GONE_ABORT || wg == SIFT_GONE_MANY {
                // SAFETY: frees `out`.
                unsafe { sift_f2b_hook_scube_free(out) };
                *served = false;
                return Ok(false);
            }
            if wg == SIFT_GONE_ROWS {
                // SAFETY: flattens gone leaves.
                unsafe { sift_f2b_hook_scube_flatten_leaves(gone.as_mut_ptr()) };
                let mut ok = false;
                let r_sub = crate::guard::host_try(|eb| {
                    // SAFETY: subtracts `gone` from `out`.
                    unsafe { sift_f2b_hook_delta_take_out(out, gone.as_ptr(), &qq, &mut ok, eb) }
                });
                // SAFETY: frees `gone`.
                unsafe { sift_f2b_hook_scube_free(gone.as_mut_ptr()) };
                r_sub?;
                if !ok {
                    // SAFETY: frees `out`.
                    unsafe { sift_f2b_hook_scube_free(out) };
                    *served = false;
                    return Ok(false);
                }
            }
        }
        if has_added_cb {
            let mut added = CubeBuf::zeroed();
            let wspan = CSiftScopeSpan {
                lo: whole_lo,
                hi: whole_hi,
                all: false,
                hi_open: false,
                pad: [0; 6],
            };
            let mut has_a = false;
            let res_a = super::call_eb(|eb| {
                // SAFETY: calls `sc->entity.added_cube`.
                unsafe {
                    sift_f2b_hook_delta_added_cube_span(
                        sc,
                        key,
                        wspan,
                        added.as_mut_ptr(),
                        &mut has_a,
                        eb,
                    )
                }
            });
            fold_checked(out, &mut have, res_a, has_a, &mut added)?;
        }
    }
    if let Some((e_lo, e_hi)) = bounds.leading_edge_slice(c_lo, c_hi) {
        let mut c = CubeBuf::zeroed();
        if slice_cube_impl(sc, key, &qq, e_lo, e_hi, c.as_mut_ptr())? {
            fold_into(out, &mut have, &mut c)?;
        }
    }
    if let Some((e_lo, e_hi)) = bounds.trailing_edge_slice(c_lo, c_hi) {
        let mut c = CubeBuf::zeroed();
        if slice_cube_impl(sc, key, &qq, e_lo, e_hi, c.as_mut_ptr())? {
            fold_into(out, &mut have, &mut c)?;
        }
    }
    if have {
        // SAFETY: checks `out->row_count`.
        if unsafe { sift_f2b_hook_scube_row_count(out) } > 0 {
            if want_dist_days
                && !range_fill_dsets(
                    sc,
                    root_buf.as_ptr() as *const c_void,
                    found_root,
                    key_ord,
                    has_excl,
                    qq.unfiltered_excl,
                    w_dlo,
                    w_dhi,
                    out,
                )?
            {
                // SAFETY: frees `out`.
                unsafe { sift_f2b_hook_scube_free(out) };
                *served = false;
                return Ok(false);
            }
            *served = true;
            return Ok(true);
        }
        // SAFETY: frees empty cube.
        unsafe { sift_f2b_hook_scube_free(out) };
    }
    *served = true;
    Ok(false)
}

/// Replaces `sift_f2_scope_range_cube` (`src/col/f2/scope/delta.c`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_scope_range_cube(
    sc: *mut c_void,
    key: i64,
    q: *const CSiftScopeQueryNeeds,
    ranged: bool,
    has_lo: bool,
    hi_max: bool,
    lo: i64,
    hi: i64,
    out: *mut c_void,
    served: *mut bool,
    has_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `q` is valid.
        let qv = unsafe { &*q };
        let mut sv = false;
        let has = range_cube_impl(sc, key, qv, ranged, has_lo, hi_max, lo, hi, out, &mut sv)?;
        // SAFETY: writes outputs.
        unsafe {
            *served = sv;
            *has_out = has;
        }
        Ok(())
    })
}
