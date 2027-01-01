//! Authoritative Format 2.0–2.5 `SCT2` v4..v6 wire structures, `ScopeCowDir`
//! v2 codecs, and `chunk_em` entity-month span delta-varint codecs matching
//! `src/col/f2/scope/{chunk_tree.h,chunk_cow.h,chunk_cow.c,chunk_em.c}`.

use crate::store_common_abi_types::CScopeEmSpan;
use sift_f2_cube::abi_types_io::{SiftScopeEntityMonthEntryC, SiftScopeEntityMonthHeaderC};
use sift_f2_cube::ent_month::{EM_ENTRY_SIZE, SiftScopeEntityMonthEntry};
use sift_f2_cube::wire::WireCur;
use sift_f2_wire::meas_mask::unzigzag;
use sift_host::SiftError;

use crate::{corrupt, le};

pub const SIFT_SCOPE_CTREE_MAGIC: u32 = 0x5343_5432; // "SCT2"
pub(crate) const SIFT_SCOPE_CTREE_VER_V4: u16 = 4;
pub const SIFT_SCOPE_CTREE_VER: u16 = 5;
pub const SIFT_SCOPE_CTREE_VER_OPT_SPLIT: u16 = 6;
pub const SIFT_SCOPE_CTREE_MAX_CHUNKS: usize = 1024;
pub const SIFT_SCOPE_CHUNK_BYTES: usize = 64 * 1024;
pub const SIFT_SCOPE_CHUNK_MAX_RAW: u64 = 2u64 << 30;
pub const SIFT_SCOPE_COMPACT_BYTES: usize = 2 * SIFT_SCOPE_CHUNK_BYTES;
pub const SIFT_SCOPE_PREBUILT_HDR_PAD: usize = 1024;
pub const SIFT_SCOPE_PACK_LEVEL: i32 = 19;
pub const SIFT_SCOPE_BULK_LEVEL: i32 = 3;
pub const SIFT_SCOPE_OPT_DIR_BLK: usize = 8192;

pub const SIFT_SCOPE_SUB_PLANES: u32 = 1u32 << 31;
pub const SIFT_SCOPE_SUB_L1_DELTA: u32 = 1u32 << 30;
pub const SIFT_SCOPE_SUB_FLAGS: u32 = SIFT_SCOPE_SUB_PLANES | SIFT_SCOPE_SUB_L1_DELTA;

pub const SIFT_SCOPE_OPT_VAR_BIT: u32 = 0x8000_0000;
pub const SIFT_SCOPE_OPT_RAW_BIT: u32 = 0x8000_0000;

/// Returns the required extent slot count for `SCT2` version `ver` and `nchunks`:
/// v4 = `2n + 3`, v5 = `2n + 5`, v6 (`OPT_SPLIT`) = `2n + 6`.
#[inline]
pub(crate) const fn extent_slots_for_version(ver: u16, nchunks: u16) -> u32 {
    let n = nchunks as u32;
    if ver >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT {
        2 * n + 6
    } else if ver >= SIFT_SCOPE_CTREE_VER {
        2 * n + 5
    } else {
        2 * n + 3
    }
}

/// 40-byte `ScopeEmSpan` (`chunk_tree.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeEmSpan {
    pub raw_off: u64,
    pub blob_off: u64,
    pub cube_base: u64,
    pub raw_len: u32,
    pub blob_len: u32,
    pub encoded_len: u32,
    pub entries: u32,
}

impl ScopeEmSpan {
    pub const WIRE_SIZE: usize = 40;

    pub fn encode(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.raw_off.to_le_bytes());
        out.extend_from_slice(&self.blob_off.to_le_bytes());
        out.extend_from_slice(&self.cube_base.to_le_bytes());
        out.extend_from_slice(&self.raw_len.to_le_bytes());
        out.extend_from_slice(&self.blob_len.to_le_bytes());
        out.extend_from_slice(&self.encoded_len.to_le_bytes());
        out.extend_from_slice(&self.entries.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::WIRE_SIZE {
            return Err(corrupt("truncated ScopeEmSpan"));
        }
        Ok(Self {
            raw_off: le::u64_at(bytes, 0),
            blob_off: le::u64_at(bytes, 8),
            cube_base: le::u64_at(bytes, 16),
            raw_len: le::u32_at(bytes, 24),
            blob_len: le::u32_at(bytes, 28),
            encoded_len: le::u32_at(bytes, 32),
            entries: le::u32_at(bytes, 36),
        })
    }
}

// ---------------------------------------------------------------------------
// Entity-Month Chunk Packing & Delta-Varint Entry Codec (`chunk_em.c`)
// ---------------------------------------------------------------------------

/// Decodes a delta-varint `ScopeEmSpan` back into `SiftScopeEntityMonthEntry`
/// records (`sift_scope_em_decode`).
pub fn decode_em_span(span: &ScopeEmSpan, encoded: &[u8]) -> Result<Vec<SiftScopeEntityMonthEntry>, SiftError> {
    if !(span.raw_len as usize).is_multiple_of(EM_ENTRY_SIZE) || encoded.len() != span.encoded_len as usize {
        return Err(corrupt("invalid ScopeEmSpan entry length"));
    }
    let n = (span.raw_len as usize) / EM_ENTRY_SIZE;
    let mut cur = WireCur::new(encoded);
    let mut out = Vec::with_capacity(n);
    let mut member = 0u64;
    let mut cube = span.cube_base;
    let mut month = 0i64;

    for _ in 0..n {
        let dm = cur.get_var();
        let dt = unzigzag(cur.get_var());
        let size_and_excl = cur.get_var();
        member = member.wrapping_add(dm);
        if dm != 0 {
            month = 0;
        }
        let next_month = month.checked_add(dt);
        let clen = size_and_excl >> 1;
        if cur.is_bad()
            || next_month.is_none_or(|m| m < i64::from(i32::MIN) || m > i64::from(i32::MAX))
            || clen > u64::from(u32::MAX)
            || clen > u64::MAX - cube
        {
            return Err(corrupt("corrupt delta-varint entity-month span"));
        }
        month = next_month.unwrap_or(0);
        out.push(SiftScopeEntityMonthEntry {
            entity_id: member as i64,
            month_id: month as i32,
            cube_len: clen as u32,
            cube_off: cube,
            is_excl: (size_and_excl & 1) as u8,
            day_mask_len: 0,
            part_slot: 0,
        });
        cube += clen;
    }
    if cur.is_bad() || !cur.at_end() {
        return Err(corrupt("trailing bytes in delta-varint entity-month span"));
    }
    Ok(out)
}

// Before the writer preserved masks, compact spans advanced past cubes but not their masks.
// Compare the last reconstructed cube end with the next independent offset.
pub fn missing_mask_bytes(
    spans: &[CScopeEmSpan],
    header: impl FnOnce() -> Result<Option<SiftScopeEntityMonthHeaderC>, SiftError>,
    read: impl Fn(u64) -> Result<SiftScopeEntityMonthEntryC, SiftError>,
) -> Result<bool, SiftError> {
    let mut compact = spans.iter().filter(|s| s.entries != 0).peekable();
    if compact.peek().is_none() {
        return Ok(false);
    }
    let damaged = || corrupt("damaged entity-month directory");
    let hdr = header()?.ok_or_else(damaged)?;
    let size = size_of::<SiftScopeEntityMonthEntryC>() as u64;
    let end = hdr.entries_off.checked_add(u64::from(hdr.nentries) * size).ok_or_else(damaged)?;
    for span in compact {
        let len = u64::from(span.raw_len);
        let next = span.raw_off.checked_add(len).ok_or_else(damaged)?;
        if len < size || span.raw_off < hdr.entries_off || next > end || !(end - next).is_multiple_of(size) {
            return Err(damaged());
        }
        let last = read(next - size)?;
        let at = last.cube_off.checked_add(u64::from(last.cube_len)).ok_or_else(damaged)?;
        let gap = if next == end {
            let limit = hdr.fences_off.checked_sub(hdr.cubes_off).ok_or_else(damaged)?;
            limit.checked_sub(at).ok_or_else(damaged)? > 7
        } else {
            let following = read(next)?;
            following.cube_off.checked_sub(at).ok_or_else(damaged)? > 0
        };
        if gap {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Ordered execution step for parallel opt-sub packing (`pack_opt_subs` / `pack_route_subs`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum OptPackStep {
    /// Emit a single source-CoW-reused entry in place without reading or compressing.
    Reuse(usize),
    /// Read, CRC32C, and compress contiguous non-reused entries `[start..end)` in parallel,
    /// then emit them serially in exact ascending index order.
    Batch { start: usize, end: usize },
}

/// Compute the maximum number of opt sub-blocks that fit in one parallel pack window
/// bounded by `budget` bytes.
#[inline]
pub fn opt_pack_window_slots(count: u32, budget: usize, block_bytes: usize, comp_cap: usize, meta_bytes: usize) -> u32 {
    if count == 0 {
        return 0;
    }
    let slot = block_bytes.saturating_add(comp_cap).saturating_add(meta_bytes).max(1);
    (count as usize).min((budget / slot).max(1)) as u32
}

/// Partition `reused.len()` opt sub-blocks into ordered `Reuse` / bounded `Batch` steps
/// so that emitting each step in order yields byte-for-byte identical output to serial packing.
pub fn partition_opt_pack_windows(reused: &[bool], max_slots: usize) -> Vec<OptPackStep> {
    let cap = max_slots.max(1);
    let mut steps = Vec::new();
    let mut i = 0usize;
    for grp in reused.chunk_by(|a, b| a == b) {
        if grp[0] {
            for idx in i..i + grp.len() {
                steps.push(OptPackStep::Reuse(idx));
            }
            i += grp.len();
        } else {
            for chunk in grp.chunks(cap) {
                let end = i + chunk.len();
                steps.push(OptPackStep::Batch { start: i, end });
                i = end;
            }
        }
    }
    steps
}
