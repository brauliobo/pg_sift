//! Day/week grain execution (`read_days_or_weeks`) and COUNT(DISTINCT)
//! member-level fallback (`dist_check`), split from `time_member.rs`.

use core::ffi::c_void;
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

use crate::agg_plan_ffi::scope_abi::CScopeSpec;
use crate::agg1_exec_ffi::abi::CSiftAggCall;
use crate::f2::cube::abi::SiftScopeL2RootC;
use crate::f2::scope::legacy_r3::{Datum, check_interrupts};
use crate::f2::scope::store::delta_serve::CSiftScopeQueryNeeds;
use crate::f2::scope::store::over_core::CSiftF2sSink;
use crate::f2_storage::cube::SiftScopeCubeAccC;

use super::abi::{
    DIST_FALLBACK_MAX_MEMBERS, SCOPE_FCLAUSE_DIST_DIM, SCOPE_FCLAUSE_DIST_NOTNULL, SIFT_GONE_ABORT,
    SIFT_SCOPE_MEMBERS_BATCH, SIFT_SMETA_ENTITY_MONTH, to_f2b_span,
};
use super::core_bridge::{bucket_datum, bucket_ok, date_utc_bucket_safe};
use super::pg_leaf::{
    f2s_pg_entity_op, pg_pfree, scope_entity_month_cube, scope_key_cube,
    scope_root_ordinal_checked, scope_view, scope_window_cube, scube_distinct, scube_dset_ids,
    scube_flatten_leaves, scube_free, scube_merge, scube_take_out,
};
use super::time_member::{key_months, take_cube};

const SIFT_SCOPE_DAY_GROUP_MAX: i64 = 4096;
use crate::f2::scope::common::SIFT_SCOPE_DIM_DICT_NULL;
use crate::f2::scope::common::SIFT_SCOPE_DIM_DICT_UNSEEN;
use crate::f2::scope::common::SIFT_SCOPE_DIM_NULL;

#[inline]
const fn scope_week_day(day: i32) -> i32 {
    let rem = (day + 5).rem_euclid(7);
    day - rem
}

struct SinkGuard {
    sink: CSiftF2sSink,
    active: bool,
}

impl SinkGuard {
    unsafe fn new(
        parts_sc: *const c_void,
        d_lo: i32,
        ndays: u32,
        err: *mut SiftErrBuf,
    ) -> Result<Self, SiftStatus> {
        let mut sink: CSiftF2sSink = unsafe { core::mem::zeroed() };
        let st = unsafe {
            crate::f2::scope::store::over_core::sift_rs_f2b_sink_days(
                parts_sc, d_lo, ndays, &mut sink, err,
            )
        };
        if st != SiftStatus::Ok {
            Err(st)
        } else {
            Ok(Self { sink, active: true })
        }
    }
}

impl Drop for SinkGuard {
    fn drop(&mut self) {
        if self.active {
            let mut eb = SiftErrBuf::uninit_header();
            let _ = unsafe {
                crate::f2::scope::store::over_core::sift_rs_f2b_sink_free(
                    &mut self.sink,
                    eb.as_mut_ptr(),
                )
            };
            self.active = false;
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn read_days_or_weeks<F>(
    sc: *mut c_void,
    sp: &CScopeSpec,
    root: *const SiftScopeL2RootC,
    key: i64,
    mut q: CSiftScopeQueryNeeds,
    w: &ScopeMonthWindowC,
    grain: u32,
    inexact: &mut bool,
    emit: &mut F,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus>
where
    F: FnMut(&SiftScopeCubeAccC, i64, i32, *mut SiftErrBuf) -> Result<(), SiftStatus>,
{
    const SAFE_MIN: i64 = -200_000_000_000_000_000;
    const SAFE_MAX: i64 = 9_000_000_000_000_000_000;
    if w.empty {
        return Ok(true);
    }
    let sv = unsafe { scope_view(sc) };
    let m = unsafe { &*sv.meta };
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
        let mut all: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
        let mut exact = true;
        q.month = SIFT_SCOPE_NO_MONTH;
        if !unsafe { scope_key_cube(sc, key, &q, &mut all, &mut exact, err)? } {
            if !exact {
                *inexact = true;
            }
            return Ok(exact);
        }
        all_rows = all.row_count;
        have_all = true;
        if !all.has_time {
            unsafe { scube_free(&mut all) };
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
        unsafe { scube_free(&mut all) };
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
                if !unsafe { date_utc_bucket_safe(GRAIN_WEEK, wk, err)? } {
                    *inexact = true;
                    return Ok(false);
                }
                wk += 7;
            }
        } else {
            for d in d_lo..=d_hi {
                if !unsafe { date_utc_bucket_safe(GRAIN_DAY, d, err)? } {
                    *inexact = true;
                    return Ok(false);
                }
            }
        }
    }
    let key_ord = unsafe { scope_root_ordinal_checked(sv.meta, root, err)? };
    let months = unsafe { key_months(sc, root, key, &q, Some(w), inexact, err)? };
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
    let parts_sc_ptr = unsafe { *(sv.parts.cast::<*const c_void>().add(3)) };
    let mut gone = unsafe { SinkGuard::new(parts_sc_ptr, d_lo, ndays, err)? };
    let mut added = unsafe { SinkGuard::new(parts_sc_ptr, d_lo, ndays, err)? };
    let mut ok = true;
    if sv.any_dirty() {
        let mut gres = 0i32;
        let st = unsafe {
            crate::f2::scope::store::over_dv::sift_rs_f2b_gone_sink(
                sv.parts,
                key,
                to_f2b_span(span),
                &mut gone.sink,
                &mut gres,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        ok = gres != SIFT_GONE_ABORT;
    }
    if ok && sv.has_added_cube() {
        let st = unsafe {
            crate::f2::scope::store::over_core::sift_rs_f2b_rowset_sink(
                sv.parts,
                sv.added.cast_mut(),
                key,
                to_f2b_span(span),
                &mut added.sink,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return Err(st);
        }
    }
    let group_emit = grain == GRAIN_WEEK || sp.month_shifted;
    let mut day: Vec<SiftScopeCubeAccC> = vec![unsafe { core::mem::zeroed() }; 62];
    let mut has = [false; 62];
    let mut pend_acc: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
    let mut has_pend = false;
    let mut pend_datum: Datum = 0;
    let mut pend_bucket = 0i32;
    let mut in_days = 0u64;
    let mut ret_st = SiftStatus::Ok;

    'outer: for &mo in &months {
        if !ok {
            break;
        }
        let lo = scope_day_of(scope_month_first(mo)).max(d_lo);
        let hi = scope_day_of(scope_month_end(mo) - 1).min(d_hi);
        if let Err(s) = check_interrupts(err) {
            ret_st = s;
            break;
        }
        if lo <= hi && key_ord != u32::MAX {
            let mut k_ok = false;
            let st = unsafe {
                crate::f2::cube::object::sift_rs_f2a_scope_key_days_cubes_stored(
                    sv.meta,
                    key_ord,
                    lo,
                    hi,
                    day.as_mut_ptr().cast(),
                    has.as_mut_ptr(),
                    &mut k_ok,
                    err,
                )
            };
            if st != SiftStatus::Ok {
                ret_st = st;
                break;
            }
            ok = k_ok;
            if ok && q.unfiltered_excl && m.excl.len > 0 {
                let mut e_ok = false;
                let st = unsafe {
                    crate::f2::cube::object_excl::sift_rs_f2a_scope_excl_days_cubes_stored(
                        sv.meta.cast(),
                        key_ord,
                        lo,
                        hi,
                        day[31..].as_mut_ptr().cast(),
                        has[31..].as_mut_ptr(),
                        &mut e_ok,
                        err,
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
            let mut acc: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
            let mut have = false;
            if w.ranged && (ds < c_lo || de > c_hi) {
                match unsafe {
                    scope_window_cube(sc, key, &q, c_lo.max(ds), c_hi.min(de), &mut acc, err)
                } {
                    Ok(h) => {
                        have = h;
                        if have {
                            unsafe { scube_flatten_leaves(&mut acc) };
                        }
                    }
                    Err(s) => {
                        ret_st = s;
                        break 'outer;
                    }
                }
            } else {
                let idx = (d - lo) as usize;
                for slot_idx in [idx, 31 + idx] {
                    if has[slot_idx] {
                        has[slot_idx] = false;
                        if let Err(s) =
                            unsafe { take_cube(&mut acc, &mut have, &mut day[slot_idx], true, err) }
                        {
                            if have {
                                unsafe { scube_free(&mut acc) };
                            }
                            ret_st = s;
                            break 'outer;
                        }
                    }
                }
                let gc = unsafe {
                    crate::f2::scope::store::over_core::sift_f2s_sink_take(&mut gone.sink, d)
                }
                .cast::<SiftScopeCubeAccC>();
                let ac = unsafe {
                    crate::f2::scope::store::over_core::sift_f2s_sink_take(&mut added.sink, d)
                }
                .cast::<SiftScopeCubeAccC>();
                if !gc.is_null() {
                    let take_res = if have {
                        unsafe { scube_flatten_leaves(gc) };
                        unsafe { scube_take_out(&mut acc, gc, &q, err) }
                    } else {
                        Ok(ok)
                    };
                    unsafe {
                        scube_free(gc);
                        pg_pfree(gc.cast());
                    }
                    match take_res {
                        Ok(tok) => ok = tok,
                        Err(s) => {
                            unsafe {
                                if !ac.is_null() {
                                    scube_free(ac);
                                    pg_pfree(ac.cast());
                                }
                                scube_free(&mut acc);
                            }
                            ret_st = s;
                            break 'outer;
                        }
                    }
                }
                if !ac.is_null() {
                    let mut ac_val = unsafe { *ac };
                    let r = unsafe { take_cube(&mut acc, &mut have, &mut ac_val, true, err) };
                    unsafe { pg_pfree(ac.cast()) };
                    if let Err(s) = r {
                        if have {
                            unsafe { scube_free(&mut acc) };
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
                    match unsafe { bucket_ok(sp, grain, bk, err) } {
                        Err(s) => {
                            unsafe { scube_free(&mut acc) };
                            ret_st = s;
                            break 'outer;
                        }
                        Ok(false) => {
                            *inexact = true;
                            ok = false;
                        }
                        Ok(true) => {
                            let out_datum = if sp.month_shifted {
                                match unsafe { bucket_datum(sp, grain, bk, err) } {
                                    Ok(v) => v,
                                    Err(s) => {
                                        unsafe { scube_free(&mut acc) };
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
                            unsafe { scube_flatten_leaves(&mut acc) };
                            if same {
                                if let Err(s) = unsafe { scube_merge(&mut pend_acc, &acc, err) } {
                                    unsafe { scube_free(&mut acc) };
                                    ret_st = s;
                                    break 'outer;
                                }
                            } else {
                                if has_pend {
                                    if let Err(s) = emit(&pend_acc, key, pend_bucket, err) {
                                        unsafe { scube_free(&mut acc) };
                                        ret_st = s;
                                        break 'outer;
                                    }
                                    unsafe { scube_free(&mut pend_acc) };
                                }
                                pend_acc = acc;
                                pend_datum = out_datum;
                                pend_bucket = bk;
                                has_pend = true;
                                have = false;
                            }
                        }
                    }
                } else if let Err(s) = emit(&acc, key, d, err) {
                    unsafe { scube_free(&mut acc) };
                    ret_st = s;
                    break 'outer;
                }
            }
            if have {
                unsafe { scube_free(&mut acc) };
            }
        }
        for idx in 0..62 {
            if has[idx] {
                unsafe { scube_free(&mut day[idx]) };
                has[idx] = false;
            }
        }
    }
    for idx in 0..62 {
        if has[idx] {
            unsafe { scube_free(&mut day[idx]) };
        }
    }
    if has_pend {
        if ret_st == SiftStatus::Ok && ok {
            if let Err(s) = emit(&pend_acc, key, pend_bucket, err) {
                ret_st = s;
            }
        }
        unsafe { scube_free(&mut pend_acc) };
    }
    drop(gone);
    drop(added);
    if ret_st != SiftStatus::Ok {
        return Err(ret_st);
    }
    if !ok {
        return Ok(false);
    }
    Ok(if !w.ranged && have_all {
        in_days == all_rows
    } else {
        true
    })
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn dist_check(
    sc: *mut c_void,
    sp: &CScopeSpec,
    w: *const ScopeMonthWindowC,
    grain: u32,
    month: i32,
    a: &CSiftAggCall,
    c: &SiftScopeCubeAccC,
    dset1_meas: i32,
    val_out: &mut u64,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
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
            && !unsafe {
                crate::f2::cube::cube::sift_scube_group(
                    (c as *const SiftScopeCubeAccC).cast(),
                    m as u32,
                    SIFT_SCOPE_DIM_DICT_UNSEEN,
                )
            }
            .is_null()
        {
            return Ok(false);
        }
        let null_key = if dict {
            SIFT_SCOPE_DIM_DICT_NULL
        } else {
            SIFT_SCOPE_DIM_NULL
        };
        let has_null = !unsafe {
            crate::f2::cube::cube::sift_scube_group(
                (c as *const SiftScopeCubeAccC).cast(),
                m as u32,
                null_key,
            )
        }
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
                || (unsafe { (*c.leaf.add(m as usize)).zflags } & SIFT_SLA_SKIP) != 0
            {
                return Ok(false);
            }
            *val_out = u64::from(c.row_count > unsafe { (*c.leaf.add(m as usize)).nnull });
            return Ok(true);
        }
        *val_out = 1;
        return Ok(true);
    }
    if a.fclause == 0 {
        if c.shape.ndsets == 0 || (!c.dset[0].is_null() && unsafe { (*c.dset[0]).overflow }) {
            return Ok(false);
        }
        *val_out = u64::from(unsafe { scube_distinct(c, 0) });
        return Ok(true);
    }
    if (m as u32) >= u32::from(c.shape.nmeas)
        || (unsafe { (*c.leaf.add(m as usize)).zflags } & SIFT_SLA_SKIP) != 0
    {
        return Ok(false);
    }
    if c.shape.ndsets >= 2 && m == dset1_meas {
        if !c.dset[1].is_null() && unsafe { (*c.dset[1]).overflow } {
            return Ok(false);
        }
        *val_out = u64::from(unsafe { scube_distinct(c, 1) });
        return Ok(true);
    }
    if unsafe { (*c.leaf.add(m as usize)).nnull } == 0 {
        if c.shape.ndsets == 0 || (!c.dset[0].is_null() && unsafe { (*c.dset[0]).overflow }) {
            return Ok(false);
        }
        *val_out = u64::from(unsafe { scube_distinct(c, 0) });
        return Ok(true);
    }
    if sc.is_null() {
        return Ok(false);
    }
    let sv = unsafe { scope_view(sc) };
    if sv.nchanged > 0 || sv.any_dirty() || !sv.added.is_null() {
        return Ok(false);
    }
    let meta = unsafe { &*sv.meta };
    if c.shape.ndsets == 0
        || c.dset[0].is_null()
        || unsafe { (*c.dset[0]).overflow || (*c.dset[0]).n > DIST_FALLBACK_MAX_MEMBERS }
    {
        return Ok(false);
    }
    let Some(dp) = dist_window_split(sp.by_month, unsafe { w.as_ref() }, grain, month) else {
        return Ok(false);
    };
    if (dp.has_whole
        && ((meta.hdr.flags & SIFT_SMETA_ENTITY_MONTH) == 0 || meta.entity_month.len == 0))
        || (dp.nedges > 0 && !sv.has_members_cubes())
    {
        return Ok(false);
    }
    let mut n = 0u32;
    let ids_p = unsafe { scube_dset_ids(c, 0, &mut n) };
    let ids = unsafe { crate::guard::opt_slice(ids_p, n as usize) };
    let mut cnt = 0u64;
    let mut rem: Vec<i64> = Vec::new();
    for &eid in ids {
        check_interrupts(err)?;
        let mut hit = false;
        if dp.has_whole {
            let mut ec: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
            if unsafe {
                scope_entity_month_cube(
                    sv.meta,
                    eid,
                    dp.whole_lo,
                    dp.whole_hi,
                    true,
                    sp.excl_col == 0,
                    c.shape,
                    &mut ec,
                    err,
                )?
            } {
                let lf = unsafe { &*ec.leaf.add(m as usize) };
                if (lf.zflags & SIFT_SLA_SKIP) != 0 {
                    unsafe { scube_free(&mut ec) };
                    return Ok(false);
                }
                if ec.row_count > lf.nnull {
                    cnt += 1;
                    hit = true;
                }
                unsafe { scube_free(&mut ec) };
            }
        }
        if !hit && dp.nedges > 0 {
            rem.push(eid);
        }
    }
    if dp.nedges > 0 && !rem.is_empty() {
        let mut cubes: Vec<SiftScopeCubeAccC> =
            vec![unsafe { core::mem::zeroed() }; SIFT_SCOPE_MEMBERS_BATCH];
        let mut has = [false; SIFT_SCOPE_MEMBERS_BATCH];
        for e in 0..(dp.nedges as usize) {
            if rem.is_empty() {
                break;
            }
            let mut next_rem = Vec::new();
            let mut from = 0usize;
            while from < rem.len() {
                let nb = SIFT_SCOPE_MEMBERS_BATCH.min(rem.len() - from);
                check_interrupts(err)?;
                has[..nb].fill(false);
                let st = unsafe {
                    f2s_pg_entity_op(
                        sc,
                        0,
                        0,
                        nb as u32,
                        dp.edges[e],
                        rem[from..].as_ptr().cast_mut().cast(),
                        cubes.as_mut_ptr().cast(),
                        has.as_mut_ptr().cast(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        err,
                    )
                };
                if st != SiftStatus::Ok {
                    return Err(st);
                }
                let mut ok = true;
                for k in 0..nb {
                    let mut hit = false;
                    if has[k] {
                        if (m as u32) >= u32::from(cubes[k].shape.nmeas)
                            || (unsafe { (*cubes[k].leaf.add(m as usize)).zflags } & SIFT_SLA_SKIP)
                                != 0
                        {
                            ok = false;
                        } else if cubes[k].row_count
                            > unsafe { (*cubes[k].leaf.add(m as usize)).nnull }
                        {
                            cnt += 1;
                            hit = true;
                        }
                        unsafe { scube_free(&mut cubes[k]) };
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
