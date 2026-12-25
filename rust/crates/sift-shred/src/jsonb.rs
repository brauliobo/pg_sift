//! Pure-Rust, zero-copy PostgreSQL `JsonbContainer` binary reader matching
//! PostgreSQL `src/include/utils/jsonb.h` with zero `unsafe` code and zero
//! panics on corrupt or adversarial byte inputs.

use core::cmp::Ordering;
use sift_abi::pg::PG_MAX_ALLOC_SIZE;

use sift_host::SiftError;

pub use crate::jsonb_enc::JsonbOwned;
pub use crate::numeric::{
    PgNumeric, PgNumericSpecial, encode_pg_numeric_i64, encode_pg_numeric_str, unwrap_varlena,
};

use crate::numeric::read_u32_le;

/// Mask for element / key-value count in `JsonbContainer.header`.
pub const JB_CMASK: u32 = 0x0FFF_FFFF;
/// Raw scalar flag (stored as a 1-element `JB_FARRAY`).
pub const JB_FSCALAR: u32 = 0x1000_0000;
/// JSONB object flag.
pub const JB_FOBJECT: u32 = 0x2000_0000;
/// JSONB array flag.
pub const JB_FARRAY: u32 = 0x4000_0000;

/// Mask for the 28-bit length or offset field in a `JEntry`.
pub const JENTRY_OFFLENMASK: u32 = 0x0FFF_FFFF;
/// Mask for the 3-bit type tag in a `JEntry`.
pub const JENTRY_TYPEMASK: u32 = 0x7000_0000;
/// High bit indicating the low 28 bits store an absolute end offset rather than a length.
pub const JENTRY_HAS_OFF: u32 = 0x8000_0000;

pub const JENTRY_ISSTRING: u32 = 0x0000_0000;
pub const JENTRY_ISNUMERIC: u32 = 0x1000_0000;
pub const JENTRY_ISBOOL_FALSE: u32 = 0x2000_0000;
pub const JENTRY_ISBOOL_TRUE: u32 = 0x3000_0000;
pub const JENTRY_ISNULL: u32 = 0x4000_0000;
pub const JENTRY_ISCONTAINER: u32 = 0x5000_0000;

/// PostgreSQL offset stride for writing absolute offsets in `JEntry` arrays.
pub const JB_OFFSET_STRIDE: usize = 32;

/// Default maximum nesting depth for recursive JSONB traversal.
pub const DEFAULT_MAX_DEPTH: usize = 128;

#[inline]
pub(crate) const fn intalign(n: usize) -> usize {
    (n + 3) & !3
}

/// Zero-copy JSONB value reference decoded from a `JsonbContainer`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum JsonbValueRef<'a> {
    Null,
    Bool(bool),
    String(&'a [u8]),
    Numeric(PgNumeric<'a>),
    Container(JsonbContainer<'a>),
}

impl<'a> JsonbValueRef<'a> {
    #[inline]
    pub fn as_container(&self) -> Option<JsonbContainer<'a>> {
        match *self {
            Self::Container(c) => Some(c),
            _ => None,
        }
    }
}

/// Zero-copy view of a PostgreSQL `JsonbContainer`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct JsonbContainer<'a> {
    bytes: &'a [u8],
    header: u32,
    count: usize,
    data_base: usize,
}

impl<'a> JsonbContainer<'a> {
    /// Parses a raw `JsonbContainer` starting with its 4-byte `header` word.
    pub fn parse(bytes: &'a [u8]) -> Result<Self, SiftError> {
        let header = read_u32_le(bytes, 0).ok_or_else(|| SiftError::CorruptData {
            msg: "truncated jsonb container header".to_owned(),
            detail: String::new(),
        })?;

        let is_obj = (header & JB_FOBJECT) != 0;
        let is_arr = (header & JB_FARRAY) != 0;
        let is_scalar = (header & JB_FSCALAR) != 0;
        let count = (header & JB_CMASK) as usize;

        if is_obj == is_arr {
            return Err(SiftError::CorruptData {
                msg: format!("invalid jsonb container flags: 0x{header:08x}"),
                detail: String::new(),
            });
        }
        if is_scalar && (!is_arr || count != 1) {
            return Err(SiftError::CorruptData {
                msg: format!("invalid jsonb raw scalar header: 0x{header:08x}"),
                detail: String::new(),
            });
        }

        let nentries = if is_obj {
            count.checked_mul(2).ok_or_else(|| SiftError::CorruptData {
                msg: "jsonb object entry count overflow".to_owned(),
                detail: String::new(),
            })?
        } else {
            count
        };
        let entries_bytes = nentries
            .checked_mul(4)
            .ok_or_else(|| SiftError::CorruptData {
                msg: "jsonb entry table size overflow".to_owned(),
                detail: String::new(),
            })?;
        let data_base =
            4usize
                .checked_add(entries_bytes)
                .ok_or_else(|| SiftError::CorruptData {
                    msg: "jsonb data offset overflow".to_owned(),
                    detail: String::new(),
                })?;
        if data_base > bytes.len() {
            return Err(SiftError::CorruptData {
                msg: format!(
                    "jsonb container truncated: header requires {data_base} bytes, have {}",
                    bytes.len()
                ),
                detail: String::new(),
            });
        }

        Ok(Self {
            bytes,
            header,
            count,
            data_base,
        })
    }

    /// Parses a full PostgreSQL `Jsonb` datum (with its varlena header).
    pub fn from_varlena(bytes: &'a [u8]) -> Result<Self, SiftError> {
        let inner = unwrap_varlena(bytes)?;
        Self::parse(inner)
    }

    #[inline]
    pub const fn as_bytes(&self) -> &'a [u8] {
        self.bytes
    }

    #[inline]
    pub const fn header(&self) -> u32 {
        self.header
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.count
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    #[inline]
    pub const fn is_object(&self) -> bool {
        (self.header & JB_FOBJECT) != 0
    }

    #[inline]
    pub const fn is_array(&self) -> bool {
        (self.header & JB_FARRAY) != 0
    }

    #[inline]
    pub const fn is_scalar(&self) -> bool {
        (self.header & JB_FSCALAR) != 0
    }

    #[inline]
    pub const fn nentries(&self) -> usize {
        if self.is_object() {
            self.count * 2
        } else {
            self.count
        }
    }

    #[inline]
    pub fn jentry(&self, idx: usize) -> Result<u32, SiftError> {
        if idx >= self.nentries() {
            return Err(SiftError::CorruptData {
                msg: format!(
                    "jsonb jentry index {idx} out of bounds ({})",
                    self.nentries()
                ),
                detail: String::new(),
            });
        }
        read_u32_le(self.bytes, 4 + idx * 4).ok_or_else(|| SiftError::CorruptData {
            msg: "truncated jsonb jentry".to_owned(),
            detail: String::new(),
        })
    }

    /// Computes `(start_off, end_off)` relative to `data_base` for `idx`.
    pub fn entry_span(&self, idx: usize) -> Result<(usize, usize), SiftError> {
        let je = self.jentry(idx)?;
        let start = self.entry_start_offset(idx)?;
        let end = if (je & JENTRY_HAS_OFF) != 0 {
            (je & JENTRY_OFFLENMASK) as usize
        } else {
            start
                .checked_add((je & JENTRY_OFFLENMASK) as usize)
                .ok_or_else(|| SiftError::CorruptData {
                    msg: "jsonb entry offset overflow".to_owned(),
                    detail: String::new(),
                })?
        };
        if end < start {
            return Err(SiftError::CorruptData {
                msg: format!("corrupt jsonb entry {idx}: end offset {end} < start offset {start}"),
                detail: String::new(),
            });
        }
        let abs_end = self
            .data_base
            .checked_add(end)
            .ok_or_else(|| SiftError::CorruptData {
                msg: "jsonb absolute offset overflow".to_owned(),
                detail: String::new(),
            })?;
        if abs_end > self.bytes.len() {
            return Err(SiftError::CorruptData {
                msg: format!(
                    "corrupt jsonb entry {idx}: end {abs_end} exceeds container length {}",
                    self.bytes.len()
                ),
                detail: String::new(),
            });
        }
        Ok((start, end))
    }

    fn entry_start_offset(&self, idx: usize) -> Result<usize, SiftError> {
        if idx == 0 {
            return Ok(0);
        }
        let mut off = 0usize;
        let mut i = idx;
        while i > 0 {
            i -= 1;
            let je = self.jentry(i)?;
            let val = (je & JENTRY_OFFLENMASK) as usize;
            off = off.checked_add(val).ok_or_else(|| SiftError::CorruptData {
                msg: "jsonb offset accumulation overflow".to_owned(),
                detail: String::new(),
            })?;
            if (je & JENTRY_HAS_OFF) != 0 {
                break;
            }
        }
        Ok(off)
    }

    fn decode_entry(
        &self,
        je: u32,
        start_off: usize,
        end_off: usize,
    ) -> Result<JsonbValueRef<'a>, SiftError> {
        if end_off < start_off {
            return Err(SiftError::CorruptData {
                msg: format!("corrupt jsonb entry span {start_off}..{end_off}"),
                detail: String::new(),
            });
        }
        let abs_start =
            self.data_base
                .checked_add(start_off)
                .ok_or_else(|| SiftError::CorruptData {
                    msg: "jsonb start offset overflow".to_owned(),
                    detail: String::new(),
                })?;
        let abs_end =
            self.data_base
                .checked_add(end_off)
                .ok_or_else(|| SiftError::CorruptData {
                    msg: "jsonb end offset overflow".to_owned(),
                    detail: String::new(),
                })?;
        if abs_end > self.bytes.len() {
            return Err(SiftError::CorruptData {
                msg: format!(
                    "jsonb entry exceeds container bounds ({abs_end} > {})",
                    self.bytes.len()
                ),
                detail: String::new(),
            });
        }

        match je & JENTRY_TYPEMASK {
            JENTRY_ISNULL => Ok(JsonbValueRef::Null),
            JENTRY_ISBOOL_FALSE => Ok(JsonbValueRef::Bool(false)),
            JENTRY_ISBOOL_TRUE => Ok(JsonbValueRef::Bool(true)),
            JENTRY_ISSTRING => Ok(JsonbValueRef::String(&self.bytes[abs_start..abs_end])),
            JENTRY_ISNUMERIC | JENTRY_ISCONTAINER => {
                let is_num = (je & JENTRY_TYPEMASK) == JENTRY_ISNUMERIC;
                let aligned = intalign(abs_start);
                if aligned > abs_end {
                    return Err(SiftError::CorruptData {
                        msg: format!(
                            "jsonb {} alignment padding exceeds entry length",
                            if is_num {
                                "numeric"
                            } else {
                                "nested container"
                            }
                        ),
                        detail: String::new(),
                    });
                }
                let slice = &self.bytes[aligned..abs_end];
                if is_num {
                    Ok(JsonbValueRef::Numeric(PgNumeric::parse_varlena(slice)?))
                } else {
                    Ok(JsonbValueRef::Container(JsonbContainer::parse(slice)?))
                }
            }
            tag => Err(SiftError::CorruptData {
                msg: format!("unknown jsonb JEntry type tag: 0x{tag:08x}"),
                detail: String::new(),
            }),
        }
    }

    pub fn extract_scalar(&self) -> Result<Option<JsonbValueRef<'a>>, SiftError> {
        if !self.is_scalar() {
            return Ok(None);
        }
        let je = self.jentry(0)?;
        if (je & JENTRY_TYPEMASK) == JENTRY_ISCONTAINER {
            return Err(SiftError::CorruptData {
                msg: "raw scalar jsonb cannot contain a nested container".to_owned(),
                detail: String::new(),
            });
        }
        let (start, end) = self.entry_span(0)?;
        Ok(Some(self.decode_entry(je, start, end)?))
    }

    pub fn array_get(&self, idx: usize) -> Result<Option<JsonbValueRef<'a>>, SiftError> {
        if !self.is_array() || idx >= self.count {
            return Ok(None);
        }
        let je = self.jentry(idx)?;
        let (start, end) = self.entry_span(idx)?;
        Ok(Some(self.decode_entry(je, start, end)?))
    }

    pub fn object_key_at(&self, idx: usize) -> Result<&'a [u8], SiftError> {
        if !self.is_object() || idx >= self.count {
            return Err(SiftError::CorruptData {
                msg: format!("jsonb object key index {idx} out of bounds"),
                detail: String::new(),
            });
        }
        let je = self.jentry(idx)?;
        if (je & JENTRY_TYPEMASK) != JENTRY_ISSTRING {
            return Err(SiftError::CorruptData {
                msg: "jsonb object key entry is not a string".to_owned(),
                detail: String::new(),
            });
        }
        let (start, end) = self.entry_span(idx)?;
        Ok(&self.bytes[self.data_base + start..self.data_base + end])
    }

    pub fn object_val_at(&self, idx: usize) -> Result<JsonbValueRef<'a>, SiftError> {
        if !self.is_object() || idx >= self.count {
            return Err(SiftError::CorruptData {
                msg: format!("jsonb object value index {idx} out of bounds"),
                detail: String::new(),
            });
        }
        let val_idx = self.count + idx;
        let je = self.jentry(val_idx)?;
        let (start, end) = self.entry_span(val_idx)?;
        self.decode_entry(je, start, end)
    }

    /// Binary-searches an object container for `key` using PostgreSQL `(len, bytes)` order.
    pub fn get_key(&self, key: &[u8]) -> Result<Option<JsonbValueRef<'a>>, SiftError> {
        if !self.is_object() {
            return Ok(None);
        }
        let mut lo = 0usize;
        let mut hi = self.count;
        while lo < hi {
            let mid = lo + ((hi - lo) >> 1);
            let k = self.object_key_at(mid)?;
            match cmp_jsonb_key(k, key) {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => return Ok(Some(self.object_val_at(mid)?)),
            }
        }
        Ok(None)
    }

    pub fn array_iter(&self) -> JsonbArrayIter<'a> {
        JsonbArrayIter {
            container: *self,
            idx: 0,
            offset: 0,
            done: !self.is_array(),
        }
    }

    pub fn object_iter(&self) -> Result<JsonbObjectIter<'a>, SiftError> {
        if !self.is_object() {
            return Ok(JsonbObjectIter {
                container: *self,
                idx: self.count,
                key_off: 0,
                val_off: 0,
            });
        }
        let val_off = if self.count == 0 {
            0
        } else {
            self.entry_start_offset(self.count)?
        };
        Ok(JsonbObjectIter {
            container: *self,
            idx: 0,
            key_off: 0,
            val_off,
        })
    }

    /// Recursively validates the container tree up to `max_depth` without allocating.
    pub fn validate(&self, max_depth: usize) -> Result<(), SiftError> {
        self.validate_depth(0, max_depth)
    }

    fn validate_depth(&self, depth: usize, max_depth: usize) -> Result<(), SiftError> {
        if depth > max_depth {
            return Err(SiftError::limit(
                format!("jsonb nesting depth exceeds maximum of {max_depth}"),
                "Flatten deeply nested JSONB documents.",
            ));
        }
        if self.is_scalar() {
            let _ = self.extract_scalar()?;
            return Ok(());
        }
        if self.is_array() {
            for item in self.array_iter() {
                if let JsonbValueRef::Container(child) = item? {
                    child.validate_depth(depth + 1, max_depth)?;
                }
            }
            return Ok(());
        }
        let mut prev_key: Option<&[u8]> = None;
        for entry in self.object_iter()? {
            let (k, v) = entry?;
            if let Some(prev) = prev_key
                && cmp_jsonb_key(prev, k) != Ordering::Less
            {
                return Err(SiftError::CorruptData {
                    msg: "jsonb object keys are not strictly sorted".to_owned(),
                    detail: String::new(),
                });
            }
            prev_key = Some(k);
            if let JsonbValueRef::Container(child) = v {
                child.validate_depth(depth + 1, max_depth)?;
            }
        }
        Ok(())
    }
}

/// PostgreSQL JSONB object key ordering: shorter keys first, then unsigned byte order.
#[inline]
pub fn cmp_jsonb_key(a: &[u8], b: &[u8]) -> Ordering {
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

#[inline]
fn advance_offset(offset: usize, je: u32) -> Result<usize, SiftError> {
    let field = (je & JENTRY_OFFLENMASK) as usize;
    if (je & JENTRY_HAS_OFF) != 0 {
        if field < offset {
            return Err(SiftError::CorruptData {
                msg: format!("jsonb absolute offset {field} moves backwards from {offset}"),
                detail: String::new(),
            });
        }
        Ok(field)
    } else {
        offset
            .checked_add(field)
            .ok_or_else(|| SiftError::CorruptData {
                msg: "jsonb offset overflow".to_owned(),
                detail: String::new(),
            })
    }
}

/// Linear O(N) iterator over elements of a `JsonbContainer` array.
#[derive(Clone, Debug)]
pub struct JsonbArrayIter<'a> {
    container: JsonbContainer<'a>,
    idx: usize,
    offset: usize,
    done: bool,
}

impl<'a> Iterator for JsonbArrayIter<'a> {
    type Item = Result<JsonbValueRef<'a>, SiftError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done || self.idx >= self.container.count {
            return None;
        }
        let idx = self.idx;
        self.idx += 1;
        let je = match self.container.jentry(idx) {
            Ok(j) => j,
            Err(e) => {
                self.done = true;
                return Some(Err(e));
            }
        };
        let start = self.offset;
        let end = match advance_offset(start, je) {
            Ok(e) => e,
            Err(e) => {
                self.done = true;
                return Some(Err(e));
            }
        };
        self.offset = end;
        match self.container.decode_entry(je, start, end) {
            Ok(v) => Some(Ok(v)),
            Err(e) => {
                self.done = true;
                Some(Err(e))
            }
        }
    }
}

/// Linear O(N) iterator over `(key, value)` pairs of a `JsonbContainer` object.
#[derive(Clone, Debug)]
pub struct JsonbObjectIter<'a> {
    container: JsonbContainer<'a>,
    idx: usize,
    key_off: usize,
    val_off: usize,
}

impl<'a> Iterator for JsonbObjectIter<'a> {
    type Item = Result<(&'a [u8], JsonbValueRef<'a>), SiftError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.idx >= self.container.count {
            return None;
        }
        let idx = self.idx;
        self.idx += 1;

        let kje = match self.container.jentry(idx) {
            Ok(j) => j,
            Err(e) => {
                self.idx = self.container.count;
                return Some(Err(e));
            }
        };
        if (kje & JENTRY_TYPEMASK) != JENTRY_ISSTRING {
            self.idx = self.container.count;
            return Some(Err(SiftError::CorruptData {
                msg: "jsonb object key is not a string".to_owned(),
                detail: String::new(),
            }));
        }
        let kstart = self.key_off;
        let kend = match advance_offset(kstart, kje) {
            Ok(e) => e,
            Err(e) => {
                self.idx = self.container.count;
                return Some(Err(e));
            }
        };
        self.key_off = kend;
        let abs_kstart = self.container.data_base + kstart;
        let abs_kend = self.container.data_base + kend;
        if abs_kend > self.container.bytes.len() {
            self.idx = self.container.count;
            return Some(Err(SiftError::CorruptData {
                msg: "jsonb object key exceeds container bounds".to_owned(),
                detail: String::new(),
            }));
        }
        let key = &self.container.bytes[abs_kstart..abs_kend];

        let vje = match self.container.jentry(self.container.count + idx) {
            Ok(j) => j,
            Err(e) => {
                self.idx = self.container.count;
                return Some(Err(e));
            }
        };
        let vstart = self.val_off;
        let vend = match advance_offset(vstart, vje) {
            Ok(e) => e,
            Err(e) => {
                self.idx = self.container.count;
                return Some(Err(e));
            }
        };
        self.val_off = vend;

        match self.container.decode_entry(vje, vstart, vend) {
            Ok(val) => Some(Ok((key, val))),
            Err(e) => {
                self.idx = self.container.count;
                Some(Err(e))
            }
        }
    }
}

/// Validates a stored 4-byte varlena JSONB payload and extracts an exact `i64`
/// if it is a raw scalar numeric integer (`sift_shred_held_int` in `src/col/shred/pg.c`).
pub fn shred_held_int(payload: Option<&[u8]>) -> Result<Option<i64>, SiftError> {
    let Some(bytes) = payload else {
        return Ok(None);
    };
    if bytes.len() < 8 || bytes.len() > PG_MAX_ALLOC_SIZE {
        return Err(SiftError::CorruptData {
            msg: format!(
                "sift: a kept jsonb value of {} bytes is not one",
                bytes.len()
            ),
            detail: String::new(),
        });
    }
    let hdr = read_u32_le(bytes, 0).ok_or_else(|| SiftError::CorruptData {
        msg: "truncated varlena header".to_owned(),
        detail: String::new(),
    })?;
    if (hdr & 0x03) != 0 || (hdr >> 2) as usize != bytes.len() {
        return Err(SiftError::CorruptData {
            msg: format!(
                "sift: a kept jsonb value of {} bytes is not one",
                bytes.len()
            ),
            detail: String::new(),
        });
    }
    let container = JsonbContainer::parse(&bytes[4..])?;
    if !container.is_scalar() {
        return Ok(None);
    }
    match container.extract_scalar()? {
        Some(JsonbValueRef::Numeric(num)) => Ok(num.to_exact_i64()),
        _ => Ok(None),
    }
}
