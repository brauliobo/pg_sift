#![forbid(unsafe_code)]

//! Canonical identifier, leaf-label, leaf-list, and `key_order` option parsing
//! (`src/col/api/ident.{c,h}`, `src/col/api/rel.h`).

use sift_abi::format::SIFT_KEY_ORDER_MAX;
pub use sift_abi::format::{SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST};
use sift_host::SiftError;

use crate::schema::{ColDef, ColSchema};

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

/// Checks whether an option list (`"a, b"` or `"auto: a, b"`) names `target`.
pub fn ident_list_has(list: &str, target: &str) -> bool {
    parse_ident_list(list)
        .map(|(_, names)| names.iter().any(|n| n == target))
        .unwrap_or(false)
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

/// Formats `"the sift_col column \"name\", path p"` for diagnostic messages (`sift_cleaf_label`).
pub fn format_leaf_label(def: Option<&ColDef>) -> String {
    match def {
        Some(d) => match d.name.as_deref() {
            Some(name) if !d.path.is_empty() => {
                format!("the sift_col column \"{name}\", path {}", d.path)
            }
            Some(name) => format!("the sift_col column \"{name}\""),
            None => "a sift_col column".to_owned(),
        },
        None => "a sift_col column".to_owned(),
    }
}

/// Resolves a comma-separated option list against `schema` (or syntax-checks if `schema` is `None`),
/// setting `selected[col_id] = true` for each matched leaf (`sift_cpagg_leaf_list`).
pub fn resolve_leaf_list<F>(
    opt: &str,
    schema: Option<&ColSchema>,
    names: &[&str],
    selected: &mut [bool],
    mut ok: F,
    bad_reason: &str,
) -> Result<(), SiftError>
where
    F: FnMut(&ColSchema, &ColDef) -> bool,
{
    let (_, items) = parse_ident_list(opt)?;
    let Some(sc) = schema else {
        return Ok(());
    };
    if selected.len() < sc.ncols() {
        return Err(SiftError::InvalidParam {
            msg: "leaf selection buffer smaller than schema".to_owned(),
        });
    }
    for item in items {
        let mut matched = None;
        for (i, def) in sc.cols.iter().enumerate() {
            let col_name = names.get(i).copied().or(def.name.as_deref()).unwrap_or("");
            if col_name == item || (!def.path.is_empty() && def.path == item) {
                matched = Some(i);
                break;
            }
        }
        let Some(idx) = matched else {
            return Err(SiftError::InvalidParam {
                msg: format!("column \"{item}\" is not a leaf of the index"),
            });
        };
        if !ok(sc, &sc.cols[idx]) {
            return Err(SiftError::InvalidParam {
                msg: format!("column \"{item}\" {bad_reason}"),
            });
        }
        selected[idx] = true;
    }
    Ok(())
}

/// One parsed entry of `key_order` (`SiftKeyOrderItem`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KeyOrderItem {
    pub name: String,
    pub flags: u8,
}

impl KeyOrderItem {
    #[inline]
    pub const fn is_desc(&self) -> bool {
        (self.flags & (SIFT_KEY_DESC as u8)) != 0
    }

    #[inline]
    pub const fn is_nulls_first(&self) -> bool {
        (self.flags & (SIFT_KEY_NULLS_FIRST as u8)) != 0
    }
}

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

/// Parses `fk -> [schema.]table(...)` up to the opening `(`, returning
/// `(fk, schema, table, rest)`.
pub fn parse_fk_target(
    input: &str,
    missing_arrow_msg: impl FnOnce() -> String,
) -> Result<(String, Option<String>, String, &str), SiftError> {
    let (fk, after_fk) = ident_take(input, "- \t\r\n")?;
    let after_arrow = after_fk
        .trim_start()
        .strip_prefix("->")
        .ok_or_else(|| SiftError::InvalidParam {
            msg: missing_arrow_msg(),
        })?
        .trim_start();
    let (first, after_first) = ident_take(after_arrow, ".(")?;
    let (schema, table, rest) = if let Some(after_dot) = after_first.strip_prefix('.') {
        let (tbl, next) = ident_take(after_dot, "(")?;
        (Some(first), tbl, next)
    } else {
        (None, first, after_first)
    };
    Ok((fk, schema, table, rest))
}

/// Splits a semicolon-delimited option value into trimmed non-empty entries,
/// treating empty or `"off"` values as empty and enforcing an optional `max`.
pub fn parse_semicolon_list<T>(
    input: &str,
    max: Option<(usize, &str)>,
    mut parse: impl FnMut(&str) -> Result<T, SiftError>,
) -> Result<Vec<T>, SiftError> {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("off") {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for raw in trimmed.split(';') {
        let entry = raw.trim();
        if entry.is_empty() {
            continue;
        }
        if let Some((limit, msg)) = max
            && out.len() >= limit
        {
            return Err(SiftError::InvalidParam {
                msg: msg.to_owned(),
            });
        }
        out.push(parse(entry)?);
    }
    Ok(out)
}
