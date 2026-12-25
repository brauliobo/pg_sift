//! Thin FFI shims bridging `src/col/f2/scope/over.c` and `over_delta.c`
//! stateful algorithms to `#![forbid(unsafe_code)]` `sift_f2_scope_store::over_exec`.

use core::ffi::c_void;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::delta_plan::SpanBounds;
use sift_f2_scope_store::over_exec::{
    collect_added_months, compute_live_dv_sig, count_cached_slab_matches,
    filter_added_granule_members, find_member_run, live_granule_rows, overlay_row_cap,
    select_key_runs, slab_bounds_meets_span, slab_meas_null_code, slab_path_tags_exact,
    slab_row_in_span, span_meets_scaled,
};

use super::scope_caches::CSiftScopeSpan;
use super::scope_state_ffi::{alloc_copy_min1, opt_slice};
use crate::ffi_guard;

#[inline]
const fn to_span(s: CSiftScopeSpan) -> SpanBounds {
    SpanBounds {
        lo: s.lo,
        hi: s.hi,
        all: s.all,
        hi_open: s.hi_open,
    }
}

/// Binary-searches member runs for `member`, returning `u32::MAX` when absent.
///
/// # Safety
/// `members` and `run_first` (for `nruns + 1`) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_rowset_run_of(
    members: *const i64,
    nrows: u32,
    run_first: *const u32,
    nruns: u32,
    member: i64,
) -> u32 {
    if nruns == 0 || members.is_null() || run_first.is_null() {
        return u32::MAX;
    }
    // SAFETY: borrows sorted member and run_first arrays.
    let (ms, rf) = unsafe {
        (
            opt_slice(members, nrows as usize),
            slice::from_raw_parts(run_first, (nruns as usize) + 1),
        )
    };
    find_member_run(ms, rf, member).unwrap_or(u32::MAX)
}

/// Selects runs belonging to `key` in safe Rust (`sift_f2s_key_runs`), returning
/// a PG-allocated `uint32 *` array.
///
/// # Safety
/// All non-null slices must be valid for their counts; `owns_cb` must use `SIFT_HOST_TRY`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_key_runs(
    key_val: *const i64,
    key_off: *const u32,
    nkeys: u32,
    key_run: *const u32,
    nkey_run: u32,
    members: *const i64,
    nrows: u32,
    run_first: *const u32,
    nruns: u32,
    pair_changed: *const i64,
    npair_changed: u32,
    key: i64,
    owns_cb: unsafe extern "C" fn(*mut c_void, i64, i64, *mut bool, *mut SiftErrBuf) -> SiftStatus,
    owns_arg: *mut c_void,
    runs_out: *mut *mut u32,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: borrows all CSR and rowset slices.
        let runs = unsafe {
            let kv = opt_slice(key_val, nkeys as usize);
            let ko = if key_off.is_null() || nkeys == 0 {
                &[][..]
            } else {
                slice::from_raw_parts(key_off, (nkeys as usize) + 1)
            };
            let kr = opt_slice(key_run, nkey_run as usize);
            let ms = opt_slice(members, nrows as usize);
            let rf = if run_first.is_null() || nruns == 0 {
                &[][..]
            } else {
                slice::from_raw_parts(run_first, (nruns as usize) + 1)
            };
            let pc = opt_slice(pair_changed, npair_changed as usize);
            select_key_runs(kv, ko, kr, ms, rf, pc, key, |m| {
                let mut owns = false;
                let mut eb = SiftErrBuf::zeroed();
                let st = owns_cb(owns_arg, m, key, &mut owns, &mut eb);
                super::status_to_err(st, &eb)?;
                Ok::<_, sift_host::SiftError>(owns)
            })?
        };
        let buf = alloc_copy_min1(&runs)?;
        // SAFETY: writes outputs.
        unsafe {
            *runs_out = buf;
            *n_out = runs.len() as u32;
        }
        Ok(())
    })
}

/// Extracts and sorts non-null month IDs across `runs` (`sift_f2s_added_months`).
///
/// # Safety
/// All non-null slices must be valid for their counts.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_added_months(
    runs: *const u32,
    nruns_sel: u32,
    run_first: *const u32,
    nruns_total: u32,
    time: *const i64,
    time_null: *const u8,
    nrows: u32,
    months_out: *mut *mut i32,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let months = if time.is_null() || time_null.is_null() || nruns_sel == 0 {
            Vec::new()
        } else {
            // SAFETY: borrows run and time arrays.
            unsafe {
                let rs = opt_slice(runs, nruns_sel as usize);
                let rf = slice::from_raw_parts(run_first, (nruns_total as usize) + 1);
                let ts = opt_slice(time, nrows as usize);
                let tn = opt_slice(time_null, nrows as usize);
                collect_added_months(rs, rf, ts, tn)
            }
        };
        let buf = alloc_copy_min1(&months)?;
        // SAFETY: writes outputs.
        unsafe {
            *months_out = buf;
            *n_out = months.len() as u32;
        }
        Ok(())
    })
}

/// Clamped overlay row budget for `object_rows` (`sift_f2s_overlay_rows`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2b_overlay_rows(object_rows: u64) -> u64 {
    overlay_row_cap(object_rows)
}

/// Writes live row ordinals `0..nrows \ gone` into `live_out`, returning live count.
///
/// # Safety
/// `gone` spans `ngone` sorted u16s; `live_out` has space for `nrows` u16s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_live_granule_rows(
    nrows: u32,
    gone: *const u16,
    ngone: u32,
    live_out: *mut u16,
) -> u32 {
    // SAFETY: borrows `gone` and writes complement into `live_out`.
    unsafe {
        let g = opt_slice(gone, ngone as usize);
        let live = live_granule_rows(nrows, g);
        if !live.is_empty() {
            ptr::copy_nonoverlapping(live.as_ptr(), live_out, live.len());
        }
        live.len() as u32
    }
}

/// Checks whether `span` meets scaled `[time_min, time_max]`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2b_span_meets_scaled(
    span: CSiftScopeSpan,
    time_min: i64,
    time_max: i64,
    unit: i64,
) -> bool {
    span_meets_scaled(to_span(span), time_min, time_max, unit)
}

/// Returns slab measure null/aside byte (`sift_f2s_slab_meas_null`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2b_slab_meas_null(is_null: bool, has_tag: bool, tag: u8) -> u8 {
    slab_meas_null_code(is_null, has_tag.then_some(tag))
}

/// Checks slab path tag exactness across span-matching rows (`slab_path_exact`).
///
/// # Safety
/// Non-null slices must span `nrows` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_slab_path_exact(
    tags: *const u8,
    nrows: u32,
    span: CSiftScopeSpan,
    time_unit: i64,
    time_vals: *const i64,
    time_null: *const bool,
) -> bool {
    if tags.is_null() || nrows == 0 {
        return true;
    }
    // SAFETY: borrows tag and optional time arrays.
    unsafe {
        let n = nrows as usize;
        let ts = slice::from_raw_parts(tags, n);
        let tv = if time_vals.is_null() {
            None
        } else {
            Some(slice::from_raw_parts(time_vals, n))
        };
        let tn = if time_null.is_null() {
            None
        } else {
            Some(slice::from_raw_parts(time_null, n))
        };
        slab_path_tags_exact(ts, to_span(span), time_unit, tv, tn)
    }
}

/// Counts rows in a cached slab that match `span`.
///
/// # Safety
/// When `has_time && nrows > 0`, `time` and `time_null` must span `nrows` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_cached_slab_count(
    nrows: u32,
    span: CSiftScopeSpan,
    has_time: bool,
    time_min: i64,
    time_max: i64,
    time: *const i64,
    time_null: *const u8,
) -> u64 {
    // SAFETY: borrows optional time slices.
    let (ts, tn) = unsafe {
        if has_time && nrows > 0 && !time.is_null() && !time_null.is_null() {
            (
                slice::from_raw_parts(time, nrows as usize),
                slice::from_raw_parts(time_null, nrows as usize),
            )
        } else {
            (&[][..], &[][..])
        }
    };
    count_cached_slab_matches(nrows, to_span(span), has_time, time_min, time_max, ts, tn)
}

/// Flat dirty-part DV stamp tuple for live-cube signature hashing.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct DvSigStampFfi {
    pub part_gen: u64,
    pub dv_gen: u64,
    pub lsn: u64,
    pub count: u64,
    pub pages: u32,
    pub pad: u32,
}

/// Computes deterministic DV signature over `stamps[0..n]`.
///
/// # Safety
/// `stamps` must span `n` elements when `n > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_live_dv_sig(stamps: *const DvSigStampFfi, n: u32) -> u64 {
    // SAFETY: borrows `stamps`.
    let tuples: Vec<(u64, u64, u64, u64, u32)> = unsafe { opt_slice(stamps, n as usize) }
        .iter()
        .map(|s| (s.part_gen, s.dv_gen, s.lsn, s.count, s.pages))
        .collect();
    compute_live_dv_sig(&tuples)
}

/// Checks whether L0 slab bounds meet `span` (`slab_meets_span` in `over.c`).
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn sift_rs_f2b_slab_bounds_meets_span(
    span: CSiftScopeSpan,
    time_leaf: i32,
    time_unit: i64,
    time_col0: i16,
    time_col1: i16,
    l0_flags: u32,
    has_time0_flag: u32,
    has_time1_flag: u32,
    time_min0: i64,
    time_max0: i64,
    time_min1: i64,
    time_max1: i64,
) -> bool {
    slab_bounds_meets_span(
        to_span(span),
        time_leaf,
        time_unit,
        [time_col0, time_col1],
        l0_flags,
        [has_time0_flag, has_time1_flag],
        [time_min0, time_min1],
        [time_max0, time_max1],
    )
}

/// Checks whether one slab row falls within `span` (`slab_row_in_span` in `over.c`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2b_slab_row_in_span(
    span: CSiftScopeSpan,
    has_time_leaf: bool,
    time_isnull: bool,
    raw_time: i64,
    time_unit: i64,
) -> bool {
    slab_row_in_span(
        to_span(span),
        has_time_leaf,
        time_isnull,
        raw_time,
        time_unit,
    )
}

/// Filters decoded granule member rows (`added_part_granule` in `over.c`).
///
/// # Safety
/// Input slices cover `nrows`; `members_out` and `rows_out` cover `nrows`; callback uses `SIFT_HOST_TRY`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_filter_added_granule(
    members: *const i64,
    member_null: *const u8,
    excluded: *const u8,
    live: *const u16,
    nrows: u32,
    filter_keys: bool,
    owns_cb: Option<
        unsafe extern "C" fn(*mut c_void, i64, *mut bool, *mut SiftErrBuf) -> SiftStatus,
    >,
    owns_arg: *mut c_void,
    members_out: *mut i64,
    rows_out: *mut u16,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nr = nrows as usize;
        // SAFETY: slices cover `nr`.
        let (ms, mn, ex, lv) = unsafe {
            (
                opt_slice(members, nr),
                opt_slice(member_null, nr),
                if excluded.is_null() {
                    None
                } else {
                    Some(opt_slice(excluded, nr))
                },
                if live.is_null() {
                    None
                } else {
                    Some(opt_slice(live, nr))
                },
            )
        };
        let (out_m, out_r) = filter_added_granule_members(ms, mn, ex, lv, filter_keys, |m| {
            if let Some(cb) = owns_cb {
                let mut ok = false;
                let mut eb = SiftErrBuf::zeroed();
                // SAFETY: invokes SIFT_HOST_TRY-guarded C callback.
                let st = unsafe { cb(owns_arg, m, &mut ok, &mut eb) };
                super::status_to_err(st, &eb)?;
                Ok::<_, sift_host::SiftError>(ok)
            } else {
                Ok(true)
            }
        })?;
        // SAFETY: output buffers cover `nr >= out_m.len()`.
        unsafe {
            if !out_m.is_empty() {
                ptr::copy_nonoverlapping(out_m.as_ptr(), members_out, out_m.len());
                ptr::copy_nonoverlapping(out_r.as_ptr(), rows_out, out_r.len());
            }
            *n_out = out_m.len() as u32;
        }
        Ok(())
    })
}
