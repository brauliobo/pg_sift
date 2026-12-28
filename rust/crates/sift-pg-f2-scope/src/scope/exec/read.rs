use crate::f2::scope::common::{
    SIFT_SCOPE_NO_MONTH, ScopeSpecInfo, check_interrupts, read_spec_info,
};
pub(crate) use crate::f2::scope::exec::run::execution::*;
use crate::shared::SiftScopeCubeAccC;
use core::ffi::c_void;
use core::{ptr, slice};
use sift_abi::pg::DATEOID;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::exec::{GRAIN_DAY, GRAIN_MONTH};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
#[derive(Debug)]
pub struct SiftRsScopeReadMonthsArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub sc: *mut sift_abi::HostScope,
    pub sp: *const sift_abi::handles::SiftAggSpec,
    pub grain: u32,
    pub merging: bool,
    pub root: *const sift_abi::HostPlannerInfo,
    pub key: i64,
    pub q: *const c_void,
    pub w: *const ScopeMonthWindowC,
    pub add_row: *const c_void,
    pub add_arg: *mut sift_abi::PgCustomScanState,
    pub keys_read: &'a0 mut u64,
    pub inexact: &'a1 mut bool,
    pub fallback: &'a2 mut *const core::ffi::c_char,
    pub ok_out: &'a3 mut bool,
    pub err: &'a4 mut SiftErrBuf,
}
pub unsafe fn sift_rs_scope_read_months(
    SiftRsScopeReadMonthsArgs {
        sc,
        sp,
        grain,
        merging,
        root,
        key,
        q,
        w,
        add_row,
        add_arg,
        keys_read,
        inexact,
        fallback,
        ok_out,
        err,
    }: SiftRsScopeReadMonthsArgs<'_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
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
            return pg_scope_read_non_month_grain(PgScopeReadNonMonthGrainArgs {
                sc,
                sp_p: sp.cast(),
                grain,
                root,
                key,
                q: q.cast(),
                w: &*w,
                _add_row_fn: add_row.cast(),
                add_arg,
                inexact,
                ok_out,
                err,
            });
        }
        let mut months_ptr = ptr::null_mut();
        let mut nm: u32 = 0;
        crate::try_status!(pg_scope_key_months(PgScopeKeyMonthsArgs {
            sc,
            root,
            key,
            q: q.cast(),
            w,
            m_out: &mut months_ptr,
            nm_out: &mut nm,
            inexact,
            err
        }));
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
            let st = pg_scope_window_month_cube(PgScopeWindowMonthCubeArgs {
                sc,
                key,
                q: q.cast(),
                w: &*w,
                mo,
                out: &mut cube,
                inexact,
                got: &mut got,
                err,
            });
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
            let st = pg_scope_add_row_cb(add_row, add_arg, &cube, key, mo, err);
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
            pg_scope_key_cube_all(sc, key, q.cast(), &mut all, &mut exact, &mut got, err)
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
    }
}
#[derive(Debug)]
pub struct SiftRsScopeReadMergedArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub sc: *mut sift_abi::HostScope,
    pub sp: *const sift_abi::handles::SiftAggSpec,
    pub keys: *const i64,
    pub nkeys: u32,
    pub q: *const c_void,
    pub w: &'a0 ScopeMonthWindowC,
    pub add_row: *const c_void,
    pub add_arg: *mut sift_abi::PgCustomScanState,
    pub keys_read: &'a1 mut u64,
    pub merged_keys: &'a2 mut i64,
    pub inexact: &'a3 mut bool,
    pub ok_out: &'a4 mut bool,
    pub err: &'a5 mut SiftErrBuf,
}
pub unsafe fn sift_rs_scope_read_merged(
    SiftRsScopeReadMergedArgs {
        sc,
        sp,
        keys,
        nkeys,
        q,
        w,
        add_row,
        add_arg,
        keys_read,
        merged_keys,
        inexact,
        ok_out,
        err,
    }: SiftRsScopeReadMergedArgs<'_, '_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let mut ak_ptr = ptr::null_mut();
        let mut na: u32 = 0;
        if keys.is_null() {
            crate::try_status!(sift_rs_f2b_added_keys(sc, &mut ak_ptr, &mut na, err));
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
                    crate::try_status!(lookup_root_checked(LookupRootCheckedArgs {
                        sc,
                        by_ord: true,
                        arg: i64::from(i),
                        scratch: scratch.as_mut_ptr(),
                        r_key: &mut r_key,
                        r_found: &mut r_found,
                        any,
                        all: &mut all,
                        ak_ptr,
                        err
                    }));
                }
            } else {
                crate::try_status!(lookup_root_checked(LookupRootCheckedArgs {
                    sc,
                    by_ord: false,
                    arg: key_sl[i as usize],
                    scratch: scratch.as_mut_ptr(),
                    r_key: &mut r_key,
                    r_found: &mut r_found,
                    any,
                    all: &mut all,
                    ak_ptr: ptr::null_mut(),
                    err
                }));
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
            let st = pg_scope_read_cube_cb(PgScopeReadCubeCbArgs {
                sc,
                root: root_ptr.cast(),
                key,
                q: q.cast(),
                w,
                out: &mut c,
                inexact,
                got: &mut got,
                err,
            });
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
                let st = crate::f2::scope::exec::merge::pg_merge_scube_merge(&mut all, &c, err);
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
            let st = pg_scope_add_row_cb(add_row, add_arg, &all, 0, 0, err);
            crate::f2::scope::exec::run::pg::scube_free(&mut all);
            crate::try_status!(st);
        } else {
            let is_scalar = crate::f2::scope::exec::run::abi::spec_is_scalar(sp.cast());
            if is_scalar {
                crate::try_status!(pg_scope_add_row_cb(
                    add_row,
                    add_arg,
                    scube_none(),
                    0,
                    0,
                    err
                ));
            }
        }
        *ok_out = !*inexact;
        SiftStatus::Ok
    }
}
struct LookupRootCheckedArgs<'a0, 'a1, 'a2, 'a3> {
    sc: *mut sift_abi::HostScope,
    by_ord: bool,
    arg: i64,
    scratch: *mut u8,
    r_key: &'a0 mut i64,
    r_found: &'a1 mut bool,
    any: bool,
    all: &'a2 mut SiftScopeCubeAccC,
    ak_ptr: *mut i64,
    err: &'a3 mut SiftErrBuf,
}
fn lookup_root_checked(
    LookupRootCheckedArgs {
        sc,
        by_ord,
        arg,
        scratch,
        r_key,
        r_found,
        any,
        all,
        ak_ptr,
        err,
    }: LookupRootCheckedArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let st = pg_scope_root_at_or_find(sc, by_ord, arg, scratch, r_key, r_found, err);
        if st != SiftStatus::Ok {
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
