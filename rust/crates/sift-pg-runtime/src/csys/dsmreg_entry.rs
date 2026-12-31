//! The registry of shared tables for C, which gets errors as jumps.

use crate::crt::entry::ERRCODE_CONFIG_LIMIT_EXCEEDED;
use crate::crt::vis_dsm::{self as host, code_id};
use crate::csys::shm_dsmreg::{self as registry, DsmOpen, SiftDsmInitFn};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::Ordering;
use sift_host::SiftError;
#[cfg(feature = "testing")]
use sift_pg_agg_abi::sys::crt_entry::EntryNamedSegment;
use sift_pg_base::pg::frame::global as pg_global;

/// # Safety
/// `text` must be null or a C string.
pub(crate) unsafe fn c_str<'a>(text: *const c_char) -> &'a CStr {
    // SAFETY: as the caller promises.
    if text.is_null() { c"" } else { unsafe { CStr::from_ptr(text) } }
}

/// # Safety
/// No frame between the caller and the guard of PostgreSQL may need a destructor.
pub(crate) unsafe fn raised<T>(none: T, work: impl FnOnce() -> Result<T, SiftError>) -> T {
    // SAFETY: as the caller promises; the locks of `work` are free when it returns.
    unsafe {
        pg_global::result_out(none, |out| {
            *out = work()?;
            Ok(())
        })
    }
}

/// The shared table `name`, or null when the server has no room for it.
///
/// # Safety
/// `init` must make a valid table from `size` zeroed bytes.
pub unsafe fn dsm_try(name: &CStr, size: usize, init: SiftDsmInitFn) -> Result<*mut c_void, SiftError> {
    // SAFETY: as the caller promises.
    unsafe { registry::open(name, size, init, DsmOpen::default()) }
}

/// The table `name` of this build and its size, or `None` when no process has made it.
pub fn dsm_find(name: &CStr) -> Result<Option<(*mut c_void, usize)>, SiftError> {
    registry::find(name, &code_id())
}

/// # Safety
/// As [`dsm_try`]; `name` must be a C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dsm_try(name: *const c_char, size: usize, init: SiftDsmInitFn) -> *mut c_void {
    // SAFETY: as the caller promises.
    unsafe { raised(ptr::null_mut(), || dsm_try(c_str(name), size, init)) }
}

/// # Safety
/// As [`sift_dsm_try`].
pub unsafe extern "C" fn sift_dsm_join(name: *const c_char, size: usize, init: SiftDsmInitFn) -> *mut c_void {
    let join = || {
        // SAFETY: as the caller promises.
        let at = unsafe { dsm_try(c_str(name), size, init) }?;
        if at.is_null() {
            let registry::NoRoom { why, hint } = registry::no_room();
            let message = format!("sift: {}", why.to_string_lossy());
            let error = SiftError::host_sqlstate(ERRCODE_CONFIG_LIMIT_EXCEEDED as u32, message);
            return Err(error.with_hint(hint.unwrap_or_default().to_string_lossy()));
        }
        Ok(at)
    };
    // SAFETY: as the caller promises.
    unsafe { raised(ptr::null_mut(), join) }
}

/// # Safety
/// As [`sift_dsm_try`].
pub unsafe extern "C" fn sift_dsm_try_warm(
    name: *const c_char,
    size: usize,
    init: SiftDsmInitFn,
    area: bool,
) -> *mut c_void {
    // SAFETY: as the caller promises.
    unsafe { raised(ptr::null_mut(), || registry::open(c_str(name), size, init, DsmOpen::warm(area))) }
}

/// # Safety
/// `name` must be a C string, and nothing in this process may use the table any more.
pub unsafe fn sift_dsm_unmap(name: *const c_char, size: usize) {
    // SAFETY: as the caller promises.
    unsafe { raised((), || registry::unmap(c_str(name), size)) };
}

/// # Safety
/// `name` must be a C string, and `size` null or writable.
pub unsafe extern "C" fn sift_dsm_find(name: *const c_char, size: *mut usize) -> *mut c_void {
    // SAFETY: as the caller promises.
    unsafe {
        let Some((at, bytes)) = raised(None, || dsm_find(c_str(name))) else { return ptr::null_mut() };
        sift_pg_base::guard::write_opt(size, bytes);
        at
    }
}

/// Attaches the table of `what`, also in a transaction, which a failure must not end. The flag tells that it failed.
///
/// # Safety
/// As [`dsm_try`].
unsafe fn attach(
    (name, size, init): (&CStr, usize, SiftDsmInitFn),
    what: &CStr,
    setting: Option<&CStr>,
    test_fail: bool,
) -> Result<(*mut c_void, bool), SiftError> {
    let no_room = if !host::in_plain_transaction() {
        // SAFETY: as the caller promises.
        let at = unsafe { dsm_try(name, size, init) }?;
        if !at.is_null() {
            return Ok((at, false));
        }
        registry::no_room()
    } else if host::is_writing_columns() {
        host::note_deferred(name);
        return Ok((ptr::null_mut(), false));
    } else {
        // SAFETY: as the caller promises.
        match unsafe { host::attach_in_subtransaction(name, size, init, what, test_fail) }? {
            Ok(at) => return Ok((at, false)),
            Err(no_room) => no_room,
        }
    };
    host::log_shortage(name, what, setting, &no_room);
    Ok((ptr::null_mut(), true))
}

/// # Safety
/// As [`sift_dsm_try`]; `what` must be a C string, `guc` null or one, and `failed` writable.
pub unsafe extern "C" fn sift_dsm_attach(
    name: *const c_char,
    size: usize,
    init: SiftDsmInitFn,
    failed: *mut bool,
    what: *const c_char,
    guc: *const c_char,
    test_fail: bool,
) -> *mut c_void {
    // SAFETY: as the caller promises.
    unsafe {
        let setting = (!guc.is_null()).then(|| c_str(guc));
        let (at, has_failed) =
            raised((ptr::null_mut(), false), || attach((c_str(name), size, init), c_str(what), setting, test_fail));
        if has_failed {
            *failed = true;
        }
        at
    }
}

/// # Safety
/// The pointers must be writable.
pub unsafe extern "C" fn sift_dsm_entry(
    i: c_int,
    others_only: bool,
    name: *mut *const c_char,
    build: *mut *const c_char,
    size: *mut u64,
    handle: *mut u32,
    users: *mut u32,
) -> bool {
    // SAFETY: as the caller promises.
    unsafe {
        let Some(entry) = raised(None, || registry::entry_at(i)) else { return false };
        *name = ptr::from_ref(&entry.name).cast();
        *build = ptr::from_ref(&entry.build).cast();
        *size = entry.size.load(Ordering::Relaxed);
        *handle = registry::handle_of(entry);
        *users = registry::users_of(entry, others_only);
    }
    true
}

#[cfg(feature = "testing")]
pub unsafe extern "C" fn sift_dsm_test_leak_user() {
    let leak = || {
        if registry::test_leak_user() {
            return Ok(());
        }
        Err(SiftError::prereq("no shared table to leak a user of", "Call sift._test_dsm_join first."))
    };
    // SAFETY: C calls this function, and nothing here needs a destructor when the error is raised.
    unsafe { raised((), leak) };
}

#[cfg(feature = "testing")]
pub unsafe extern "C" fn sift_dsm_test_magic(magic: u32) -> u32 {
    let swap = || {
        registry::test_magic(magic)?.ok_or_else(|| {
            let why = registry::no_room().why;
            let why = why.to_string_lossy();
            SiftError::invariant(format!("the directory of the shared tables cannot be made: {why}"))
        })
    };
    // SAFETY: as in `sift_dsm_test_leak_user`.
    unsafe { raised(0, swap) }
}

#[cfg(feature = "testing")]
pub unsafe extern "C" fn sift_dsm_test_register(name: *const c_char, size: usize, init: SiftDsmInitFn) {
    let mut r = EntryNamedSegment::default();
    r.p0 = crate::ffi_ptr(name);
    r.u64s_0 = size as u64;
    r.init = Some(init);
    // SAFETY: the test passes a C string and a function for a segment of this size.
    unsafe { pg_global::call(|err| r.call(err)) };
}
