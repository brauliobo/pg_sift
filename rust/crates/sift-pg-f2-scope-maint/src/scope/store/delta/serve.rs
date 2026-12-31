use crate::f2::cube::abi::{SiftScopeCubeAccC, SiftScopeL2RootC};
use crate::f2::cube::cube::{sift_rs_f2a_scube_merge, sift_scube_free};
use crate::f2::cube::dayblock::sift_scube_flatten_leaves;
use crate::f2::cube::delta::sift_rs_f2a_scope_cube_take_out;
pub(crate) use crate::f2::scope::common::SIFT_SCOPE_NO_MONTH;
use crate::scope::store::caches::CSiftScopeSpan;
use crate::scope::store::delta::range::range_cube;
use crate::scope::store::host_pfree;
use crate::scope::store::hot_cache::CSiftScopeNeedMask;
use crate::scope::store::over::core::CSiftMeasMask;
use crate::scope::store::structs::ScopeHandle;
use crate::scope::store::unnamed::{sift_scope_xs, xs_on};
use core::mem::size_of;
use core::ptr;
use sift_f2_cube::shape::{
    scope_day_end, scope_day_of, scope_day_start, scope_month_end, scope_month_first, scope_month_of,
};
use sift_host::SiftError;
const SIFT_SCOPE_REST_RATIO: i64 = 4;
const SPAN_ALL: CSiftScopeSpan = CSiftScopeSpan { lo: 0, hi: 0, all: true, hi_open: false, pad: [0; 6] };
const RANGE_SAFE_MIN: i64 = -200_000_000_000_000_000;
const RANGE_SAFE_MAX: i64 = 9_000_000_000_000_000_000;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopeQueryNeeds {
    pub minmax: bool,
    pub pad0: [u8; 3],
    pub month: i32,
    pub distinct: bool,
    pub dim_bins: bool,
    pub has_need: bool,
    pub pad1: [u8; 5],
    pub need: CSiftScopeNeedMask,
    pub unfiltered_excl: bool,
    pub pad2: [u8; 7],
}
const _: () = assert!(size_of::<CSiftScopeQueryNeeds>() == 72);
use crate::scope::store::delta::rt::{
    sift_f2b_hook_delta_key_ctx, sift_f2b_hook_delta_key_cube_changed, sift_f2b_hook_delta_key_cube_unchanged,
    sift_f2b_hook_delta_months_live, sift_f2b_hook_delta_slice_cube,
};
#[inline]
fn flat_need(q: &CSiftScopeQueryNeeds) -> bool {
    q.has_need && q.need.dim_mask == 0 && !q.distinct
}
#[inline]
pub(crate) fn query_need_mask(q: &CSiftScopeQueryNeeds) -> CSiftScopeNeedMask {
    let mut n = if q.has_need {
        q.need
    } else {
        CSiftScopeNeedMask {
            meas_mask: [u64::MAX, u64::MAX],
            dim_mask: u32::MAX,
            pad0: 0,
            map_mask: [u64::MAX, u64::MAX],
            rollup_mask: u16::MAX,
            dset_mask: u8::MAX,
            distinct: true,
            dim_bins: true,
            pad1: [0; 3],
        }
    };
    if !q.distinct {
        n.distinct = false;
        n.dset_mask = 0;
    } else if n.dset_mask == 0 {
        n.dset_mask = u8::MAX;
    }
    n
}
fn rest_subtracts(sc: &ScopeHandle, q: &CSiftScopeQueryNeeds) -> bool {
    let meas = if q.has_need {
        CSiftMeasMask { w: q.need.meas_mask }.or(CSiftMeasMask { w: q.need.map_mask })
    } else {
        CSiftMeasMask::ALL
    };
    !q.minmax && !q.distinct && !CSiftMeasMask { w: sc.shape().float_meas.w }.and(meas).any()
}
pub(crate) fn fold_into(
    dst: &mut SiftScopeCubeAccC,
    have: &mut bool,
    src: &mut SiftScopeCubeAccC,
) -> Result<(), SiftError> {
    unsafe {
        sift_scube_flatten_leaves(src);
        if !*have {
            *dst = *src;
            *have = true;
            Ok(())
        } else {
            let res = sift_rs_f2a_scube_merge(dst, src, ptr::null());
            sift_scube_free(src);
            res
        }
    }
}
/// Reads the cube of `key`; false when the key has no rows.
pub fn key_cube(
    sc: &ScopeHandle,
    key: i64,
    q: &CSiftScopeQueryNeeds,
    out: &mut SiftScopeCubeAccC,
    exact_out: &mut bool,
) -> Result<bool, SiftError> {
    unsafe {
        let mut root_buf = SiftScopeL2RootC::default();
        let (unfiltered_excl, changed, nchanged, has_root) = {
            let mut __ho_val = (false, ptr::null(), 0u32, false);
            let (unfiltered_excl, changed, nchanged, has_root) = &mut __ho_val;
            (sift_f2b_hook_delta_key_ctx(sc, key, unfiltered_excl, changed, nchanged, has_root, &mut root_buf))
                .map(|()| __ho_val)
        }?;
        let mut qq = *q;
        qq.unfiltered_excl = unfiltered_excl;
        *exact_out = true;
        let mut have = false;
        if nchanged == 0 {
            sift_f2b_hook_delta_key_cube_unchanged(sc, &root_buf, has_root, key, &qq, out, exact_out, &mut have)?;
            return Ok(have);
        }
        sift_f2b_hook_delta_key_cube_changed(
            sc, &root_buf, has_root, key, &qq, changed, nchanged, out, exact_out, &mut have,
        )?;
        Ok(have)
    }
}
pub(crate) fn slice_cube(
    sc: &ScopeHandle,
    key: i64,
    q: &CSiftScopeQueryNeeds,
    lo: i64,
    hi: i64,
    out: &mut SiftScopeCubeAccC,
) -> Result<bool, SiftError> {
    {
        let mut __ho_val = false;
        let output = &mut __ho_val;
        (unsafe { sift_f2b_hook_delta_slice_cube(sc, key, q, lo, hi, out, output) }).map(|()| __ho_val)
    }
}
fn month_less_rest(
    sc: &ScopeHandle,
    key: i64,
    mut q: CSiftScopeQueryNeeds,
    lo: i64,
    hi: i64,
    out: &mut SiftScopeCubeAccC,
    served: &mut bool,
) -> Result<bool, SiftError> {
    unsafe {
        let month = scope_month_of(lo);
        let rest = [(scope_month_first(month), lo), (hi, scope_month_end(month))];
        q.month = month;
        let mut exact = false;
        let mut has = key_cube(sc, key, &q, out, &mut exact)?;
        *served = exact;
        for &(r0, r1) in &rest {
            if !has {
                break;
            }
            if r0 >= r1 {
                continue;
            }
            let mut c = SiftScopeCubeAccC::default();
            if !slice_cube(sc, key, &q, r0, r1, &mut c)? {
                continue;
            }
            let mut ok = false;
            let res = sift_rs_f2a_scope_cube_take_out(out, &c, (&raw const q).cast(), &mut ok);
            sift_scube_free(&mut c);
            res?;
            *served = ok;
            if !ok {
                sift_scube_free(out);
                return Ok(false);
            }
        }
        if has {
            if out.row_count == 0 {
                sift_scube_free(out);
                has = false;
            }
        }
        Ok(has)
    }
}
pub(crate) fn range_bounds(
    sc: &ScopeHandle,
    key: i64,
    qq: CSiftScopeQueryNeeds,
    has_lo: bool,
    hi_max: bool,
    months: bool,
    lo: &mut i64,
    hi: &mut i64,
    served: &mut bool,
) -> Result<bool, SiftError> {
    unsafe {
        if !has_lo || hi_max {
            let mut all = SiftScopeCubeAccC::default();
            let aq = CSiftScopeQueryNeeds {
                month: SIFT_SCOPE_NO_MONTH,
                has_need: qq.has_need,
                need: qq.need,
                unfiltered_excl: qq.unfiltered_excl,
                ..CSiftScopeQueryNeeds::default()
            };
            let mut exact = true;
            let has_all = key_cube(sc, key, &aq, &mut all, &mut exact)?;
            if !has_all || !all.has_time {
                if has_all {
                    sift_scube_free(&mut all);
                }
                *served = exact;
                return Ok(false);
            }
            if !has_lo {
                let time_min = all.time_min;
                *lo = if time_min < RANGE_SAFE_MIN {
                    time_min
                } else if months {
                    scope_month_first(scope_month_of(time_min))
                } else {
                    scope_day_start(scope_day_of(time_min))
                };
            }
            if hi_max {
                let time_max = all.time_max;
                *hi = if time_max > RANGE_SAFE_MAX {
                    i64::MAX
                } else if months {
                    scope_month_end(scope_month_of(time_max))
                } else {
                    scope_day_end(scope_day_of(time_max))
                };
            }
            sift_scube_free(&mut all);
        }
        if *lo < RANGE_SAFE_MIN || *hi > RANGE_SAFE_MAX {
            *served = false;
            return Ok(false);
        }
        if *lo >= *hi {
            *served = true;
            return Ok(false);
        }
        Ok(true)
    }
}
pub(crate) fn range_cube_dims(
    sc: &ScopeHandle,
    key: i64,
    qq: CSiftScopeQueryNeeds,
    has_lo: bool,
    hi_max: bool,
    lo: i64,
    hi: i64,
    out: &mut SiftScopeCubeAccC,
    served: &mut bool,
) -> Result<bool, SiftError> {
    unsafe {
        let (mut c_lo, mut c_hi) = (lo, hi);
        if !range_bounds(sc, key, qq, has_lo, hi_max, true, &mut c_lo, &mut c_hi, served)? {
            return Ok(false);
        }
        let (m_lo, m_hi) = (scope_month_of(c_lo), scope_month_of(c_hi - 1));
        let (nchanged, mut nm, months) = {
            let mut __ho_val = (0u32, 0u32, ptr::null_mut());
            let (nchanged, nm, months) = &mut __ho_val;
            (sift_f2b_hook_delta_months_live(sc, key, nchanged, months, nm)).map(|()| __ho_val)
        }?;
        if nchanged != 0 {
            if i64::from(m_hi) - i64::from(m_lo) >= 600 {
                *served = false;
                return Ok(false);
            }
            nm = (m_hi - m_lo + 1) as u32;
        }
        let mut have = false;
        for i in 0..nm {
            let mo = if !months.is_null() { *months.add(i as usize) } else { m_lo + i as i32 };
            if mo < m_lo || mo > m_hi {
                continue;
            }
            let (ms, me) = (scope_month_first(mo), scope_month_end(mo));
            let mut c = SiftScopeCubeAccC::default();
            let has = if c_lo <= ms && me <= c_hi {
                let mut mq = qq;
                mq.month = mo;
                let mut exact = true;
                let h = match key_cube(sc, key, &mq, &mut c, &mut exact) {
                    Ok(v) => v,
                    Err(e) => {
                        if have {
                            sift_scube_free(out);
                        }
                        host_pfree(months as *mut u8);
                        return Err(e);
                    }
                };
                if !exact {
                    if h {
                        sift_scube_free(&mut c);
                    }
                    if have {
                        sift_scube_free(out);
                    }
                    host_pfree(months as *mut u8);
                    *served = false;
                    return Ok(false);
                }
                h
            } else {
                match window_cube(sc, key, &qq, c_lo.max(ms), c_hi.min(me), &mut c) {
                    Ok(v) => v,
                    Err(e) => {
                        if have {
                            sift_scube_free(out);
                        }
                        host_pfree(months as *mut u8);
                        return Err(e);
                    }
                }
            };
            if !has {
                continue;
            }
            if have {
                let r_m = sift_rs_f2a_scube_merge(out, &c, ptr::null());
                sift_scube_free(&mut c);
                if let Err(e) = r_m {
                    sift_scube_free(out);
                    host_pfree(months as *mut u8);
                    return Err(e);
                }
            } else {
                *out = c;
                have = true;
            }
        }
        host_pfree(months as *mut u8);
        *served = true;
        if have {
            if out.row_count > 0 {
                return Ok(true);
            }
            sift_scube_free(out);
        }
        Ok(false)
    }
}
/// Reads the rows of `key` in the window `lo..hi`, which lies in one month.
pub fn window_cube(
    sc: &ScopeHandle,
    key: i64,
    q: &CSiftScopeQueryNeeds,
    lo: i64,
    hi: i64,
    out: &mut SiftScopeCubeAccC,
) -> Result<bool, SiftError> {
    unsafe {
        let month = scope_month_of(lo);
        let end = scope_month_end(month);
        let rest = end - scope_month_first(month) - (hi - lo);
        let (mut served, mut has) = (false, false);
        (*sift_scope_xs.as_ptr()).range_why = ptr::null();
        if flat_need(q) {
            has = range_cube(sc, key, q, true, true, false, lo, hi, out, &mut served)?;
        }
        if !served && end < i64::MAX && rest.saturating_mul(SIFT_SCOPE_REST_RATIO) <= hi - lo && rest_subtracts(sc, q) {
            has = month_less_rest(sc, key, *q, lo, hi, out, &mut served)?;
        }
        if !served {
            if xs_on() {
                let xs = &mut *sift_scope_xs.as_ptr();
                xs.slice_fallbacks += 1;
                if xs.slice_why.is_null() {
                    xs.slice_why = if !flat_need(q) {
                        c"dims".as_ptr()
                    } else if !xs.range_why.is_null() {
                        xs.range_why
                    } else if !rest_subtracts(sc, q) {
                        c"minmax_distinct_or_float".as_ptr()
                    } else {
                        c"rest_of_month_too_large".as_ptr()
                    };
                }
            }
            return slice_cube(sc, key, q, lo, hi, out);
        }
        Ok(has)
    }
}
/// Whether an added row of `key` may rank among its newest rows, the last of which has `last_time`.
pub fn added_rank(
    sc: &ScopeHandle,
    key: i64,
    ring: i32,
    missing: i32,
    last_time: Option<i64>,
) -> Result<bool, SiftError> {
    let mut cube = SiftScopeCubeAccC::default();
    if !sc.added_cube(key, SPAN_ALL, &mut cube)? {
        return Ok(false);
    }
    // SAFETY: the read above filled the cube.
    unsafe { sift_scube_free(&mut cube) };
    Ok(ring != 0 || missing > 0 || last_time.is_none_or(|last| cube.has_time && cube.time_max >= last))
}
