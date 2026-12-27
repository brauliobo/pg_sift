//! Complete Rust migration of `key_months`, `read_non_month_grain`, and
//! `read_month_rollup` (day/week & member readers live in `time_days.rs` and `member_read.rs`).

use core::ptr;

use sift_abi::pg::DATEOID;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::exec::{GRAIN_QUARTER, GRAIN_YEAR, quarter_end, quarter_of_month};
use sift_f2_agg::scope::exec_ext::{ScopeSpanC, month_is_whole, sort_dedup_i32};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::{
    SIFT_SCOPE_NO_MONTH, scope_month_end, scope_month_first, scope_month_of, scope_year_end,
    scope_year_of,
};

use crate::f2::cube::abi::{SiftScopeL2RootC, SiftScopeNeedMaskC};
use crate::f2::scope::common::check_interrupts;
use crate::f2::scope::store::delta::serve::CSiftScopeQueryNeeds;
use crate::shared::CScopeSpec;
use crate::shared::SiftMeasMaskC;
use crate::shared::SiftScopeCubeAccC;

use super::abi::{SIFT_SCOPE_MEMBERS_BATCH, flat_need};
use super::time_days::read_days_or_weeks;
use super::topk::known_timed;
use crate::scope::exec::run::core::date_utc_bucket_safe;
use crate::scope::exec::run::pg::f2s_pg_entity_op;
use crate::scope::exec::run::pg::scope_key_cube;
use crate::scope::exec::run::pg::scope_months_live_vec;
use crate::scope::exec::run::pg::scope_overlay_classify_checked;
use crate::scope::exec::run::pg::scope_root_ordinal_checked;
use crate::scope::exec::run::pg::scope_view;
use crate::scope::exec::run::pg::scope_window_cube;
use crate::scope::exec::run::pg::scube_flatten_leaves;
use crate::scope::exec::run::pg::scube_free;
use crate::scope::exec::run::pg::scube_merge;

pub use super::member_read::{read_ent_cube, read_member};
pub use super::time_days::dist_check;

#[inline]
const fn scope_ends_by(end: i64, limit: i64) -> bool {
    end < i64::MAX && end <= limit
}

#[inline]
const fn scope_span_months(m0: i32, m1: i32) -> ScopeSpanC {
    ScopeSpanC {
        all: false,
        hi_open: m1 >= scope_month_of(i64::MAX),
        lo: scope_month_first(m0),
        hi: scope_month_end(m1),
    }
}

#[inline]
pub(super) unsafe fn take_cube(
    acc: &mut SiftScopeCubeAccC,
    have: &mut bool,
    c: &mut SiftScopeCubeAccC,
    flatten: bool,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    if flatten {
        unsafe { scube_flatten_leaves(c) };
    }
    if *have {
        let r = unsafe { scube_merge(acc, c, err) };
        unsafe { scube_free(c) };
        r
    } else {
        *acc = *c;
        *have = true;
        Ok(())
    }
}

struct AccGuard {
    acc: SiftScopeCubeAccC,
    have: bool,
}

impl AccGuard {
    fn new() -> Self {
        Self {
            acc: unsafe { core::mem::zeroed() },
            have: false,
        }
    }

    unsafe fn take(
        &mut self,
        c: &mut SiftScopeCubeAccC,
        flatten: bool,
        err: *mut SiftErrBuf,
    ) -> Result<(), SiftStatus> {
        unsafe { take_cube(&mut self.acc, &mut self.have, c, flatten, err) }
    }
}

impl Drop for AccGuard {
    fn drop(&mut self) {
        if self.have {
            unsafe { scube_free(&mut self.acc) };
            self.have = false;
        }
    }
}

// ---- 1. `key_months` ----

pub unsafe fn key_months(
    sc: *mut sift_abi::HostScope,
    root: *const SiftScopeL2RootC,
    key: i64,
    q: &CSiftScopeQueryNeeds,
    w: Option<&ScopeMonthWindowC>,
    inexact: &mut bool,
    err: *mut SiftErrBuf,
) -> Result<Vec<i32>, SiftStatus> {
    let sv = unsafe { scope_view(sc) };
    let mut zero = SiftScopeL2RootC::default();
    zero.scope_key = key;
    let r_ptr = if root.is_null() { &zero } else { root };
    let mut all = unsafe { scope_months_live_vec(sv.meta, r_ptr, sv.entity, err)? };
    if sv.nchanged == 0 {
        return Ok(all);
    }
    let mut ed = unsafe {
        scope_overlay_classify_checked(sv.meta, root, key, sv.entity, sv.changed, sv.nchanged, err)?
    };
    let em_len = unsafe { (*sv.meta).entity_month.len };
    let mut need: Vec<i64> = Vec::new();
    // SAFETY: `ed.own` covers the input range.
    for &eid in unsafe { sift_pg_base::guard::opt_slice(ed.own, ed.nown as usize) } {
        let mut mbuf = [0i32; 512];
        let mut got = 0u32;
        if em_len > 0 {
            // SAFETY: pointer, alignment, and lifetime invariants are upheld by the enclosing checks.
            unsafe {
                let st = crate::f2::cube::ent_month_read::sift_rs_f2a_scope_entity_months(
                    sv.meta,
                    eid,
                    true,
                    q.unfiltered_excl,
                    mbuf.as_mut_ptr(),
                    mbuf.len() as u32,
                    &mut got,
                    err,
                );
                if st != SiftStatus::Ok {
                    crate::f2::cube::overlay::sift_scope_edit_free(&mut ed);
                    return Err(st);
                }
            }
        }
        if got > 0 && (got as usize) <= mbuf.len() {
            all.extend_from_slice(&mbuf[..got as usize]);
        } else {
            need.push(eid);
        }
    }
    unsafe { crate::f2::cube::overlay::sift_scope_edit_free(&mut ed) };
    let mut ok = true;
    if !need.is_empty() && (sv.has_members_cubes() || sv.has_member_cube()) {
        // SAFETY: pointer, alignment, and lifetime invariants are upheld by the enclosing checks.
        unsafe {
            let mut cubes: Vec<SiftScopeCubeAccC> =
                vec![core::mem::zeroed(); SIFT_SCOPE_MEMBERS_BATCH];
            let mut has = [false; SIFT_SCOPE_MEMBERS_BATCH];
            let mut from = 0usize;
            while from < need.len() && ok {
                let nb = SIFT_SCOPE_MEMBERS_BATCH.min(need.len() - from);
                check_interrupts(err)?;
                has[..nb].fill(false);
                if sv.has_members_cubes() {
                    crate::check_status(f2s_pg_entity_op(
                        sc,
                        0,
                        0,
                        nb as u32,
                        ScopeSpanC::ALL,
                        need[from..].as_ptr().cast_mut().cast(),
                        cubes.as_mut_ptr().cast(),
                        has.as_mut_ptr().cast(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        err,
                    ))?;
                } else {
                    for i in 0..nb {
                        let st = f2s_pg_entity_op(
                            sc,
                            1,
                            need[from + i],
                            0,
                            ScopeSpanC::ALL,
                            (&raw mut cubes[i]).cast(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            &mut has[i],
                            err,
                        );
                        if st != SiftStatus::Ok {
                            for c in &mut cubes[..i] {
                                scube_free(c);
                            }
                            return Err(st);
                        }
                    }
                }
                for i in 0..nb {
                    if has[i] {
                        if cubes[i].has_time {
                            let mut m0 = scope_month_of(cubes[i].time_min);
                            let mut m1 = scope_month_of(cubes[i].time_max);
                            if let Some(wr) = w {
                                if wr.ranged {
                                    if wr.has_lo && m0 < wr.first {
                                        m0 = wr.first;
                                    }
                                    if !wr.hi_max && m1 > wr.last {
                                        m1 = wr.last;
                                    }
                                }
                            }
                            if m0 <= m1 {
                                if i64::from(m1) - i64::from(m0) >= 600 {
                                    ok = false;
                                } else {
                                    for m in m0..=m1 {
                                        all.push(m);
                                    }
                                }
                            }
                        }
                        scube_free(&mut cubes[i]);
                    }
                }
                from += nb;
            }
        }
    }
    if !ok {
        *inexact = true;
        return Ok(Vec::new());
    }
    let u = sort_dedup_i32(&mut all);
    all.truncate(u);
    Ok(all)
}

// ---- 2. Non-month grain readers (year, quarter, day, week) ----

#[allow(clippy::too_many_arguments)]
pub unsafe fn read_non_month_grain<F>(
    sc: *mut sift_abi::HostScope,
    sp: &CScopeSpec,
    grain: u32,
    root: *const SiftScopeL2RootC,
    key: i64,
    q: CSiftScopeQueryNeeds,
    w: &ScopeMonthWindowC,
    inexact: &mut bool,
    emit: &mut F,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus>
where
    F: FnMut(&SiftScopeCubeAccC, i64, i32, *mut SiftErrBuf) -> Result<(), SiftStatus>,
{
    if grain == GRAIN_YEAR || grain == GRAIN_QUARTER {
        unsafe { read_month_rollup(sc, sp, root, key, q, w, grain, inexact, emit, err) }
    } else {
        unsafe { read_days_or_weeks(sc, sp, root, key, q, w, grain, inexact, emit, err) }
    }
}

unsafe fn read_year_stored_into(
    meta: *const crate::f2::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    bk: i32,
    need_m: SiftScopeNeedMaskC,
    is_excl: bool,
    flatten: bool,
    acc: &mut AccGuard,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut c = SiftScopeCubeAccC::default();
        let mut got = false;
        crate::check_status(if is_excl {
            crate::f2::cube::object_excl::sift_rs_f2a_scope_excl_year_cube_mask_stored(
                meta, key_ord, bk, need_m, &raw mut c, &mut got, err,
            )
        } else {
            crate::f2::cube::object::sift_rs_f2a_scope_key_year_cube_mask_stored(
                meta, key_ord, bk, need_m, &raw mut c, &mut got, err,
            )
        })?;
        if got {
            acc.take(&mut c, flatten, err)?;
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn read_month_rollup<F>(
    sc: *mut sift_abi::HostScope,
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if w.empty {
            return Ok(true);
        }
        let sv = scope_view(sc);
        let m = &*sv.meta;
        let key_ord = scope_root_ordinal_checked(sv.meta, root, err)?;
        let months = key_months(sc, root, key, &q, Some(w), inexact, err)?;
        if *inexact {
            return Ok(false);
        }
        let mut in_buckets = 0u64;
        let mut i = 0usize;
        let bucket_of = |mo: i32| {
            if grain == GRAIN_YEAR {
                scope_year_of(mo)
            } else {
                quarter_of_month(mo)
            }
        };
        while i < months.len() {
            let bk = bucket_of(months[i]);
            let mut j = i;
            while j < months.len() && bucket_of(months[j]) == bk {
                j += 1;
            }
            let bstart = scope_month_first(if grain == GRAIN_YEAR {
                (bk - 2000) * 12
            } else {
                bk * 3
            });
            let bend = if grain == GRAIN_YEAR {
                scope_year_end(bk)
            } else {
                quarter_end(bk)
            };
            let bk_whole = !w.ranged || (w.lo <= bstart && (w.hi_max || scope_ends_by(bend, w.hi)));
            if w.ranged
                && ((w.has_lo && scope_ends_by(bend, w.lo)) || (!w.hi_max && bstart >= w.hi))
            {
                i = j;
                continue;
            }
            if sp.time_type == DATEOID && sp.month_utc && !date_utc_bucket_safe(grain, bk, err)? {
                *inexact = true;
                return Ok(false);
            }
            let mut acc = AccGuard::new();
            if grain == GRAIN_YEAR
                && bk_whole
                && sp.dim_mask == 0
                && sv.nchanged == 0
                && !sv.any_dirty()
                && !sv.need_summary_excl()
                && m.l2_year.len > 0
                && key_ord != u32::MAX
            {
                let need_m = SiftScopeNeedMaskC {
                    meas_mask: SiftMeasMaskC {
                        w: q.need.meas_mask,
                    },
                    dim_mask: q.need.dim_mask,
                    map_mask: SiftMeasMaskC { w: q.need.map_mask },
                    rollup_mask: q.need.rollup_mask,
                    dset_mask: q.need.dset_mask,
                    distinct: q.distinct,
                    dim_bins: q.dim_bins,
                };

                read_year_stored_into(
                    sv.meta,
                    key_ord,
                    bk,
                    need_m,
                    false,
                    !q.distinct,
                    &mut acc,
                    err,
                )?;

                if q.unfiltered_excl && m.excl.len > 0 {
                    read_year_stored_into(
                        sv.meta,
                        key_ord,
                        bk,
                        need_m,
                        true,
                        !q.distinct,
                        &mut acc,
                        err,
                    )?;
                }
                if sv.has_added_cube() {
                    let mut ac = SiftScopeCubeAccC::default();
                    let mut agot = false;
                    let span = scope_span_months((bk - 2000) * 12, (bk - 2000) * 12 + 11);
                    crate::check_status(f2s_pg_entity_op(
                        sc,
                        2,
                        key,
                        0,
                        span,
                        (&raw mut ac).cast(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        &mut agot,
                        err,
                    ))?;
                    if agot {
                        acc.take(&mut ac, !q.distinct, err)?;
                    }
                }
            } else {
                let flat = flat_need((&raw const q).cast());
                for &mo in &months[i..j] {
                    if w.ranged && (mo < w.first || mo > w.last) {
                        continue;
                    }
                    let mut c = SiftScopeCubeAccC::default();
                    let has = if w.ranged && !month_is_whole(w, mo) {
                        let mend = scope_month_end(mo);
                        if w.hi_max && mend == i64::MAX {
                            *inexact = true;
                            break;
                        }

                        scope_window_cube(
                            sc,
                            key,
                            &q,
                            w.lo.max(scope_month_first(mo)),
                            w.hi.min(mend),
                            &mut c,
                            err,
                        )?
                    } else {
                        let mut mq = q;
                        mq.month = mo;
                        let mut exact = true;
                        let h = scope_key_cube(sc, key, &mq, &mut c, &mut exact, err)?;
                        if !exact {
                            *inexact = true;
                        }
                        h
                    };
                    if has {
                        acc.take(&mut c, flat, err)?;
                    }
                }
            }
            if acc.have && acc.acc.row_count > 0 {
                in_buckets = in_buckets.wrapping_add(acc.acc.row_count);
                emit(&acc.acc, key, bk, err)?;
            }
            drop(acc);
            i = j;
        }
        if *inexact {
            return Ok(false);
        }
        if w.ranged || known_timed(sc, root, key, q.unfiltered_excl, err)? {
            return Ok(true);
        }
        let mut all = SiftScopeCubeAccC::default();
        let mut exact = true;
        q.month = SIFT_SCOPE_NO_MONTH;
        let has = scope_key_cube(sc, key, &q, &mut all, &mut exact, err)?;
        if !exact {
            *inexact = true;
            return Ok(false);
        }
        if !has {
            return Ok(in_buckets == 0);
        }
        let eq = all.row_count == in_buckets;
        scube_free(&mut all);
        Ok(eq)
    }
}
