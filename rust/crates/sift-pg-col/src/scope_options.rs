use core::ffi::CStr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_scope_plan::decl::parse_scope_option_strict;
pub use sift_scope_plan::decl::{ScopeDecl, ScopeRelDecl};
pub fn parse_scope(text: &CStr) -> Result<Vec<ScopeDecl>, SiftError> {
    let s = text.to_str().map_err(|_| SiftError::invalid("invalid UTF-8 in scope option"))?;
    parse_scope_option_strict(s).map_err(|pe| SiftError::invalid(pe.message))
}
pub fn checked_scope(text: Option<&CStr>, err: &mut SiftErrBuf) -> Option<Vec<ScopeDecl>> {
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
