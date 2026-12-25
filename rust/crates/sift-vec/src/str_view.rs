//! Safe lifetime-bound German-style string views, `ByteArena` offsets, and dictionaries.
//!
//! Storing `(offset, len)` against `Arc<ByteArena>` eliminates dangling `SVEC_STRVIEW`
//! pointers across per-arm `MemoryContext` resets (`TwoSharedScan.dim_cache`).

use std::cmp::Ordering;

use sift_host::SiftError;

/// Inline byte capacity of German-style string views (`prefix[4] + tail[8]`).
pub const STRVIEW_INLINE_MAX: usize = 12;

/// Safe lifetime-bound German-style string view.
///
/// Strings `<= 12` bytes are stored completely inline in `prefix[4] + inline[8]`.
/// Longer strings keep their first 4 bytes in `prefix` for O(1) mismatch rejection
/// alongside a lifetime-checked `&'a [u8]` slice (zero raw pointers, zero UAF).
#[derive(Clone, Copy, Debug)]
pub struct StrView<'a> {
    len: u32,
    prefix: [u8; 4],
    storage: StrStorage<'a>,
}

#[derive(Clone, Copy, Debug)]
enum StrStorage<'a> {
    Inline([u8; 8]),
    Borrowed(&'a [u8]),
}

impl<'a> StrView<'a> {
    pub const EMPTY: Self = Self {
        len: 0,
        prefix: [0; 4],
        storage: StrStorage::Inline([0; 8]),
    };

    #[inline]
    pub fn from_bytes(bytes: &'a [u8]) -> Self {
        let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
        let mut prefix = [0u8; 4];
        let p_take = bytes.len().min(4);
        prefix[..p_take].copy_from_slice(&bytes[..p_take]);
        if bytes.len() <= STRVIEW_INLINE_MAX {
            let mut tail = [0u8; 8];
            if bytes.len() > 4 {
                tail[..bytes.len() - 4].copy_from_slice(&bytes[4..]);
            }
            Self {
                len,
                prefix,
                storage: StrStorage::Inline(tail),
            }
        } else {
            Self {
                len,
                prefix,
                storage: StrStorage::Borrowed(bytes),
            }
        }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.len as usize
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub const fn prefix(&self) -> [u8; 4] {
        self.prefix
    }

    #[inline]
    pub const fn is_inline(&self) -> bool {
        matches!(self.storage, StrStorage::Inline(_))
    }

    /// Fast header equality check (length + first 4 bytes) before touching tail bytes.
    #[inline]
    pub const fn header_eq(&self, other: &Self) -> bool {
        self.len == other.len && u32::from_ne_bytes(self.prefix) == u32::from_ne_bytes(other.prefix)
    }

    /// Compares two string views by content, rejecting mismatched lengths/prefixes in O(1).
    #[inline]
    pub fn content_eq(&self, other: &Self) -> bool {
        if !self.header_eq(other) {
            return false;
        }
        match (self.storage, other.storage) {
            (StrStorage::Inline(a), StrStorage::Inline(b)) => a == b,
            (StrStorage::Borrowed(a), StrStorage::Borrowed(b)) => a == b,
            _ => false,
        }
    }

    /// Compares content against an arbitrary byte slice.
    #[inline]
    pub fn eq_bytes(&self, other: &[u8]) -> bool {
        if self.len as usize != other.len() {
            return false;
        }
        let n = other.len();
        let p = n.min(4);
        if self.prefix[..p] != other[..p] {
            return false;
        }
        match self.storage {
            StrStorage::Inline(tail) => n <= 4 || tail[..n - 4] == other[4..],
            StrStorage::Borrowed(slice) => slice == other,
        }
    }

    /// Returns the bytes of this view. For inline views (`<= 12` bytes), copies into `buf`.
    #[inline]
    pub fn as_bytes_with<'b>(&'b self, buf: &'b mut [u8; STRVIEW_INLINE_MAX]) -> &'b [u8] {
        match self.storage {
            StrStorage::Borrowed(s) => s,
            StrStorage::Inline(tail) => {
                let n = self.len as usize;
                buf[..4].copy_from_slice(&self.prefix);
                buf[4..12].copy_from_slice(&tail);
                &buf[..n]
            }
        }
    }

    /// Returns `Some(&'a [u8])` for out-of-line borrowed views without copying.
    #[inline]
    pub const fn as_borrowed(&self) -> Option<&'a [u8]> {
        match self.storage {
            StrStorage::Borrowed(s) => Some(s),
            StrStorage::Inline(_) => None,
        }
    }

    /// Copies the view contents into an owned `Vec<u8>`.
    pub fn to_vec(&self) -> Vec<u8> {
        let mut buf = [0u8; STRVIEW_INLINE_MAX];
        self.as_bytes_with(&mut buf).to_vec()
    }
}

impl PartialEq for StrView<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.content_eq(other)
    }
}

impl Eq for StrView<'_> {}

impl Ord for StrView<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        let mut a_buf = [0u8; STRVIEW_INLINE_MAX];
        let mut b_buf = [0u8; STRVIEW_INLINE_MAX];
        self.as_bytes_with(&mut a_buf)
            .cmp(other.as_bytes_with(&mut b_buf))
    }
}

impl PartialOrd for StrView<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Owned, reference-counted byte arena for `OwnedColVec` strings.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ByteArena {
    bytes: Vec<u8>,
}

impl ByteArena {
    pub fn new() -> Self {
        Self { bytes: Vec::new() }
    }

    pub fn with_capacity(cap: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(cap),
        }
    }

    /// Appends `data` and returns its `(offset, len)` span.
    pub fn push(&mut self, data: &[u8]) -> Result<(u32, u32), SiftError> {
        let off = u32::try_from(self.bytes.len()).map_err(|_| {
            SiftError::limit(
                "byte arena offset exceeds u32::MAX",
                "Split into smaller column batches or spill to disk.",
            )
        })?;
        let len = u32::try_from(data.len()).map_err(|_| {
            SiftError::limit(
                "string length exceeds u32::MAX",
                "Use shorter string values.",
            )
        })?;
        if self.bytes.len().checked_add(data.len()).is_none() {
            return Err(SiftError::limit(
                "byte arena size overflow",
                "Split into smaller column batches.",
            ));
        }
        self.bytes.extend_from_slice(data);
        Ok((off, len))
    }

    #[inline]
    pub fn get(&self, offset: u32, len: u32) -> Option<&[u8]> {
        let start = offset as usize;
        let end = start.checked_add(len as usize)?;
        self.bytes.get(start..end)
    }

    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }
}

/// Arena-offset string entry for `OwnedColData::Str` (zero raw pointers, `Send + Sync`).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct OffsetStrView {
    len: u32,
    prefix: [u8; 4],
    payload: OffsetStrPayload,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
enum OffsetStrPayload {
    Inline([u8; 8]),
    ArenaOffset(u32),
}

impl OffsetStrView {
    pub const EMPTY: Self = Self {
        len: 0,
        prefix: [0; 4],
        payload: OffsetStrPayload::Inline([0; 8]),
    };

    /// Interns `bytes` into `arena` if `bytes.len() > 12`, or stores inline otherwise.
    pub fn intern(bytes: &[u8], arena: &mut ByteArena) -> Result<Self, SiftError> {
        let len = u32::try_from(bytes.len()).map_err(|_| {
            SiftError::limit("string length exceeds u32::MAX", "Use shorter strings.")
        })?;
        let mut prefix = [0u8; 4];
        let p_take = bytes.len().min(4);
        prefix[..p_take].copy_from_slice(&bytes[..p_take]);
        if bytes.len() <= STRVIEW_INLINE_MAX {
            let mut tail = [0u8; 8];
            if bytes.len() > 4 {
                tail[..bytes.len() - 4].copy_from_slice(&bytes[4..]);
            }
            Ok(Self {
                len,
                prefix,
                payload: OffsetStrPayload::Inline(tail),
            })
        } else {
            let (off, _) = arena.push(bytes)?;
            Ok(Self {
                len,
                prefix,
                payload: OffsetStrPayload::ArenaOffset(off),
            })
        }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.len as usize
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub const fn is_inline(&self) -> bool {
        matches!(self.payload, OffsetStrPayload::Inline(_))
    }

    /// Borrows this entry as a lifetime-bound `StrView<'a>` tied to `arena`.
    #[inline]
    pub fn as_str_view<'a>(&self, arena: &'a ByteArena) -> StrView<'a> {
        match self.payload {
            OffsetStrPayload::Inline(tail) => StrView {
                len: self.len,
                prefix: self.prefix,
                storage: StrStorage::Inline(tail),
            },
            OffsetStrPayload::ArenaOffset(off) => {
                let slice = arena.get(off, self.len).unwrap_or(&[]);
                StrView {
                    len: slice.len() as u32,
                    prefix: self.prefix,
                    storage: StrStorage::Borrowed(slice),
                }
            }
        }
    }
}

/// Borrowed granule/part dictionary (`offsets.len() == n_entries + 1`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DictView<'a> {
    pub offsets: &'a [u32],
    pub bytes: &'a [u8],
    pub part_gen: u64,
}

impl<'a> DictView<'a> {
    #[inline]
    pub fn len(&self) -> usize {
        self.offsets.len().saturating_sub(1)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn get(&self, code: u32) -> Option<&'a [u8]> {
        let idx = code as usize;
        let start = *self.offsets.get(idx)? as usize;
        let end = *self.offsets.get(idx + 1)? as usize;
        self.bytes.get(start..end)
    }

    pub fn to_owned_dict(&self) -> OwnedDict {
        OwnedDict {
            offsets: self.offsets.to_vec().into_boxed_slice(),
            bytes: self.bytes.to_vec().into_boxed_slice(),
            part_gen: self.part_gen,
        }
    }
}

/// Self-owning dictionary for `OwnedColData::Dict32`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OwnedDict {
    pub offsets: Box<[u32]>,
    pub bytes: Box<[u8]>,
    pub part_gen: u64,
}

impl OwnedDict {
    pub fn from_entries<B: AsRef<[u8]>>(entries: &[B], part_gen: u64) -> Result<Self, SiftError> {
        let mut offsets = Vec::with_capacity(entries.len() + 1);
        let mut bytes = Vec::new();
        offsets.push(0u32);
        for entry in entries {
            let s = entry.as_ref();
            bytes.extend_from_slice(s);
            let off = u32::try_from(bytes.len()).map_err(|_| {
                SiftError::limit("dictionary exceeds 4 GiB", "Split dictionary across parts.")
            })?;
            offsets.push(off);
        }
        Ok(Self {
            offsets: offsets.into_boxed_slice(),
            bytes: bytes.into_boxed_slice(),
            part_gen,
        })
    }

    #[inline]
    pub fn as_view(&self) -> DictView<'_> {
        DictView {
            offsets: &self.offsets,
            bytes: &self.bytes,
            part_gen: self.part_gen,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.offsets.len().saturating_sub(1)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
