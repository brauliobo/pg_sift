#[cfg(feature = "testing")]
use crate::crt::entry::ERRCODE_OBJECT_NOT_IN_PREREQ;
use crate::crt::entry::{ERRCODE_CONFIG_LIMIT_EXCEEDED, PG_ERROR, core_ereport};
use crate::crt::vis_dsm::dsm_host_code_id;
use crate::csys::shm_dsmreg::{
    SiftDsmInitFn, dsm_try_impl, sift_dsm_why, sift_rs_dsm_attach, sift_rs_dsm_entry, sift_rs_dsm_find_build,
    sift_rs_dsm_list, sift_rs_dsm_try, sift_rs_dsm_unmap, sift_rs_dsm_why_hint,
};
#[cfg(feature = "testing")]
use crate::csys::shm_dsmreg::{sift_rs_dsm_test_leak_user, sift_rs_dsm_test_magic};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_host::SiftError;
#[cfg(feature = "testing")]
use sift_pg_agg_abi::sys::crt_entry::EntryNamedSegment;
use sift_pg_base::pg::frame::global as pg_global;
use std::ffi::CString;
/// The shared table `name`, or null when the server has no room for it.
///
/// # Safety
/// `init` must make a valid table from `size` zeroed bytes.
pub(crate) unsafe fn dsm_try(name: &CStr, size: usize, init: SiftDsmInitFn) -> Result<*mut u8, SiftError> {
    Ok(dsm_try_impl(name.as_ptr(), size, init, false, 0)?.cast())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dsm_try(name: *const c_char, size: usize, init: SiftDsmInitFn) -> *mut c_void {
    // SAFETY: the caller has no Rust frame that needs its destructors.
    unsafe {
        pg_global::result_out(ptr::null_mut(), |at| {
            *at = dsm_try_impl(name, size, init, false, 0)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_dsm_join(name: *const c_char, size: usize, init: SiftDsmInitFn) -> *mut c_void {
    unsafe {
        let p = sift_dsm_try(name, size, init);
        if p.is_null() {
            let why = sift_pg_base::cstr::cstr_lossy(sift_dsm_why());
            let hp = sift_rs_dsm_why_hint();
            let msg = CString::new(format!("sift: {why}")).unwrap_or_default();
            let hint = if !hp.is_null() { Some(CStr::from_ptr(hp)) } else { None };
            core_ereport(PG_ERROR, ERRCODE_CONFIG_LIMIT_EXCEEDED, &msg, hint, None);
        }
        p
    }
}
pub unsafe fn sift_dsm_list(i: c_int, name: *mut c_char, size: *mut u64) -> bool {
    let mut has_more = false;
    unsafe {
        pg_global::call(|eb| sift_rs_dsm_list(i, name, size, &mut has_more, eb));
    }
    has_more
}
#[cfg(feature = "testing")]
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
pub unsafe extern "C" fn sift_dsm_test_magic(magic: u32) -> u32 {
    unsafe {
        let (mut was, mut ok) = (0u32, false);
        pg_global::call(|eb| sift_rs_dsm_test_magic(magic, &mut was, &mut ok, eb));
        if !ok {
            let why = sift_pg_base::cstr::cstr_lossy(sift_dsm_why());
            let msg = CString::new(format!("sift: the directory of the shared tables cannot be made: {why}"))
                .unwrap_or_default();
            core_ereport(PG_ERROR, 0, &msg, None, None);
        }
        was
    }
}
#[cfg(feature = "testing")]
pub unsafe extern "C" fn sift_dsm_test_register(name: *const c_char, size: usize, init: SiftDsmInitFn) {
    let mut r = EntryNamedSegment::default();
    r.p0 = crate::ffi_ptr(name);
    r.u64s_0 = size as u64;
    r.init = Some(init);
    unsafe { pg_global::call(|err| r.call(err)) };
}
pub unsafe extern "C" fn sift_dsm_try_warm(
    name: *const c_char,
    size: usize,
    init: SiftDsmInitFn,
    area: bool,
) -> *mut c_void {
    let mut p = ptr::null_mut();
    let mode = if area { 2 } else { 1 };
    unsafe {
        pg_global::call(|eb| sift_rs_dsm_try(name, size, init, false, mode, &mut p, eb));
    }
    p
}
pub unsafe fn sift_dsm_unmap(name: *const c_char, size: usize) {
    unsafe { pg_global::call(|eb| sift_rs_dsm_unmap(name, size, eb)) };
}
pub unsafe fn sift_dsm_find_build(name: *const c_char, build: *const c_char, size: *mut usize) -> *mut c_void {
    let mut p = ptr::null_mut();
    unsafe {
        pg_global::call(|eb| sift_rs_dsm_find_build(name, build, size, &mut p, eb));
    }
    p
}
pub unsafe extern "C" fn sift_dsm_find(name: *const c_char, size: *mut usize) -> *mut c_void {
    unsafe {
        let build = dsm_host_code_id();
        sift_dsm_find_build(name, build, size)
    }
}
pub unsafe extern "C" fn sift_dsm_attach(
    name: *const c_char,
    size: usize,
    init: SiftDsmInitFn,
    failed: *mut bool,
    what: *const c_char,
    guc: *const c_char,
    test_fail: bool,
) -> *mut c_void {
    let mut p = ptr::null_mut();
    unsafe {
        pg_global::call(|eb| sift_rs_dsm_attach(name, size, init, failed, what, guc, test_fail, &mut p, eb));
    }
    p
}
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
    unsafe {
        pg_global::call(|eb| sift_rs_dsm_entry(i, others_only, name, build, size, handle, users, &mut ok, eb));
    }
    ok
}
