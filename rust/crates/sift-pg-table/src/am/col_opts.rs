#[cfg(not(all(feature = "testing", feature = "host-pg")))]
use crate::host_helpers::host_limit;
use crate::host_helpers::host_strdup_bytes;
use core::ffi::CStr;
use core::ffi::c_int;
use core::ptr;
use sift_abi::format::{SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST, SIFT_KEY_ORDER_MAX};
use sift_col_am::dispatch::{SiftColSqlFn, SqlAcl};
use sift_col_am::options::{SIFT_F2_KLL_MAX_COLS, SIFT_KLL_K_MAX};
use sift_col_api::ident_take;
use sift_host::SiftError;
#[cfg(all(feature = "testing", feature = "host-pg"))]
unsafe extern "C" {
    fn sift_r3_f1_limit_get(name: *const core::ffi::c_char, def: i64) -> i64;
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
const KEY_ORDER_SYNTAX: &core::ffi::CStr =
    c"a list of column names, each with an optional ASC or DESC and NULLS FIRST or NULLS LAST ('group, key' for two)";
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
    let nf = if nulls_said { nulls_first } else { desc && !table };
    let flags = (if desc { SIFT_KEY_DESC as u8 } else { 0 }) | (if nf { SIFT_KEY_NULLS_FIRST as u8 } else { 0 });
    Ok(Some((name, flags)))
}
pub fn sift_rs_key_order_parse(
    text: &CStr,
    items: &mut [CSiftKeyOrderItem],
    table: bool,
) -> Result<Result<usize, &'static CStr>, SiftError> {
    let bytes = text.to_bytes();
    let max_cols =
        opt_limit(if table { c"tbl_key_order_cols" } else { c"key_order_cols" }, SIFT_KEY_ORDER_MAX as i64) as usize;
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
            return Ok(Err(KEY_ORDER_SYNTAX));
        };
        let item = items.get_mut(count).ok_or_else(|| SiftError::invariant("key order output buffer too short"))?;
        let name = unsafe { host_strdup_bytes(ptr::null_mut(), name.as_bytes()) };
        if name.is_null() {
            return Err(SiftError::oom("out of memory", String::new()));
        }
        *item = CSiftKeyOrderItem { name, flags };
        count += 1;
        if split >= rest.len() {
            return Ok(Ok(count));
        }
        rest = &rest[split + 1..];
    }
}
pub fn sift_skip_index_syntax(value: &CStr) -> Option<&'static CStr> {
    let Ok(mut rest) = value.to_str() else {
        return Some(c"an item is 'column: bloom' or 'column: trigram'");
    };
    while !rest.is_empty() {
        let Ok((name, after_name)) = ident_take(rest, ":,") else {
            return Some(c"an item is 'column: bloom' or 'column: trigram'");
        };
        let Some(after_colon) = after_name.strip_prefix(':') else {
            return Some(c"an item is 'column: bloom' or 'column: trigram'");
        };
        if name.is_empty() {
            return Some(c"an item is 'column: bloom' or 'column: trigram'");
        }
        let after_ws = after_colon.trim_start_matches(|c: char| c.is_ascii_whitespace());
        let after_kind = if let Some(s) = after_ws.strip_prefix("bloom") {
            s
        } else if let Some(s) = after_ws.strip_prefix("trigram") {
            s
        } else {
            return Some(c"the kind of a skipping index is bloom or trigram");
        };
        let after_kw = after_kind.trim_start_matches(|c: char| c.is_ascii_whitespace());
        if let Some(next) = after_kw.strip_prefix(',') {
            if next.is_empty() {
                return Some(c"an item is 'column: bloom' or 'column: trigram'");
            }
            rest = next;
        } else if !after_kw.is_empty() {
            return Some(c"the items are separated by commas");
        } else {
            break;
        }
    }
    None
}
pub fn sift_col_paths_auto(opt: &CStr) -> bool {
    opt == c"auto" || opt.to_bytes().starts_with(b"auto:")
}
pub fn sift_rs_col_paths_strip(opt: &CStr) -> &CStr {
    if opt == c"auto" {
        return c"";
    }
    if let Some(rest) = opt.to_bytes().strip_prefix(b"auto:") {
        return &opt[5 + rest.iter().take_while(|&&b| b == b' ').count()..];
    }
    opt
}
pub fn sift_rs_col_key_cut_strip(v: &CStr) -> &CStr {
    match v.to_bytes() {
        b"auto" | b"off" => c"",
        [b'a', b'u', b't', b'o', b':', ..] => &v[5..],
        _ => v,
    }
}
pub fn sift_rs_col_sketch_validate(flags: &[bool], ks: &[u16]) -> Result<(), SiftError> {
    let n = flags.len();
    if n != ks.len() {
        return Err(SiftError::invariant("sketch flags and accuracy lengths differ"));
    }
    let max_kll = opt_limit(c"kll_cols", SIFT_F2_KLL_MAX_COLS as i64) as u32;
    if n > 2 * max_kll as usize {
        return Err(SiftError::limit(
            format!("sketches names {n} columns, at most {}", 2 * max_kll),
            "Name fewer columns in the sketches option.",
        ));
    }
    let k_max = opt_limit(c"kll_k_max", SIFT_KLL_K_MAX as i64) as u32;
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
