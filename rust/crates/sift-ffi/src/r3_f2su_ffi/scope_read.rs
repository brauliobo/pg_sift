//! Live C-ABI FFI cutover for `sift_f2_scope_{read_months,read_merged,open_summary}` (`scope/run_ext.c`).

use core::ffi::c_void;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::exec::{GRAIN_DAY, GRAIN_MONTH};
use sift_f2_agg::scope::r3_exec::plan_scope_open_measures;
use sift_f2_agg::two_scope::ScopeMonthWindowC;

use crate::f2_storage::cube::{SiftMeasMaskC, SiftScopeCubeAccC};
use crate::r3_f2su_ffi::{R3ScopeSpecInfo, check_interrupts, r3_pg_scope_spec_info};

use sift_abi::pg::DATEOID;
const SIFT_SCOPE_NO_MONTH: i32 = i32::MIN;

pub(crate) use crate::r3_f2su_ffi::scope_run::r3_compat::*;

/// Live C-ABI cutover of `sift_f2_scope_read_months`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_scope_read_months(
    sc: *mut c_void,
    sp: *const c_void,
    grain: u32,
    merging: bool,
    root: *const c_void,
    key: i64,
    q: *const c_void,
    w: *const ScopeMonthWindowC,
    add_row: *const c_void,
    add_arg: *mut c_void,
    keys_read: *mut u64,
    inexact: *mut bool,
    fallback: *mut *const core::ffi::c_char,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `w` is valid.
    let win = unsafe { &*w };
    if win.empty {
        // SAFETY: `ok_out` is writable.
        unsafe {
            *ok_out = true;
        }
        return SiftStatus::Ok;
    }
    // SAFETY: `keys_read` is writable.
    unsafe {
        *keys_read = (*keys_read).wrapping_add(1);
    }
    let mut info = R3ScopeSpecInfo::default();
    // SAFETY: `sp` and `sc` are valid.
    unsafe { r3_pg_scope_spec_info(sp, sc, &mut info) };
    if grain != GRAIN_MONTH {
        if grain == GRAIN_DAY && merging && info.month_shifted && info.shift_months != 0 {
            // SAFETY: `ok_out` is writable.
            unsafe {
                *ok_out = false;
            }
            return SiftStatus::Ok;
        }
        // SAFETY: delegates to year/quarter/week/day reader under `SIFT_HOST_TRY`.
        return unsafe {
            r3_pg_scope_read_non_month_grain(
                sc, sp, grain, root, key, q, w, add_row, add_arg, inexact, ok_out, err,
            )
        };
    }

    let mut months_ptr: *mut i32 = ptr::null_mut();
    let mut nm: u32 = 0;
    // SAFETY: fetches key months under `SIFT_HOST_TRY`.
    crate::try_status!(unsafe {
        r3_pg_scope_key_months(sc, root, key, q, w, &mut months_ptr, &mut nm, inexact, err)
    });
    // SAFETY: `inexact` is valid.
    if unsafe { *inexact } {
        if !months_ptr.is_null() {
            // SAFETY: frees PG-allocated `months_ptr`.
            unsafe { r3_pg_scope_pfree(months_ptr.cast::<c_void>()) };
        }
        // SAFETY: `ok_out` is writable.
        unsafe {
            *ok_out = false;
        }
        return SiftStatus::Ok;
    }
    let months = if nm > 0 && !months_ptr.is_null() {
        // SAFETY: `months_ptr` holds `nm` valid `i32`s.
        unsafe { slice::from_raw_parts(months_ptr, nm as usize) }
    } else {
        &[]
    };
    let mut in_months = 0u64;
    for &mo in months {
        if let Err(st) = check_interrupts(err) {
            if !months_ptr.is_null() {
                // SAFETY: frees `months_ptr`.
                unsafe { r3_pg_scope_pfree(months_ptr.cast::<c_void>()) };
            }
            return st;
        }
        if win.ranged && (mo < win.first || mo > win.last) {
            continue;
        }
        if info.time_type == DATEOID && info.month_utc {
            // SAFETY: pure date UTC bucket safety check.
            if !unsafe { r3_pg_scope_date_utc_safe(GRAIN_MONTH, mo) } {
                if !months_ptr.is_null() {
                    // SAFETY: frees `months_ptr`.
                    unsafe { r3_pg_scope_pfree(months_ptr.cast::<c_void>()) };
                }
                // SAFETY: sets static C fallback string & marks inexact.
                unsafe {
                    r3_pg_scope_set_fallback(
                        fallback,
                        c"the months of the summary are those of UTC, not of the session time zone"
                            .as_ptr(),
                    );
                    *inexact = true;
                    *ok_out = false;
                }
                return SiftStatus::Ok;
            }
        }
        // SAFETY: populated by `r3_pg_scope_window_month_cube`.
        let mut cube: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
        let mut got = false;
        // SAFETY: reads window month cube under `SIFT_HOST_TRY`.
        let st = unsafe {
            r3_pg_scope_window_month_cube(sc, key, q, w, mo, &mut cube, inexact, &mut got, err)
        };
        if st != SiftStatus::Ok {
            if !months_ptr.is_null() {
                // SAFETY: frees `months_ptr`.
                unsafe { r3_pg_scope_pfree(months_ptr.cast::<c_void>()) };
            }
            return st;
        }
        if !got {
            continue;
        }
        in_months = in_months.wrapping_add(cube.row_count);
        // SAFETY: invokes `add_row` callback under `SIFT_HOST_TRY`.
        let st = unsafe { r3_pg_scope_add_row_cb(add_row, add_arg, &cube, key, mo, err) };
        // SAFETY: frees cube.
        unsafe { crate::r3_f2su_ffi::scope_merge::r3_pg_merge_scube_free(&mut cube) };
        if st != SiftStatus::Ok {
            if !months_ptr.is_null() {
                // SAFETY: frees `months_ptr`.
                unsafe { r3_pg_scope_pfree(months_ptr.cast::<c_void>()) };
            }
            return st;
        }
    }
    if !months_ptr.is_null() {
        // SAFETY: frees `months_ptr`.
        unsafe { r3_pg_scope_pfree(months_ptr.cast::<c_void>()) };
    }
    if win.ranged {
        // SAFETY: `ok_out` is writable.
        unsafe {
            *ok_out = true;
        }
        return SiftStatus::Ok;
    }
    // SAFETY: populated by `r3_pg_scope_key_cube_all`.
    let mut all: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
    let mut exact = false;
    let mut got = false;
    // SAFETY: reads full-key cube with `SIFT_SCOPE_NO_MONTH` under `SIFT_HOST_TRY`.
    let st = unsafe {
        let _ = SIFT_SCOPE_NO_MONTH;
        r3_pg_scope_key_cube_all(sc, key, q, &mut all, &mut exact, &mut got, err)
    };
    crate::try_status!(st);
    if !got {
        // SAFETY: `inexact` and `ok_out` are writable.
        unsafe {
            *inexact |= !exact;
            *ok_out = in_months == 0;
        }
        return SiftStatus::Ok;
    }
    let eq_cnt = all.row_count == in_months;
    // SAFETY: frees `all` and writes outputs.
    unsafe {
        crate::r3_f2su_ffi::scope_merge::r3_pg_merge_scube_free(&mut all);
        *inexact |= !exact;
        *ok_out = eq_cnt;
    }
    SiftStatus::Ok
}

/// Live C-ABI cutover of `sift_f2_scope_read_merged`.
///
/// # Safety
/// All pointers must be valid (`keys` may be null when scanning all keys).
pub unsafe extern "C" fn sift_rs_scope_read_merged(
    sc: *mut c_void,
    sp: *const c_void,
    keys: *const i64,
    nkeys: u32,
    q: *const c_void,
    w: *const ScopeMonthWindowC,
    add_row: *const c_void,
    add_arg: *mut c_void,
    keys_read: *mut u64,
    merged_keys: *mut i64,
    inexact: *mut bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ak_ptr: *mut i64 = ptr::null_mut();
    let mut na: u32 = 0;
    if keys.is_null() {
        // SAFETY: fetches added keys under `SIFT_HOST_TRY`.
        crate::try_status!(unsafe { r3_pg_scope_added_keys(sc, &mut ak_ptr, &mut na, err) });
    }
    let ak = if na > 0 && !ak_ptr.is_null() {
        // SAFETY: `ak_ptr` holds `na` valid sorted `i64`s.
        unsafe { slice::from_raw_parts(ak_ptr, na as usize) }
    } else {
        &[]
    };
    let key_sl = if !keys.is_null() && nkeys > 0 {
        // SAFETY: `keys` holds `nkeys` valid `i64`s.
        unsafe { slice::from_raw_parts(keys, nkeys as usize) }
    } else {
        &[]
    };
    // SAFETY: `merged_keys` is writable.
    unsafe {
        *merged_keys = 0;
    }
    // SAFETY: `flat_need` is pure read-only check.
    let flat = unsafe { r3_pg_scope_flat_need(q) };
    // SAFETY: initialized when `any` becomes true.
    let mut all: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
    let mut any = false;
    let mut i = 0u32;
    let mut j = 0u32;
    let mut scratch = [0u8; 256];

    while i < nkeys || j < na {
        let mut r_key = 0i64;
        let mut r_found = false;
        if keys.is_null() {
            if i < nkeys {
                crate::try_status!(lookup_root_checked(
                    sc,
                    true,
                    i64::from(i),
                    scratch.as_mut_ptr(),
                    &mut r_key,
                    &mut r_found,
                    any,
                    &mut all,
                    ak_ptr,
                    err,
                ));
            }
        } else {
            crate::try_status!(lookup_root_checked(
                sc,
                false,
                key_sl[i as usize],
                scratch.as_mut_ptr(),
                &mut r_key,
                &mut r_found,
                any,
                &mut all,
                ptr::null_mut(),
                err,
            ));
        }

        let (key, has_root) = if !keys.is_null() {
            let k = key_sl[i as usize];
            i += 1;
            (k, r_found)
        } else if r_found && (j == na || r_key <= ak[j as usize]) {
            i += 1;
            if j < na && ak[j as usize] == r_key {
                j += 1;
            }
            (r_key, true)
        } else {
            let k = ak[j as usize];
            j += 1;
            (k, false)
        };
        // SAFETY: `keys_read` is writable.
        unsafe {
            *keys_read = (*keys_read).wrapping_add(1);
        }
        // SAFETY: populated by `r3_pg_scope_read_cube_cb`.
        let mut c: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
        let mut got = false;
        let root_ptr = if has_root {
            scratch.as_ptr().cast::<c_void>()
        } else {
            ptr::null()
        };
        // SAFETY: reads cube under `SIFT_HOST_TRY`.
        let st = unsafe {
            r3_pg_scope_read_cube_cb(sc, root_ptr, key, q, w, &mut c, inexact, &mut got, err)
        };
        if st != SiftStatus::Ok {
            if any {
                // SAFETY: frees `all`.
                unsafe { crate::r3_f2su_ffi::scope_merge::r3_pg_merge_scube_free(&mut all) };
            }
            if !ak_ptr.is_null() {
                // SAFETY: frees `ak_ptr`.
                unsafe { r3_pg_scope_pfree(ak_ptr.cast::<c_void>()) };
            }
            return st;
        }
        if !got {
            continue;
        }
        if c.row_count > 0 {
            // SAFETY: `merged_keys` is writable.
            unsafe {
                *merged_keys += 1;
            }
        }
        if flat {
            // SAFETY: flattens leaves in-place (non-throwing).
            unsafe { r3_pg_scope_flatten_leaves(&mut c) };
        }
        if any {
            // SAFETY: merges `c` into `all` under `SIFT_HOST_TRY`.
            let st = unsafe {
                crate::r3_f2su_ffi::scope_merge::r3_pg_merge_scube_merge(&mut all, &c, err)
            };
            // SAFETY: frees `c`.
            unsafe { crate::r3_f2su_ffi::scope_merge::r3_pg_merge_scube_free(&mut c) };
            if st != SiftStatus::Ok {
                // SAFETY: frees `all` and `ak_ptr`.
                unsafe {
                    crate::r3_f2su_ffi::scope_merge::r3_pg_merge_scube_free(&mut all);
                    if !ak_ptr.is_null() {
                        r3_pg_scope_pfree(ak_ptr.cast::<c_void>());
                    }
                }
                return st;
            }
        } else {
            all = c;
            any = true;
        }
    }
    if !ak_ptr.is_null() {
        // SAFETY: frees `ak_ptr`.
        unsafe { r3_pg_scope_pfree(ak_ptr.cast::<c_void>()) };
    }
    if any {
        // SAFETY: emits merged cube via `add_row` under `SIFT_HOST_TRY`.
        let st = unsafe { r3_pg_scope_add_row_cb(add_row, add_arg, &all, 0, 0, err) };
        // SAFETY: frees `all`.
        unsafe { crate::r3_f2su_ffi::scope_merge::r3_pg_merge_scube_free(&mut all) };
        crate::try_status!(st);
    } else {
        // SAFETY: `sp` is valid.
        let is_scalar = unsafe { r3_pg_scope_is_scalar(sp) };
        if is_scalar {
            // SAFETY: emits empty scalar cube via `add_row` under `SIFT_HOST_TRY`.
            crate::try_status!(unsafe {
                r3_pg_scope_add_row_cb(add_row, add_arg, r3_pg_scope_scube_none(), 0, 0, err)
            });
        }
    }
    // SAFETY: `inexact` and `ok_out` are valid.
    unsafe {
        *ok_out = !*inexact;
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
fn lookup_root_checked(
    sc: *mut c_void,
    by_ord: bool,
    arg: i64,
    scratch: *mut u8,
    r_key: &mut i64,
    r_found: &mut bool,
    any: bool,
    all: &mut SiftScopeCubeAccC,
    ak_ptr: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: calls `sift_scope_l2_at` / `sift_scope_l2_find` under `SIFT_HOST_TRY`.
    let st = unsafe { r3_pg_scope_root_at_or_find(sc, by_ord, arg, scratch, r_key, r_found, err) };
    if st != SiftStatus::Ok {
        if any {
            // SAFETY: frees `all`.
            unsafe { crate::r3_f2su_ffi::scope_merge::r3_pg_merge_scube_free(all) };
        }
        if !ak_ptr.is_null() {
            // SAFETY: frees `ak_ptr`.
            unsafe { r3_pg_scope_pfree(ak_ptr.cast::<c_void>()) };
        }
    }
    st
}

/// Live C-ABI cutover of `sift_f2_scope_open_summary`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_scope_open_summary(
    rel: *mut c_void,
    sp: *const c_void,
    km: *mut c_void,
    snap: *mut c_void,
    span: *const c_void,
    keys: *const i64,
    nkeys: u32,
    out_sc: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (info, aggs) = crate::r3_f2su_ffi::scope_merge::read_scope_agg_items(sp);
    let nmap = if info.map_each {
        (info.nmap_active.max(1) as usize).min(info.map_slots.len())
    } else {
        0
    };
    let (measures, want_dim_bins) = plan_scope_open_measures(
        info.map_each,
        &info.map_slots[..nmap],
        info.nbin_bands,
        info.bin_band_meas,
        info.has_dim_usage,
        &aggs,
    );
    // SAFETY: pure check on `sp`.
    let need_dist =
        unsafe { r3_pg_scope_has_agg_kind(sp, true) } || info.by_member || info.has_member_lookup;
    // SAFETY: opens summary plan under `SIFT_HOST_TRY`.
    unsafe {
        r3_pg_scope_open_plan(
            rel,
            sp,
            km,
            snap,
            span,
            keys,
            nkeys,
            SiftMeasMaskC::from_wire(measures),
            need_dist,
            want_dim_bins,
            out_sc,
            err,
        )
    }
}
