#[cfg(not(feature = "host-pg"))]
use crate::host::types::CSiftShredSpec;
use crate::shred::abi::{CSiftShred, CSiftShredDoc};
#[cfg(not(feature = "host-pg"))]
use crate::shred::abi::{CSiftShredLimits, SIFT_SHRED_SKIP};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::pg::PG_MAX_ALLOC_SIZE;
use sift_pg_base::guard::{opt_slice, write_opt};
use sift_shred::jsonb::shred_held_int as rs_shred_held_int;

pub unsafe extern "C" fn sift_shred_reset_keys(sh: *mut CSiftShred) {
    // SAFETY: C caller guarantees `sh` is null or a valid live `CSiftShred`.
    if let Some(sh) = unsafe { sh.as_mut() } {
        sh.reset_keys();
    }
}

pub unsafe extern "C" fn sift_shred_free(sh: *mut CSiftShred) {
    // SAFETY: C caller transfers ownership of `sh` (or passes null).
    if let Some(sh) = unsafe { sh.as_ref() } {
        sh.free_mcxt();
    }
}

pub unsafe extern "C" fn sift_shred_leave(sh: *mut CSiftShred) {
    // SAFETY: C caller guarantees `sh` is a valid live `CSiftShred`.
    if let Some(sh) = unsafe { sh.as_mut() } {
        sh.leave();
    }
}

pub unsafe extern "C" fn sift_shred_full(sh: *const CSiftShred) -> bool {
    // SAFETY: C caller guarantees `sh` is a valid live `CSiftShred`.
    unsafe { sh.as_ref() }.is_some_and(CSiftShred::is_full)
}

pub unsafe extern "C" fn sift_shred_object_keys(sh: *const CSiftShred) -> c_int {
    // SAFETY: C caller guarantees `sh` is a valid live `CSiftShred`.
    unsafe { sh.as_ref() }.map_or(0, |sh| sh.object_keys_count() as c_int)
}

pub unsafe extern "C" fn sift_shred_object_key(sh: *const CSiftShred, i: c_int, len: *mut c_int) -> *const c_char {
    // SAFETY: C caller guarantees `sh` is valid and `len` is writable.
    unsafe {
        let Some(bytes) = sh.as_ref().and_then(|sh| sh.object_key(i as usize)) else {
            return ptr::null();
        };
        write_opt(len, bytes.len() as c_int);
        bytes.as_ptr().cast()
    }
}

pub unsafe extern "C" fn sift_shred_wants_number(sh: *const CSiftShred) -> bool {
    // SAFETY: C caller guarantees `sh` is a valid live `CSiftShred`.
    unsafe { sh.as_ref() }.is_some_and(CSiftShred::wants_number)
}

pub unsafe extern "C" fn sift_shred_expand_parents(doc: *const CSiftShredDoc, g: c_int, parent: *mut u32) {
    // SAFETY: C caller guarantees `doc` is valid and `parent` has room for group `g`'s elements.
    unsafe {
        if let Some(doc) = doc.as_ref() {
            doc.expand_parents_raw(g, parent);
        }
    }
}

pub fn shred_held_int(payload: &[u8]) -> Result<Option<i64>, ()> {
    if !(8..=PG_MAX_ALLOC_SIZE).contains(&payload.len()) {
        return Err(());
    }
    rs_shred_held_int(Some(payload)).map_err(|_| ())
}

pub unsafe fn sift_rs_shred_held_int(payload: *const c_char, len: u32, out: *mut i64) -> c_int {
    if payload.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `payload` has `len` readable bytes and `out` is null or writable.
    unsafe {
        match shred_held_int(opt_slice(payload.cast::<u8>(), len as usize)) {
            Ok(Some(v)) => {
                write_opt(out, v);
                1
            }
            Ok(None) => 0,
            Err(()) => -1,
        }
    }
}

#[cfg(not(feature = "host-pg"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_create(
    spec: *const CSiftShredSpec,
    limits: *const CSiftShredLimits,
    cached: bool,
) -> *mut CSiftShred {
    // SAFETY: embedded C caller guarantees `spec` outlives the shredder and `limits` is null or readable.
    unsafe { CSiftShred::create(spec, limits.as_ref(), cached) }.map_or(ptr::null_mut(), |sh| sh.into_raw())
}
#[cfg(not(feature = "host-pg"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_begin(sh: *mut CSiftShred) {
    // SAFETY: embedded C caller guarantees `sh` is valid.
    if let Some(sh) = unsafe { sh.as_mut() } {
        let _ = sh.begin();
    }
}
#[cfg(not(feature = "host-pg"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_key(sh: *mut CSiftShred, key: *const c_char, len: c_int) -> c_int {
    // SAFETY: embedded C caller guarantees `sh` is valid and `key` has `len` readable bytes.
    unsafe {
        sh.as_mut()
            .and_then(|sh| sh.key(opt_slice(key.cast::<u8>(), len.max(0) as usize)).ok())
            .map_or(SIFT_SHRED_SKIP, |a| a.to_c_int())
    }
}
#[cfg(not(feature = "host-pg"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_enter(sh: *mut CSiftShred, is_array: bool) -> bool {
    // SAFETY: embedded C caller guarantees `sh` is valid.
    unsafe { sh.as_mut() }.is_some_and(|sh| sh.enter(is_array).unwrap_or(false))
}
#[cfg(not(feature = "host-pg"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_null(sh: *mut CSiftShred) {
    // SAFETY: embedded C caller guarantees `sh` is valid.
    if let Some(sh) = unsafe { sh.as_mut() } {
        let _ = sh.null();
    }
}
#[cfg(not(feature = "host-pg"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_bool(sh: *mut CSiftShred, b: bool) {
    // SAFETY: embedded C caller guarantees `sh` is valid.
    if let Some(sh) = unsafe { sh.as_mut() } {
        let _ = sh.bool_val(b);
    }
}
#[cfg(not(feature = "host-pg"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_string(sh: *mut CSiftShred, s: *const c_char, len: c_int) {
    // SAFETY: embedded C caller guarantees `sh` is valid and `s` has `len` readable bytes.
    unsafe {
        if let Some(sh) = sh.as_mut() {
            let _ = sh.string(opt_slice(s.cast::<u8>(), len.max(0) as usize));
        }
    }
}
#[cfg(not(feature = "host-pg"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_number(sh: *mut CSiftShred, text: *const c_char, len: c_int) {
    // SAFETY: embedded C caller guarantees `sh` is valid and `text` is null or has `len` readable bytes.
    unsafe {
        if let Some(sh) = sh.as_mut() {
            let bytes = (!text.is_null()).then(|| opt_slice(text.cast::<u8>(), len.max(0) as usize));
            let _ = sh.number(bytes);
        }
    }
}
#[cfg(not(feature = "host-pg"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_finish(sh: *mut CSiftShred) {
    // SAFETY: embedded C caller guarantees `sh` is valid.
    if let Some(sh) = unsafe { sh.as_ref() } {
        let _ = sh.finish();
    }
}
