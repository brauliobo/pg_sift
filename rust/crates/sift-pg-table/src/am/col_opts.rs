#[cfg(not(all(feature = "testing", feature = "host-pg")))]
use crate::host_helpers::host_limit;
use crate::host_helpers::{cstr_bytes, host_strdup_bytes};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::format::{SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST, SIFT_KEY_ORDER_MAX};
use sift_col_am::dispatch::{SiftColSqlFn, SqlAcl};
use sift_col_am::options::{SIFT_F2_KLL_MAX_COLS, SIFT_KLL_K_MAX};
use sift_col_api::ident_take;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
#[cfg(all(feature = "testing", feature = "host-pg"))]
unsafe extern "C" {
    fn sift_r3_f1_limit_get(name: *const c_char, def: i64) -> i64;
}
#[inline]
pub fn opt_limit(name: &core::ffi::CStr, default_val: i64) -> i64 {
    #[cfg(all(feature = "testing", feature = "host-pg"))]
    {
        unsafe { sift_r3_f1_limit_get(name.as_ptr(), default_val) }
    }
    #[cfg(not(all(feature = "testing", feature = "host-pg")))]
    {
        host_limit(name, default_val)
    }
}
pub use sift_pg_col::host::types::CSiftKeyOrderItem;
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
    let (mut desc, mut nulls_first, mut nulls_said) = (false, false, false);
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
        Err(err) if matches!(err.kind(), sift_host::SiftErrorKind::InvalidParam { msg } if msg.starts_with("invalid list of column names:")) =>
        {
            return Err(err);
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
pub unsafe fn sift_rs_key_order_parse(
    text: *const c_char,
    items: *mut CSiftKeyOrderItem,
    n_out: *mut c_int,
    table: bool,
    syntax_err_out: *mut *const c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let bytes = {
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
        let mut rest = bytes;
        loop {
            let mut quoted = false;
            let split = rest
                .iter()
                .position(|&b| {
                    if b == b'"' {
                        quoted = !quoted;
                    }
                    !quoted && b == b','
                })
                .unwrap_or(rest.len());
            if count >= max_cols {
                if table {
                    return Err(SiftError::limit(
                        format!("key_order names more than {max_cols} columns"),
                        format!("Name at most {max_cols} columns in key_order."),
                    ));
                }
                return Err(SiftError::limit_with_detail(
                    format!("key_order lists more than {max_cols} columns"),
                    format!("SIFT_KEY_ORDER_MAX is {max_cols}."),
                ));
            }
            let Some((name, flags)) = parse_key_order_item(&rest[..split], table)? else {
                *syntax_err_out = KEY_ORDER_SYNTAX.as_ptr();
                return Ok(());
            };
            let c_name = host_strdup_bytes(ptr::null_mut(), name.as_bytes());
            items.add(count).write(CSiftKeyOrderItem {
                name: c_name,
                flags,
            });
            count += 1;
            *n_out = count as i32;
            if split >= rest.len() {
                return Ok(());
            }
            rest = &rest[split + 1..];
        }
    }
}
pub unsafe fn sift_skip_index_syntax(value: *const c_char) -> *const c_char {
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
pub unsafe fn sift_col_paths_auto(opt: *const c_char) -> bool {
    let bytes = unsafe { cstr_bytes(opt) };
    bytes == b"auto" || bytes.starts_with(b"auto:")
}
pub unsafe fn sift_rs_col_paths_strip(opt: *const c_char) -> *const c_char {
    unsafe {
        let bytes = cstr_bytes(opt);
        if bytes == b"auto" {
            return c"".as_ptr();
        }
        if bytes.starts_with(b"auto:") {
            let off = 5 + bytes[5..]
                .iter()
                .position(|&b| b != b' ')
                .unwrap_or(bytes.len() - 5);
            return opt.add(off);
        }
        opt
    }
}
pub unsafe fn sift_rs_col_key_cut_strip(v: *const c_char) -> *const c_char {
    unsafe {
        let bytes = cstr_bytes(v);
        if bytes.starts_with(b"auto:") {
            return v.add(5);
        }
        if bytes == b"auto" || bytes == b"off" {
            return c"".as_ptr();
        }
        v
    }
}
pub unsafe fn sift_rs_col_sketch_validate(
    n: u32,
    kll_flags: *const bool,
    k_vals: *const u16,
) -> Result<(), sift_host::SiftError> {
    let max_kll = opt_limit(c"kll_cols", SIFT_F2_KLL_MAX_COLS as i64) as u32;
    if n > 2 * max_kll {
        return Err(SiftError::limit(
            format!("sketches names {n} columns, at most {}", 2 * max_kll),
            "Name fewer columns in the sketches option.",
        ));
    }
    let k_max = opt_limit(c"kll_k_max", SIFT_KLL_K_MAX as i64) as u32;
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
}
pub fn sift_rs_col_sql_requires_maintain(sql_fn: c_int) -> bool {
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
