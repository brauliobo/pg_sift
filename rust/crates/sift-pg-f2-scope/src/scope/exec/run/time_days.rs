use super::abi::{
    DIST_FALLBACK_MAX_MEMBERS, SCOPE_FCLAUSE_DIST_DIM, SCOPE_FCLAUSE_DIST_NOTNULL, SIFT_GONE_ABORT,
    SIFT_SCOPE_MEMBERS_BATCH, SIFT_SMETA_ENTITY_MONTH, to_f2b_span,
};
use super::time_member::{key_months, take_cube};
use crate::f2::cube::abi::SiftScopeL2RootC;
use crate::f2::scope::common::{Datum, check_interrupts};
use crate::f2::scope::store::delta::serve::CSiftScopeQueryNeeds;
use crate::f2::scope::store::over::core::CSiftF2sSink;
use crate::scope::exec::run::core::{bucket_datum, bucket_ok, date_utc_bucket_safe};
use crate::scope::exec::run::pg::{
    EntityOp, f2s_pg_entity_op, pg_pfree, scope_entity_month_cube, scope_key_cube,
    scope_root_ordinal_checked, scope_view, scope_window_cube, scube_distinct, scube_dset_ids,
    scube_flatten_leaves, scube_free, scube_merge, scube_take_out,
};
use crate::shared::{CScopeSpec, ExecCSiftAggCall as CSiftAggCall, SiftScopeCubeAccC};
use core::ptr;
use sift_abi::pg::{DATEOID, INT8OID, TEXTOID, VARCHAROID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::exec::{GRAIN_DAY, GRAIN_WEEK};
use sift_f2_agg::scope::exec_ext::{ScopeSpanC, dist_window_split};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::{
    SIFT_SCOPE_NO_MONTH, SIFT_SLA_SKIP, scope_day_end, scope_day_of, scope_day_start,
    scope_month_end, scope_month_first,
};
use sift_pg_base::zero::FromZeros;
const SIFT_SCOPE_DAY_GROUP_MAX: i64 = 4096;
use crate::f2::scope::common::{
    SIFT_SCOPE_DIM_DICT_NULL, SIFT_SCOPE_DIM_DICT_UNSEEN, SIFT_SCOPE_DIM_NULL,
};
#[inline]
const fn scope_week_day(day: i32) -> i32 {
    let rem = (day + 5).rem_euclid(7);
    day - rem
}
struct SinkGuard(CSiftF2sSink);
impl Drop for SinkGuard {
    fn drop(&mut self) {
        unsafe {
            self.0.clear_days();
            crate::scope::store::host_pfree(self.0.day);
        }
    }
}
pub(super) unsafe fn read_days_or_weeks<F>(
    sc: *mut sift_abi::HostScope,
    sp: &CScopeSpec,
    root: *const SiftScopeL2RootC,
    key: i64,
    mut q: CSiftScopeQueryNeeds,
    w: &ScopeMonthWindowC,
    grain: u32,
    inexact: &mut bool,
    emit: &mut F,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus>
where
    F: FnMut(&SiftScopeCubeAccC, i64, i32, &mut SiftErrBuf) -> Result<(), SiftStatus>,
{
    unsafe {
        const SAFE_MIN: i64 = -200_000_000_000_000_000;
        const SAFE_MAX: i64 = 9_000_000_000_000_000_000;
        if w.empty {
            return Ok(true);
        }
        let sv = scope_view(sc);
        let m = &*sv.meta;
        if q.distinct
            || sp.dim_mask != 0
            || sv.nchanged > 0
            || sv.need_summary_excl()
            || m.hdr.time_leaf < 0
            || m.dayblocks.len == 0
        {
            return Ok(false);
        }
        let mut c_lo = w.lo;
        let mut c_hi = w.hi;
        let mut all_rows = 0u64;
        let mut have_all = false;
        if !w.ranged || !w.has_lo || w.hi_max {
            let mut all = SiftScopeCubeAccC::default();
            let mut exact = true;
            q.month = SIFT_SCOPE_NO_MONTH;
            if !scope_key_cube(sc, key, &q, &mut all, &mut exact, err)? {
                if !exact {
                    *inexact = true;
                }
                return Ok(exact);
            }
            all_rows = all.row_count;
            have_all = true;
            if !all.has_time {
                scube_free(&mut all);
                return Ok(if !w.ranged { all_rows == 0 } else { true });
            }
            if !w.ranged || !w.has_lo {
                c_lo = if all.time_min >= SAFE_MIN {
                    scope_day_start(scope_day_of(all.time_min))
                } else {
                    all.time_min
                };
            }
            if !w.ranged || w.hi_max {
                c_hi = if all.time_max <= SAFE_MAX {
                    scope_day_end(scope_day_of(all.time_max))
                } else {
                    i64::MAX
                };
            }
            scube_free(&mut all);
        }
        if c_lo < SAFE_MIN || c_hi > SAFE_MAX {
            return Ok(false);
        }
        if c_lo >= c_hi {
            return Ok(true);
        }
        let d_lo = scope_day_of(c_lo);
        let d_hi = scope_day_of(c_hi - 1);
        if i64::from(d_hi) - i64::from(d_lo) > SIFT_SCOPE_DAY_GROUP_MAX {
            return Ok(false);
        }
        if sp.time_type == DATEOID && sp.month_utc {
            if grain == GRAIN_WEEK {
                let mut wk = scope_week_day(d_lo);
                let wk_end = scope_week_day(d_hi);
                while wk <= wk_end {
                    if !date_utc_bucket_safe(GRAIN_WEEK, wk, err)? {
                        *inexact = true;
                        return Ok(false);
                    }
                    wk += 7;
                }
            } else {
                for d in d_lo..=d_hi {
                    if !date_utc_bucket_safe(GRAIN_DAY, d, err)? {
                        *inexact = true;
                        return Ok(false);
                    }
                }
            }
        }
        let key_ord = scope_root_ordinal_checked(sv.meta, root, err)?;
        let months = key_months(sc, root, key, &q, Some(w), inexact, err)?;
        if *inexact {
            return Ok(false);
        }
        let span = ScopeSpanC {
            all: false,
            hi_open: false,
            lo: scope_day_start(d_lo),
            hi: scope_day_end(d_hi),
        };
        let ndays = (d_hi - d_lo + 1) as u32;
        let cfg = (*sv.parts).sc;
        let collect = || -> Result<_, sift_host::SiftError> {
            let mut gone = SinkGuard(CSiftF2sSink::days(&*cfg, d_lo, ndays)?);
            let mut added = SinkGuard(CSiftF2sSink::days(&*cfg, d_lo, ndays)?);
            let span = to_f2b_span(span);
            let ok = !sv.any_dirty()
                || crate::scope::store::over::dv::sift_rs_f2b_gone_sink(
                    sv.parts,
                    key,
                    span,
                    &mut gone.0,
                )? != SIFT_GONE_ABORT as i32;
            if ok && sv.has_added_cube() {
                crate::scope::store::over::core::sift_rs_f2b_rowset_sink(
                    sv.parts,
                    sv.added.cast_mut(),
                    key,
                    span,
                    &mut added.0,
                )?;
            }
            Ok((gone, added, ok))
        };
        let (mut gone, mut added, mut ok) =
            collect().map_err(|e| crate::guard::write_error(err, &e))?;
        let group_emit = grain == GRAIN_WEEK || sp.month_shifted;
        let is_v3_pl = if key_ord != u32::MAX && m.delta_overlay.is_null() {
            let mut pl = false;
            let st = crate::status_of(
                err,
                crate::f2::cube::native_v3_read::query::sift_rs_f2a_v3_key_is_part_local(
                    sv.meta, key_ord, &mut pl,
                ),
            );
            if st != SiftStatus::Ok {
                return Err(st);
            }
            pl
        } else {
            false
        };
        let batched_v3 = is_v3_pl && ndays <= 1096;
        let slot_stride = if batched_v3 { ndays as usize } else { 31usize };
        let mut day: Vec<SiftScopeCubeAccC> = vec![FromZeros::new_zeroed(); slot_stride * 2];
        let mut has: Vec<bool> = vec![false; slot_stride * 2];
        let mut pend_acc = SiftScopeCubeAccC::default();
        let mut has_pend = false;
        let mut pend_datum: Datum = 0;
        let mut pend_bucket = 0i32;
        let mut in_days = 0u64;
        let mut ret_st = SiftStatus::Ok;
        if batched_v3 && ok && !months.is_empty() {
            let mut k_ok = false;
            let st = crate::status_of(
                err,
                crate::f2::cube::native_v3_read::query::sift_rs_f2a_v3_days_cubes_need(
                    sv.meta,
                    key_ord,
                    false,
                    d_lo,
                    d_hi,
                    q.has_need,
                    q.need,
                    day.as_mut_ptr(),
                    has.as_mut_ptr(),
                    &mut k_ok,
                ),
            );
            if st != SiftStatus::Ok {
                ret_st = st;
            } else {
                ok = k_ok;
                if ok && q.unfiltered_excl && m.excl.len > 0 {
                    let mut e_ok = false;
                    let st = crate::status_of(
                        err,
                        crate::f2::cube::native_v3_read::query::sift_rs_f2a_v3_days_cubes_need(
                            sv.meta,
                            key_ord,
                            true,
                            d_lo,
                            d_hi,
                            q.has_need,
                            q.need,
                            day[slot_stride..].as_mut_ptr(),
                            has[slot_stride..].as_mut_ptr(),
                            &mut e_ok,
                        ),
                    );
                    if st != SiftStatus::Ok {
                        ret_st = st;
                    } else {
                        ok = e_ok;
                    }
                }
            }
        }
        'outer: for &mo in &months {
            if ret_st != SiftStatus::Ok || !ok {
                break;
            }
            let lo = scope_day_of(scope_month_first(mo)).max(d_lo);
            let hi = scope_day_of(scope_month_end(mo) - 1).min(d_hi);
            if let Err(s) = check_interrupts(err) {
                ret_st = s;
                break;
            }
            if !batched_v3 && lo <= hi && key_ord != u32::MAX {
                let mut k_ok = false;
                let st = if is_v3_pl {
                    crate::status_of(
                        err,
                        crate::f2::cube::native_v3_read::query::sift_rs_f2a_v3_days_cubes_need(
                            sv.meta,
                            key_ord,
                            false,
                            lo,
                            hi,
                            q.has_need,
                            q.need,
                            day.as_mut_ptr(),
                            has.as_mut_ptr(),
                            &mut k_ok,
                        ),
                    )
                } else {
                    crate::status_of(
                        err,
                        crate::f2::cube::object::sift_rs_f2a_scope_key_days_cubes_stored(
                            sv.meta,
                            key_ord,
                            lo,
                            hi,
                            day.as_mut_ptr(),
                            has.as_mut_ptr(),
                            &mut k_ok,
                        ),
                    )
                };
                if st != SiftStatus::Ok {
                    ret_st = st;
                    break;
                }
                ok = k_ok;
                if ok && q.unfiltered_excl && m.excl.len > 0 {
                    let mut e_ok = false;
                    let st = if is_v3_pl {
                        crate::status_of(
                            err,
                            crate::f2::cube::native_v3_read::query::sift_rs_f2a_v3_days_cubes_need(
                                sv.meta,
                                key_ord,
                                true,
                                lo,
                                hi,
                                q.has_need,
                                q.need,
                                day[slot_stride..].as_mut_ptr(),
                                has[slot_stride..].as_mut_ptr(),
                                &mut e_ok,
                            ),
                        )
                    } else {
                        crate::status_of(
                            err,
                            crate::f2::cube::object_excl::sift_rs_f2a_scope_excl_days_cubes_stored(
                                sv.meta,
                                key_ord,
                                lo,
                                hi,
                                day[slot_stride..].as_mut_ptr(),
                                has[slot_stride..].as_mut_ptr(),
                                &mut e_ok,
                            ),
                        )
                    };
                    if st != SiftStatus::Ok {
                        ret_st = st;
                        break;
                    }
                    ok = e_ok;
                }
            }
            for d in lo..=hi {
                if !ok {
                    break;
                }
                let ds = scope_day_start(d);
                let de = scope_day_end(d);
                let mut acc = SiftScopeCubeAccC::default();
                let mut have = false;
                if w.ranged && (ds < c_lo || de > c_hi) {
                    match scope_window_cube(sc, key, &q, c_lo.max(ds), c_hi.min(de), &mut acc, err)
                    {
                        Ok(h) => {
                            have = h;
                            if have {
                                scube_flatten_leaves(&mut acc);
                            }
                        }
                        Err(s) => {
                            ret_st = s;
                            break 'outer;
                        }
                    }
                } else {
                    let idx = if batched_v3 {
                        (d - d_lo) as usize
                    } else {
                        (d - lo) as usize
                    };
                    for slot_idx in [idx, slot_stride + idx] {
                        if has[slot_idx] {
                            has[slot_idx] = false;
                            if let Err(s) =
                                take_cube(&mut acc, &mut have, &mut day[slot_idx], true, err)
                            {
                                if have {
                                    scube_free(&mut acc);
                                }
                                ret_st = s;
                                break 'outer;
                            }
                        }
                    }
                    let gc =
                        crate::f2::scope::store::over::core::sift_f2s_sink_take(&mut gone.0, d)
                            .cast::<SiftScopeCubeAccC>();
                    let ac =
                        crate::f2::scope::store::over::core::sift_f2s_sink_take(&mut added.0, d)
                            .cast::<SiftScopeCubeAccC>();
                    if !gc.is_null() {
                        let take_res = if have {
                            scube_flatten_leaves(gc);
                            scube_take_out(&mut acc, gc, &q, err)
                        } else {
                            Ok(ok)
                        };
                        scube_free(gc);
                        pg_pfree(gc);
                        match take_res {
                            Ok(tok) => ok = tok,
                            Err(s) => {
                                if !ac.is_null() {
                                    scube_free(ac);
                                    pg_pfree(ac);
                                }
                                scube_free(&mut acc);
                                ret_st = s;
                                break 'outer;
                            }
                        }
                    }
                    if !ac.is_null() {
                        let mut ac_val = *ac;
                        let r = take_cube(&mut acc, &mut have, &mut ac_val, true, err);
                        pg_pfree(ac);
                        if let Err(s) = r {
                            if have {
                                scube_free(&mut acc);
                            }
                            ret_st = s;
                            break 'outer;
                        }
                    }
                }
                if ok && have && acc.row_count > 0 {
                    in_days = in_days.wrapping_add(acc.row_count);
                    if group_emit {
                        let bk = if grain == GRAIN_WEEK {
                            scope_week_day(d)
                        } else {
                            d
                        };
                        match bucket_ok(sp, grain, bk, err) {
                            Err(s) => {
                                scube_free(&mut acc);
                                ret_st = s;
                                break 'outer;
                            }
                            Ok(false) => {
                                *inexact = true;
                                ok = false;
                            }
                            Ok(true) => {
                                let out_datum = if sp.month_shifted {
                                    match bucket_datum(sp, grain, bk, err) {
                                        Ok(v) => v,
                                        Err(s) => {
                                            scube_free(&mut acc);
                                            ret_st = s;
                                            break 'outer;
                                        }
                                    }
                                } else {
                                    0
                                };
                                let same = has_pend
                                    && if sp.month_shifted {
                                        if sp.month_type == DATEOID {
                                            (out_datum as i32) == (pend_datum as i32)
                                        } else {
                                            (out_datum as i64) == (pend_datum as i64)
                                        }
                                    } else {
                                        bk == pend_bucket
                                    };
                                scube_flatten_leaves(&mut acc);
                                if same {
                                    if let Err(s) = scube_merge(&mut pend_acc, &acc, err) {
                                        scube_free(&mut acc);
                                        ret_st = s;
                                        break 'outer;
                                    }
                                } else {
                                    if has_pend {
                                        if let Err(s) = emit(&pend_acc, key, pend_bucket, &mut *err)
                                        {
                                            scube_free(&mut acc);
                                            ret_st = s;
                                            break 'outer;
                                        }
                                        scube_free(&mut pend_acc);
                                    }
                                    pend_acc = acc;
                                    pend_datum = out_datum;
                                    pend_bucket = bk;
                                    has_pend = true;
                                    have = false;
                                }
                            }
                        }
                    } else if let Err(s) = emit(&acc, key, d, &mut *err) {
                        scube_free(&mut acc);
                        ret_st = s;
                        break 'outer;
                    }
                }
                if have {
                    scube_free(&mut acc);
                }
            }
            if !batched_v3 {
                for idx in 0..has.len() {
                    if has[idx] {
                        scube_free(&mut day[idx]);
                        has[idx] = false;
                    }
                }
            }
        }
        for idx in 0..has.len() {
            if has[idx] {
                scube_free(&mut day[idx]);
            }
        }
        if has_pend {
            if ret_st == SiftStatus::Ok && ok {
                if let Err(s) = emit(&pend_acc, key, pend_bucket, &mut *err) {
                    ret_st = s;
                }
            }
            scube_free(&mut pend_acc);
        }
        drop(gone);
        drop(added);
        ret_st.into_result()?;
        if !ok {
            return Ok(false);
        }
        Ok(if !w.ranged && have_all {
            in_days == all_rows
        } else {
            true
        })
    }
}
pub unsafe fn dist_check(
    sc: *mut sift_abi::HostScope,
    sp: &CScopeSpec,
    w: *const ScopeMonthWindowC,
    grain: u32,
    month: i32,
    a: &CSiftAggCall,
    c: &SiftScopeCubeAccC,
    dset1_meas: i32,
    val_out: &mut u64,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let m = a.arg.attno;
        if c.row_count == 0 {
            *val_out = 0;
            return Ok(true);
        }
        if a.fclause == SCOPE_FCLAUSE_DIST_DIM {
            let dict = a.arg.typid == TEXTOID || a.arg.typid == VARCHAROID;
            if m >= i32::from(c.shape.ndims) || c.dim[m as usize].overflow {
                return Ok(false);
            }
            if dict
                && !crate::f2::cube::cube::sift_scube_group(
                    c as *const SiftScopeCubeAccC,
                    m as u32,
                    SIFT_SCOPE_DIM_DICT_UNSEEN,
                )
                .is_null()
            {
                return Ok(false);
            }
            let null_key = if dict {
                SIFT_SCOPE_DIM_DICT_NULL
            } else {
                SIFT_SCOPE_DIM_NULL
            };
            let has_null = !crate::f2::cube::cube::sift_scube_group(
                c as *const SiftScopeCubeAccC,
                m as u32,
                null_key,
            )
            .is_null();
            if has_null && a.arg.typid == INT8OID {
                return Ok(false);
            }
            *val_out = u64::from(c.dim[m as usize].ngroups) - u64::from(has_null);
            return Ok(true);
        }
        if sp.by_member {
            if a.fclause == SCOPE_FCLAUSE_DIST_NOTNULL {
                if (m as u32) >= u32::from(c.shape.nmeas)
                    || ((*c.leaf.add(m as usize)).zflags & SIFT_SLA_SKIP) != 0
                {
                    return Ok(false);
                }
                *val_out = u64::from(c.row_count > (*c.leaf.add(m as usize)).nnull);
                return Ok(true);
            }
            *val_out = 1;
            return Ok(true);
        }
        if a.fclause == 0 {
            if c.shape.ndsets == 0 || (!c.dset[0].is_null() && (*c.dset[0]).overflow) {
                return Ok(false);
            }
            *val_out = u64::from(scube_distinct(c, 0));
            return Ok(true);
        }
        if (m as u32) >= u32::from(c.shape.nmeas)
            || ((*c.leaf.add(m as usize)).zflags & SIFT_SLA_SKIP) != 0
        {
            return Ok(false);
        }
        if c.shape.ndsets >= 2 && m == dset1_meas {
            if !c.dset[1].is_null() && (*c.dset[1]).overflow {
                return Ok(false);
            }
            *val_out = u64::from(scube_distinct(c, 1));
            return Ok(true);
        }
        if (*c.leaf.add(m as usize)).nnull == 0 {
            if c.shape.ndsets == 0 || (!c.dset[0].is_null() && (*c.dset[0]).overflow) {
                return Ok(false);
            }
            *val_out = u64::from(scube_distinct(c, 0));
            return Ok(true);
        }
        if sc.is_null() {
            return Ok(false);
        }
        let sv = scope_view(sc);
        if sv.nchanged > 0 || sv.any_dirty() || !sv.added.is_null() {
            return Ok(false);
        }
        let meta = &*sv.meta;
        if c.shape.ndsets == 0
            || c.dset[0].is_null()
            || (*c.dset[0]).overflow
            || (*c.dset[0]).n > DIST_FALLBACK_MAX_MEMBERS
        {
            return Ok(false);
        }
        let Some(dp) = dist_window_split(sp.by_month, w.as_ref(), grain, month) else {
            return Ok(false);
        };
        if (dp.has_whole
            && ((meta.hdr.flags & SIFT_SMETA_ENTITY_MONTH) == 0 || meta.entity_month.len == 0))
            || (dp.nedges > 0 && !sv.has_members_cubes())
        {
            return Ok(false);
        }
        let mut n = 0u32;
        let ids_p = scube_dset_ids(c, 0, &mut n);
        let ids = crate::guard::opt_slice(ids_p, n as usize);
        let mut cnt = 0u64;
        let mut rem: Vec<i64> = Vec::new();
        for &eid in ids {
            check_interrupts(err)?;
            let mut hit = false;
            if dp.has_whole {
                let mut ec = SiftScopeCubeAccC::default();
                if scope_entity_month_cube(
                    sv.meta,
                    eid,
                    dp.whole_lo,
                    dp.whole_hi,
                    true,
                    sp.excl_col == 0,
                    c.shape,
                    &mut ec,
                    err,
                )? {
                    let lf = &*ec.leaf.add(m as usize);
                    if (lf.zflags & SIFT_SLA_SKIP) != 0 {
                        scube_free(&mut ec);
                        return Ok(false);
                    }
                    if ec.row_count > lf.nnull {
                        cnt += 1;
                        hit = true;
                    }
                    scube_free(&mut ec);
                }
            }
            if !hit && dp.nedges > 0 {
                rem.push(eid);
            }
        }
        if dp.nedges > 0 && !rem.is_empty() {
            let mut cubes: Vec<SiftScopeCubeAccC> =
                vec![FromZeros::new_zeroed(); SIFT_SCOPE_MEMBERS_BATCH];
            let mut has = [false; SIFT_SCOPE_MEMBERS_BATCH];
            for e in 0..(dp.nedges as usize) {
                if rem.is_empty() {
                    break;
                }
                let (mut next_rem, mut from) = (Vec::new(), 0usize);
                while from < rem.len() {
                    let nb = SIFT_SCOPE_MEMBERS_BATCH.min(rem.len() - from);
                    check_interrupts(err)?;
                    has[..nb].fill(false);
                    crate::check_status(f2s_pg_entity_op(
                        sc,
                        EntityOp::KeyCubes,
                        0,
                        nb as u32,
                        dp.edges[e],
                        rem[from..].as_ptr().cast_mut().cast(),
                        cubes.as_mut_ptr().cast(),
                        has.as_mut_ptr().cast(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        err,
                    ))?;
                    let mut ok = true;
                    for k in 0..nb {
                        let mut hit = false;
                        if has[k] {
                            if (m as u32) >= u32::from(cubes[k].shape.nmeas)
                                || ((*cubes[k].leaf.add(m as usize)).zflags & SIFT_SLA_SKIP) != 0
                            {
                                ok = false;
                            } else if cubes[k].row_count > (*cubes[k].leaf.add(m as usize)).nnull {
                                cnt += 1;
                                hit = true;
                            }
                            scube_free(&mut cubes[k]);
                        }
                        if ok && !hit {
                            next_rem.push(rem[from + k]);
                        }
                    }
                    if !ok {
                        return Ok(false);
                    }
                    from += nb;
                }
                rem = next_rem;
            }
        }
        *val_out = cnt;
        Ok(true)
    }
}
