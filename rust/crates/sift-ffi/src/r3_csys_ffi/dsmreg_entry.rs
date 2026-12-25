//! Direct C-ABI entrypoints for `core/shm/dsmreg.h` via `pg_rs_call`,
//! eliminating `SIFT_RS_CALL` trampolines from `src/host_pg/shm_dsmreg_pg.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use std::ffi::CString;

use crate::r3_core_ffi::core_entry_pg_ops::{
    ERRCODE_CONFIG_LIMIT_EXCEEDED, ERRCODE_OBJECT_NOT_IN_PREREQ, PG_ERROR, SiftCorePgReq,
    core_ereport, core_op,
};
use crate::r3_core_ffi::core_vis_dsm_ops::dsm_host_code_id;
use crate::r3_core_ffi::pg_rs_call;
use crate::r3_csys_ffi::shm_dsmreg::{
    SiftDsmInitFn, sift_dsm_why, sift_rs_dsm_attach, sift_rs_dsm_entry, sift_rs_dsm_find_build,
    sift_rs_dsm_list, sift_rs_dsm_try, sift_rs_dsm_unmap, sift_rs_dsm_why_hint,
};
#[cfg(feature = "testing")]
use crate::r3_csys_ffi::shm_dsmreg::{sift_rs_dsm_test_leak_user, sift_rs_dsm_test_magic};

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dsm_try(
    name: *const c_char,
    size: usize,
    init: SiftDsmInitFn,
) -> *mut c_void {
    let mut p: *mut c_void = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_dsm_try(name, size, init, false, 0, &mut p, eb)
        });
    }
    p
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dsm_join(
    name: *const c_char,
    size: usize,
    init: SiftDsmInitFn,
) -> *mut c_void {
    let p = unsafe { sift_dsm_try(name, size, init) };
    if p.is_null() {
        let why = unsafe { CStr::from_ptr(sift_dsm_why()) }.to_string_lossy();
        let hp = sift_rs_dsm_why_hint();
        let msg = CString::new(format!("sift: {why}")).unwrap_or_default();
        let hint = if !hp.is_null() {
            Some(unsafe { CStr::from_ptr(hp) })
        } else {
            None
        };
        unsafe { core_ereport(PG_ERROR, ERRCODE_CONFIG_LIMIT_EXCEEDED, &msg, hint, None) };
    }
    p
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dsm_list(i: c_int, name: *mut c_char, size: *mut u64) -> bool {
    let mut has_more = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_dsm_list(i, name, size, &mut has_more, eb)
        });
    }
    has_more
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dsm_test_leak_user() {
    if !sift_rs_dsm_test_leak_user() {
        unsafe {
            core_ereport(
                PG_ERROR,
                ERRCODE_OBJECT_NOT_IN_PREREQ,
                c"no shared table to leak a user of",
                Some(c"Call sift._test_dsm_join first."),
                None,
            );
        }
    }
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dsm_test_magic(magic: u32) -> u32 {
    let mut was = 0u32;
    let mut ok = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_dsm_test_magic(magic, &mut was, &mut ok, eb)
        });
    }
    if !ok {
        let why = unsafe { CStr::from_ptr(sift_dsm_why()) }.to_string_lossy();
        let msg = CString::new(format!(
            "sift: the directory of the shared tables cannot be made: {why}"
        ))
        .unwrap_or_default();
        unsafe { core_ereport(PG_ERROR, 0, &msg, None, None) };
    }
    was
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dsm_test_register(
    name: *const c_char,
    size: usize,
    init: SiftDsmInitFn,
) {
    let mut r = SiftCorePgReq::default();
    r.p[0] = name.cast_mut().cast();
    r.u64s[0] = size as u64;
    r.p[1] = (init as *const ()).cast_mut().cast();
    unsafe { core_op(91, &mut r) };
}

/// Direct C-ABI export replacing `sift_dsm_try_warm` (`core/shm/dsmreg.h`).
///
/// # Safety
/// `name` must be a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dsm_try_warm(
    name: *const c_char,
    size: usize,
    init: SiftDsmInitFn,
    area: bool,
) -> *mut c_void {
    let mut p: *mut c_void = ptr::null_mut();
    let mode = if area { 2 } else { 1 };
    // SAFETY: pushes/pops `SiftFfiFrame` and calls `sift_rs_dsm_try`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_dsm_try(name, size, init, false, mode, &mut p, eb)
        });
    }
    p
}

/// Direct C-ABI export replacing `sift_dsm_unmap` (`core/shm/dsmreg.h`).
///
/// # Safety
/// `name` must be a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dsm_unmap(name: *const c_char, size: usize) {
    // SAFETY: pushes/pops `SiftFfiFrame` and calls `sift_rs_dsm_unmap`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| sift_rs_dsm_unmap(name, size, eb));
    }
}

/// Direct C-ABI export replacing `sift_dsm_find_build` (`core/shm/dsmreg.h`).
///
/// # Safety
/// `name` and `build` must be valid NUL-terminated strings; `size` optional.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dsm_find_build(
    name: *const c_char,
    build: *const c_char,
    size: *mut usize,
) -> *mut c_void {
    let mut p: *mut c_void = ptr::null_mut();
    // SAFETY: pushes/pops `SiftFfiFrame` and calls `sift_rs_dsm_find_build`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_dsm_find_build(name, build, size, &mut p, eb)
        });
    }
    p
}

/// Direct C-ABI export replacing `sift_dsm_find` (`core/shm/dsmreg.h`).
///
/// # Safety
/// `name` must be a valid NUL-terminated string; `size` optional.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dsm_find(name: *const c_char, size: *mut usize) -> *mut c_void {
    // SAFETY: `sift_dsm_host_code_id` returns a valid static/test build ID string.
    let build = unsafe { dsm_host_code_id() };
    // SAFETY: forwards validated pointers to `sift_dsm_find_build`.
    unsafe { sift_dsm_find_build(name, build, size) }
}

/// Direct C-ABI export replacing `sift_dsm_attach` (`core/shm/dsmreg.h`).
///
/// # Safety
/// All string pointers and `failed` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dsm_attach(
    name: *const c_char,
    size: usize,
    init: SiftDsmInitFn,
    failed: *mut bool,
    what: *const c_char,
    guc: *const c_char,
    test_fail: bool,
) -> *mut c_void {
    let mut p: *mut c_void = ptr::null_mut();
    // SAFETY: pushes/pops `SiftFfiFrame` and calls `sift_rs_dsm_attach`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_dsm_attach(name, size, init, failed, what, guc, test_fail, &mut p, eb)
        });
    }
    p
}

/// Direct C-ABI export replacing `sift_dsm_entry` (`core/shm/dsmreg.h`).
///
/// # Safety
/// All output pointers must be valid or null per caller contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_dsm_entry(
    i: c_int,
    others_only: bool,
    name: *mut *const c_char,
    build: *mut *const c_char,
    size: *mut u64,
    handle: *mut u32,
    users: *mut u32,
) -> bool {
    let mut ok = false;
    // SAFETY: pushes/pops `SiftFfiFrame` and calls `sift_rs_dsm_entry`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_dsm_entry(
                i,
                others_only,
                name,
                build,
                size,
                handle,
                users,
                &mut ok,
                eb,
            )
        });
    }
    ok
}
