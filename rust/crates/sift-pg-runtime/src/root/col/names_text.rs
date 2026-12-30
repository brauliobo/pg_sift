use crate::col::names::{
    sift_flip7_names_connect_text, sift_flip7_names_list_lookup_text, sift_flip7_names_pairs_text,
    sift_flip7_names_renamed_options_walk, sift_flip7_names_scope_text,
    sift_flip7_quote_identifier,
};
use core::ffi::{CStr, c_char};
use core::ptr;
use sift_col_am::names_text::{NamesMode, find_option_ref, is_list_mode, rewrite_names};
pub use sift_pg_col::host::types::{SiftNameChange, SiftNameKind};
use sift_pg_table::host_helpers::host_strdup_bytes;
fn pg_quote_ident(name: &[u8]) -> Vec<u8> {
    unsafe {
        let mut nul = Vec::with_capacity(name.len() + 1);
        nul.extend_from_slice(name);
        nul.push(0);
        let q_ptr = sift_flip7_quote_identifier(nul.as_ptr().cast());
        if q_ptr.is_null() {
            return name.to_vec();
        }
        CStr::from_ptr(q_ptr).to_bytes().to_vec()
    }
}
pub unsafe fn sift_names_list_option(
    option: *const c_char,
    text: *const c_char,
    from: *const c_char,
    to: *const c_char,
) -> *mut c_char {
    unsafe {
        if option.is_null() || text.is_null() || from.is_null() || to.is_null() {
            return ptr::null_mut();
        }
        let (opt, txt, f, t) = (
            sift_pg_base::guard::cstr_or_empty(option),
            sift_pg_base::cstr::cstr_bytes(text),
            sift_pg_base::cstr::cstr_bytes(from),
            sift_pg_base::cstr::cstr_bytes(to),
        );
        let Some(r) = find_option_ref(opt, None) else {
            return ptr::null_mut();
        };
        if !is_list_mode(r.mode) {
            return ptr::null_mut();
        }
        rewrite_names(txt, r.mode, r.auto_prefix, f, t, pg_quote_ident)
            .map_or(ptr::null_mut(), |v| host_strdup_bytes(ptr::null_mut(), &v))
    }
}
pub unsafe fn sift_rs_names_rewrite_option_for_am(
    option: *const c_char,
    amname: *const c_char,
    text: *const c_char,
    host: u32,
    c: *const SiftNameChange,
) -> *mut c_char {
    unsafe {
        if option.is_null() || text.is_null() || c.is_null() {
            return ptr::null_mut();
        }
        let (opt, am, ch) = (
            sift_pg_base::guard::cstr_or_empty(option),
            if amname.is_null() {
                None
            } else {
                CStr::from_ptr(amname).to_str().ok()
            },
            &*c,
        );
        let Some(r) = find_option_ref(opt, am) else {
            return ptr::null_mut();
        };
        match r.mode {
            NamesMode::Connect => sift_flip7_names_connect_text(text, host, c),
            NamesMode::Scope => sift_flip7_names_scope_text(text, host, c),
            NamesMode::Pairs => sift_flip7_names_pairs_text(text, host, c),
            NamesMode::ListLookup => sift_flip7_names_list_lookup_text(text, host, c),
            _ => {
                if ch.kind == SiftNameKind::Column
                    && host == ch.relid
                    && !ch.from.is_null()
                    && !ch.to.is_null()
                {
                    let (txt, f, t) = (
                        sift_pg_base::cstr::cstr_bytes(text),
                        sift_pg_base::cstr::cstr_bytes(ch.from),
                        sift_pg_base::cstr::cstr_bytes(ch.to),
                    );
                    rewrite_names(txt, r.mode, r.auto_prefix, f, t, pg_quote_ident)
                        .map_or(ptr::null_mut(), |v| host_strdup_bytes(ptr::null_mut(), &v))
                } else {
                    ptr::null_mut()
                }
            }
        }
    }
}
pub unsafe fn sift_names_renamed_option(
    name: *const c_char,
    text: *const c_char,
    host: u32,
    c: *const SiftNameChange,
) -> *mut c_char {
    unsafe {
        if name.is_null() || text.is_null() || c.is_null() {
            return ptr::null_mut();
        }
        let opt = CStr::from_ptr(name).to_str().unwrap_or("");
        let Some(r) = find_option_ref(opt, None) else {
            return ptr::null_mut();
        };
        if is_list_mode(r.mode) {
            return ptr::null_mut();
        }
        sift_rs_names_rewrite_option_for_am(name, ptr::null(), text, host, c)
    }
}
pub unsafe fn sift_names_option_names_column(
    option: *const c_char,
    text: *const c_char,
    host: u32,
    column: *const c_char,
) -> bool {
    let c = SiftNameChange {
        kind: SiftNameKind::Column,
        relid: host,
        from_schema: ptr::null(),
        from: column,
        to_schema: ptr::null(),
        to: column,
    };
    unsafe {
        !sift_names_renamed_option(option, text, host, &c).is_null()
            || !sift_names_list_option(option, text, column, column).is_null()
    }
}
pub unsafe fn sift_names_renamed_options(
    index: *mut sift_abi::HostRel,
    c: *const SiftNameChange,
) -> *mut sift_abi::PgList {
    unsafe { sift_flip7_names_renamed_options_walk(index, c) }
}
