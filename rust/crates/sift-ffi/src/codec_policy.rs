//! C-ABI FFI exports for column compression policy (`src/col/codec/policy.c`),
//! backed by `sift_codec::policy`.

use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use core::slice;

use sift_abi::SiftErrBuf;
use sift_codec::policy::{CcAlg, CcMode, CcPolicy, policy_for_columns, validate_policy_list};
use sift_host::SiftError;

use crate::c_host::sift_host_alloc;

/// C-ABI mirror of `SiftCcPolicy` in `src/col/codec/codec.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCcPolicy {
    pub mode: u8,
    pub alg: u8,
    pub level: u8,
    pub explicit_encs: u8,
    pub encs: u16,
    pub fast_decode: u8,
}

impl From<CcPolicy> for SiftCcPolicy {
    fn from(p: CcPolicy) -> Self {
        Self {
            mode: p.mode as u8,
            alg: p.alg as u8,
            level: p.level,
            explicit_encs: u8::from(p.explicit_encs),
            encs: p.encs,
            fast_decode: u8::from(p.fast_decode),
        }
    }
}

impl From<SiftCcPolicy> for CcPolicy {
    fn from(p: SiftCcPolicy) -> Self {
        let mode = match p.mode {
            1 => CcMode::None,
            2 => CcMode::Layer,
            _ => CcMode::Auto,
        };
        let alg = CcAlg::from_u8(p.alg).unwrap_or(CcAlg::Auto);
        Self {
            mode,
            alg,
            level: p.level,
            explicit_encs: p.explicit_encs != 0,
            encs: p.encs,
            fast_decode: p.fast_decode != 0,
        }
    }
}

const ERR_MORE_THAN_ONE_ALG: &CStr = c"more than one general-purpose algorithm";
const ERR_LZ4_LEVEL: &CStr = c"lz4 level must be a number between 1 and 12";
const ERR_ZSTD_LEVEL: &CStr = c"zstd level must be a number between 1 and 22";
const ERR_UNKNOWN: &CStr =
    c"unknown compression: expected auto, none, lz4[:N], zstd[:N] or for, delta, rle, dict, alp joined by '+'";
const ERR_EMPTY: &CStr = c"empty compression";
const ERR_NONE_COMBINED: &CStr = c"none cannot be combined with other compression settings";
const ERR_MORE_THAN_ONE_DEF: &CStr = c"more than one default compression";
const ERR_EMPTY_COL: &CStr = c"empty column name before '='";

fn map_policy_err(err: &SiftError) -> *const c_char {
    let msg = match err {
        SiftError::InvalidParam { msg } => msg.as_str(),
        _ => return ERR_UNKNOWN.as_ptr(),
    };
    match msg {
        "more than one general-purpose algorithm" => ERR_MORE_THAN_ONE_ALG.as_ptr(),
        "lz4 level must be a number between 1 and 12" => ERR_LZ4_LEVEL.as_ptr(),
        "zstd level must be a number between 1 and 22" => ERR_ZSTD_LEVEL.as_ptr(),
        "empty compression" => ERR_EMPTY.as_ptr(),
        "none cannot be combined with other compression settings" => ERR_NONE_COMBINED.as_ptr(),
        "more than one default compression" => ERR_MORE_THAN_ONE_DEF.as_ptr(),
        "empty column name before '='" => ERR_EMPTY_COL.as_ptr(),
        _ => ERR_UNKNOWN.as_ptr(),
    }
}

/// Initializes `*p` to the default `auto` compression policy.
///
/// # Safety
/// `p` must point to writable `SiftCcPolicy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_policy_default(p: *mut SiftCcPolicy) {
    if !p.is_null() {
        // SAFETY: caller guarantees `p` is writable.
        unsafe { ptr::write(p, SiftCcPolicy::from(CcPolicy::auto())) };
    }
}

/// Parses one compression policy string. Returns `NULL` on success or a static C error string.
///
/// # Safety
/// `spec` must be a valid NUL-terminated C string; `p` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_policy_parse(
    spec: *const c_char,
    p: *mut SiftCcPolicy,
) -> *const c_char {
    if !p.is_null() {
        // SAFETY: caller guarantees `p` is writable.
        unsafe { ptr::write(p, SiftCcPolicy::from(CcPolicy::auto())) };
    }
    if spec.is_null() {
        return ERR_EMPTY.as_ptr();
    }
    // SAFETY: caller guarantees `spec` is NUL-terminated.
    let Ok(s) = unsafe { CStr::from_ptr(spec) }.to_str() else {
        return ERR_UNKNOWN.as_ptr();
    };
    match CcPolicy::parse(s) {
        Ok(pol) => {
            if !p.is_null() {
                // SAFETY: caller guarantees `p` is writable.
                unsafe { ptr::write(p, SiftCcPolicy::from(pol)) };
            }
            ptr::null()
        }
        Err(ref e) => map_policy_err(e),
    }
}

/// Validates a semicolon-separated column policy list.
///
/// # Safety
/// `spec` must be a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_policy_validate_list(spec: *const c_char) -> *const c_char {
    if spec.is_null() {
        return ptr::null();
    }
    // SAFETY: caller guarantees `spec` is NUL-terminated.
    let Ok(s) = unsafe { CStr::from_ptr(spec) }.to_str() else {
        return ERR_UNKNOWN.as_ptr();
    };
    match validate_policy_list(s) {
        Ok(()) => ptr::null(),
        Err(ref e) => map_policy_err(e),
    }
}

/// Resolves policies for `ncols` columns in one pass over `spec`.
///
/// # Safety
/// `spec` must be NUL-terminated; when `ncols > 0` and `policies` is non-null, `colnames` and `policies` must hold `ncols` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_policy_for_columns(
    spec: *const c_char,
    colnames: *const *const c_char,
    ncols: c_int,
    policies: *mut SiftCcPolicy,
    def_out: *mut SiftCcPolicy,
) -> *const c_char {
    if !def_out.is_null() {
        // SAFETY: caller guarantees `def_out` is writable.
        unsafe { ptr::write(def_out, SiftCcPolicy::from(CcPolicy::auto())) };
    }
    if spec.is_null() {
        return ptr::null();
    }
    // SAFETY: caller guarantees `spec` is NUL-terminated.
    let Ok(s) = unsafe { CStr::from_ptr(spec) }.to_str() else {
        return ERR_UNKNOWN.as_ptr();
    };
    let n = if ncols > 0 && !policies.is_null() && !colnames.is_null() {
        ncols as usize
    } else {
        0
    };
    let mut owned_names = Vec::with_capacity(n);
    for i in 0..n {
        // SAFETY: `i < n` and `colnames` holds `n` valid C string pointers.
        let cptr = unsafe { *colnames.add(i) };
        let name = if cptr.is_null() {
            String::new()
        } else {
            // SAFETY: `cptr` is a valid NUL-terminated string.
            unsafe { CStr::from_ptr(cptr) }
                .to_string_lossy()
                .into_owned()
        };
        owned_names.push(name);
    }
    let name_refs: Vec<&str> = owned_names.iter().map(String::as_str).collect();
    match policy_for_columns(s, &name_refs) {
        Ok((pols, def)) => {
            if !def_out.is_null() {
                // SAFETY: caller guarantees `def_out` is writable.
                unsafe { ptr::write(def_out, SiftCcPolicy::from(def)) };
            }
            if n > 0 {
                // SAFETY: `policies` holds `n` writable entries.
                let dst = unsafe { slice::from_raw_parts_mut(policies, n) };
                for (slot, pol) in dst.iter_mut().zip(pols) {
                    *slot = SiftCcPolicy::from(pol);
                }
            }
            ptr::null()
        }
        Err(ref e) => map_policy_err(e),
    }
}

/// Resolves the policy of one column from `spec`.
///
/// # Safety
/// `spec` and `colname` must be NUL-terminated C strings; `p` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_policy_for_column(
    spec: *const c_char,
    colname: *const c_char,
    p: *mut SiftCcPolicy,
) -> *const c_char {
    // SAFETY: forwards validated arguments to `sift_cc_policy_for_columns`.
    unsafe { sift_cc_policy_for_columns(spec, &colname, 1, p, ptr::null_mut()) }
}

/// Formats `*p` into a `palloc`'d canonical C string.
///
/// # Safety
/// `p` must point to a valid `SiftCcPolicy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_policy_name(p: *const SiftCcPolicy) -> *mut c_char {
    let pol = if p.is_null() {
        CcPolicy::auto()
    } else {
        // SAFETY: caller guarantees `p` is valid.
        CcPolicy::from(unsafe { *p })
    };
    let name = pol.canonical_name();
    let bytes = name.as_bytes();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: allocates `bytes.len() + 1` bytes in `CurrentMemoryContext`.
    let out = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            bytes.len() + 1,
            1,
            false,
            &mut eb,
        )
        .cast::<u8>()
    };
    if out.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `out` has `bytes.len() + 1` writable bytes.
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), out, bytes.len());
        *out.add(bytes.len()) = 0;
    }
    out.cast::<c_char>()
}
