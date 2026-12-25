//! Shared Format 2.0–2.5 wire helpers, 40-byte order-preserving key bounds,
//! `SiftL0Bounds`, varint/zigzag codecs, TID utilities, and MVCC visibility traits.

use core::cmp::Ordering;
pub use sift_abi::format::{SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST};
use sift_host::SiftError;

/// Order-preserving partition/row key bound width (`SIFT_BOUND_BYTES`).
pub use sift_abi::format::SIFT_BOUND_BYTES;
/// Maximum integer key components encoded inside a 40-byte bound (`SIFT_BOUND_COMPS`).
pub use sift_abi::format::SIFT_BOUND_COMPS;
/// Maximum payload bytes inside a `SiftBound` (`SIFT_BOUND_PAYLOAD`).
pub use sift_abi::format::SIFT_BOUND_PAYLOAD;
/// Maximum number of sort columns in `key_order` (`SIFT_KEY_ORDER_MAX`).
pub use sift_abi::format::SIFT_KEY_ORDER_MAX;
/// Maximum 48-bit packed TID (`SIFT_BOUND_TID_MAX`).
pub const SIFT_BOUND_TID_MAX: u64 = (1u64 << 48) - 1;

/// Sentinel invalid PostgreSQL `BlockNumber`.
pub const INVALID_BLOCK_NO: u32 = u32::MAX;
/// Sentinel invalid 32-bit `TransactionId`.
pub use sift_abi::pg::INVALID_XID;
/// Bootstrap `TransactionId`.
pub const BOOTSTRAP_XID: u32 = 1;
/// First normal `TransactionId`.
pub use sift_abi::pg::FIRST_NORMAL_XID;
/// Frozen `TransactionId` (always visible / settled).
pub use sift_abi::pg::FROZEN_XID;
/// Sentinel invalid 64-bit `FullTransactionId`.
pub const INVALID_FULL_XID: u64 = 0;
/// Sentinel invalid `SubTransactionId`.
pub const INVALID_SUBXID: u32 = 0;

/// Wire size of `SiftL0Bounds` (`120` bytes in `PTAL` v2).
pub const SIFT_L0_BOUNDS_WIRE_SIZE: usize = 120;

const TAG_NULL_FIRST: u8 = 1;
const TAG_INT: u8 = 2;
const TAG_NULL_LAST: u8 = 3;
const TAG_TID: u8 = 4;

#[inline]
pub const fn xid_is_valid(xid: u32) -> bool {
    xid != INVALID_XID
}

pub use sift_abi::xid::xid_is_normal;

#[inline]
pub const fn fxid_is_valid(fxid: u64) -> bool {
    fxid != INVALID_FULL_XID
}

/// Packs `(block, offset)` into a 48-bit TID (`(block << 16) | offset`).
#[inline]
pub const fn pack_tid(block: u32, offset: u16) -> u64 {
    ((block as u64) << 16) | (offset as u64)
}

/// Extracts the 32-bit heap block number from a packed 48-bit TID.
#[inline]
pub const fn tid_block(tid: u64) -> u32 {
    ((tid & SIFT_BOUND_TID_MAX) >> 16) as u32
}

/// Extracts the 16-bit item offset from a packed 48-bit TID.
#[inline]
pub const fn tid_offset(tid: u64) -> u16 {
    (tid & 0xFFFF) as u16
}

/// Single-bit 64-bit Bloom signature for the heap block of `tid` (`sift_tid_block_bit`).
#[inline]
pub const fn tid_block_bit(tid: u64) -> u64 {
    let blk = tid_block(tid) as u64;
    let h = blk.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 58;
    1u64 << (h & 63)
}

/// MurmurHash3 64-bit finalizer (`sift_fmix64`).
pub use sift_abi::hash::fmix64;

/// Rounds `n` up to the next multiple of 8 (`MAXALIGN`).
pub use sift_abi::align::align8 as maxalign;

/// Rounds `n` up to the next multiple of 4.
pub use sift_abi::align::align4;

/// Zigzag-encodes a signed 64-bit integer (`sift_zigzag`).
pub use sift_abi::varint::zigzag;

/// Decodes a zigzag-encoded unsigned 64-bit integer (`sift_unzigzag`).
pub use sift_abi::varint::unzigzag;

/// Appends an unsigned LEB128 varint matching `sift_col_put_varint`.
pub use sift_abi::varint::put_varint;

/// Reads an unsigned LEB128 varint from `buf[*pos..]` matching `sift_get_varint64_n`.
#[inline]
pub fn get_varint(buf: &[u8], pos: &mut usize) -> Result<u64, SiftError> {
    let mut val = 0u64;
    let mut shift = 0u32;
    let mut i = *pos;
    while i < buf.len() {
        let b = buf[i];
        i += 1;
        if shift >= 64 || (shift == 63 && (b & 0x7E) != 0) {
            return Err(SiftError::CorruptData {
                msg: "sift: varint overflow in L0 record".to_owned(),
                detail: String::new(),
            });
        }
        val |= u64::from(b & 0x7F) << shift;
        if (b & 0x80) == 0 {
            *pos = i;
            return Ok(val);
        }
        shift += 7;
    }
    Err(SiftError::CorruptData {
        msg: "sift: truncated varint in L0 record".to_owned(),
        detail: String::new(),
    })
}

#[inline]
pub fn read_u16(buf: &[u8], off: usize) -> Result<u16, SiftError> {
    let s = buf
        .get(off..off + 2)
        .ok_or_else(|| SiftError::CorruptData {
            msg: "sift: truncated u16".to_owned(),
            detail: format!("off={off}, len={}", buf.len()),
        })?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

#[inline]
pub fn read_u32(buf: &[u8], off: usize) -> Result<u32, SiftError> {
    let s = buf
        .get(off..off + 4)
        .ok_or_else(|| SiftError::CorruptData {
            msg: "sift: truncated u32".to_owned(),
            detail: format!("off={off}, len={}", buf.len()),
        })?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

#[inline]
pub fn read_u64(buf: &[u8], off: usize) -> Result<u64, SiftError> {
    let s = buf
        .get(off..off + 8)
        .ok_or_else(|| SiftError::CorruptData {
            msg: "sift: truncated u64".to_owned(),
            detail: format!("off={off}, len={}", buf.len()),
        })?;
    Ok(u64::from_le_bytes([
        s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
    ]))
}

#[inline]
pub fn read_i64(buf: &[u8], off: usize) -> Result<i64, SiftError> {
    Ok(read_u64(buf, off)? as i64)
}

#[inline]
pub fn put_u16(buf: &mut [u8], off: usize, v: u16) {
    buf[off..off + 2].copy_from_slice(&v.to_le_bytes());
}

#[inline]
pub fn put_u32(buf: &mut [u8], off: usize, v: u32) {
    buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

#[inline]
pub fn put_u64(buf: &mut [u8], off: usize, v: u64) {
    buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

#[inline]
pub fn put_i64(buf: &mut [u8], off: usize, v: i64) {
    buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

/// 40-byte order-preserving key bound (`SiftBound` / packed `[u8; 40]`).
///
/// Byte-order comparison (`Ord`) matches the configured key sort order
/// (`ASC`/`DESC`, `NULLS FIRST`/`NULLS LAST`) followed by the 48-bit TID.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct KeyBound {
    pub bytes: [u8; SIFT_BOUND_BYTES],
}

impl Default for KeyBound {
    fn default() -> Self {
        Self::ZERO
    }
}

impl Ord for KeyBound {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        self.bytes.cmp(&other.bytes)
    }
}

impl PartialOrd for KeyBound {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl KeyBound {
    pub const ZERO: Self = Self {
        bytes: [0u8; SIFT_BOUND_BYTES],
    };

    #[inline]
    pub const fn from_bytes(bytes: [u8; SIFT_BOUND_BYTES]) -> Self {
        Self { bytes }
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.bytes[0] == 0
    }

    /// Encodes up to `SIFT_BOUND_COMPS` optional integer key components with sort flags
    /// and an optional 48-bit TID into the 40-byte packed representation.
    pub fn encode(components: &[(Option<i64>, u8)], tid: Option<u64>) -> Self {
        let mut out = [0u8; SIFT_BOUND_BYTES];
        let mut pos = 0usize;
        let count = components.len().min(SIFT_BOUND_COMPS);
        for &(val, flags) in &components[..count] {
            match val {
                None => {
                    out[pos] = if (flags & (SIFT_KEY_NULLS_FIRST as u8)) != 0 {
                        TAG_NULL_FIRST
                    } else {
                        TAG_NULL_LAST
                    };
                    pos += 1;
                }
                Some(v) => {
                    out[pos] = TAG_INT;
                    pos += 1;
                    let mut ord = (v as u64) ^ (1u64 << 63);
                    if (flags & (SIFT_KEY_DESC as u8)) != 0 {
                        ord = !ord;
                    }
                    out[pos..pos + 8].copy_from_slice(&ord.to_be_bytes());
                    pos += 8;
                }
            }
        }
        if let Some(t) = tid
            && components.len() <= SIFT_BOUND_COMPS
            && pos + 7 <= SIFT_BOUND_BYTES
        {
            out[pos] = TAG_TID;
            pos += 1;
            let be = (t & SIFT_BOUND_TID_MAX).to_be_bytes();
            out[pos..pos + 6].copy_from_slice(&be[2..8]);
        }
        Self { bytes: out }
    }

    /// Extracts the trailing 48-bit TID if present in this bound.
    pub fn tid(&self) -> Option<u64> {
        let mut pos = 0usize;
        while pos < SIFT_BOUND_BYTES {
            match self.bytes[pos] {
                0 => return None,
                TAG_NULL_FIRST | TAG_NULL_LAST => pos += 1,
                TAG_INT => pos += 9,
                TAG_TID if pos + 7 <= SIFT_BOUND_BYTES => {
                    let mut raw = [0u8; 8];
                    raw[2..8].copy_from_slice(&self.bytes[pos + 1..pos + 7]);
                    return Some(u64::from_be_bytes(raw));
                }
                _ => return None,
            }
        }
        None
    }

    /// Replaces the trailing 48-bit TID in place if this bound carries one.
    pub fn set_tid(&mut self, tid: u64) -> bool {
        let mut pos = 0usize;
        while pos < SIFT_BOUND_BYTES {
            match self.bytes[pos] {
                0 => return false,
                TAG_NULL_FIRST | TAG_NULL_LAST => pos += 1,
                TAG_INT => pos += 9,
                TAG_TID if pos + 7 <= SIFT_BOUND_BYTES => {
                    let be = (tid & SIFT_BOUND_TID_MAX).to_be_bytes();
                    self.bytes[pos + 1..pos + 7].copy_from_slice(&be[2..8]);
                    return true;
                }
                _ => return false,
            }
        }
        false
    }

    /// Big-endian `(hi, lo)` 16-byte prefix used by `LoserTree` for fast comparisons.
    #[inline]
    pub fn prefix_u64s(&self) -> (u64, u64) {
        let hi = u64::from_be_bytes([
            self.bytes[0],
            self.bytes[1],
            self.bytes[2],
            self.bytes[3],
            self.bytes[4],
            self.bytes[5],
            self.bytes[6],
            self.bytes[7],
        ]);
        let lo = u64::from_be_bytes([
            self.bytes[8],
            self.bytes[9],
            self.bytes[10],
            self.bytes[11],
            self.bytes[12],
            self.bytes[13],
            self.bytes[14],
            self.bytes[15],
        ]);
        (hi, lo)
    }

    /// Returns true if `self` lies within `[lo, hi)` (where `hi.is_empty()` is unbounded).
    #[inline]
    pub fn in_range(&self, lo: &KeyBound, hi: &KeyBound) -> bool {
        self >= lo && (hi.is_empty() || self < hi)
    }
}

/// 120-byte L0 envelope bounds carried in `PTAL` v2 (`SiftL0Bounds`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftL0Bounds {
    pub flags: u16,
    pub time_mask: u16,
    pub key_sig: u32,
    pub key_lo: KeyBound,
    pub key_hi: KeyBound,
    pub time_min: [i64; 2],
    pub time_max: [i64; 2],
}

pub const SIFT_L0_BOUNDS_VALID: u16 = 1 << 0;
pub const SIFT_L0_BOUNDS_HAS_KEYS: u16 = 1 << 1;

impl SiftL0Bounds {
    pub fn empty_known(key_sig: u32) -> Self {
        Self {
            flags: SIFT_L0_BOUNDS_VALID,
            time_mask: 0,
            key_sig,
            key_lo: KeyBound::ZERO,
            key_hi: KeyBound::ZERO,
            time_min: [i64::MAX, i64::MAX],
            time_max: [i64::MIN, i64::MIN],
        }
    }

    pub fn widen(&mut self, other: &Self) {
        if (other.flags & SIFT_L0_BOUNDS_VALID) == 0 {
            self.flags = 0;
            return;
        }
        if (self.flags & SIFT_L0_BOUNDS_VALID) == 0 {
            *self = *other;
            return;
        }
        if (other.flags & SIFT_L0_BOUNDS_HAS_KEYS) != 0 {
            if (self.flags & SIFT_L0_BOUNDS_HAS_KEYS) == 0 {
                self.key_lo = other.key_lo;
                self.key_hi = other.key_hi;
                self.flags |= SIFT_L0_BOUNDS_HAS_KEYS;
            } else {
                if other.key_lo < self.key_lo {
                    self.key_lo = other.key_lo;
                }
                if other.key_hi > self.key_hi {
                    self.key_hi = other.key_hi;
                }
            }
        }
        for i in 0..2 {
            let bit = 1u16 << i;
            if (other.time_mask & bit) != 0 {
                if (self.time_mask & bit) == 0 {
                    self.time_min[i] = other.time_min[i];
                    self.time_max[i] = other.time_max[i];
                    self.time_mask |= bit;
                } else {
                    self.time_min[i] = self.time_min[i].min(other.time_min[i]);
                    self.time_max[i] = self.time_max[i].max(other.time_max[i]);
                }
            }
        }
    }

    pub fn encode(&self) -> [u8; SIFT_L0_BOUNDS_WIRE_SIZE] {
        let mut buf = [0u8; SIFT_L0_BOUNDS_WIRE_SIZE];
        put_u16(&mut buf, 0, self.flags);
        put_u16(&mut buf, 2, self.time_mask);
        put_u32(&mut buf, 4, self.key_sig);
        buf[8..48].copy_from_slice(&self.key_lo.bytes);
        buf[48..88].copy_from_slice(&self.key_hi.bytes);
        put_i64(&mut buf, 88, self.time_min[0]);
        put_i64(&mut buf, 96, self.time_min[1]);
        put_i64(&mut buf, 104, self.time_max[0]);
        put_i64(&mut buf, 112, self.time_max[1]);
        buf
    }

    pub fn decode(buf: &[u8]) -> Result<Self, SiftError> {
        if buf.len() < SIFT_L0_BOUNDS_WIRE_SIZE {
            return Err(SiftError::CorruptData {
                msg: "sift: truncated SiftL0Bounds".to_owned(),
                detail: format!("len={}", buf.len()),
            });
        }
        let mut key_lo = [0u8; SIFT_BOUND_BYTES];
        let mut key_hi = [0u8; SIFT_BOUND_BYTES];
        key_lo.copy_from_slice(&buf[8..48]);
        key_hi.copy_from_slice(&buf[48..88]);
        Ok(Self {
            flags: read_u16(buf, 0)?,
            time_mask: read_u16(buf, 2)?,
            key_sig: read_u32(buf, 4)?,
            key_lo: KeyBound::from_bytes(key_lo),
            key_hi: KeyBound::from_bytes(key_hi),
            time_min: [read_i64(buf, 88)?, read_i64(buf, 96)?],
            time_max: [read_i64(buf, 104)?, read_i64(buf, 112)?],
        })
    }
}

/// Transaction commit/abort/in-progress status for pure-Rust MVCC checks.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum XidStatus {
    Committed,
    Aborted,
    InProgress,
}

/// Pure-Rust transaction status & full-XID epoch oracle (`SiftDvOps` + clog).
pub trait XidOracle {
    fn status(&self, xid: u32) -> XidStatus;
    fn full_xid(&self, xid: u32) -> u64;

    #[inline]
    fn is_committed(&self, xid: u32) -> bool {
        !xid_is_normal(xid) || self.status(xid) == XidStatus::Committed
    }

    #[inline]
    fn is_aborted(&self, xid: u32) -> bool {
        xid_is_normal(xid) && self.status(xid) == XidStatus::Aborted
    }
}

/// Simple deterministic MVCC snapshot for pure-Rust visibility evaluation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MvccSnapshot {
    /// All transactions with `xid < xmin` are finished (committed or aborted).
    pub xmin: u32,
    /// All transactions with `xid >= xmax` are invisible (started after snapshot).
    pub xmax: u32,
    /// Transactions in `[xmin, xmax)` that were still in progress when snapshot was taken.
    pub in_progress: Vec<u32>,
    /// Current transaction ID (sees own changes up to `cur_cid`).
    pub cur_xid: u32,
    /// Current command ID within `cur_xid`.
    pub cur_cid: u32,
}

impl MvccSnapshot {
    /// Creates a snapshot that sees every committed transaction below `xmax`.
    pub fn at(xmax: u32) -> Self {
        Self {
            xmin: xmax,
            xmax,
            in_progress: Vec::new(),
            cur_xid: INVALID_XID,
            cur_cid: 0,
        }
    }

    /// Returns true if a transaction `(xid, cid)` is visible to this snapshot.
    pub fn sees_xid<O: XidOracle + ?Sized>(&self, xid: u32, cid: u32, oracle: &O) -> bool {
        if xid == INVALID_XID {
            return true;
        }
        if xid == FROZEN_XID || xid == BOOTSTRAP_XID {
            return true;
        }
        if self.cur_xid != INVALID_XID && xid == self.cur_xid {
            return cid < self.cur_cid;
        }
        if xid >= self.xmax {
            return false;
        }
        if xid >= self.xmin && self.in_progress.contains(&xid) {
            return false;
        }
        oracle.is_committed(xid)
    }
}

/// Deterministic in-memory `XidOracle` useful for unit & crash tests.
#[derive(Clone, Debug, Default)]
pub struct StaticXidOracle {
    pub epoch: u64,
    pub committed: Vec<u32>,
    pub aborted: Vec<u32>,
}

impl StaticXidOracle {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn commit(&mut self, xid: u32) {
        self.aborted.retain(|&x| x != xid);
        if !self.committed.contains(&xid) {
            self.committed.push(xid);
        }
    }

    pub fn abort(&mut self, xid: u32) {
        self.committed.retain(|&x| x != xid);
        if !self.aborted.contains(&xid) {
            self.aborted.push(xid);
        }
    }
}

impl XidOracle for StaticXidOracle {
    fn status(&self, xid: u32) -> XidStatus {
        if !xid_is_normal(xid) {
            return XidStatus::Committed;
        }
        if self.aborted.contains(&xid) {
            XidStatus::Aborted
        } else if self.committed.contains(&xid) {
            XidStatus::Committed
        } else {
            XidStatus::InProgress
        }
    }

    fn full_xid(&self, xid: u32) -> u64 {
        if !xid_is_valid(xid) {
            INVALID_FULL_XID
        } else {
            (self.epoch << 32) | u64::from(xid)
        }
    }
}
