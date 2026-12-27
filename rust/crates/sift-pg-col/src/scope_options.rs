use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use crate::host::types::agg::{CScopeRel, OwnedScopeSpec as CScopeSpec};
pub use crate::host::types::agg::{SiftRsScopeParsed, SiftRsScopeRelView, SiftRsScopeSpecView};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_scope_plan::decl::parse_scope_option_strict;

/// Strictly parses a scope option string via `sift_scope_plan::decl::parse_scope_option_strict`.
///
/// On parse failure, writes the exact error message into `err` and returns
/// `SiftStatus::ErrInvalidParam`.
///
/// # Safety
/// `text` must be a valid NUL-terminated UTF-8 string; `out` must be writable;
/// `err` must be null or a valid writable `SiftErrBuf`.
pub unsafe fn sift_rs_scope_parse(
    text: *const c_char,
    out: *mut *mut SiftRsScopeParsed,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _f = || {
        // SAFETY: caller passes valid `out`.
        let out_slot = unsafe { out.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_rs_scope_parse: null out".to_owned(),
        })?;
        *out_slot = ptr::null_mut();
        if text.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "a name is expected here".to_owned(),
            });
        }
        // SAFETY: caller passes valid NUL-terminated C string.
        let s = unsafe { CStr::from_ptr(text) }
            .to_str()
            .map_err(|_| SiftError::InvalidParam {
                msg: "invalid UTF-8 in scope option".to_owned(),
            })?;
        let decls = parse_scope_option_strict(s)
            .map_err(|pe| SiftError::InvalidParam { msg: pe.message })?;
        let parsed = SiftRsScopeParsed {
            specs: decls.iter().map(CScopeSpec::from_decl).collect(),
        };
        *out_slot = Box::into_raw(Box::new(parsed));
        Ok(())
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}

/// Drops a `SiftRsScopeParsed` handle.
///
/// # Safety
/// `p` must be null or returned by `sift_rs_scope_parse` and not yet dropped.
pub unsafe fn sift_rs_scope_parsed_drop(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` was allocated via `Box::into_raw`.
        unsafe { drop(Box::from_raw(p.cast::<SiftRsScopeParsed>())) };
    }
}

/// Returns the number of parsed scope declarations.
///
/// # Safety
/// `p` must be a valid readable `SiftRsScopeParsed`.
pub unsafe fn sift_rs_scope_parsed_len(p: *const SiftRsScopeParsed) -> c_int {
    // SAFETY: caller passes valid handle.
    unsafe { p.as_ref() }.map_or(0, |s| s.specs.len() as c_int)
}

/// Reads the `idx`-th parsed scope declaration into `out`.
///
/// # Safety
/// `p` and `out` must be valid pointers; borrowed pointers in `out` remain valid
/// until `sift_rs_scope_parsed_drop(p)`.
pub unsafe fn sift_rs_scope_parsed_get(
    p: *const SiftRsScopeParsed,
    idx: c_int,
    out: *mut SiftRsScopeSpecView,
) -> bool {
    // SAFETY: caller passes valid pointers.
    let (Some(parsed), Some(slot)) = (unsafe { p.as_ref() }, unsafe { out.as_mut() }) else {
        return false;
    };
    let Some(sp) = usize::try_from(idx).ok().and_then(|i| parsed.specs.get(i)) else {
        return false;
    };
    *slot = SiftRsScopeSpecView {
        key_name: sp.key_name.as_ptr(),
        fk: sp.fk.as_ptr(),
        rel: sp.rel.as_view(),
        has_joined: sp.joined.is_some(),
        joined: sp
            .joined
            .as_ref()
            .map_or_else(SiftRsScopeRelView::default, CScopeRel::as_view),
        has_via: sp.via.is_some(),
        via: sp
            .via
            .as_ref()
            .map_or_else(SiftRsScopeRelView::default, CScopeRel::as_view),
        ncols: sp.cols.len() as u32,
        max_multiplicity: sp.max_multiplicity,
        raw_text: sp.raw_text.as_ptr(),
    };
    true
}

/// Returns the `col_idx`-th column name in `cols(...)` of the `spec_idx`-th scope.
///
/// # Safety
/// `p` must be a valid readable `SiftRsScopeParsed`.
pub unsafe fn sift_rs_scope_parsed_col(
    p: *const SiftRsScopeParsed,
    spec_idx: c_int,
    col_idx: u32,
) -> *const c_char {
    // SAFETY: caller passes valid handle.
    let Some(parsed) = (unsafe { p.as_ref() }) else {
        return ptr::null();
    };
    usize::try_from(spec_idx)
        .ok()
        .and_then(|i| parsed.specs.get(i))
        .and_then(|sp| sp.cols.get(col_idx as usize))
        .map_or(ptr::null(), |c| c.as_ptr())
}
