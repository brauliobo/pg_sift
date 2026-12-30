//! Packed Inline Parts (`SFPK` v1) matching `src/col/f2/part/packed.c` and
//! `src/col/f2/meta.h`.
//!
//! Up to 16 tiny inline-stream parts (`<= 2000 B` each) are packed into a
//! single `SIFT_PT_PACKED_PART` page with exact 8-byte aligned `(off, len)`
//! slot descriptors and zero extra data-page I/O.

use sift_f2_wire::abi_consts::shared::SIFT_PACKED_SLOT_MAX_BYTES;
use sift_f2_wire::page::{PageReader, SiftPageType};
use sift_f2_wire::tags::{
    SIFT_PACKED_MAGIC, SIFT_PACKED_MAX_SLOTS, SIFT_PACKED_VERSION, SIFT_PART_FLAG_BUILT, SIFT_PARTHDR_MAGIC,
    SiftPackedPageData, SiftPartHeaderData,
};
use sift_host::SiftError;
use sift_page::PageId;

use crate::container::{PartAt, expect_page};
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

/// The header of one part of a packed page, with its part id and slot.
pub(crate) fn packed_header(page: &PageReader<'_>, at: PartAt) -> Result<(Vec<u8>, u32, Option<u8>), SiftError> {
    let blk = at.block;
    expect_page(page, blk, SiftPageType::PackedPart, PageId::new(SiftPageType::PackedPart as u16, 0))?;
    let payload = page.payload();
    let decoded = SiftPackedPageData::decode(payload).ok().filter(|pp| {
        pp.magic == SIFT_PACKED_MAGIC
            && pp.version == SIFT_PACKED_VERSION
            && (1..=SIFT_PACKED_MAX_SLOTS).contains(&usize::from(pp.nslots))
            && usize::from(pp.used_end) <= payload.len()
            && page.sum_ok()
    });
    let pp = decoded.ok_or_else(|| {
        corrupt(format!("Block {blk}: the packed page has the wrong magic, version, slot count or checksum."))
    })?;
    let slots = pp.slots[..usize::from(pp.nslots)].iter().zip(0u8..);
    let mut named = slots.filter(|&(slot, i)| slot.part_gen == at.generation && at.slot.is_none_or(|at| at == i));
    let (slot, i) = named
        .next()
        .ok_or_else(|| corrupt(format!("Block {blk}: the packed page has no slot for part {}.", at.generation)))?;
    let bytes = usize::from(slot.off)..usize::from(slot.off) + usize::from(slot.len);
    if bytes.start < SiftPackedPageData::WIRE_SIZE || bytes.start % 8 != 0 || bytes.end > usize::from(pp.used_end) {
        return Err(corrupt(format!("Block {blk}: slot {i} of the packed page lies outside its bytes.")));
    }
    let stored = &payload[bytes];
    let compressed = stored.len() >= SiftPartHeaderData::WIRE_SIZE && crate::le::u32_at(stored, 0) == PACKED_PGLZ_MAGIC;
    let header = if compressed { decompress_slot(stored)? } else { stored.to_vec() };
    Ok((header, slot.part_id, Some(i)))
}

/// The header page content of a slot whose sections are compressed as one run after its header.
fn decompress_slot(stored: &[u8]) -> Result<Vec<u8>, SiftError> {
    let hdr = SiftPartHeaderData::decode(stored)?;
    let (at, len) = (hdr.inline_meta_off as usize, hdr.inline_meta_len as usize);
    let fits = at.saturating_add(len) as u64 <= SIFT_PACKED_SLOT_MAX_BYTES;
    if at < SiftPartHeaderData::WIRE_SIZE || at >= stored.len() || !fits {
        return Err(corrupt("Invalid compressed slot bounds."));
    }
    let sections = pglz::decompress(&stored[at..], len).ok_or_else(|| corrupt("Invalid compressed packed image."))?;
    Ok([&SIFT_PARTHDR_MAGIC.to_le_bytes(), &stored[4..at], &sections].concat())
}
