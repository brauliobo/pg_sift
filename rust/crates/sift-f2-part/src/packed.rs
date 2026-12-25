//! Packed Inline Parts (`SFPK` v1) matching `src/col/f2/part/packed.c` and
//! `src/col/f2/part/format.h`.
//!
//! Up to 16 tiny inline-stream parts (`<= 2000 B` each) are packed into a
//! single `SIFT_PT_PACKED_PART` page with exact 8-byte aligned `(off, len)`
//! slot descriptors and zero extra data-page I/O.

use sift_f2_wire::page::{BLCKSZ, PageReader, PageWriter, SIFT_PAGE_PAYLOAD, SiftPageType};
use sift_f2_wire::tags::{
    SIFT_PACKED_MAGIC, SIFT_PACKED_MAX_SLOTS, SIFT_PACKED_SLOT_MAX_BYTES, SIFT_PACKED_VERSION,
    SIFT_PART_FLAG_BUILT, SIFT_PART_FLAG_INLINE_STREAM, SIFT_PART_FLAG_PACKED_SLOT,
    SiftPackedPageData, SiftPackedSlot, SiftPartHeaderData,
};
use sift_host::{RelHandle, SiftError};

use crate::container::{Part, parse_part_payload};
use crate::extlist::PageAlloc;
use crate::{PartHost, corrupt, invalid, rup8, write_pages_xlog};

/// Magic word stored in place of `PHD2` when a packed slot payload is
/// pglz-compressed (`PACKED_PGLZ`, `0x50475A33`).
pub const PACKED_PGLZ_MAGIC: u32 = 0x5047_5A33;

/// Compact floor threshold below which small L1 parts are eligible for merging.
pub const SIFT_COMPACT_FLOOR_BYTES: u64 = 256 * 1024;

/// One inline-stream part image to pack into a `SIFT_PT_PACKED_PART` page.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PackItem {
    pub part_gen: u64,
    pub part_id: u32,
    pub image: Vec<u8>,
}

impl PackItem {
    /// Extracts a [`PackItem`] from an opened inline-stream [`Part`], or `None`
    /// if the part is not inline-stream or exceeds `SIFT_PACKED_SLOT_MAX_BYTES`.
    pub fn from_part(part: &Part) -> Option<Self> {
        if !part.is_inline_stream() || part.inline_payload.len() > SIFT_PACKED_SLOT_MAX_BYTES {
            return None;
        }
        Some(Self {
            part_gen: part.hdr.part_gen,
            part_id: part.hdr.part_id,
            image: part.inline_payload.clone(),
        })
    }
}

/// Returns how many leading items in `items` fit into a single `SFPK` page.
pub fn pack_fit(items: &[PackItem]) -> usize {
    let mut end = SiftPackedPageData::WIRE_SIZE;
    let mut k = 0usize;
    while k < items.len() && k < SIFT_PACKED_MAX_SLOTS {
        if items[k].image.len() > SIFT_PACKED_SLOT_MAX_BYTES {
            break;
        }
        let next = rup8(end) + items[k].image.len();
        if next > SIFT_PAGE_PAYLOAD {
            break;
        }
        end = next;
        k += 1;
    }
    k
}

/// Returns whether a part descriptor is packable into a `SFPK` page
/// (`sift_part_packable`).
#[inline]
pub const fn is_part_packable(level: u16, flags: u32, is_remote: bool, nbytes: u64) -> bool {
    !is_remote
        && ((flags & SIFT_PART_FLAG_PACKED_SLOT) != 0
            || (level > 0 && nbytes <= SIFT_PACKED_SLOT_MAX_BYTES as u64))
}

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

/// Writes `items` into a single sealed `SIFT_PT_PACKED_PART` (`SFPK` v1) page
/// and returns its allocated block number.
pub fn write_packed_page<H: PartHost, A: PageAlloc>(
    host: &H,
    rel: RelHandle,
    alloc: &mut A,
    items: &[PackItem],
) -> Result<u32, SiftError> {
    if items.is_empty() || items.len() != pack_fit(items) {
        return Err(invalid(format!(
            "packed page items ({}) do not fit within SFPK limits",
            items.len()
        )));
    }
    let mut page = [0u8; BLCKSZ];
    let mut pw = PageWriter::init(&mut page, SiftPageType::PackedPart, 0, 0);
    let mut pp = SiftPackedPageData {
        magic: SIFT_PACKED_MAGIC,
        version: SIFT_PACKED_VERSION,
        nslots: items.len() as u16,
        crc32c: 0,
        used_end: 0,
        reserved: 0,
        slots: [SiftPackedSlot::default(); SIFT_PACKED_MAX_SLOTS],
    };

    let mut end = SiftPackedPageData::WIRE_SIZE;
    {
        let area = pw.payload_area_mut();
        for (i, item) in items.iter().enumerate() {
            end = rup8(end);
            pp.slots[i] = SiftPackedSlot {
                part_gen: item.part_gen,
                part_id: item.part_id,
                off: end as u16,
                len: item.image.len() as u16,
            };
            area[end..end + item.image.len()].copy_from_slice(&item.image);
            end += item.image.len();
        }
        pp.used_end = end as u16;
        pp.encode(&mut area[..SiftPackedPageData::WIRE_SIZE])?;
    }
    pw.set_used(end)?;
    pw.seal()?;

    let blk = alloc.alloc_meta_page()?;
    write_pages_xlog(host, rel, &[(blk, page)])?;
    Ok(blk)
}

/// Reads and validates the `SiftPackedPageData` header of a packed page.
pub fn read_packed_page<H: PartHost>(
    host: &H,
    rel: RelHandle,
    blk: u32,
) -> Result<SiftPackedPageData, SiftError> {
    let mut raw = [0u8; BLCKSZ];
    host.read_page(rel, blk, &mut raw)?;
    decode_packed_page(&raw, blk)
}

fn decode_packed_page(raw: &[u8; BLCKSZ], blk: u32) -> Result<SiftPackedPageData, SiftError> {
    let pr = PageReader::open(raw)?;
    pr.expect(SiftPageType::PackedPart, 0, 0)?;
    pr.verify_sum()?;
    let payload = pr.payload();
    if payload.len() < SiftPackedPageData::WIRE_SIZE {
        return Err(corrupt(format!(
            "block {blk}: packed page header truncated"
        )));
    }
    let pp = SiftPackedPageData::decode(payload)?;
    if pp.magic != SIFT_PACKED_MAGIC
        || pp.version != SIFT_PACKED_VERSION
        || pp.nslots == 0
        || usize::from(pp.nslots) > SIFT_PACKED_MAX_SLOTS
        || usize::from(pp.used_end) > payload.len()
        || pp.reserved != 0
    {
        return Err(corrupt(format!(
            "block {blk}: packed page has invalid magic, version, nslots, or used_end"
        )));
    }
    Ok(pp)
}

/// Verifies a packed page and every slot header/bounds inside it.
pub fn verify_packed_page<H: PartHost>(
    host: &H,
    rel: RelHandle,
    blk: u32,
) -> Result<SiftPackedPageData, SiftError> {
    let mut raw = [0u8; BLCKSZ];
    host.read_page(rel, blk, &mut raw)?;
    let pp = decode_packed_page(&raw, blk)?;
    for i in 0..usize::from(pp.nslots) {
        let s = pp.slots[i];
        let _ =
            open_packed_slot_from_page(host, rel, &raw, blk, s.part_gen, s.part_id, Some(i as u8))?;
    }
    Ok(pp)
}

/// Opens a specific slot of a packed page by `(part_gen, slot_hint)`.
pub fn open_packed_slot<H: PartHost>(
    host: &H,
    rel: RelHandle,
    blk: u32,
    part_gen: u64,
    part_id: u32,
    slot_hint: Option<u8>,
) -> Result<Part, SiftError> {
    let mut raw = [0u8; BLCKSZ];
    host.read_page(rel, blk, &mut raw)?;
    open_packed_slot_from_page(host, rel, &raw, blk, part_gen, part_id, slot_hint)
}

pub(crate) fn open_packed_slot_from_page<H: PartHost>(
    host: &H,
    rel: RelHandle,
    raw: &[u8; BLCKSZ],
    blk: u32,
    part_gen: u64,
    part_id: u32,
    slot_hint: Option<u8>,
) -> Result<Part, SiftError> {
    let pp = decode_packed_page(raw, blk)?;
    let pr = PageReader::open(raw)?;
    let payload = pr.payload();

    let mut found = None;
    for i in 0..usize::from(pp.nslots) {
        if slot_hint.is_none_or(|h| usize::from(h) == i) && pp.slots[i].part_gen == part_gen {
            found = Some(i);
            break;
        }
    }
    let at = found.ok_or_else(|| {
        corrupt(format!(
            "block {blk}: packed page has no slot for part {part_gen}"
        ))
    })?;
    let slot = pp.slots[at];
    let off = usize::from(slot.off);
    let len = usize::from(slot.len);
    if off < SiftPackedPageData::WIRE_SIZE || (off % 8) != 0 || off + len > usize::from(pp.used_end)
    {
        return Err(corrupt(format!(
            "block {blk}: slot {at} lies outside packed page payload"
        )));
    }
    if part_id != sift_f2_wire::page::SIFT_PART_ID_ANY && slot.part_id != part_id {
        return Err(corrupt(format!("block {blk}: slot {at} part_id mismatch")));
    }
    let slot_bytes = &payload[off..off + len];
    if len >= SiftPartHeaderData::WIRE_SIZE && crate::le::u32_at(slot_bytes, 0) == PACKED_PGLZ_MAGIC
    {
        return Err(crate::unsupported(
            format!("block {blk}: packed slot {at} uses PostgreSQL pglz compression"),
            "Decompress pglz slots via C host shim or write uncompressed slots.",
        ));
    }

    let mut part = parse_part_payload(
        host,
        rel,
        slot_bytes.to_vec(),
        blk,
        part_gen,
        slot.part_id,
        true,
    )?;
    if (part.hdr.flags & SIFT_PART_FLAG_INLINE_STREAM) == 0 {
        return Err(corrupt(format!(
            "block {blk}: packed slot {at} holds a part without INLINE_STREAM"
        )));
    }
    part.is_packed = true;
    part.pack_slot = at as u8;
    Ok(part)
}
