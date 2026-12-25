//! Live C-ABI FFI replacement for `src/col/am/{key_order,options_read,sql_dispatch,key_attrs,exec_hooks}.c`.
//!
//! Backed by `sift-col-am::{options, dispatch}` and `sift-col-api::ident_take`.

use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::format::SIFT_KEY_DESC;
use sift_abi::format::SIFT_KEY_NULLS_FIRST;
use sift_abi::format::SIFT_KEY_ORDER_MAX;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_col_am::dispatch::{SiftColSqlFn, SqlAcl};
use sift_col_am::options::{SIFT_F2_KLL_MAX_COLS, SIFT_KLL_K_MAX};
use sift_col_api::ident_take;
use sift_host::SiftError;

#[cfg(not(all(feature = "testing", feature = "host-pg")))]
use crate::am_table_ffi::host_helpers::host_limit;
use crate::am_table_ffi::host_helpers::{cstr_bytes, host_strdup_bytes};
use crate::ffi_guard;
use crate::guard::opt_slice;

#[cfg(all(feature = "testing", feature = "host-pg"))]
unsafe extern "C" {
    fn sift_r3_f1_limit_get(name: *const c_char, def: i64) -> i64;
}

#[inline]
pub(crate) fn opt_limit(name: &core::ffi::CStr, default_val: i64) -> i64 {
    #[cfg(all(feature = "testing", feature = "host-pg"))]
    {
        // SAFETY: `name` is a valid static NUL-terminated C string.
        unsafe { sift_r3_f1_limit_get(name.as_ptr(), default_val) }
    }
    #[cfg(not(all(feature = "testing", feature = "host-pg")))]
    {
        host_limit(name, default_val)
    }
}

/// C-ABI layout matching `SiftKeyOrderItem` (`src/col/api/rel.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftKeyOrderItem {
    pub name: *mut c_char,
    pub flags: u8,
}

const KEY_ORDER_SYNTAX: &core::ffi::CStr = c"a list of column names, each with an optional ASC or DESC and NULLS FIRST or NULLS LAST ('group, key' for two)";

#[inline]
fn last_word(s: &[u8]) -> Option<(&[u8], &[u8])> {
    let mut b = s.len();
    while b > 0 && s[b - 1].is_ascii_alphabetic() {
        b -= 1;
    }
    if b == s.len() || b == 0 || !s[b - 1].is_ascii_whitespace() {
        return None;
    }
    let word = &s[b..];
    let mut before = b;
    while before > 0 && s[before - 1].is_ascii_whitespace() {
        before -= 1;
    }
    Some((word, &s[..before]))
}

fn parse_key_order_item(raw: &[u8], table: bool) -> Result<Option<(String, u8)>, SiftError> {
    let mut end = raw.len();
    while end > 0 && raw[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    let mut cur = &raw[..end];
    let mut desc = false;
    let mut nulls_first = false;
    let mut nulls_said = false;

    if let Some((w, before)) = last_word(cur)
        && (w.eq_ignore_ascii_case(b"first") || w.eq_ignore_ascii_case(b"last"))
    {
        nulls_first = w.eq_ignore_ascii_case(b"first");
        nulls_said = true;
        let Some((nw, nbefore)) = last_word(before) else {
            return Ok(None);
        };
        if !nw.eq_ignore_ascii_case(b"nulls") {
            return Ok(None);
        }
        cur = nbefore;
    }
    if let Some((w, before)) = last_word(cur)
        && (w.eq_ignore_ascii_case(b"asc") || w.eq_ignore_ascii_case(b"desc"))
    {
        desc = w.eq_ignore_ascii_case(b"desc");
        cur = before;
    }
    let Ok(text) = core::str::from_utf8(cur) else {
        return Ok(None);
    };
    let (name, rest) = match ident_take(text, "") {
        Ok(v) => v,
        Err(SiftError::InvalidParam { msg })
            if msg.starts_with("invalid list of column names:") =>
        {
            return Err(SiftError::InvalidParam { msg });
        }
        Err(_) => return Ok(None),
    };
    if name.is_empty() || !rest.is_empty() {
        return Ok(None);
    }
    let nf = if nulls_said {
        nulls_first
    } else {
        desc && !table
    };
    let flags = (if desc { SIFT_KEY_DESC as u8 } else { 0 })
        | (if nf { SIFT_KEY_NULLS_FIRST as u8 } else { 0 });
    Ok(Some((name, flags)))
}

/// Parses `key_order` text into `items[0..*n]`, returning `SiftStatus::ErrLimit` on max_cols
/// overflow (exact PG error/detail/hint) or setting `*syntax_err_out` on syntax error.
///
/// # Safety
/// `text`, `items`, `n_out`, and `syntax_err_out` must be valid pointers; `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_key_order_parse(
    text: *const c_char,
    items: *mut CSiftKeyOrderItem,
    n_out: *mut c_int,
    table: bool,
    syntax_err_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees `text` is a valid C string and output pointers are writable.
        let bytes = unsafe {
            *n_out = 0;
            *syntax_err_out = ptr::null();
            cstr_bytes(text)
        };
        let max_cols = opt_limit(
            if table {
                c"tbl_key_order_cols"
            } else {
                c"key_order_cols"
            },
            SIFT_KEY_ORDER_MAX as i64,
        ) as usize;
        let mut count = 0usize;
        let mut pos = 0usize;

        loop {
            let start = pos;
            let mut quoted = false;
            while pos < bytes.len() && (quoted || bytes[pos] != b',') {
                if bytes[pos] == b'"' {
                    quoted = !quoted;
                }
                pos += 1;
            }
            if count >= max_cols {
                if table {
                    return Err(SiftError::Limit {
                        msg: format!("key_order names more than {max_cols} columns"),
                        detail: String::new(),
                        hint: format!("Name at most {max_cols} columns in key_order."),
                    });
                }
                return Err(SiftError::Limit {
                    msg: format!("key_order lists more than {max_cols} columns"),
                    detail: format!("SIFT_KEY_ORDER_MAX is {max_cols}."),
                    hint: String::new(),
                });
            }
            let Some((name, flags)) = parse_key_order_item(&bytes[start..pos], table)? else {
                // SAFETY: caller guarantees `syntax_err_out` is writable.
                unsafe { *syntax_err_out = KEY_ORDER_SYNTAX.as_ptr() };
                return Ok(());
            };
            // SAFETY: allocates NUL-terminated string in `CurrentMemoryContext`; `count < max_cols` and `n_out` is writable.
            unsafe {
                let c_name = host_strdup_bytes(ptr::null_mut(), name.as_bytes());
                *items.add(count) = CSiftKeyOrderItem {
                    name: c_name,
                    flags,
                };
                count += 1;
                *n_out = count as c_int;
            }
            if pos >= bytes.len() {
                return Ok(());
            }
            pos += 1;
        }
    })
}

/// Validates `skip_index` syntax (`'col: bloom, col2: trigram'`).
/// Returns NULL when valid, or a static C error string.
///
/// # Safety
/// `value` must be a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_skip_index_syntax(value: *const c_char) -> *const c_char {
    // SAFETY: caller guarantees `value` is a valid C string.
    let Ok(mut rest) = core::str::from_utf8(unsafe { cstr_bytes(value) }) else {
        return c"an item is 'column: bloom' or 'column: trigram'".as_ptr();
    };
    while !rest.is_empty() {
        let Ok((name, after_name)) = ident_take(rest, ":,") else {
            return c"an item is 'column: bloom' or 'column: trigram'".as_ptr();
        };
        let Some(after_colon) = after_name.strip_prefix(':') else {
            return c"an item is 'column: bloom' or 'column: trigram'".as_ptr();
        };
        if name.is_empty() {
            return c"an item is 'column: bloom' or 'column: trigram'".as_ptr();
        }
        let after_ws = after_colon.trim_start_matches(|c: char| c.is_ascii_whitespace());
        let after_kind = if let Some(s) = after_ws.strip_prefix("bloom") {
            s
        } else if let Some(s) = after_ws.strip_prefix("trigram") {
            s
        } else {
            return c"the kind of a skipping index is bloom or trigram".as_ptr();
        };
        let after_kw = after_kind.trim_start_matches(|c: char| c.is_ascii_whitespace());
        if let Some(next) = after_kw.strip_prefix(',') {
            if next.is_empty() {
                return c"an item is 'column: bloom' or 'column: trigram'".as_ptr();
            }
            rest = next;
        } else if !after_kw.is_empty() {
            return c"the items are separated by commas".as_ptr();
        } else {
            break;
        }
    }
    ptr::null()
}

/// Returns true if `opt` is `"auto"` or begins with `"auto:"`.
///
/// # Safety
/// `opt` must be a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_paths_auto(opt: *const c_char) -> bool {
    // SAFETY: caller guarantees `opt` is a valid C string.
    let bytes = unsafe { cstr_bytes(opt) };
    bytes == b"auto" || bytes.starts_with(b"auto:")
}

/// Strips optional `"auto:"` prefix (and spaces after `:`) from a `paths` option pointer.
///
/// # Safety
/// `opt` must be a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_paths_strip(opt: *const c_char) -> *const c_char {
    // SAFETY: caller guarantees `opt` is a valid C string.
    let bytes = unsafe { cstr_bytes(opt) };
    if bytes == b"auto" {
        return c"".as_ptr();
    }
    if bytes.starts_with(b"auto:") {
        let mut off = 5usize;
        while off < bytes.len() && bytes[off] == b' ' {
            off += 1;
        }
        // SAFETY: `off <= bytes.len()` stays within `opt`'s NUL-terminated buffer.
        return unsafe { opt.add(off) };
    }
    opt
}

/// Strips `"auto:"` / `"auto"` / `"off"` from a `key_cut` option string pointer.
///
/// # Safety
/// `v` must be a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_key_cut_strip(v: *const c_char) -> *const c_char {
    // SAFETY: caller guarantees `v` is a valid C string.
    let bytes = unsafe { cstr_bytes(v) };
    if bytes.starts_with(b"auto:") {
        // SAFETY: `5 <= bytes.len()`.
        return unsafe { v.add(5) };
    }
    if bytes == b"auto" || bytes == b"off" {
        return c"".as_ptr();
    }
    v
}

/// Validates parsed KLL/sketch column counts and `k` accuracy limits (`sift_col_sketch_columns`).
///
/// # Safety
/// `kll_flags` and `k_vals` must each have `n` readable elements; `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_sketch_validate(
    n: u32,
    kll_flags: *const bool,
    k_vals: *const u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let max_kll = opt_limit(c"kll_cols", SIFT_F2_KLL_MAX_COLS as i64) as u32;
        if n > 2 * max_kll {
            return Err(SiftError::limit(
                format!("sketches names {n} columns, at most {}", 2 * max_kll),
                "Name fewer columns in the sketches option.",
            ));
        }
        let k_max = opt_limit(c"kll_k_max", SIFT_KLL_K_MAX as i64) as u32;
        // SAFETY: caller guarantees `kll_flags` and `k_vals` have `n` readable elements when non-null.
        let (flags, ks) = unsafe {
            (
                opt_slice(kll_flags, n as usize),
                opt_slice(k_vals, n as usize),
            )
        };
        let mut nkll = 0u32;
        for (&is_kll, &k_val) in flags.iter().zip(ks.iter()) {
            if is_kll {
                if u32::from(k_val) > k_max {
                    return Err(SiftError::limit(
                        format!("kll sketch accuracy {k_val} is above the limit {k_max}"),
                        format!("Use a k value of at most {k_max}."),
                    ));
                }
                nkll += 1;
            }
        }
        if nkll > max_kll {
            return Err(SiftError::limit(
                format!("sketches names {nkll} kll columns, at most {max_kll}"),
                "Name fewer columns in kll(...).",
            ));
        }
        Ok(())
    })
}

/// Returns true iff `sql_fn` (matching `SiftColSqlFn` enum) requires MAINTAIN privilege
/// rather than INSPECT (`sift-col-am::dispatch::SiftColSqlFn::acl`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_col_sql_requires_maintain(sql_fn: c_int) -> bool {
    let f = match sql_fn {
        0 => SiftColSqlFn::Space,
        1 => SiftColSqlFn::Extents,
        2 => SiftColSqlFn::ShrinkHistory,
        3 => SiftColSqlFn::IndexInfo,
        4 => SiftColSqlFn::Segments,
        5 => SiftColSqlFn::Leaves,
        6 => SiftColSqlFn::Sections,
        7 => SiftColSqlFn::Verify,
        8 => SiftColSqlFn::Maintain,
        9 => SiftColSqlFn::MaintenanceDue,
        10 => SiftColSqlFn::MaintenanceStatus,
        11 => SiftColSqlFn::Tracking,
        12 => SiftColSqlFn::WorkerState,
        13 => SiftColSqlFn::WorkerHistory,
        14 => SiftColSqlFn::Refresh,
        15 => SiftColSqlFn::Clustering,
        _ => SiftColSqlFn::Choices,
    };
    f.required_acl() == SqlAcl::Maintain
}
