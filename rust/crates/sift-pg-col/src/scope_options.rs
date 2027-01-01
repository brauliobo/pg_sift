use crate::host::types::agg::{CScopeRel, OwnedScopeSpec as CScopeSpec};
pub use crate::host::types::agg::{SiftRsScopeParsed, SiftRsScopeRelView, SiftRsScopeSpecView};
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_scope_plan::decl::parse_scope_option_strict;
fn parse_scope(text: &CStr) -> Result<SiftRsScopeParsed, SiftError> {
    let s = text.to_str().map_err(|_| SiftError::invalid("invalid UTF-8 in scope option"))?;
    let decls = parse_scope_option_strict(s).map_err(|pe| SiftError::invalid(pe.message))?;
    Ok(SiftRsScopeParsed { specs: decls.iter().map(CScopeSpec::from_decl).collect() })
}
#[cfg(feature = "host-pg")]
pub(crate) fn checked_scope(text: Option<&CStr>, err: &mut SiftErrBuf) -> Option<SiftRsScopeParsed> {
    let mut parsed = None;
    let parse = || {
        let text = text.ok_or_else(|| SiftError::invalid("a name is expected here"))?;
        parsed = Some(parse_scope(text)?);
        Ok(())
    };
    // SAFETY: err is exclusively borrowed for the whole error frame.
    match unsafe { crate::guard::run_ffi(err, parse) } {
        SiftStatus::Ok => parsed,
        _ => None,
    }
}
pub unsafe fn sift_rs_scope_parse(
    text: *const c_char,
    out: *mut *mut SiftRsScopeParsed,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let slot = out.as_mut().ok_or_else(|| SiftError::invalid("sift_rs_scope_parse: null out"))?;
            *slot = ptr::null_mut();
            if text.is_null() {
                return Err(SiftError::invalid("a name is expected here"));
            }
            *slot = Box::into_raw(Box::new(parse_scope(CStr::from_ptr(text))?));
            Ok(())
        })
    }
}
pub unsafe fn sift_rs_scope_parsed_drop(p: *mut SiftRsScopeParsed) {
    unsafe { sift_pg_base::guard::drop_raw_box(p) };
}
pub unsafe fn sift_rs_scope_parsed_len(p: *const SiftRsScopeParsed) -> c_int {
    unsafe { p.as_ref() }.map_or(0, |s| s.specs.len() as i32)
}
pub unsafe fn sift_rs_scope_parsed_get(p: *const SiftRsScopeParsed, idx: c_int, out: *mut SiftRsScopeSpecView) -> bool {
    unsafe {
        let (Some(parsed), Some(slot)) = (p.as_ref(), out.as_mut()) else {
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
            joined: sp.joined.as_ref().map_or_else(SiftRsScopeRelView::default, CScopeRel::as_view),
            has_via: sp.via.is_some(),
            via: sp.via.as_ref().map_or_else(SiftRsScopeRelView::default, CScopeRel::as_view),
            ncols: sp.cols.len() as u32,
            max_multiplicity: sp.max_multiplicity,
            raw_text: sp.raw_text.as_ptr(),
        };
        true
    }
}
pub unsafe fn sift_rs_scope_parsed_col(p: *const SiftRsScopeParsed, spec_idx: c_int, col_idx: u32) -> *const c_char {
    let Some(parsed) = (unsafe { p.as_ref() }) else {
        return ptr::null();
    };
    usize::try_from(spec_idx)
        .ok()
        .and_then(|i| parsed.specs.get(i))
        .and_then(|sp| sp.cols.get(col_idx as usize))
        .map_or(ptr::null(), |c| c.as_ptr())
}
