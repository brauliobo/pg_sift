#![forbid(unsafe_code)]

//! Canonical identifier, leaf-label, leaf-list, and `key_order` option parsing
//! (`src/col/api/ident.{c,h}`, `src/col/ffi.h`).

use sift_abi::format::SIFT_KEY_ORDER_MAX;
pub use sift_abi::format::{SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST};
use sift_host::SiftError;

/// Reads one name from an option list up to any byte in `stops` (or end of string),
/// mirroring `sift_ident_take` in `src/col/api/ident.c`.
///
/// Leading and trailing ASCII whitespace around an unquoted name are trimmed; a
/// double-quoted name preserves internal whitespace and unescapes `""` -> `"`.
/// Returns `(name, rest)` where `rest` starts on the stop delimiter or is empty.
pub fn ident_take<'a>(input: &'a str, stops: &str) -> Result<(String, &'a str), SiftError> {
    let s = input.trim_start_matches(|c: char| c.is_ascii_whitespace());
    if let Some(after_open) = s.strip_prefix('"') {
        let mut name = String::new();
        let bytes = after_open.as_bytes();
        let mut i = 0usize;
        let mut closed = false;
        while i < bytes.len() {
            if bytes[i] == b'"' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                    name.push('"');
                    i += 2;
                    continue;
                }
                i += 1;
                closed = true;
                break;
            }
            let ch = after_open[i..]
                .chars()
                .next()
                .ok_or_else(|| SiftError::InvalidParam {
                    msg: "invalid UTF-8 in quoted identifier".to_owned(),
                })?;
            name.push(ch);
            i += ch.len_utf8();
        }
        if !closed {
            return Err(SiftError::InvalidParam {
                msg: format!(
                    "invalid list of column names: the quote that opens at \"{s}\" is not closed"
                ),
            });
        }
        let rest = after_open[i..].trim_start_matches(|c: char| c.is_ascii_whitespace());
        if let Some(first) = rest.chars().next()
            && !stops.contains(first)
        {
            return Err(SiftError::InvalidParam {
                msg: format!("invalid list of column names: \"{rest}\" follows a quoted name"),
            });
        }
        Ok((name, rest))
    } else {
        let end = s.find(|c: char| stops.contains(c)).unwrap_or(s.len());
        let name = s[..end].trim_end_matches(|c: char| c.is_ascii_whitespace());
        Ok((name.to_owned(), &s[end..]))
    }
}

/// Parses a comma-separated list of column/leaf names (optionally prefixed with `"auto:"`).
pub fn parse_ident_list(opt: &str) -> Result<(bool, Vec<String>), SiftError> {
    let trimmed = opt.trim();
    let (automatic, mut rest) = if let Some(after) = trimmed.strip_prefix("auto:") {
        (true, after.trim())
    } else if trimmed.eq_ignore_ascii_case("auto") {
        return Ok((true, Vec::new()));
    } else {
        (false, trimmed)
    };
    if rest.is_empty() {
        return Ok((automatic, Vec::new()));
    }
    let mut out = Vec::new();
    loop {
        let (name, next) = ident_take(rest, ",")?;
        if name.is_empty() {
            return Err(SiftError::InvalidParam {
                msg: "invalid list of column names: empty entry".to_owned(),
            });
        }
        out.push(name);
        if next.is_empty() {
            break;
        }
        rest = &next[1..];
    }
    Ok((automatic, out))
}

/// Quotes an identifier when it contains spaces, commas, quotes, or semicolons.
pub fn format_ident(name: &str) -> String {
    let needs_quote = name.is_empty()
        || name.bytes().any(|b| {
            b.is_ascii_whitespace() || matches!(b, b',' | b'"' | b';' | b':' | b'(' | b')')
        });
    if !needs_quote {
        return name.to_owned();
    }
    let mut out = String::with_capacity(name.len() + 2);
    out.push('"');
    for ch in name.chars() {
        if ch == '"' {
            out.push('"');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

/// One parsed entry of `key_order` (`SiftKeyOrderItem`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KeyOrderItem {
    pub name: String,
    pub flags: u8,
}

impl KeyOrderItem {}

/// Parses `key_order` (`"name [ASC | DESC] [NULLS FIRST | NULLS LAST], ..."`).
///
/// Mirrors `sift_key_order_parse`: for indexes, `DESC` defaults to `NULLS FIRST`
/// (PostgreSQL default); for `table = true`, both directions default to `NULLS LAST`.
pub fn parse_key_order(text: &str, table: bool) -> Result<Vec<KeyOrderItem>, SiftError> {
    let trimmed = text.trim();
    let body = trimmed.strip_prefix("auto:").map_or(trimmed, str::trim);
    if body.is_empty() || body.eq_ignore_ascii_case("auto") || body.eq_ignore_ascii_case("off") {
        return Ok(Vec::new());
    }
    let mut items = Vec::new();
    let mut rest = body;
    loop {
        if items.len() >= SIFT_KEY_ORDER_MAX {
            return Err(SiftError::InvalidParam {
                msg: format!("key_order accepts at most {SIFT_KEY_ORDER_MAX} columns"),
            });
        }
        let (name, after_name) = ident_take(rest, ", \t\r\n")?;
        if name.is_empty() {
            return Err(SiftError::InvalidParam {
                msg: "key_order contains an empty column name".to_owned(),
            });
        }
        let comma_pos = after_name.find(',').unwrap_or(after_name.len());
        let mods = after_name[..comma_pos].trim();
        let mut desc = false;
        let mut dir_set = false;
        let mut nulls_first = false;
        let mut nulls_set = false;
        let mut toks = mods.split_ascii_whitespace();
        while let Some(tok) = toks.next() {
            if tok.eq_ignore_ascii_case("ASC") && !dir_set && !nulls_set {
                desc = false;
                dir_set = true;
            } else if tok.eq_ignore_ascii_case("DESC") && !dir_set && !nulls_set {
                desc = true;
                dir_set = true;
            } else if tok.eq_ignore_ascii_case("NULLS") && !nulls_set {
                let Some(which) = toks.next() else {
                    return Err(SiftError::InvalidParam {
                        msg: "expected FIRST or LAST after NULLS in key_order".to_owned(),
                    });
                };
                if which.eq_ignore_ascii_case("FIRST") {
                    nulls_first = true;
                } else if which.eq_ignore_ascii_case("LAST") {
                    nulls_first = false;
                } else {
                    return Err(SiftError::InvalidParam {
                        msg: format!("unexpected token \"{which}\" after NULLS in key_order"),
                    });
                }
                nulls_set = true;
            } else {
                return Err(SiftError::InvalidParam {
                    msg: format!("unexpected modifier \"{tok}\" in key_order"),
                });
            }
        }
        if !nulls_set {
            nulls_first = !table && desc;
        }
        let flags = if desc { SIFT_KEY_DESC as u8 } else { 0 }
            | if nulls_first {
                SIFT_KEY_NULLS_FIRST as u8
            } else {
                0
            };
        items.push(KeyOrderItem { name, flags });
        if comma_pos == after_name.len() {
            break;
        }
        rest = &after_name[comma_pos + 1..];
    }
    Ok(items)
}
