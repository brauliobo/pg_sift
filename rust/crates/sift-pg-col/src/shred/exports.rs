#[cfg(not(feature = "host-pg"))]
use crate::host::types::CSiftShredSpec;
use crate::shred::abi::{CSiftShred, CSiftShredDoc};
#[cfg(not(feature = "host-pg"))]
use crate::shred::abi::{CSiftShredLimits, SIFT_SHRED_SKIP};
use core::ffi::{c_char, c_int};
use core::ptr;
#[cfg(not(feature = "host-pg"))]
use sift_pg_base::guard::opt_slice;
pub use sift_shred::jsonb::{kept_jsonb_len, shred_held_int as kept_jsonb_int};
pub unsafe extern "C" fn sift_shred_reset_keys(sh: *mut CSiftShred) {
    // SAFETY: C caller guarantees `sh` is null or a valid live `CSiftShred`.
    if let Some(sh) = unsafe { sh.as_mut() } {
        sh.reset_keys();
    }
}

pub use super::abi::sift_shred_free;

pub extern "C" fn sift_shred_leave(sh: Option<&mut CSiftShred>) {
    if let Some(sh) = sh {
        sh.leave();
    }
}

pub extern "C" fn sift_shred_full(sh: Option<&CSiftShred>) -> bool {
    sh.is_some_and(CSiftShred::is_full)
}

pub extern "C" fn sift_shred_object_keys(sh: Option<&CSiftShred>) -> c_int {
    sh.map_or(0, |sh| sh.object_keys_count() as c_int)
}

pub extern "C" fn sift_shred_object_key(
    sh: Option<&CSiftShred>,
    i: c_int,
    len: Option<&mut c_int>,
) -> *const c_char {
    let Some(bytes) = sh.and_then(|sh| sh.object_key(i as usize)) else {
        return ptr::null();
    };
    if let Some(len) = len {
        *len = bytes.len() as c_int;
    }
    bytes.as_ptr().cast()
}

pub extern "C" fn sift_shred_wants_number(sh: Option<&CSiftShred>) -> bool {
    sh.is_some_and(CSiftShred::wants_number)
}

pub unsafe extern "C" fn sift_shred_expand_parents(doc: *const CSiftShredDoc, g: c_int, parent: *mut u32) {
    // SAFETY: C caller guarantees `doc` is valid and `parent` has room for group `g`'s elements.
    unsafe {
        if let Some(doc) = doc.as_ref()
            && g >= 0
            && !parent.is_null()
        {
            let ends = doc.parent_ends(g as usize);
            let rows = ends.last().copied().unwrap_or(0) as usize;
            CSiftShredDoc::expand_parents(ends, sift_pg_base::guard::opt_slice_mut(parent, rows));
        }
    }
}
#[cfg(not(feature = "host-pg"))]
#[unsafe(no_mangle)]
pub extern "C" fn sift_shred_create(
    spec: Option<&CSiftShredSpec>,
    limits: Option<&CSiftShredLimits>,
    cached: bool,
) -> *mut CSiftShred {
    unsafe { CSiftShred::create(spec, limits, cached) }.map_or(ptr::null_mut(), |sh| sh.into_raw())
}
#[cfg(not(feature = "host-pg"))]
#[unsafe(no_mangle)]
pub extern "C" fn sift_shred_begin(sh: Option<&mut CSiftShred>) {
    if let Some(sh) = sh {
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
pub extern "C" fn sift_shred_enter(sh: Option<&mut CSiftShred>, is_array: bool) -> bool {
    sh.is_some_and(|sh| sh.enter(is_array).unwrap_or(false))
}
#[cfg(not(feature = "host-pg"))]
#[unsafe(no_mangle)]
pub extern "C" fn sift_shred_null(sh: Option<&mut CSiftShred>) {
    if let Some(sh) = sh {
        let _ = sh.null();
    }
}
#[cfg(not(feature = "host-pg"))]
#[unsafe(no_mangle)]
pub extern "C" fn sift_shred_bool(sh: Option<&mut CSiftShred>, b: bool) {
    if let Some(sh) = sh {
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
pub extern "C" fn sift_shred_finish(sh: Option<&CSiftShred>) {
    if let Some(sh) = sh {
        let _ = sh.finish();
    }
}
