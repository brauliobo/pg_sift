//! Pure-Rust zero-copy read-only `JsonbSlice<'a>` delegating to `sift-shred`,
//! plus the [`PgExprHost`] trait for batched PostgreSQL fallback evaluation.
//!
//! Supports `->`, `->>`, `jsonb_array_length`, `jsonb_typeof`, exact PG JSONB
//! equality/ordering, and PG 17 vs PG 18+ JSON-null numeric cast semantics.

use std::borrow::Cow;

use sift_host::SiftError;
use sift_shred::{JsonbContainer, JsonbValueRef};
use sift_vec::{BitMask2048, ColVec, OwnedColVec};

use crate::fail::PgHostErr;

/// Zero-copy read-only wrapper around a PostgreSQL binary [`JsonbContainer`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct JsonbSlice<'a> {
    container: JsonbContainer<'a>,
}

impl<'a> JsonbSlice<'a> {
    /// Parses a raw `JsonbContainer` payload (starting at the 4-byte container header).
    pub fn parse(bytes: &'a [u8]) -> Result<Self, SiftError> {
        Ok(Self {
            container: JsonbContainer::parse(bytes)?,
        })
    }

    /// Object field lookup (`doc -> 'key'`) using PG binary search.
    pub(crate) fn get_field(&self, key: &[u8]) -> Result<Option<JsonbValueRef<'a>>, SiftError> {
        self.container.get_key(key)
    }

    /// Implements `doc ->> 'key'`: extracts scalar text zero-copy for strings/booleans,
    /// returns `Ok(None)` for missing keys or JSON `null`, formats numbers/containers.
    pub(crate) fn extract_field_text(
        &self,
        key: &[u8],
    ) -> Result<Option<Cow<'a, [u8]>>, SiftError> {
        let Some(val) = self.get_field(key)? else {
            return Ok(None);
        };
        extract_value_text(val)
    }
}

/// Converts a decoded [`JsonbValueRef`] into PostgreSQL `->>` text bytes.
/// Returns `Ok(None)` for JSON `null`.
pub(crate) fn extract_value_text<'a>(
    val: JsonbValueRef<'a>,
) -> Result<Option<Cow<'a, [u8]>>, SiftError> {
    match val {
        JsonbValueRef::Null => Ok(None),
        JsonbValueRef::Bool(true) => Ok(Some(Cow::Borrowed(b"true"))),
        JsonbValueRef::Bool(false) => Ok(Some(Cow::Borrowed(b"false"))),
        JsonbValueRef::String(s) => Ok(Some(Cow::Borrowed(s))),
        JsonbValueRef::Numeric(num) => Ok(Some(Cow::Owned(num.to_decimal_string().into_bytes()))),
        JsonbValueRef::Container(c) => {
            let mut buf = Vec::new();
            format_container_json(c, &mut buf)?;
            Ok(Some(Cow::Owned(buf)))
        }
    }
}

fn format_container_json(c: JsonbContainer<'_>, out: &mut Vec<u8>) -> Result<(), SiftError> {
    if c.is_scalar()
        && let Some(v) = c.extract_scalar()?
    {
        return format_value_json(v, out);
    }
    if c.is_array() {
        out.push(b'[');
        for (i, item) in c.array_iter().enumerate() {
            if i > 0 {
                out.extend_from_slice(b", ");
            }
            format_value_json(item?, out)?;
        }
        out.push(b']');
        return Ok(());
    }
    out.push(b'{');
    for (i, pair) in c.object_iter()?.enumerate() {
        let (k, v) = pair?;
        if i > 0 {
            out.extend_from_slice(b", ");
        }
        format_json_string(k, out);
        out.extend_from_slice(b": ");
        format_value_json(v, out)?;
    }
    out.push(b'}');
    Ok(())
}

fn format_value_json(v: JsonbValueRef<'_>, out: &mut Vec<u8>) -> Result<(), SiftError> {
    match v {
        JsonbValueRef::Null => out.extend_from_slice(b"null"),
        JsonbValueRef::Bool(true) => out.extend_from_slice(b"true"),
        JsonbValueRef::Bool(false) => out.extend_from_slice(b"false"),
        JsonbValueRef::String(s) => format_json_string(s, out),
        JsonbValueRef::Numeric(n) => out.extend_from_slice(n.to_decimal_string().as_bytes()),
        JsonbValueRef::Container(c) => format_container_json(c, out)?,
    }
    Ok(())
}

fn format_json_string(s: &[u8], out: &mut Vec<u8>) {
    out.push(b'"');
    for &b in s {
        match b {
            b'"' => out.extend_from_slice(b"\\\""),
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\r' => out.extend_from_slice(b"\\r"),
            b'\t' => out.extend_from_slice(b"\\t"),
            c if c < 0x20 => {
                let esc = format!("\\u{c:04x}");
                out.extend_from_slice(esc.as_bytes());
            }
            c => out.push(c),
        }
    }
    out.push(b'"');
}

/// Batched PostgreSQL expression host fallback trait (`ext_exec.c` / `expr/pg.c`).
///
/// Implemented by the C-FFI bridge in production (`sift-ffi`) and by pure-Rust
/// test doubles in unit/integration tests.
pub trait PgExprHost: core::fmt::Debug {
    /// Evaluates an external PostgreSQL expression `expr_id` on rows selected by `active`.
    ///
    /// On a row data exception, returns `Err((row_idx, PgHostErr))` so the VM's
    /// [`crate::fail::FailTracker`] preserves exact row-major precedence.
    fn eval_batch(
        &self,
        expr_id: u32,
        inputs: &[ColVec<'_>],
        active: &BitMask2048,
        n_raw: u16,
    ) -> Result<OwnedColVec, (u32, PgHostErr)>;

    /// Evaluates a POSIX regex match (`~`, `~*`, `!~`, `!~*`) for rows in `active`.
    fn eval_regex_batch(
        &self,
        _pattern: &str,
        _icase: bool,
        _input: &ColVec<'_>,
        _active: &BitMask2048,
        _n_raw: u16,
    ) -> Result<BitMask2048, (u32, PgHostErr)> {
        Err((
            0,
            PgHostErr::new("0A000", "regex host evaluator not configured"),
        ))
    }
}
