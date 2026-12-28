//! Safe lifetime-bound German-style string views, `ByteArena` offsets, and dictionaries.
//!
//! Storing `(offset, len)` against `Arc<ByteArena>` eliminates dangling `SVEC_STRVIEW`
//! pointers across per-arm `MemoryContext` resets (`TwoSharedScan.dim_cache`).

use std::cmp::Ordering;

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

    /// Fast header equality check (length + first 4 bytes) before touching tail bytes.
    #[inline]
    pub(crate) const fn header_eq(&self, other: &Self) -> bool {
        self.len == other.len && u32::from_ne_bytes(self.prefix) == u32::from_ne_bytes(other.prefix)
    }

    /// Compares two string views by content, rejecting mismatched lengths/prefixes in O(1).
    #[inline]
    pub(crate) fn content_eq(&self, other: &Self) -> bool {
        if !self.header_eq(other) {
            return false;
        }
        match (self.storage, other.storage) {
            (StrStorage::Inline(a), StrStorage::Inline(b)) => a == b,
            (StrStorage::Borrowed(a), StrStorage::Borrowed(b)) => a == b,
            _ => false,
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
}

/// Self-owning dictionary for `OwnedColData::Dict32`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OwnedDict {
    pub offsets: Box<[u32]>,
    pub bytes: Box<[u8]>,
    pub part_gen: u64,
}

impl OwnedDict {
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
