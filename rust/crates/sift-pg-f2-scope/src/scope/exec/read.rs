use crate::f2::scope::common::{SIFT_SCOPE_NO_MONTH, ScopeSpecInfo, check_interrupts_rs, read_spec_info};
pub(crate) use crate::f2::scope::exec::run::execution::*;
use crate::f2::scope::store::delta::serve::CSiftScopeQueryNeeds;
use crate::scope::store::structs::ScopeHandle;
use crate::shared::SiftScopeCubeAccC;
use core::ffi::c_void;
use core::ptr;
use sift_abi::pg::DATEOID;
use sift_f2_agg::scope::exec::{GRAIN_DAY, GRAIN_MONTH};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
pub unsafe fn sift_rs_scope_read_months(
    sc: &ScopeHandle,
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
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let win = &*w;
        if win.empty {
            return Ok(true);
        }
        *keys_read = keys_read.wrapping_add(1);
        let mut info = ScopeSpecInfo::default();
        read_spec_info(sp.cast(), Some(sc), &mut info);
        if grain != GRAIN_MONTH {
            if grain == GRAIN_DAY && merging && info.month_shifted && info.shift_months != 0 {
                return Ok(false);
            }
            return pg_scope_read_non_month_grain(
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
            );
        }
        let (months_ptr, nm) = pg_scope_key_months(sc, root, key, q.cast(), w, inexact)?;
        if *inexact {
            if !months_ptr.is_null() {
                crate::f2::scope::exec::run::pg::pg_pfree(months_ptr);
            }
            return Ok(false);
        }
        let months = crate::guard::opt_slice(months_ptr, nm as usize);
        let mut in_months = 0u64;
        for &mo in months {
            if let Err(e) = check_interrupts_rs() {
                if !months_ptr.is_null() {
                    crate::f2::scope::exec::run::pg::pg_pfree(months_ptr);
                }
                return Err(e);
            }
            if win.ranged && (mo < win.first || mo > win.last) {
                continue;
            }
            if info.time_type == DATEOID && info.month_utc && !pg_scope_date_utc_safe(GRAIN_MONTH, mo) {
                if !months_ptr.is_null() {
                    crate::f2::scope::exec::run::pg::pg_pfree(months_ptr);
                }
                pg_scope_set_fallback(
                    fallback,
                    c"the months of the summary are those of UTC, not of the session time zone".as_ptr(),
                );
                *inexact = true;
                return Ok(false);
            }
            let mut cube = SiftScopeCubeAccC::default();
            let mut got = false;
            let res = pg_scope_window_month_cube(
                sc,
                key,
                &*q.cast::<CSiftScopeQueryNeeds>(),
                &*w,
                mo,
                &mut cube,
                inexact,
                &mut got,
            );
            if let Err(e) = res {
                if !months_ptr.is_null() {
                    crate::f2::scope::exec::run::pg::pg_pfree(months_ptr);
                }
                return Err(e);
            }
            if !got {
                continue;
            }
            in_months = in_months.wrapping_add(cube.row_count);
            let res = pg_scope_add_row_cb(add_row, add_arg, &cube, key, mo);
            crate::f2::scope::exec::run::pg::scube_free(&mut cube);
            if let Err(e) = res {
                if !months_ptr.is_null() {
                    crate::f2::scope::exec::run::pg::pg_pfree(months_ptr);
                }
                return Err(e);
            }
        }
        if !months_ptr.is_null() {
            crate::f2::scope::exec::run::pg::pg_pfree(months_ptr);
        }
        if win.ranged {
            return Ok(true);
        }
        let mut all = SiftScopeCubeAccC::default();
        let mut exact = false;
        let mut got = false;
        let _ = SIFT_SCOPE_NO_MONTH;
        pg_scope_key_cube_all(sc, key, &*q.cast::<CSiftScopeQueryNeeds>(), &mut all, &mut exact, &mut got)?;
        if !got {
            *inexact |= !exact;
            return Ok(in_months == 0);
        }
        let eq_cnt = all.row_count == in_months;
        crate::f2::scope::exec::run::pg::scube_free(&mut all);
        *inexact |= !exact;
        Ok(eq_cnt)
    }
}
pub unsafe fn sift_rs_scope_read_merged(
    sc: &ScopeHandle,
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
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let mut ak_ptr = ptr::null_mut();
        let mut na: u32 = 0;
        if keys.is_null() {
            sift_rs_f2b_added_keys(sc, &mut ak_ptr, &mut na)?;
        }
        let ak = crate::guard::opt_slice(ak_ptr, na as usize);
        let key_sl = crate::guard::opt_slice(keys, nkeys as usize);
        *merged_keys = 0;
        let flat = flat_need(q.cast());
        let mut all = SiftScopeCubeAccC::default();
        let mut any = false;
        let mut i = 0u32;
        let mut ak_rest = ak;
        let mut scratch = [0u8; 256];
        loop {
            if i >= nkeys && ak_rest.is_empty() {
                break;
            }
            let mut r_key = 0i64;
            let mut r_found = false;
            if keys.is_null() {
                if i < nkeys {
                    lookup_root_checked(
                        sc,
                        true,
                        i64::from(i),
                        scratch.as_mut_ptr(),
                        &mut r_key,
                        &mut r_found,
                        any,
                        &mut all,
                        ak_ptr,
                    )?;
                }
            } else {
                lookup_root_checked(
                    sc,
                    false,
                    key_sl[i as usize],
                    scratch.as_mut_ptr(),
                    &mut r_key,
                    &mut r_found,
                    any,
                    &mut all,
                    ptr::null_mut(),
                )?;
            }
            let (key, has_root) = if !keys.is_null() {
                let k = key_sl[i as usize];
                i += 1;
                (k, r_found)
            } else if r_found && ak_rest.first().is_none_or(|&ak0| r_key <= ak0) {
                i += 1;
                if ak_rest.first() == Some(&r_key) {
                    ak_rest = &ak_rest[1..];
                }
                (r_key, true)
            } else {
                let (&k, tail) = ak_rest.split_first().unwrap_or((&0, &[]));
                ak_rest = tail;
                (k, false)
            };
            *keys_read = keys_read.wrapping_add(1);
            let mut c = SiftScopeCubeAccC::default();
            let mut got = false;
            let root_ptr: *const u8 = if has_root { scratch.as_ptr().cast() } else { ptr::null() };
            let st = pg_scope_read_cube_cb(
                sc,
                root_ptr.cast(),
                key,
                &*q.cast::<CSiftScopeQueryNeeds>(),
                w,
                &mut c,
                inexact,
                &mut got,
            );
            if let Err(e) = st {
                if any {
                    crate::f2::scope::exec::run::pg::scube_free(&mut all);
                }
                if !ak_ptr.is_null() {
                    crate::f2::scope::exec::run::pg::pg_pfree(ak_ptr);
                }
                return Err(e);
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
                let st = crate::f2::scope::exec::merge::pg_merge_scube_merge(&mut all, &c);
                crate::f2::scope::exec::run::pg::scube_free(&mut c);
                if let Err(e) = st {
                    crate::f2::scope::exec::run::pg::scube_free(&mut all);
                    if !ak_ptr.is_null() {
                        crate::f2::scope::exec::run::pg::pg_pfree(ak_ptr);
                    }
                    return Err(e);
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
            let st = pg_scope_add_row_cb(add_row, add_arg, &all, 0, 0);
            crate::f2::scope::exec::run::pg::scube_free(&mut all);
            st?;
        } else {
            let is_scalar = crate::f2::scope::exec::views::SpecView::from_opaque(sp).is_some_and(|v| v.is_scalar());
            if is_scalar {
                pg_scope_add_row_cb(add_row, add_arg, &*scube_none(), 0, 0)?;
            }
        }
        Ok(!*inexact)
    }
}
fn lookup_root_checked(
    sc: &ScopeHandle,
    by_ord: bool,
    arg: i64,
    scratch: *mut u8,
    r_key: &mut i64,
    r_found: &mut bool,
    any: bool,
    all: &mut SiftScopeCubeAccC,
    ak_ptr: *mut i64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let st = pg_scope_root_at_or_find(sc, by_ord, arg, scratch, r_key, r_found);
        if st.is_err() {
            if any {
                crate::f2::scope::exec::run::pg::scube_free(all);
            }
            if !ak_ptr.is_null() {
                crate::f2::scope::exec::run::pg::pg_pfree(ak_ptr);
            }
        }
        st
    }
}
