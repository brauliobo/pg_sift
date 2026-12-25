//! Thin C-ABI shim for option-text column/relation/schema name rewriter
//! (`sift_col_am::names_text`).

use core::ffi::{CStr, c_char, c_void};
use core::ptr;

use sift_col_am::names_text::{NamesMode, find_option_ref, is_list_mode, rewrite_names};

use super::host_alloc_in;

/// Name change kind (`src/col/names.h` `SiftNameKind`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SiftNameKind {
    Column = 0,
    Table = 1,
    Index = 2,
    Schema = 3,
}

/// Name change event (`src/col/names.h` `SiftNameChange`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftNameChange {
    pub kind: SiftNameKind,
    pub relid: u32,
    pub from_schema: *const c_char,
    pub from: *const c_char,
    pub to_schema: *const c_char,
    pub to: *const c_char,
}

unsafe extern "C" {
    fn sift_flip7_quote_identifier(ident: *const c_char) -> *const c_char;
    fn sift_flip7_names_connect_text(
        text: *const c_char,
        host: u32,
        c: *const SiftNameChange,
    ) -> *mut c_char;
    fn sift_flip7_names_scope_text(
        text: *const c_char,
        host: u32,
        c: *const SiftNameChange,
    ) -> *mut c_char;
    fn sift_flip7_names_pairs_text(
        text: *const c_char,
        host: u32,
        c: *const SiftNameChange,
    ) -> *mut c_char;
    fn sift_flip7_names_list_lookup_text(
        text: *const c_char,
        host: u32,
        c: *const SiftNameChange,
    ) -> *mut c_char;
    fn sift_flip7_names_renamed_options_walk(
        index: *mut c_void,
        c: *const SiftNameChange,
    ) -> *mut c_void;
}

fn pg_quote_ident(name: &[u8]) -> Vec<u8> {
    let mut nul = Vec::with_capacity(name.len() + 1);
    nul.extend_from_slice(name);
    nul.push(0);
    // SAFETY: `nul` is NUL-terminated and `sift_flip7_quote_identifier` wraps `quote_identifier`.
    let q_ptr = unsafe { sift_flip7_quote_identifier(nul.as_ptr().cast()) };
    if q_ptr.is_null() {
        return name.to_vec();
    }
    // SAFETY: `q_ptr` is NUL-terminated.
    unsafe { CStr::from_ptr(q_ptr) }.to_bytes().to_vec()
}

fn alloc_cstr_cur(bytes: &[u8]) -> *mut c_char {
    // SAFETY: allocates NUL-terminated buffer in `CurrentMemoryContext`.
    let p = unsafe { host_alloc_in(ptr::null_mut(), bytes.len() + 1, 1, false) }.cast::<u8>();
    if p.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `p` has `bytes.len() + 1` writable bytes.
    unsafe {
        if !bytes.is_empty() {
            ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        }
        *p.add(bytes.len()) = 0;
    }
    p.cast::<c_char>()
}

/// Rewrites `from -> to` in a list-syntax option string; returns null when unchanged.
///
/// # Safety
/// All pointers must be valid NUL-terminated C strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_names_list_option(
    option: *const c_char,
    text: *const c_char,
    from: *const c_char,
    to: *const c_char,
) -> *mut c_char {
    if option.is_null() || text.is_null() || from.is_null() || to.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: caller passes valid NUL-terminated C strings.
    let (opt, txt, f, t) = unsafe {
        (
            CStr::from_ptr(option).to_str().unwrap_or(""),
            CStr::from_ptr(text).to_bytes(),
            CStr::from_ptr(from).to_bytes(),
            CStr::from_ptr(to).to_bytes(),
        )
    };
    let Some(r) = find_option_ref(opt, None) else {
        return ptr::null_mut();
    };
    if !is_list_mode(r.mode) {
        return ptr::null_mut();
    }
    rewrite_names(txt, r.mode, r.auto_prefix, f, t, pg_quote_ident)
        .map_or(ptr::null_mut(), |v| alloc_cstr_cur(&v))
}

/// Rewrites `text` for option `option` (scoped by optional `amname`) under name change `c`.
///
/// # Safety
/// `option`, `text`, and `c` must be valid pointers; `amname` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_names_rewrite_option_for_am(
    option: *const c_char,
    amname: *const c_char,
    text: *const c_char,
    host: u32,
    c: *const SiftNameChange,
) -> *mut c_char {
    if option.is_null() || text.is_null() || c.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `option` and `c` are valid; `amname` is null or NUL-terminated.
    let (opt, am, ch) = unsafe {
        (
            CStr::from_ptr(option).to_str().unwrap_or(""),
            if amname.is_null() {
                None
            } else {
                CStr::from_ptr(amname).to_str().ok()
            },
            &*c,
        )
    };
    let Some(r) = find_option_ref(opt, am) else {
        return ptr::null_mut();
    };
    match r.mode {
        // SAFETY: structured rewriters delegate to PG parser hooks wrapped in `PG_TRY`.
        NamesMode::Connect => unsafe { sift_flip7_names_connect_text(text, host, c) },
        // SAFETY: structured rewriters delegate to PG parser hooks wrapped in `PG_TRY`.
        NamesMode::Scope => unsafe { sift_flip7_names_scope_text(text, host, c) },
        // SAFETY: structured rewriters delegate to PG parser hooks wrapped in `PG_TRY`.
        NamesMode::Pairs => unsafe { sift_flip7_names_pairs_text(text, host, c) },
        // SAFETY: structured rewriters delegate to PG parser hooks wrapped in `PG_TRY`.
        NamesMode::ListLookup => unsafe { sift_flip7_names_list_lookup_text(text, host, c) },
        _ => {
            if ch.kind == SiftNameKind::Column
                && host == ch.relid
                && !ch.from.is_null()
                && !ch.to.is_null()
            {
                // SAFETY: valid NUL-terminated strings.
                let (txt, f, t) = unsafe {
                    (
                        CStr::from_ptr(text).to_bytes(),
                        CStr::from_ptr(ch.from).to_bytes(),
                        CStr::from_ptr(ch.to).to_bytes(),
                    )
                };
                rewrite_names(txt, r.mode, r.auto_prefix, f, t, pg_quote_ident)
                    .map_or(ptr::null_mut(), |v| alloc_cstr_cur(&v))
            } else {
                ptr::null_mut()
            }
        }
    }
}

/// Rewrites a structured reference option (`connect`, `scope`, `pairs`, `list_lookup`) for `c`.
///
/// # Safety
/// `name`, `text`, and `c` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_names_renamed_option(
    name: *const c_char,
    text: *const c_char,
    host: u32,
    c: *const SiftNameChange,
) -> *mut c_char {
    if name.is_null() || text.is_null() || c.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `name` is NUL-terminated.
    let opt = unsafe { CStr::from_ptr(name) }.to_str().unwrap_or("");
    let Some(r) = find_option_ref(opt, None) else {
        return ptr::null_mut();
    };
    if is_list_mode(r.mode) {
        return ptr::null_mut();
    }
    // SAFETY: delegates to `sift_rs_names_rewrite_option_for_am`.
    unsafe { sift_rs_names_rewrite_option_for_am(name, ptr::null(), text, host, c) }
}

/// Returns whether option `option` with value `text` on table `host` names `column`.
///
/// # Safety
/// `option`, `text`, and `column` must be valid NUL-terminated C strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_names_option_names_column(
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
    // SAFETY: delegates to `sift_names_renamed_option` and `sift_names_list_option`.
    unsafe {
        !sift_names_renamed_option(option, text, host, &c).is_null()
            || !sift_names_list_option(option, text, column, column).is_null()
    }
}

/// Returns a PostgreSQL `List *` of rewritten `DefElem` options for `index` under `c`.
///
/// # Safety
/// `index` must be a valid PostgreSQL `Relation` and `c` must be a valid `SiftNameChange`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_names_renamed_options(
    index: *mut c_void,
    c: *const SiftNameChange,
) -> *mut c_void {
    // SAFETY: reads reloptions from PG syscache inside `PG_TRY` and calls back into Rust rewriter.
    unsafe { sift_flip7_names_renamed_options_walk(index, c) }
}
