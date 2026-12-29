use crate::f2::scope::common::{
    SIFT_SCOPE_NO_MONTH, ScopeSpecInfo, check_interrupts, read_spec_info,
};
pub(crate) use crate::f2::scope::exec::run::execution::*;
use crate::shared::SiftScopeCubeAccC;
use core::ffi::c_void;
use core::{ptr, slice};
use sift_abi::SiftStatus;
use sift_abi::pg::DATEOID;
use sift_f2_agg::scope::exec::{GRAIN_DAY, GRAIN_MONTH};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
pub unsafe fn sift_rs_scope_read_months(
    sc: *mut sift_abi::HostScope,
    sp: *const sift_abi::handles::SiftAggSpec,
    grain: u32,
    merging: bool,
    root: *const sift_abi::HostPlannerInfo,
    key: i64,
    q: *const c_void,
    w: *const ScopeMonthWindowC,
    add_row: *const c_void,
    add_arg: *mut sift_abi::PgCustomScanState,
    keys_read: &mut u64,
    inexact: &mut bool,
    fallback: &mut *const core::ffi::c_char,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let win = &*w;
        if win.empty {
            *ok_out = true;
            return SiftStatus::Ok;
        }
        *keys_read = keys_read.wrapping_add(1);
        let mut info = ScopeSpecInfo::default();
        read_spec_info(sp.cast(), sc, &mut info);
        if grain != GRAIN_MONTH {
            if grain == GRAIN_DAY && merging && info.month_shifted && info.shift_months != 0 {
                *ok_out = false;
                return SiftStatus::Ok;
            }
            return crate::status_of(
                err,
                pg_scope_read_non_month_grain(
                    sc,
                    sp.cast(),
                    grain,
                    root,
                    key,
                    q.cast(),
                    &*w,
                    add_row.cast(),
                    add_arg,
                    inexact,
                    ok_out,
                ),
            );
        }
        let mut months_ptr = ptr::null_mut();
        let mut nm: u32 = 0;
        crate::try_status!(crate::status_of(
            err,
            pg_scope_key_months(
                sc,
                root,
                key,
                q.cast(),
                w,
                &mut months_ptr,
                &mut nm,
                inexact
            )
        ));
        if *inexact {
            if !months_ptr.is_null() {
                crate::f2::scope::exec::run::pg::pg_pfree(months_ptr);
            }
            *ok_out = false;
            return SiftStatus::Ok;
        }
        let months = if nm > 0 && !months_ptr.is_null() {
            slice::from_raw_parts(months_ptr, nm as usize)
        } else {
            &[]
        };
        let mut in_months = 0u64;
        for &mo in months {
            if let Err(st) = check_interrupts(err) {
                if !months_ptr.is_null() {
                    crate::f2::scope::exec::run::pg::pg_pfree(months_ptr);
                }
                return st;
            }
            if win.ranged && (mo < win.first || mo > win.last) {
                continue;
            }
            if info.time_type == DATEOID && info.month_utc {
                if !pg_scope_date_utc_safe(GRAIN_MONTH, mo) {
                    if !months_ptr.is_null() {
                        crate::f2::scope::exec::run::pg::pg_pfree(months_ptr);
                    }
                    pg_scope_set_fallback(
                        fallback,
                        c"the months of the summary are those of UTC, not of the session time zone"
                            .as_ptr(),
                    );
                    *inexact = true;
                    *ok_out = false;
                    return SiftStatus::Ok;
                }
            }
            let mut cube = SiftScopeCubeAccC::default();
            let mut got = false;
            let st = crate::status_of(
                err,
                pg_scope_window_month_cube(
                    sc,
                    key,
                    q.cast(),
                    &*w,
                    mo,
                    &mut cube,
                    inexact,
                    &mut got,
                ),
            );
            if st != SiftStatus::Ok {
                if !months_ptr.is_null() {
                    crate::f2::scope::exec::run::pg::pg_pfree(months_ptr);
                }
                return st;
            }
            if !got {
                continue;
            }
            in_months = in_months.wrapping_add(cube.row_count);
            let st = crate::status_of(err, pg_scope_add_row_cb(add_row, add_arg, &cube, key, mo));
            crate::f2::scope::exec::run::pg::scube_free(&mut cube);
            if st != SiftStatus::Ok {
                if !months_ptr.is_null() {
                    crate::f2::scope::exec::run::pg::pg_pfree(months_ptr);
                }
                return st;
            }
        }
        if !months_ptr.is_null() {
            crate::f2::scope::exec::run::pg::pg_pfree(months_ptr);
        }
        if win.ranged {
            *ok_out = true;
            return SiftStatus::Ok;
        }
        let mut all = SiftScopeCubeAccC::default();
        let mut exact = false;
        let mut got = false;
        let st = {
            let _ = SIFT_SCOPE_NO_MONTH;
            crate::status_of(
                err,
                pg_scope_key_cube_all(sc, key, q.cast(), &mut all, &mut exact, &mut got),
            )
        };
        crate::try_status!(st);
        if !got {
            *inexact |= !exact;
            *ok_out = in_months == 0;
            return SiftStatus::Ok;
        }
        let eq_cnt = all.row_count == in_months;
        crate::f2::scope::exec::run::pg::scube_free(&mut all);
        *inexact |= !exact;
        *ok_out = eq_cnt;
        SiftStatus::Ok
    })
}
pub unsafe fn sift_rs_scope_read_merged(
    sc: *mut sift_abi::HostScope,
    sp: *const sift_abi::handles::SiftAggSpec,
    keys: *const i64,
    nkeys: u32,
    q: *const c_void,
    w: &ScopeMonthWindowC,
    add_row: *const c_void,
    add_arg: *mut sift_abi::PgCustomScanState,
    keys_read: &mut u64,
    merged_keys: &mut i64,
    inexact: &mut bool,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let mut ak_ptr = ptr::null_mut();
        let mut na: u32 = 0;
        if keys.is_null() {
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2b_added_keys(sc, &mut ak_ptr, &mut na)
            ));
        }
        let ak = if na > 0 && !ak_ptr.is_null() {
            slice::from_raw_parts(ak_ptr, na as usize)
        } else {
            &[]
        };
        let key_sl = if !keys.is_null() && nkeys > 0 {
            slice::from_raw_parts(keys, nkeys as usize)
        } else {
            &[]
        };
        *merged_keys = 0;
        let flat = flat_need(q.cast());
        let mut all = SiftScopeCubeAccC::default();
        let mut any = false;
        let mut i = 0u32;
        let mut j = 0u32;
        let mut scratch = [0u8; 256];
        while i < nkeys || j < na {
            let mut r_key = 0i64;
            let mut r_found = false;
            if keys.is_null() {
                if i < nkeys {
                    crate::try_status!(crate::status_of(
                        err,
                        lookup_root_checked(
                            sc,
                            true,
                            i64::from(i),
                            scratch.as_mut_ptr(),
                            &mut r_key,
                            &mut r_found,
                            any,
                            &mut all,
                            ak_ptr
                        )
                    ));
                }
            } else {
                crate::try_status!(crate::status_of(
                    err,
                    lookup_root_checked(
                        sc,
                        false,
                        key_sl[i as usize],
                        scratch.as_mut_ptr(),
                        &mut r_key,
                        &mut r_found,
                        any,
                        &mut all,
                        ptr::null_mut()
                    )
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
            *keys_read = keys_read.wrapping_add(1);
            let mut c = SiftScopeCubeAccC::default();
            let mut got = false;
            let root_ptr: *const u8 = if has_root {
                scratch.as_ptr().cast()
            } else {
                ptr::null()
            };
            let st = crate::status_of(
                err,
                pg_scope_read_cube_cb(
                    sc,
                    root_ptr.cast(),
                    key,
                    q.cast(),
                    w,
                    &mut c,
                    inexact,
                    &mut got,
                ),
            );
            if st != SiftStatus::Ok {
                if any {
                    crate::f2::scope::exec::run::pg::scube_free(&mut all);
                }
                if !ak_ptr.is_null() {
                    crate::f2::scope::exec::run::pg::pg_pfree(ak_ptr);
                }
                return st;
            }
            if !got {
                continue;
            }
            if c.row_count > 0 {
                *merged_keys += 1;
            }
            if flat {
                crate::f2::scope::exec::run::pg::scube_flatten_leaves(&mut c);
            }
            if any {
                let st = crate::status_of(
                    err,
                    crate::f2::scope::exec::merge::pg_merge_scube_merge(&mut all, &c),
                );
                crate::f2::scope::exec::run::pg::scube_free(&mut c);
                if st != SiftStatus::Ok {
                    crate::f2::scope::exec::run::pg::scube_free(&mut all);
                    if !ak_ptr.is_null() {
                        crate::f2::scope::exec::run::pg::pg_pfree(ak_ptr);
                    }
                    return st;
                }
            } else {
                all = c;
                any = true;
            }
        }
        if !ak_ptr.is_null() {
            crate::f2::scope::exec::run::pg::pg_pfree(ak_ptr);
        }
        if any {
            let st = crate::status_of(err, pg_scope_add_row_cb(add_row, add_arg, &all, 0, 0));
            crate::f2::scope::exec::run::pg::scube_free(&mut all);
            crate::try_status!(st);
        } else {
            let is_scalar = crate::f2::scope::exec::run::abi::spec_is_scalar(sp.cast());
            if is_scalar {
                crate::try_status!(crate::status_of(
                    err,
                    pg_scope_add_row_cb(add_row, add_arg, scube_none(), 0, 0)
                ));
            }
        }
        *ok_out = !*inexact;
        SiftStatus::Ok
    })
}
fn lookup_root_checked(
    sc: *mut sift_abi::HostScope,
    by_ord: bool,
    arg: i64,
    scratch: *mut u8,
    r_key: &mut i64,
    r_found: &mut bool,
    any: bool,
    all: &mut SiftScopeCubeAccC,
    ak_ptr: *mut i64,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let st = crate::status_of(
            err,
            pg_scope_root_at_or_find(sc, by_ord, arg, scratch, r_key, r_found),
        );
        if st != SiftStatus::Ok {
            if any {
                crate::f2::scope::exec::run::pg::scube_free(all);
            }
            if !ak_ptr.is_null() {
                crate::f2::scope::exec::run::pg::pg_pfree(ak_ptr);
            }
        }
        st
    })
}
