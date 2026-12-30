//! Packed Inline Parts (`SFPK` v1) matching `src/col/f2/part/packed.c` and
//! `src/col/f2/meta.h`.
//!
//! Up to 16 tiny inline-stream parts (`<= 2000 B` each) are packed into a
//! single `SIFT_PT_PACKED_PART` page with exact 8-byte aligned `(off, len)`
//! slot descriptors and zero extra data-page I/O.

use sift_f2_wire::abi_consts::shared::SIFT_PACKED_SLOT_MAX_BYTES;
use sift_f2_wire::page::{PageReader, SIFT_PART_ID_ANY, SiftPageType};
use sift_f2_wire::tags::{
    SIFT_PACKED_MAGIC, SIFT_PACKED_MAX_SLOTS, SIFT_PACKED_VERSION, SIFT_PART_FLAG_BUILT, SIFT_PARTHDR_MAGIC,
    SiftPackedPageData, SiftPartHeaderData,
};
use sift_host::SiftError;

use crate::container::HeaderBytes;
use crate::{corrupt, pglz};

/// Magic word stored in place of `PHD2` when a packed slot payload is
/// pglz-compressed (`PACKED_PGLZ`, `0x50475A33`).
pub(crate) const PACKED_PGLZ_MAGIC: u32 = 0x5047_5A33;

/// Compact floor threshold below which small L1 parts are eligible for merging.
pub const SIFT_COMPACT_FLOOR_BYTES: u64 = 256 * 1024;

/// Returns whether a part was consolidated by a build or compaction
/// (`sift_part_consolidated`).
#[inline]
pub const fn is_part_consolidated(level: u16, flags: u32) -> bool {
    level > 0 && (flags & SIFT_PART_FLAG_BUILT) != 0
}

/// Returns whether a part is below the compaction small-part floor
/// (`sift_part_small`).
#[inline]
pub const fn is_part_small(level: u16, flags: u32, nbytes: u64) -> bool {
    !is_part_consolidated(level, flags) && nbytes < SIFT_COMPACT_FLOOR_BYTES
}

fn decode_packed_page(pr: &PageReader<'_>, blk: u32) -> Result<SiftPackedPageData, SiftError> {
    pr.expect(SiftPageType::PackedPart, 0, 0)?;
    pr.verify_sum()?;
    let payload = pr.payload();
    if payload.len() < SiftPackedPageData::WIRE_SIZE {
        return Err(corrupt(format!("block {blk}: packed page header truncated")));
    }
    let pp = SiftPackedPageData::decode(payload)?;
    if pp.magic != SIFT_PACKED_MAGIC
        || pp.version != SIFT_PACKED_VERSION
        || pp.nslots == 0
        || usize::from(pp.nslots) > SIFT_PACKED_MAX_SLOTS
        || usize::from(pp.used_end) > payload.len()
        || pp.reserved != 0
    {
        return Err(corrupt(format!("block {blk}: packed page has invalid magic, version, nslots, or used_end")));
    }
    Ok(pp)
}

/// The header of one part of a packed page.
pub(crate) fn packed_header(
    pr: &PageReader<'_>,
    blk: u32,
    part_gen: u64,
    part_id: u32,
) -> Result<HeaderBytes, SiftError> {
    let pp = decode_packed_page(pr, blk)?;
    let payload = pr.payload();
    let slots = &pp.slots[..usize::from(pp.nslots)];
    let found = slots.iter().position(|slot| slot.part_gen == part_gen);
    let at = found.ok_or_else(|| corrupt(format!("block {blk}: packed page has no slot for part {part_gen}")))?;
    let slot = pp.slots[at];
    let off = usize::from(slot.off);
    let len = usize::from(slot.len);
    if off < SiftPackedPageData::WIRE_SIZE || (off % 8) != 0 || off + len > usize::from(pp.used_end) {
        return Err(corrupt(format!("block {blk}: slot {at} lies outside packed page payload")));
    }
    if part_id != SIFT_PART_ID_ANY && slot.part_id != part_id {
        return Err(corrupt(format!("block {blk}: slot {at} part_id mismatch")));
    }
    let stored = &payload[off..off + len];
    let compressed = len >= SiftPartHeaderData::WIRE_SIZE && crate::le::u32_at(stored, 0) == PACKED_PGLZ_MAGIC;
    let bytes = if compressed {
        let raw = decompress_slot(stored)?;
        raw.ok_or_else(|| corrupt(format!("block {blk}: packed slot {at} does not decompress")))?
    } else {
        stored.to_vec()
    };

    Ok(HeaderBytes { bytes, part_id: slot.part_id, slot: Some(at as u8) })
}

/// The header page content of a slot whose sections are compressed as one run after its header.
fn decompress_slot(stored: &[u8]) -> Result<Option<Vec<u8>>, SiftError> {
    let hdr = SiftPartHeaderData::decode(stored)?;
    let (at, len) = (hdr.inline_meta_off as usize, hdr.inline_meta_len as usize);
    let fits = at.saturating_add(len) as u64 <= SIFT_PACKED_SLOT_MAX_BYTES;
    if at < SiftPartHeaderData::WIRE_SIZE || at >= stored.len() || !fits {
        return Ok(None);
    }
    let sections = pglz::decompress(&stored[at..], len);
    Ok(sections.map(|sections| [&SIFT_PARTHDR_MAGIC.to_le_bytes(), &stored[4..at], &sections].concat()))
}
