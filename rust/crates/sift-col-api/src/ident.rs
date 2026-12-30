#![forbid(unsafe_code)]

//! Canonical identifier, leaf-label, leaf-list, and `key_order` option parsing
//! (`src/col/api/ident.{c,h}`, `src/col/ffi.h`).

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
        let mut rest = after_open;
        let mut closed = false;
        while let Some(ch) = rest.chars().next() {
            if ch == '"' {
                if let Some(after) = rest.strip_prefix("\"\"") {
                    name.push('"');
                    rest = after;
                    continue;
                }
                rest = &rest[1..];
                closed = true;
                break;
            }
            name.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
        let i = after_open.len() - rest.len();
        if !closed {
            return Err(SiftError::invalid(format!(
                "invalid list of column names: the quote that opens at \"{s}\" is not closed"
            )));
        }
        let rest = after_open[i..].trim_start_matches(|c: char| c.is_ascii_whitespace());
        if let Some(first) = rest.chars().next()
            && !stops.contains(first)
        {
            return Err(SiftError::invalid(format!(
                "invalid list of column names: \"{rest}\" follows a quoted name"
            )));
        }
        Ok((name, rest))
    } else {
        let end = s.find(|c: char| stops.contains(c)).unwrap_or(s.len());
        let name = s[..end].trim_end_matches(|c: char| c.is_ascii_whitespace());
        Ok((name.to_owned(), &s[end..]))
    }
}
