//! Optional `SEC_SCOPE_L1_DAYINDEX` (`0x0427`, `SDI1` v1) codec and pruning helpers,
//! plus `SIFT_PCONTRIB_FLAG_DAY_MASK` day-presence bitmask helpers.

use crate::le::{check_len, i32_at, u32_at, u64_at};
use sift_host::SiftError;

pub const L1_DAYINDEX_MAGIC: [u8; 4] = *b"SDI1";
pub const L1_DAYINDEX_VER: u32 = 1;
pub const L1_DAYINDEX_HDR_LEN: usize = 16;
pub const L1_DAYINDEX_ENTRY_LEN: usize = 16;
pub const L1_DAYINDEX_SPAN_BITS: u32 = 64;
pub const L1_DAYINDEX_EMPTY_EXCL_MIN: i32 = i32::MAX;
pub const L1_DAYINDEX_EMPTY_EXCL_MAX: i32 = i32::MIN;
pub const SIFT_PCONTRIB_FLAG_DAY_MASK: u32 = 1 << 1;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct L1DayIndexHdr {
    pub magic: [u8; 4],
    pub version: u32,
    pub nnodes: u32,
    pub flags: u32,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct L1DayIndexEntry {
    pub excl_day_min: i32,
    pub excl_day_max: i32,
    pub day_bits: u64,
}

impl L1DayIndexEntry {
    #[inline]
    pub const fn empty() -> Self {
        Self {
            excl_day_min: L1_DAYINDEX_EMPTY_EXCL_MIN,
            excl_day_max: L1_DAYINDEX_EMPTY_EXCL_MAX,
            day_bits: 0,
        }
    }

    #[inline]
    pub const fn conservative() -> Self {
        l1_dayindex_conservative_entry(true, true)
    }

    pub fn from_days(node_min_day: i32, live_days: &[i32], excl_days: &[i32]) -> Self {
        l1_dayindex_entry_from_days(node_min_day, live_days, excl_days)
    }
}

/// Conservative fallback entry for verbatim-carried or undecoded L1 nodes.
/// Empty live/excl tables still keep exact empty bounds; non-empty tables never false-prune.
#[inline]
pub const fn l1_dayindex_conservative_entry(has_live: bool, has_excl: bool) -> L1DayIndexEntry {
    L1DayIndexEntry {
        excl_day_min: if has_excl {
            i32::MIN
        } else {
            L1_DAYINDEX_EMPTY_EXCL_MIN
        },
        excl_day_max: if has_excl {
            i32::MAX
        } else {
            L1_DAYINDEX_EMPTY_EXCL_MAX
        },
        day_bits: if has_live { u64::MAX } else { 0 },
    }
}

/// Builds a 16-byte `L1DayIndexEntry` from an L1 node's minimum day, live day list,
/// and exclusive day list.
pub fn l1_dayindex_entry_from_days(
    node_min_day: i32,
    live_days: &[i32],
    excl_days: &[i32],
) -> L1DayIndexEntry {
    let mut excl_day_min = L1_DAYINDEX_EMPTY_EXCL_MIN;
    let mut excl_day_max = L1_DAYINDEX_EMPTY_EXCL_MAX;
    for &d in excl_days {
        if d < excl_day_min {
            excl_day_min = d;
        }
        if d > excl_day_max {
            excl_day_max = d;
        }
    }
    let day_bits = pcontrib_day_mask_from_days(node_min_day, live_days.iter().copied());
    L1DayIndexEntry {
        excl_day_min,
        excl_day_max,
        day_bits,
    }
}

#[inline]
pub const fn l1_dayindex_byte_len(nnodes: u32) -> u64 {
    (L1_DAYINDEX_HDR_LEN as u64) + (nnodes as u64) * (L1_DAYINDEX_ENTRY_LEN as u64)
}

pub fn encode_l1_dayindex(entries: &[L1DayIndexEntry], flags: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(L1_DAYINDEX_HDR_LEN + entries.len() * L1_DAYINDEX_ENTRY_LEN);
    out.extend_from_slice(&L1_DAYINDEX_MAGIC);
    out.extend_from_slice(&L1_DAYINDEX_VER.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    out.extend_from_slice(&flags.to_le_bytes());
    for e in entries {
        out.extend_from_slice(&e.excl_day_min.to_le_bytes());
        out.extend_from_slice(&e.excl_day_max.to_le_bytes());
        out.extend_from_slice(&e.day_bits.to_le_bytes());
    }
    out
}

pub fn decode_l1_dayindex_hdr(bytes: &[u8]) -> Result<L1DayIndexHdr, SiftError> {
    let hdr = check_len(bytes, L1_DAYINDEX_HDR_LEN, "l1_dayindex header")?;
    let magic: [u8; 4] = [hdr[0], hdr[1], hdr[2], hdr[3]];
    if magic != L1_DAYINDEX_MAGIC {
        return Err(SiftError::corrupt_data("l1_dayindex bad magic"));
    }
    let version = u32_at(hdr, 4);
    if version != L1_DAYINDEX_VER {
        return Err(SiftError::corrupt_data("l1_dayindex unsupported version"));
    }
    let nnodes = u32_at(hdr, 8);
    let flags = u32_at(hdr, 12);
    Ok(L1DayIndexHdr {
        magic,
        version,
        nnodes,
        flags,
    })
}

pub fn decode_l1_dayindex_entry_raw(entry_bytes: &[u8]) -> Result<L1DayIndexEntry, SiftError> {
    let sl = check_len(entry_bytes, L1_DAYINDEX_ENTRY_LEN, "l1_dayindex entry")?;
    Ok(L1DayIndexEntry {
        excl_day_min: i32_at(sl, 0),
        excl_day_max: i32_at(sl, 4),
        day_bits: u64_at(sl, 8),
    })
}

pub fn decode_l1_dayindex_entry(bytes: &[u8], idx: u32) -> Result<L1DayIndexEntry, SiftError> {
    let hdr = decode_l1_dayindex_hdr(bytes)?;
    if idx >= hdr.nnodes {
        return Err(SiftError::corrupt_data(
            "l1_dayindex entry index out of range",
        ));
    }
    let off = L1_DAYINDEX_HDR_LEN
        .checked_add((idx as usize).saturating_mul(L1_DAYINDEX_ENTRY_LEN))
        .ok_or_else(|| SiftError::corrupt_data("l1_dayindex entry offset overflow"))?;
    let sl = bytes
        .get(off..off + L1_DAYINDEX_ENTRY_LEN)
        .ok_or_else(|| SiftError::corrupt_data("truncated l1_dayindex entry"))?;
    decode_l1_dayindex_entry_raw(sl)
}

#[inline]
pub const fn l1_excl_may_overlap(entry: &L1DayIndexEntry, lo_day: i32, hi_day: i32) -> bool {
    if lo_day > hi_day || entry.excl_day_min > entry.excl_day_max {
        return false;
    }
    !(entry.excl_day_max < lo_day || entry.excl_day_min > hi_day)
}

#[inline]
const fn daymask_may_overlap_bits(
    node_min_day: i32,
    day_bits: u64,
    lo_day: i32,
    hi_day: i32,
) -> bool {
    if lo_day > hi_day || day_bits == 0 || hi_day < node_min_day {
        return false;
    }
    if day_bits == u64::MAX {
        return true;
    }
    let rel_lo = (lo_day as i64) - (node_min_day as i64);
    let rel_hi = (hi_day as i64) - (node_min_day as i64);
    if rel_hi < 0 || rel_lo >= L1_DAYINDEX_SPAN_BITS as i64 {
        return false;
    }
    let bit_lo = if rel_lo < 0 { 0u32 } else { rel_lo as u32 };
    let bit_hi = if rel_hi >= L1_DAYINDEX_SPAN_BITS as i64 {
        L1_DAYINDEX_SPAN_BITS - 1
    } else {
        rel_hi as u32
    };
    let width = bit_hi - bit_lo + 1;
    let qmask = if width >= L1_DAYINDEX_SPAN_BITS {
        u64::MAX
    } else {
        ((1u64 << width) - 1) << bit_lo
    };
    (day_bits & qmask) != 0
}

#[inline]
pub const fn l1_live_daymask_may_overlap(
    node_min_day: i32,
    entry: &L1DayIndexEntry,
    lo_day: i32,
    hi_day: i32,
) -> bool {
    daymask_may_overlap_bits(node_min_day, entry.day_bits, lo_day, hi_day)
}

/// Builds a 64-bit day-presence bitmask relative to `min_day`.
/// Saturates to `u64::MAX` whenever any day falls outside `[min_day, min_day + 63]`.
pub fn pcontrib_day_mask_from_days<I>(min_day: i32, days: I) -> u64
where
    I: IntoIterator<Item = i32>,
{
    let mut mask = 0u64;
    for d in days {
        let delta = i64::from(d) - i64::from(min_day);
        if !(0..i64::from(L1_DAYINDEX_SPAN_BITS)).contains(&delta) {
            return u64::MAX;
        }
        mask |= 1u64 << (delta as u32);
    }
    mask
}

#[inline]
pub const fn encode_pcontrib_day_mask(day_bits: u64) -> [u8; 8] {
    day_bits.to_le_bytes()
}

pub fn decode_pcontrib_day_mask(bytes: &[u8]) -> Result<u64, SiftError> {
    let sl = check_len(bytes, 8, "pcontrib day_mask")?;
    Ok(u64_at(sl, 0))
}

#[inline]
pub const fn pcontrib_day_mask_may_overlap(
    min_day: i32,
    max_day: i32,
    day_bits: u64,
    lo_day: i32,
    hi_day: i32,
) -> bool {
    if lo_day > hi_day || min_day > max_day || max_day < lo_day || min_day > hi_day {
        return false;
    }
    daymask_may_overlap_bits(min_day, day_bits, lo_day, hi_day)
}
