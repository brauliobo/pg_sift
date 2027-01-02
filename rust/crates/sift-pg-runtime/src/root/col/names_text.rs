use crate::col::names::{rewrite_option, sift_flip7_names_renamed_options_walk, sift_flip7_quote_identifier};
use core::ffi::{CStr, c_char};
use core::ptr;
use sift_col_am::names_text::{NamesMode, find_option_ref, is_list_mode, rewrite_names};
pub use sift_pg_col::host::types::{SiftNameChange, SiftNameKind};
use sift_pg_table::host_helpers::host_strdup_bytes;
fn pg_quote_ident(name: &[u8]) -> Vec<u8> {
    let mut nul = Vec::with_capacity(name.len() + 1);
    nul.extend_from_slice(name);
    nul.push(0);
    sift_flip7_quote_identifier(CStr::from_bytes_until_nul(&nul).unwrap_or(c"")).into_bytes()
}
fn strdup_cur(bytes: &[u8]) -> *mut c_char {
    // SAFETY: allocates a NUL-terminated copy in PostgreSQL's CurrentMemoryContext.
    unsafe { host_strdup_bytes(ptr::null_mut(), bytes) }
}
pub fn sift_names_list_option(option: &str, text: &[u8], from: &[u8], to: &[u8]) -> *mut c_char {
    let Some(r) = find_option_ref(option, None) else {
        return ptr::null_mut();
    };
    if !is_list_mode(r.mode) {
        return ptr::null_mut();
    }
    rewrite_names(text, r.mode, r.auto_prefix, from, to, pg_quote_ident).map_or(ptr::null_mut(), |v| strdup_cur(&v))
}
pub fn sift_rs_names_rewrite_option_for_am(
    option: &str,
    amname: Option<&str>,
    text: &CStr,
    host: u32,
    ch: &SiftNameChange,
) -> *mut c_char {
    let Some(r) = find_option_ref(option, amname) else {
        return ptr::null_mut();
    };
    match r.mode {
        NamesMode::Connect | NamesMode::Scope | NamesMode::Pairs | NamesMode::ListLookup => {
            rewrite_option(r.mode, text, host, ch).map_or(ptr::null_mut(), |s| strdup_cur(s.as_bytes()))
        }
        _ => {
            if ch.kind == SiftNameKind::Column && host == ch.relid && !ch.from.is_null() && !ch.to.is_null() {
                let (f, t) =
                    unsafe { (sift_pg_base::cstr::cstr_bytes(ch.from), sift_pg_base::cstr::cstr_bytes(ch.to)) };
                rewrite_names(text.to_bytes(), r.mode, r.auto_prefix, f, t, pg_quote_ident)
                    .map_or(ptr::null_mut(), |v| strdup_cur(&v))
            } else {
                ptr::null_mut()
            }
        }
    }
}
pub fn sift_names_renamed_option(name: &str, text: &CStr, host: u32, c: &SiftNameChange) -> *mut c_char {
    let Some(r) = find_option_ref(name, None) else {
        return ptr::null_mut();
    };
    if is_list_mode(r.mode) {
        return ptr::null_mut();
    }
    sift_rs_names_rewrite_option_for_am(name, None, text, host, c)
}
pub fn sift_names_option_names_column(option: &str, text: &CStr, host: u32, column: &CStr) -> bool {
    let c = SiftNameChange {
        kind: SiftNameKind::Column,
        relid: host,
        from_schema: ptr::null(),
        from: column.as_ptr(),
        to_schema: ptr::null(),
        to: column.as_ptr(),
    };
    !sift_names_renamed_option(option, text, host, &c).is_null()
        || !sift_names_list_option(option, text.to_bytes(), column.to_bytes(), column.to_bytes()).is_null()
}
pub fn sift_names_renamed_options(index: &sift_abi::HostRel, c: &SiftNameChange) -> *mut sift_abi::PgList {
    sift_flip7_names_renamed_options_walk(index, c)
}
