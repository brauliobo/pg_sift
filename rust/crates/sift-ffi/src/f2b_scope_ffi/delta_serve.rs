//! Live Rust FFI implementation replacing `src/col/f2/scope/delta.c` (part 1:
//! `sift_f2_scope_mode`, `sift_f2_scope_key_cube`, `sift_f2_scope_window_cube`,
//! `sift_f2_scope_added_rank`, and shared range helpers).

use core::ffi::c_void;
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_cube::shape::{
    scope_day_end, scope_day_of, scope_day_start, scope_month_end, scope_month_first,
    scope_month_of,
};

use super::delta_range::range_cube_impl;
use super::hot_cache_ffi::CSiftScopeNeedMask;
use super::misc_utils::{sift_scope_xs, xs_on};
use super::over_core::{
    CSiftMeasMask, CSiftScopeNewest, CSiftScopeShape, sift_f2b_hook_scube_free,
};
use super::over_dv::sift_f2b_hook_scube_row_count;
use super::scope_caches::CSiftScopeSpan;
use super::{host_pfree, status_to_err};
use crate::ffi_guard;

const SIFT_SERVE_CLEAN_CUBE: i32 = 0;
const SIFT_SERVE_DELTA_CUBE: i32 = 1;
pub(crate) const SIFT_SCOPE_NO_MONTH: i32 = i32::MIN;
const SIFT_SCOPE_REST_RATIO: i64 = 4;
const RANGE_SAFE_MIN: i64 = -200_000_000_000_000_000;
const RANGE_SAFE_MAX: i64 = 9_000_000_000_000_000_000;

/// Exact C ABI layout of `SiftScopeQueryNeeds` (72 bytes).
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

/// Exact C ABI layout of `SiftScopeDeltaStats` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopeDeltaStats {
    pub dead_total: u64,
    pub granule_scans: u32,
    pub node_descents: u32,
    pub subtracted: u32,
    pub surgical: u32,
    pub aborted: bool,
    pub clean: bool,
    pub pad: [u8; 6],
}

/// Opaque inline buffer holding a `SiftScopeCubeAcc` (664 bytes, 8-byte aligned).
#[repr(C, align(8))]
#[derive(Copy, Clone)]
pub(crate) struct CubeBuf {
    pub bytes: [u8; 664],
}

impl CubeBuf {
    pub(crate) fn zeroed() -> Self {
        Self { bytes: [0; 664] }
    }

    pub(crate) fn as_ptr(&self) -> *const c_void {
        self.bytes.as_ptr() as *const c_void
    }

    pub(crate) fn as_mut_ptr(&mut self) -> *mut c_void {
        self.bytes.as_mut_ptr() as *mut c_void
    }
}

const _: () = assert!(size_of::<CSiftScopeQueryNeeds>() == 72);
const _: () = assert!(size_of::<CSiftScopeDeltaStats>() == 32);

use super::delta_rt::sift_f2b_hook_delta_key_ctx;
use super::delta_rt::sift_f2b_hook_delta_key_cube_changed;
use super::delta_rt::sift_f2b_hook_delta_key_cube_unchanged;
use super::delta_rt::sift_f2b_hook_delta_months_live;
use super::delta_rt::sift_f2b_hook_delta_slice_cube;
pub(crate) use super::query_rt::sift_f2b_hook_delta_added_cube_span;
use super::query_rt::sift_f2b_hook_delta_added_rank_info;
use super::query_rt::sift_f2b_hook_delta_mode_dirty;
use super::query_rt::sift_f2b_hook_delta_shape;
pub(crate) use super::query_rt::sift_f2b_hook_delta_take_out;
pub(crate) use super::query_rt::sift_f2b_hook_scube_flatten_leaves;
pub(crate) use super::query_rt::sift_f2b_hook_scube_merge;
use super::query_rt::sift_f2b_hook_scube_time_info;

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

fn rest_subtracts(sc: *const c_void, q: &CSiftScopeQueryNeeds) -> bool {
    let mut shape = MaybeUninit::<CSiftScopeShape>::zeroed();
    // SAFETY: reads `p->sc->shape`.
    unsafe { sift_f2b_hook_delta_shape(sc, shape.as_mut_ptr()) };
    // SAFETY: initialized.
    let shape = unsafe { shape.assume_init() };
    let meas = if q.has_need {
        CSiftMeasMask {
            w: q.need.meas_mask,
        }
        .or(CSiftMeasMask { w: q.need.map_mask })
    } else {
        CSiftMeasMask::ALL
    };
    !q.minmax && !q.distinct && !shape.float_meas.and(meas).any()
}

pub(crate) fn fold_into(
    dst: *mut c_void,
    have: &mut bool,
    src: &mut CubeBuf,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: flattens source cube leaves.
    unsafe { sift_f2b_hook_scube_flatten_leaves(src.as_mut_ptr()) };
    if !*have {
        // SAFETY: moves `SiftScopeCubeAcc` bytes into `dst`.
        unsafe { ptr::copy_nonoverlapping(src.bytes.as_ptr(), dst as *mut u8, 664) };
        *have = true;
        Ok(())
    } else {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: merges `src` into `dst` and frees `src`.
        let st = unsafe { sift_f2b_hook_scube_merge(dst, src.as_ptr(), &mut eb) };
        // SAFETY: frees `src`.
        unsafe { sift_f2b_hook_scube_free(src.as_mut_ptr()) };
        status_to_err(st, &eb)
    }
}

pub(crate) fn key_cube_impl(
    sc: *mut c_void,
    key: i64,
    q: &CSiftScopeQueryNeeds,
    out: *mut c_void,
    exact_out: &mut bool,
) -> Result<bool, sift_host::SiftError> {
    let mut shape = MaybeUninit::<CSiftScopeShape>::zeroed();
    let mut unfiltered_excl = false;
    let mut changed: *const i64 = ptr::null();
    let mut nchanged = 0u32;
    let mut has_added_cb = false;
    let mut has_root = false;
    let mut root_buf = [0u64; 16];
    crate::guard::host_try(|eb| {
        // SAFETY: gathers key edit context and L2 root.
        unsafe {
            sift_f2b_hook_delta_key_ctx(
                sc,
                key,
                shape.as_mut_ptr(),
                &mut unfiltered_excl,
                &mut changed,
                &mut nchanged,
                &mut has_added_cb,
                &mut has_root,
                root_buf.as_mut_ptr() as *mut c_void,
                eb,
            )
        }
    })?;
    let _ = (shape, has_added_cb);
    let mut qq = *q;
    qq.unfiltered_excl = unfiltered_excl;
    *exact_out = true;
    let mut have = false;
    if nchanged == 0 {
        crate::guard::host_try(|eb| {
            // SAFETY: serves unchanged key cube via live cache/object + added_cube.
            unsafe {
                sift_f2b_hook_delta_key_cube_unchanged(
                    sc,
                    root_buf.as_ptr() as *const c_void,
                    has_root,
                    key,
                    &qq,
                    out,
                    exact_out,
                    &mut have,
                    eb,
                )
            }
        })?;
        return Ok(have);
    }
    crate::guard::host_try(|eb| {
        // SAFETY: classifies changed members, computes overlay cube + added_cube.
        unsafe {
            sift_f2b_hook_delta_key_cube_changed(
                sc,
                root_buf.as_ptr() as *const c_void,
                has_root,
                key,
                &qq,
                changed,
                nchanged,
                out,
                exact_out,
                &mut have,
                eb,
            )
        }
    })?;
    Ok(have)
}

pub(crate) fn slice_cube_impl(
    sc: *mut c_void,
    key: i64,
    q: &CSiftScopeQueryNeeds,
    lo: i64,
    hi: i64,
    out: *mut c_void,
) -> Result<bool, sift_host::SiftError> {
    let mut has = false;
    crate::guard::host_try(|eb| {
        // SAFETY: slices overlay cube in `[lo, hi)`.
        unsafe { sift_f2b_hook_delta_slice_cube(sc, key, q, lo, hi, out, &mut has, eb) }
    })?;
    Ok(has)
}

fn month_less_rest(
    sc: *mut c_void,
    key: i64,
    mut q: CSiftScopeQueryNeeds,
    lo: i64,
    hi: i64,
    out: *mut c_void,
    served: &mut bool,
) -> Result<bool, sift_host::SiftError> {
    let month = scope_month_of(lo);
    let rest = [(scope_month_first(month), lo), (hi, scope_month_end(month))];
    q.month = month;
    let mut exact = false;
    let mut has = key_cube_impl(sc, key, &q, out, &mut exact)?;
    *served = exact;
    let mut eb = SiftErrBuf::zeroed();
    for &(r0, r1) in &rest {
        if !has {
            break;
        }
        if r0 >= r1 {
            continue;
        }
        let mut c = CubeBuf::zeroed();
        if !slice_cube_impl(sc, key, &q, r0, r1, c.as_mut_ptr())? {
            continue;
        }
        let mut ok = false;
        // SAFETY: subtracts `c` from `out`.
        let st = unsafe { sift_f2b_hook_delta_take_out(out, c.as_ptr(), &q, &mut ok, &mut eb) };
        // SAFETY: frees `c`.
        unsafe { sift_f2b_hook_scube_free(c.as_mut_ptr()) };
        status_to_err(st, &eb)?;
        *served = ok;
        if !ok {
            // SAFETY: frees `out`.
            unsafe { sift_f2b_hook_scube_free(out) };
            return Ok(false);
        }
    }
    if has {
        // SAFETY: checks `out->row_count`.
        if unsafe { sift_f2b_hook_scube_row_count(out) } == 0 {
            // SAFETY: frees empty cube.
            unsafe { sift_f2b_hook_scube_free(out) };
            has = false;
        }
    }
    Ok(has)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn range_bounds(
    sc: *mut c_void,
    key: i64,
    qq: CSiftScopeQueryNeeds,
    has_lo: bool,
    hi_max: bool,
    months: bool,
    lo: &mut i64,
    hi: &mut i64,
    served: &mut bool,
) -> Result<bool, sift_host::SiftError> {
    if !has_lo || hi_max {
        let mut all = CubeBuf::zeroed();
        let aq = CSiftScopeQueryNeeds {
            month: SIFT_SCOPE_NO_MONTH,
            has_need: qq.has_need,
            need: qq.need,
            unfiltered_excl: qq.unfiltered_excl,
            ..CSiftScopeQueryNeeds::default()
        };
        let mut exact = true;
        let has_all = key_cube_impl(sc, key, &aq, all.as_mut_ptr(), &mut exact)?;
        let (mut has_time, mut time_min, mut time_max) = (false, 0i64, 0i64);
        if has_all {
            // SAFETY: reads `all.has_time/time_min/time_max`.
            unsafe {
                sift_f2b_hook_scube_time_info(
                    all.as_ptr(),
                    &mut has_time,
                    &mut time_min,
                    &mut time_max,
                );
            }
        }
        if !has_all || !has_time {
            if has_all {
                // SAFETY: frees `all`.
                unsafe { sift_f2b_hook_scube_free(all.as_mut_ptr()) };
            }
            *served = exact;
            return Ok(false);
        }
        if !has_lo {
            *lo = if time_min < RANGE_SAFE_MIN {
                time_min
            } else if months {
                scope_month_first(scope_month_of(time_min))
            } else {
                scope_day_start(scope_day_of(time_min))
            };
        }
        if hi_max {
            *hi = if time_max > RANGE_SAFE_MAX {
                i64::MAX
            } else if months {
                scope_month_end(scope_month_of(time_max))
            } else {
                scope_day_end(scope_day_of(time_max))
            };
        }
        // SAFETY: frees `all`.
        unsafe { sift_f2b_hook_scube_free(all.as_mut_ptr()) };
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

#[allow(clippy::too_many_arguments)]
pub(crate) fn range_cube_dims(
    sc: *mut c_void,
    key: i64,
    qq: CSiftScopeQueryNeeds,
    has_lo: bool,
    hi_max: bool,
    lo: i64,
    hi: i64,
    out: *mut c_void,
    served: &mut bool,
) -> Result<bool, sift_host::SiftError> {
    let (mut c_lo, mut c_hi) = (lo, hi);
    if !range_bounds(
        sc, key, qq, has_lo, hi_max, true, &mut c_lo, &mut c_hi, served,
    )? {
        return Ok(false);
    }
    let (m_lo, m_hi) = (scope_month_of(c_lo), scope_month_of(c_hi - 1));
    let (mut nchanged, mut nm) = (0u32, 0u32);
    let mut months: *mut i32 = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: fetches live months when `sc->nchanged == 0`.
        unsafe { sift_f2b_hook_delta_months_live(sc, key, &mut nchanged, &mut months, &mut nm, eb) }
    })?;
    if nchanged != 0 {
        if i64::from(m_hi) - i64::from(m_lo) >= 600 {
            *served = false;
            return Ok(false);
        }
        nm = (m_hi - m_lo + 1) as u32;
    }
    let mut have = false;
    for i in 0..nm {
        let mo = if !months.is_null() {
            // SAFETY: `i < nm`.
            unsafe { *months.add(i as usize) }
        } else {
            m_lo + i as i32
        };
        if mo < m_lo || mo > m_hi {
            continue;
        }
        let (ms, me) = (scope_month_first(mo), scope_month_end(mo));
        let mut c = CubeBuf::zeroed();
        let has = if c_lo <= ms && me <= c_hi {
            let mut mq = qq;
            mq.month = mo;
            let mut exact = true;
            let h = match key_cube_impl(sc, key, &mq, c.as_mut_ptr(), &mut exact) {
                Ok(v) => v,
                Err(e) => {
                    if have {
                        // SAFETY: frees partial result.
                        unsafe { sift_f2b_hook_scube_free(out) };
                    }
                    // SAFETY: frees months array.
                    unsafe { host_pfree(months as *mut c_void) };
                    return Err(e);
                }
            };
            if !exact {
                if h {
                    // SAFETY: frees `c`.
                    unsafe { sift_f2b_hook_scube_free(c.as_mut_ptr()) };
                }
                if have {
                    // SAFETY: frees `out`.
                    unsafe { sift_f2b_hook_scube_free(out) };
                }
                // SAFETY: frees `months`.
                unsafe { host_pfree(months as *mut c_void) };
                *served = false;
                return Ok(false);
            }
            h
        } else {
            match window_cube_impl(sc, key, &qq, c_lo.max(ms), c_hi.min(me), c.as_mut_ptr()) {
                Ok(v) => v,
                Err(e) => {
                    if have {
                        // SAFETY: frees partial result.
                        unsafe { sift_f2b_hook_scube_free(out) };
                    }
                    // SAFETY: frees `months`.
                    unsafe { host_pfree(months as *mut c_void) };
                    return Err(e);
                }
            }
        };
        if !has {
            continue;
        }
        if have {
            let r_m = crate::guard::host_try(|eb| {
                // SAFETY: merges `c` into `out`.
                unsafe { sift_f2b_hook_scube_merge(out, c.as_ptr(), eb) }
            });
            // SAFETY: frees `c`.
            unsafe { sift_f2b_hook_scube_free(c.as_mut_ptr()) };
            if let Err(e) = r_m {
                // SAFETY: frees `out` and `months`.
                unsafe {
                    sift_f2b_hook_scube_free(out);
                    host_pfree(months as *mut c_void);
                }
                return Err(e);
            }
        } else {
            // SAFETY: moves `c` into `out`.
            unsafe { ptr::copy_nonoverlapping(c.bytes.as_ptr(), out as *mut u8, 664) };
            have = true;
        }
    }
    // SAFETY: frees `months`.
    unsafe { host_pfree(months as *mut c_void) };
    *served = true;
    if have {
        // SAFETY: checks `out->row_count`.
        if unsafe { sift_f2b_hook_scube_row_count(out) } > 0 {
            return Ok(true);
        }
        // SAFETY: frees empty cube.
        unsafe { sift_f2b_hook_scube_free(out) };
    }
    Ok(false)
}

fn window_cube_impl(
    sc: *mut c_void,
    key: i64,
    q: &CSiftScopeQueryNeeds,
    lo: i64,
    hi: i64,
    out: *mut c_void,
) -> Result<bool, sift_host::SiftError> {
    let month = scope_month_of(lo);
    let end = scope_month_end(month);
    let rest = end - scope_month_first(month) - (hi - lo);
    let (mut served, mut has) = (false, false);
    // SAFETY: clears range_why diagnostic field.
    unsafe { (*sift_scope_xs.as_ptr()).range_why = ptr::null() };
    if flat_need(q) {
        has = range_cube_impl(sc, key, q, true, true, false, lo, hi, out, &mut served)?;
    }
    if !served
        && end < i64::MAX
        && rest.saturating_mul(SIFT_SCOPE_REST_RATIO) <= hi - lo
        && rest_subtracts(sc, q)
    {
        has = month_less_rest(sc, key, *q, lo, hi, out, &mut served)?;
    }
    if !served {
        if xs_on() {
            // SAFETY: updates backend-local execution stats.
            unsafe {
                let xs = sift_scope_xs.as_ptr();
                (*xs).slice_fallbacks += 1;
                if (*xs).slice_why.is_null() {
                    (*xs).slice_why = if !flat_need(q) {
                        c"dims".as_ptr()
                    } else if !(*xs).range_why.is_null() {
                        (*xs).range_why
                    } else if !rest_subtracts(sc, q) {
                        c"minmax_distinct_or_float".as_ptr()
                    } else {
                        c"rest_of_month_too_large".as_ptr()
                    };
                }
            }
        }
        return slice_cube_impl(sc, key, q, lo, hi, out);
    }
    Ok(has)
}

/// Replaces `sift_f2_scope_mode` (`src/col/f2/scope/delta.c`).
///
/// # Safety
/// `sc` must be a valid `SiftF2Scope` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_mode(sc: *const c_void) -> i32 {
    // SAFETY: reads dirty flags (infallible).
    if unsafe { sift_f2b_hook_delta_mode_dirty(sc) } {
        SIFT_SERVE_DELTA_CUBE
    } else {
        SIFT_SERVE_CLEAN_CUBE
    }
}

/// Replaces `sift_f2_scope_key_cube` (`src/col/f2/scope/delta.c`).
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_f2b_scope_key_cube(
    sc: *mut c_void,
    key: i64,
    q: *const CSiftScopeQueryNeeds,
    out: *mut c_void,
    exact: *mut bool,
    has_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `q` is valid.
        let qv = unsafe { &*q };
        let mut ex = true;
        let has = key_cube_impl(sc, key, qv, out, &mut ex)?;
        // SAFETY: writes outputs.
        unsafe {
            *exact = ex;
            *has_out = has;
        }
        Ok(())
    })
}

/// Replaces `sift_f2_scope_window_cube` (`src/col/f2/scope/delta.c`).
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_f2b_scope_window_cube(
    sc: *mut c_void,
    key: i64,
    q: *const CSiftScopeQueryNeeds,
    lo: i64,
    hi: i64,
    out: *mut c_void,
    has_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `q` is valid.
        let qv = unsafe { &*q };
        let has = window_cube_impl(sc, key, qv, lo, hi, out)?;
        // SAFETY: writes output.
        unsafe { *has_out = has };
        Ok(())
    })
}

/// Replaces `sift_f2_scope_added_rank` (`src/col/f2/scope/delta.c`).
///
/// # Safety
/// `sc`, `rank_out`, and `err` must be valid pointers (`last` may be null).
pub unsafe extern "C" fn sift_rs_f2b_scope_added_rank(
    sc: *const c_void,
    key: i64,
    ring: i32,
    missing: i32,
    last: *const CSiftScopeNewest,
    rank_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut has_added = false;
        // SAFETY: checks `p->added != NULL`.
        unsafe { sift_f2b_hook_delta_added_rank_info(sc, &mut has_added) };
        if !has_added {
            // SAFETY: writes output.
            unsafe { *rank_out = false };
            return Ok(());
        }
        let mut cube = CubeBuf::zeroed();
        let mut has_cube = false;
        let all_span = CSiftScopeSpan {
            lo: 0,
            hi: 0,
            all: true,
            hi_open: false,
            pad: [0; 6],
        };
        crate::guard::host_try(|eb| {
            // SAFETY: fetches added cube over `SIFT_SPAN_ALL`.
            unsafe {
                sift_f2b_hook_delta_added_cube_span(
                    sc as *mut c_void,
                    key,
                    all_span,
                    cube.as_mut_ptr(),
                    &mut has_cube,
                    eb,
                )
            }
        })?;
        if !has_cube {
            // SAFETY: writes output.
            unsafe { *rank_out = false };
            return Ok(());
        }
        let (mut has_time, mut time_min, mut time_max) = (false, 0i64, 0i64);
        // SAFETY: reads `cube.has_time/time_max` and frees cube.
        unsafe {
            sift_f2b_hook_scube_time_info(
                cube.as_ptr(),
                &mut has_time,
                &mut time_min,
                &mut time_max,
            );
            sift_f2b_hook_scube_free(cube.as_mut_ptr());
        }
        let last_time = if last.is_null() {
            0
        } else {
            // SAFETY: `last` is non-null.
            unsafe { (*last).time }
        };
        let rank =
            ring != 0 || missing > 0 || last.is_null() || (has_time && time_max >= last_time);
        // SAFETY: writes output.
        unsafe { *rank_out = rank };
        Ok(())
    })
}
