//! Pure-Rust zero-copy read-only `JsonbSlice<'a>` delegating to `sift-shred`,
//! plus the [`PgExprHost`] trait for batched PostgreSQL fallback evaluation.
//!
//! Supports `->`, `->>`, `jsonb_array_length`, `jsonb_typeof`, exact PG JSONB
//! equality/ordering, and PG 17 vs PG 18+ JSON-null numeric cast semantics.

use std::borrow::Cow;
use std::cmp::Ordering;

use sift_host::SiftError;
use sift_shred::{JsonbContainer, JsonbValueRef, PgNumeric, PgNumericSpecial, cmp_jsonb_key};
use sift_vec::{BitMask2048, ColVec, OwnedColVec};

use crate::fail::{PgHostErr, VexprErrKind};

/// PostgreSQL major-version boundary controlling JSON `null` number-cast behavior.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum PgJsonNullCastMode {
    /// PG 17 and earlier: `(doc -> 'k')::int/float8/numeric` raises `22023` on JSON `null`.
    Pg17Raise,
    /// PG 18+: `(doc -> 'k')::int/float8/numeric` casts JSON `null` to SQL `NULL`.
    #[default]
    Pg18SqlNull,
}

/// JSONB value type returned by `jsonb_typeof`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum JsonbType {
    Object,
    Array,
    String,
    Number,
    Boolean,
    Null,
}

impl JsonbType {
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Object => "object",
            Self::Array => "array",
            Self::String => "string",
            Self::Number => "number",
            Self::Boolean => "boolean",
            Self::Null => "null",
        }
    }
}

/// One path navigation step for [`JsonbSlice::walk_path`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JsonbPathStep<'a> {
    Field(&'a [u8]),
    Index(i32),
}

/// Zero-copy read-only wrapper around a PostgreSQL binary [`JsonbContainer`].
#[derive(Clone, Copy, Debug)]
pub struct JsonbSlice<'a> {
    container: JsonbContainer<'a>,
}

impl<'a> JsonbSlice<'a> {
    /// Parses a raw `JsonbContainer` payload (starting at the 4-byte container header).
    pub fn parse(bytes: &'a [u8]) -> Result<Self, SiftError> {
        Ok(Self {
            container: JsonbContainer::parse(bytes)?,
        })
    }

    /// Parses a full PostgreSQL `Jsonb` datum with its varlena header.
    pub fn from_varlena(bytes: &'a [u8]) -> Result<Self, SiftError> {
        Ok(Self {
            container: JsonbContainer::from_varlena(bytes)?,
        })
    }

    #[inline]
    pub const fn from_container(container: JsonbContainer<'a>) -> Self {
        Self { container }
    }

    #[inline]
    pub const fn container(&self) -> JsonbContainer<'a> {
        self.container
    }

    #[inline]
    pub const fn as_bytes(&self) -> &'a [u8] {
        self.container.as_bytes()
    }

    /// Implements `jsonb_typeof(doc)` with zero allocations.
    pub fn typeof_val(&self) -> Result<JsonbType, SiftError> {
        if self.container.is_object() {
            return Ok(JsonbType::Object);
        }
        if self.container.is_scalar() {
            return match self.container.extract_scalar()? {
                Some(JsonbValueRef::Bool(_)) => Ok(JsonbType::Boolean),
                Some(JsonbValueRef::String(_)) => Ok(JsonbType::String),
                Some(JsonbValueRef::Numeric(_)) => Ok(JsonbType::Number),
                _ => Ok(JsonbType::Null),
            };
        }
        Ok(JsonbType::Array)
    }

    /// Implements `jsonb_array_length(doc)` in O(1) header check.
    ///
    /// Raises [`VexprErrKind::InvalidParameterValue`] (`SQLSTATE 22023`) when the
    /// container is an object or a raw scalar.
    pub fn array_len(&self) -> Result<i64, VexprErrKind> {
        if self.container.is_array() && !self.container.is_scalar() {
            Ok(self.container.len() as i64)
        } else {
            let what = if self.container.is_object() {
                "cannot get array length of an object"
            } else {
                "cannot get array length of a scalar"
            };
            Err(VexprErrKind::InvalidParameterValue(what.to_owned()))
        }
    }

    /// Object field lookup (`doc -> 'key'`) using PG binary search.
    pub fn get_field(&self, key: &[u8]) -> Result<Option<JsonbValueRef<'a>>, SiftError> {
        self.container.get_key(key)
    }

    /// Array index lookup (`doc -> idx`), supporting PostgreSQL negative indexing.
    pub fn get_index(&self, idx: i32) -> Result<Option<JsonbValueRef<'a>>, SiftError> {
        if !self.container.is_array() || self.container.is_scalar() {
            return Ok(None);
        }
        let len = self.container.len() as i64;
        let pos = if idx < 0 {
            len + i64::from(idx)
        } else {
            i64::from(idx)
        };
        if pos < 0 || pos >= len {
            return Ok(None);
        }
        self.container.array_get(pos as usize)
    }

    /// Walks a multi-step path (`doc -> 'a' -> 0 -> 'b'`).
    pub fn walk_path(
        &self,
        steps: &[JsonbPathStep<'_>],
    ) -> Result<Option<JsonbValueRef<'a>>, SiftError> {
        if steps.is_empty() {
            return Ok(Some(JsonbValueRef::Container(self.container)));
        }
        let mut cur = match steps[0] {
            JsonbPathStep::Field(k) => self.get_field(k)?,
            JsonbPathStep::Index(i) => self.get_index(i)?,
        };
        for &step in &steps[1..] {
            let Some(val) = cur else {
                return Ok(None);
            };
            let Some(c) = val.as_container() else {
                return Ok(None);
            };
            let sub = Self::from_container(c);
            cur = match step {
                JsonbPathStep::Field(k) => sub.get_field(k)?,
                JsonbPathStep::Index(i) => sub.get_index(i)?,
            };
        }
        Ok(cur)
    }

    /// Implements `doc ->> 'key'`: extracts scalar text zero-copy for strings/booleans,
    /// returns `Ok(None)` for missing keys or JSON `null`, formats numbers/containers.
    pub fn extract_field_text(&self, key: &[u8]) -> Result<Option<Cow<'a, [u8]>>, SiftError> {
        let Some(val) = self.get_field(key)? else {
            return Ok(None);
        };
        extract_value_text(val)
    }

    /// Implements `doc ->> idx` on an array.
    pub fn extract_index_text(&self, idx: i32) -> Result<Option<Cow<'a, [u8]>>, SiftError> {
        let Some(val) = self.get_index(idx)? else {
            return Ok(None);
        };
        extract_value_text(val)
    }

    /// Exact PostgreSQL JSONB total ordering (`jsonb_cmp`).
    pub fn cmp_pg(&self, other: &Self) -> Result<Ordering, SiftError> {
        cmp_jsonb_containers(self.container, other.container)
    }

    /// Exact PostgreSQL JSONB equality (`jsonb_eq`).
    pub fn eq_pg(&self, other: &Self) -> Result<bool, SiftError> {
        Ok(self.cmp_pg(other)? == Ordering::Equal)
    }

    /// Casts a JSONB scalar to `i64`, enforcing PG 17 vs PG 18+ JSON-null semantics.
    pub fn cast_to_i64(&self, null_mode: PgJsonNullCastMode) -> Result<Option<i64>, VexprErrKind> {
        let val = self.unwrap_root_value().map_err(|e| {
            VexprErrKind::InvalidParameterValue(format!("invalid jsonb container: {e}"))
        })?;
        cast_value_to_i64(val, null_mode)
    }

    /// Casts a JSONB scalar to `f64`, enforcing PG 17 vs PG 18+ JSON-null semantics.
    pub fn cast_to_f64(&self, null_mode: PgJsonNullCastMode) -> Result<Option<f64>, VexprErrKind> {
        let val = self.unwrap_root_value().map_err(|e| {
            VexprErrKind::InvalidParameterValue(format!("invalid jsonb container: {e}"))
        })?;
        cast_value_to_f64(val, null_mode)
    }

    fn unwrap_root_value(&self) -> Result<JsonbValueRef<'a>, SiftError> {
        if self.container.is_scalar()
            && let Some(s) = self.container.extract_scalar()?
        {
            return Ok(s);
        }
        Ok(JsonbValueRef::Container(self.container))
    }
}

/// Converts a decoded [`JsonbValueRef`] into PostgreSQL `->>` text bytes.
/// Returns `Ok(None)` for JSON `null`.
pub fn extract_value_text<'a>(val: JsonbValueRef<'a>) -> Result<Option<Cow<'a, [u8]>>, SiftError> {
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

/// Casts a [`JsonbValueRef`] to `i64` with PG 17 vs PG 18+ JSON-null semantics.
pub fn cast_value_to_i64(
    val: JsonbValueRef<'_>,
    null_mode: PgJsonNullCastMode,
) -> Result<Option<i64>, VexprErrKind> {
    match val {
        JsonbValueRef::Null => match null_mode {
            PgJsonNullCastMode::Pg18SqlNull => Ok(None),
            PgJsonNullCastMode::Pg17Raise => Err(VexprErrKind::InvalidParameterValue(
                "cannot cast jsonb null to type bigint".to_owned(),
            )),
        },
        JsonbValueRef::Numeric(num) => {
            if let Some(v) = num.to_exact_i64() {
                return Ok(Some(v));
            }
            let s = num.to_decimal_string();
            let f: f64 = s.parse().map_err(|_| {
                VexprErrKind::InvalidParameterValue(format!("invalid numeric for bigint: {s}"))
            })?;
            let rounded = f.round();
            if !rounded.is_finite()
                || rounded < (i64::MIN as f64)
                || rounded >= 9_223_372_036_854_775_808.0
            {
                return Err(VexprErrKind::Int8OutOfRange);
            }
            Ok(Some(rounded as i64))
        }
        _ => Err(VexprErrKind::InvalidParameterValue(
            "cannot cast jsonb value to type bigint".to_owned(),
        )),
    }
}

/// Casts a [`JsonbValueRef`] to `f64` with PG 17 vs PG 18+ JSON-null semantics.
pub fn cast_value_to_f64(
    val: JsonbValueRef<'_>,
    null_mode: PgJsonNullCastMode,
) -> Result<Option<f64>, VexprErrKind> {
    match val {
        JsonbValueRef::Null => match null_mode {
            PgJsonNullCastMode::Pg18SqlNull => Ok(None),
            PgJsonNullCastMode::Pg17Raise => Err(VexprErrKind::InvalidParameterValue(
                "cannot cast jsonb null to type double precision".to_owned(),
            )),
        },
        JsonbValueRef::Numeric(num) => {
            let s = num.to_decimal_string();
            let f: f64 = s.parse().map_err(|_| {
                VexprErrKind::InvalidParameterValue(format!("invalid numeric for float8: {s}"))
            })?;
            if f.is_infinite() {
                return Err(VexprErrKind::FloatOverflow);
            }
            Ok(Some(f))
        }
        _ => Err(VexprErrKind::InvalidParameterValue(
            "cannot cast jsonb value to type double precision".to_owned(),
        )),
    }
}

/// Type rank matching PostgreSQL `compareJsonbScalarValue` / `compareJsonbContainers`:
/// `Null < String < Numeric < Bool < Array < Object`.
#[inline]
fn value_type_rank(val: &JsonbValueRef<'_>) -> u8 {
    match val {
        JsonbValueRef::Null => 0,
        JsonbValueRef::String(_) => 1,
        JsonbValueRef::Numeric(_) => 2,
        JsonbValueRef::Bool(_) => 3,
        JsonbValueRef::Container(c) if c.is_array() => 4,
        JsonbValueRef::Container(_) => 5,
    }
}

/// Exact PostgreSQL comparison between two `PgNumeric` values.
pub fn cmp_pg_numeric(a: &PgNumeric<'_>, b: &PgNumeric<'_>) -> Ordering {
    let rank = |n: &PgNumeric<'_>| match n.special {
        Some(PgNumericSpecial::NegInf) => 0u8,
        None => 1u8,
        Some(PgNumericSpecial::PosInf) => 2u8,
        Some(PgNumericSpecial::Nan) => 3u8,
    };
    let ra = rank(a);
    let rb = rank(b);
    if ra != rb {
        return ra.cmp(&rb);
    }
    if ra != 1 {
        return Ordering::Equal;
    }
    let az = a.is_zero();
    let bz = b.is_zero();
    if az && bz {
        return Ordering::Equal;
    }
    if az {
        return if b.neg {
            Ordering::Greater
        } else {
            Ordering::Less
        };
    }
    if bz {
        return if a.neg {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    if a.neg != b.neg {
        return if a.neg {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    let mag_ord = cmp_numeric_mag(a, b);
    if a.neg { mag_ord.reverse() } else { mag_ord }
}

fn cmp_numeric_mag(a: &PgNumeric<'_>, b: &PgNumeric<'_>) -> Ordering {
    let first_nz = |n: &PgNumeric<'_>| -> Option<(i32, usize)> {
        for i in 0..n.ndigits() {
            if n.digit(i).unwrap_or(0) != 0 {
                return Some((i32::from(n.weight) - (i as i32), i));
            }
        }
        None
    };
    let (Some((wa, ia)), Some((wb, ib))) = (first_nz(a), first_nz(b)) else {
        return Ordering::Equal;
    };
    if wa != wb {
        return wa.cmp(&wb);
    }
    let rem_a = a.ndigits() - ia;
    let rem_b = b.ndigits() - ib;
    let max_len = rem_a.max(rem_b);
    for k in 0..max_len {
        let da = if k < rem_a {
            a.digit(ia + k).unwrap_or(0)
        } else {
            0
        };
        let db = if k < rem_b {
            b.digit(ib + k).unwrap_or(0)
        } else {
            0
        };
        if da != db {
            return da.cmp(&db);
        }
    }
    Ordering::Equal
}

/// Exact PostgreSQL comparison of two [`JsonbValueRef`]s.
pub fn cmp_jsonb_values(a: JsonbValueRef<'_>, b: JsonbValueRef<'_>) -> Result<Ordering, SiftError> {
    let ra = value_type_rank(&a);
    let rb = value_type_rank(&b);
    if ra != rb {
        return Ok(ra.cmp(&rb));
    }
    match (a, b) {
        (JsonbValueRef::String(sa), JsonbValueRef::String(sb)) => Ok(cmp_jsonb_key(sa, sb)),
        (JsonbValueRef::Numeric(na), JsonbValueRef::Numeric(nb)) => Ok(cmp_pg_numeric(&na, &nb)),
        (JsonbValueRef::Bool(ba), JsonbValueRef::Bool(bb)) => Ok(ba.cmp(&bb)),
        (JsonbValueRef::Container(ca), JsonbValueRef::Container(cb)) => {
            cmp_jsonb_containers(ca, cb)
        }
        _ => Ok(Ordering::Equal),
    }
}

/// Exact PostgreSQL comparison of two [`JsonbContainer`]s (`compareJsonbContainers`).
pub fn cmp_jsonb_containers(
    a: JsonbContainer<'_>,
    b: JsonbContainer<'_>,
) -> Result<Ordering, SiftError> {
    let a_val = if a.is_scalar() {
        a.extract_scalar()?
    } else {
        None
    };
    let b_val = if b.is_scalar() {
        b.extract_scalar()?
    } else {
        None
    };
    match (a_val, b_val) {
        (Some(va), Some(vb)) => return cmp_jsonb_values(va, vb),
        (Some(va), None) => {
            return Ok(value_type_rank(&va).cmp(&value_type_rank(&JsonbValueRef::Container(b))));
        }
        (None, Some(vb)) => {
            return Ok(value_type_rank(&JsonbValueRef::Container(a)).cmp(&value_type_rank(&vb)));
        }
        (None, None) => {}
    }

    if a.is_object() != b.is_object() {
        return Ok(a.is_object().cmp(&b.is_object()));
    }
    if a.len() != b.len() {
        return Ok(a.len().cmp(&b.len()));
    }
    if a.is_array() {
        let mut ia = a.array_iter();
        let mut ib = b.array_iter();
        while let (Some(ra), Some(rb)) = (ia.next(), ib.next()) {
            let ord = cmp_jsonb_values(ra?, rb?)?;
            if ord != Ordering::Equal {
                return Ok(ord);
            }
        }
        return Ok(Ordering::Equal);
    }

    let mut oa = a.object_iter()?;
    let mut ob = b.object_iter()?;
    while let (Some(ra), Some(rb)) = (oa.next(), ob.next()) {
        let (ka, va) = ra?;
        let (kb, vb) = rb?;
        let ko = cmp_jsonb_key(ka, kb);
        if ko != Ordering::Equal {
            return Ok(ko);
        }
        let vo = cmp_jsonb_values(va, vb)?;
        if vo != Ordering::Equal {
            return Ok(vo);
        }
    }
    Ok(Ordering::Equal)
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

/// Default no-op host that rejects fallback calls with `0A000`.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopPgExprHost;

impl PgExprHost for NoopPgExprHost {
    fn eval_batch(
        &self,
        expr_id: u32,
        _inputs: &[ColVec<'_>],
        _active: &BitMask2048,
        _n_raw: u16,
    ) -> Result<OwnedColVec, (u32, PgHostErr)> {
        Err((
            0,
            PgHostErr::new(
                "0A000",
                format!("no PostgreSQL expression host registered for expr {expr_id}"),
            ),
        ))
    }
}
