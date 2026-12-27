//! Cache-line aligned 64-byte slot (`AggSlot64`), inline key, config, and wide-key arena.
//!
//! Mirrors `SiftAggSlot64`, `SiftInlineKey16`, and `SiftWideKey` in `src/agg/ht/ffi.h`.

use core::mem::size_of;
use sift_abi::bytes::u64_at;

use sift_host::SiftError;

/// Number of control bytes matched in a single SIMD/scalar group probe.
pub const HT_GROUP_WIDTH: usize = 16;
/// Minimum power-of-2 slot capacity of a `SaltedHt`.
pub const HT_MIN_SLOTS: usize = 64;
/// Load factor numerator (`7/8 = 87.5%`).
pub const HT_MAX_LOAD_NUM: usize = 7;
/// Load factor denominator (`7/8 = 87.5%`).
pub const HT_MAX_LOAD_DEN: usize = 8;
/// Sentinel indicating a slot has no out-of-line extended state block.
pub const HT_NO_EXT: u32 = u32::MAX;

/// Control byte for a never-occupied slot (terminates probe chains).
pub const CTRL_EMPTY: u8 = 0x00;
/// Control byte for a deleted slot (tombstone: probe continues, insert may reuse).
pub const CTRL_DELETED: u8 = 0x7F;

/// Fixed 16-byte inline group key (two `u64` words).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct InlineKey16 {
    pub words: [u64; 2],
}

impl InlineKey16 {
    #[inline]
    pub const fn new(lo: u64, hi: u64) -> Self {
        Self { words: [lo, hi] }
    }

    #[inline]
    pub const fn from_u64(v: u64) -> Self {
        Self { words: [v, 0] }
    }

    #[inline]
    pub const fn from_i64(v: i64) -> Self {
        Self {
            words: [v as u64, 0],
        }
    }

    #[inline]
    pub fn to_le_bytes(self) -> [u8; 16] {
        let mut out = [0u8; 16];
        out[..8].copy_from_slice(&self.words[0].to_le_bytes());
        out[8..].copy_from_slice(&self.words[1].to_le_bytes());
        out
    }

    #[inline]
    pub fn from_le_bytes(bytes: [u8; 16]) -> Self {
        let lo = u64_at(&bytes, 0);
        let hi = u64_at(&bytes, 8);
        Self { words: [lo, hi] }
    }
}

/// 32-byte inline aggregate state inside `AggSlot64`.
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SlotAgg {
    pub raw: [u8; 32],
}

impl SlotAgg {
    #[inline]
    pub fn i64_at(&self, idx: usize) -> i64 {
        let off = idx * 8;
        i64::from_le_bytes([
            self.raw[off],
            self.raw[off + 1],
            self.raw[off + 2],
            self.raw[off + 3],
            self.raw[off + 4],
            self.raw[off + 5],
            self.raw[off + 6],
            self.raw[off + 7],
        ])
    }

    #[inline]
    pub fn set_i64_at(&mut self, idx: usize, val: i64) {
        let off = idx * 8;
        self.raw[off..off + 8].copy_from_slice(&val.to_le_bytes());
    }

    #[inline]
    pub fn f64_at(&self, idx: usize) -> f64 {
        f64::from_bits(self.i64_at(idx) as u64)
    }

    #[inline]
    pub fn i128_at(&self, idx: usize) -> i128 {
        let off = idx * 16;
        let mut bytes = [0u8; 16];
        bytes.copy_from_slice(&self.raw[off..off + 16]);
        i128::from_le_bytes(bytes)
    }

    /// Initializes the first four `i64` lanes as `(count=0, sum=0, min=i64::MAX, max=i64::MIN)`.
    #[inline]
    pub fn init_cmsm(&mut self) {
        self.set_i64_at(0, 0);
        self.set_i64_at(1, 0);
        self.set_i64_at(2, i64::MAX);
        self.set_i64_at(3, i64::MIN);
    }

    /// Folds a single `i64` value into `(count, wrapping_sum, min, max)`.
    #[inline]
    pub fn add_cmsm(&mut self, v: i64) {
        self.set_i64_at(0, self.i64_at(0).wrapping_add(1));
        self.set_i64_at(1, self.i64_at(1).wrapping_add(v));
        self.set_i64_at(2, self.i64_at(2).min(v));
        self.set_i64_at(3, self.i64_at(3).max(v));
    }

    /// Merges another `(count, wrapping_sum, min, max)` slot into `self`.
    #[inline]
    pub fn merge_cmsm(&mut self, other: &Self) {
        self.set_i64_at(0, self.i64_at(0).wrapping_add(other.i64_at(0)));
        self.set_i64_at(1, self.i64_at(1).wrapping_add(other.i64_at(1)));
        self.set_i64_at(2, self.i64_at(2).min(other.i64_at(2)));
        self.set_i64_at(3, self.i64_at(3).max(other.i64_at(3)));
    }
}

/// 64-byte cache-line aligned hash table slot matching `SiftAggSlot64` in `src/agg/ht/ffi.h`.
///
/// Layout: `[0..8] hash64`, `[8..24] key`, `[24..28] flags`, `[28..32] ext_idx`, `[32..64] agg`.
/// For wide-key tables: `key.words[0]` packs `(arena_off: u32) | ((len: u32) << 32)` and
/// `key.words[1]` stores `key_nulls`.
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct AggSlot64 {
    pub hash64: u64,
    pub key: InlineKey16,
    pub flags: u32,
    pub ext_idx: u32,
    pub agg: SlotAgg,
}

const _: () = assert!(size_of::<AggSlot64>() == 64);

impl AggSlot64 {
    #[inline]
    pub const fn wide_ref(&self) -> (usize, usize) {
        let off = (self.key.words[0] & 0xFFFF_FFFF) as usize;
        let len = (self.key.words[0] >> 32) as usize;
        (off, len)
    }

    #[inline]
    pub const fn wide_nulls(&self) -> u64 {
        self.key.words[1]
    }

    #[inline]
    pub(crate) fn set_wide_ref(&mut self, off: u32, len: u32, nulls: u64) {
        self.key.words[0] = (off as u64) | ((len as u64) << 32);
        self.key.words[1] = nulls;
    }
}

/// Configuration for creating a `SaltedHt`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct HtConfig {
    /// Minimum initial slot capacity (rounded up to power of two >= 64).
    pub min_slots: usize,
    /// When `true`, keys are arbitrary byte slices stored in the table's wide arena.
    pub wide_key: bool,
    /// Out-of-line extended state block size per group (0 = none; rounded up to multiple of 16).
    pub ext_stride: usize,
    /// When `true`, extended state is stored inline inside `slot.agg.raw` (requires `ext_stride <= 32`).
    pub inline_ext: bool,
    /// Optional strict `work_mem` cap in bytes; growing past this returns `SiftError::WorkMem`.
    pub max_bytes: Option<usize>,
    /// Optional group lock cap (like `lock_at` in C); once `len() >= lock_at`, misses return `Locked`.
    pub lock_at: Option<usize>,
}

impl Default for HtConfig {
    fn default() -> Self {
        Self {
            min_slots: HT_MIN_SLOTS,
            wide_key: false,
            ext_stride: 0,
            inline_ext: false,
            max_bytes: None,
            lock_at: None,
        }
    }
}

impl HtConfig {
    #[inline]
    pub const fn inline(min_slots: usize) -> Self {
        Self {
            min_slots,
            wide_key: false,
            ext_stride: 0,
            inline_ext: false,
            max_bytes: None,
            lock_at: None,
        }
    }

    #[inline]
    pub const fn wide(min_slots: usize) -> Self {
        Self {
            min_slots,
            wide_key: true,
            ext_stride: 0,
            inline_ext: false,
            max_bytes: None,
            lock_at: None,
        }
    }

    #[inline]
    pub const fn with_max_bytes(mut self, max_bytes: usize) -> Self {
        self.max_bytes = Some(max_bytes);
        self
    }

    #[inline]
    pub const fn with_ext_stride(mut self, ext_stride: usize) -> Self {
        self.ext_stride = ext_stride;
        self
    }

    #[inline]
    pub const fn with_lock_at(mut self, lock_at: usize) -> Self {
        self.lock_at = Some(lock_at);
        self
    }
}

/// Result of an upsert into `SaltedHt`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum UpsertOutcome {
    /// Existing group slot at `index`.
    Found(usize),
    /// Newly created group slot at `index`.
    Inserted(usize),
    /// Table reached `lock_at` and rejected inserting a new group.
    Locked,
}

impl UpsertOutcome {
    #[inline]
    pub const fn index(self) -> Option<usize> {
        match self {
            Self::Found(i) | Self::Inserted(i) => Some(i),
            Self::Locked => None,
        }
    }

    #[inline]
    pub const fn is_found(self) -> bool {
        matches!(self, Self::Found(_))
    }

    #[inline]
    pub const fn is_inserted(self) -> bool {
        matches!(self, Self::Inserted(_))
    }
}

/// Safe bump arena storing variable-length wide keys as contiguous bytes.
#[derive(Clone, Debug, Default)]
pub struct WideArena {
    buf: Vec<u8>,
}

impl WideArena {
    #[inline]
    pub fn len(&self) -> usize {
        self.buf.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.buf.capacity()
    }

    #[inline]
    pub fn clear(&mut self) {
        self.buf.clear();
    }

    #[inline]
    pub fn shrink_clear(&mut self) {
        self.buf = Vec::new();
    }

    #[inline]
    pub fn slice(&self, off: usize, len: usize) -> &[u8] {
        &self.buf[off..off + len]
    }

    pub(crate) fn append_parts(
        &mut self,
        head: &[u8],
        tail: &[u8],
    ) -> Result<(u32, u32), SiftError> {
        let total = head
            .len()
            .checked_add(tail.len())
            .ok_or_else(|| SiftError::limit("wide key exceeds u32 length", "Reduce key width."))?;
        let len_u32 = u32::try_from(total)
            .map_err(|_| SiftError::limit("wide key exceeds u32 length", "Reduce key width."))?;
        let off_u32 = u32::try_from(self.buf.len()).map_err(|_| {
            SiftError::limit(
                "wide key arena exceeds 4 GiB",
                "Spill or reduce group count.",
            )
        })?;
        self.buf.extend_from_slice(head);
        self.buf.extend_from_slice(tail);
        Ok((off_u32, len_u32))
    }
}
