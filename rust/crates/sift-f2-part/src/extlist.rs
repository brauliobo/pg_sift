//! Indirect extent lists (`SIFT_PT_EXTLIST`, `EXT2`).

use sift_f2_wire::page::{PageWriter, SIFT_PAGE_PAYLOAD, SiftPageType};
use sift_host::{BlockNo, SiftError};
use sift_page::{Extent, PageBytes, PageId, PageSink, PageSource};

use crate::container::{expect_page, on_page};
use crate::{INVALID_BLOCK_NUMBER, corrupt, invalid, le};

/// Magic word for `SIFT_PT_EXTLIST` pages (`"EXT2"`).
pub(crate) const SIFT_EXTLIST_MAGIC: u32 = 0x4558_5432;

/// Maximum extents stored per `SIFT_PT_EXTLIST` page (`(8152 - 24) / 8 == 1016`).
pub const SIFT_EXTLIST_CAP: usize = (SIFT_PAGE_PAYLOAD - SiftExtentListPageData::HDR_SIZE) / EXTENT_SIZE;

pub(crate) const EXTENT_SIZE: usize = 8;

pub(crate) fn extents_at(bytes: &[u8]) -> impl Iterator<Item = Extent> + '_ {
    let at = |b: &[u8; EXTENT_SIZE]| Extent { start: le::u32_at(b, 0), nblocks: le::u32_at(b, 4) };
    bytes.as_chunks().0.iter().map(at)
}

pub(crate) fn put_extents(dst: &mut [u8], extents: &[Extent]) {
    for (cell, e) in dst.as_chunks_mut::<EXTENT_SIZE>().0.iter_mut().zip(extents) {
        le::put_u32_at(cell, 0, e.start);
        le::put_u32_at(cell, 4, e.nblocks);
    }
}

/// 24-byte `SIFT_PT_EXTLIST` page header (`SiftExtentListPageData`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct SiftExtentListPageData {
    pub magic: u32,
    pub nentries: u16,
    pub flags: u16,
    pub crc32c: u32,
    pub next_blk: u32,
    pub part_gen: u64,
}

const _: () = assert!(core::mem::size_of::<SiftExtentListPageData>() == 24);

impl SiftExtentListPageData {
    pub(crate) const HDR_SIZE: usize = 24;

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::HDR_SIZE {
            return Err(corrupt("SiftExtentListPageData truncated"));
        }
        Ok(Self {
            magic: le::u32_at(bytes, 0),
            nentries: le::u16_at(bytes, 4),
            flags: le::u16_at(bytes, 6),
            crc32c: le::u32_at(bytes, 8),
            next_blk: le::u32_at(bytes, 12),
            part_gen: le::u64_at(bytes, 16),
        })
    }

    pub fn encode(&self, dst: &mut [u8]) -> Result<(), SiftError> {
        if dst.len() < Self::HDR_SIZE {
            return Err(invalid("SiftExtentListPageData output buffer too short"));
        }
        le::put_u32_at(dst, 0, self.magic);
        le::put_u16_at(dst, 4, self.nentries);
        le::put_u16_at(dst, 6, self.flags);
        le::put_u32_at(dst, 8, self.crc32c);
        le::put_u32_at(dst, 12, self.next_blk);
        le::put_u64_at(dst, 16, self.part_gen);
        Ok(())
    }
}

/// Fills one new page with `fill` and writes it to a block of its own.
pub(crate) fn write_page<K: PageSink>(
    sink: &mut K,
    fill: impl FnOnce(&mut PageBytes) -> Result<(), SiftError>,
) -> Result<u32, SiftError> {
    let block = sink.reserve(1, 1)?.start;
    let mut page = sink.new_page()?;
    page.fill(0);
    fill(&mut page)?;
    sink.write(BlockNo::new(block), page)?;
    Ok(block)
}

/// Writes the extents that do not fit the part header, last page first, and returns the first
/// page of the chain and how many it has.
pub(crate) fn write_extlist<K: PageSink>(
    sink: &mut K,
    part_gen: u64,
    part_id: u32,
    extents: &[Extent],
) -> Result<(u32, u32), SiftError> {
    let mut next_blk = INVALID_BLOCK_NUMBER;
    let pages = extents.chunks(SIFT_EXTLIST_CAP);
    let npages = pages.len() as u32;
    for chunk in pages.rev() {
        let hdr = SiftExtentListPageData {
            magic: SIFT_EXTLIST_MAGIC,
            nentries: chunk.len() as u16,
            flags: 0,
            crc32c: 0,
            next_blk,
            part_gen,
        };
        next_blk = write_page(sink, |page| {
            let mut pw = PageWriter::init(page, SiftPageType::ExtList, part_gen, part_id);
            let used = SiftExtentListPageData::HDR_SIZE + chunk.len() * EXTENT_SIZE;
            let (head, entries) = pw.payload_area_mut()[..used].split_at_mut(SiftExtentListPageData::HDR_SIZE);
            hdr.encode(head)?;
            put_extents(entries, chunk);
            pw.set_used(used)?;
            pw.seal().map(drop)
        })?;
    }
    Ok((next_blk, npages))
}

/// The extents a chain of pages lists, and the pages of the chain.
#[derive(Debug, Default)]
pub struct ExtentList {
    pub extents: Vec<Extent>,
    pub pages: Vec<u32>,
}

/// Reads the `expected` extents of the chain that starts at `head`.
pub fn read_extlist<S: PageSource>(
    source: &S,
    head: u32,
    part_gen: u64,
    part_id: u32,
    expected: usize,
) -> Result<ExtentList, SiftError> {
    let mut list = ExtentList::default();
    let mut blk = head;
    let id = PageId::new(SiftPageType::ExtList as u16, part_gen).in_part(part_id);
    while blk != INVALID_BLOCK_NUMBER {
        list.pages.push(blk);
        blk = on_page(source, blk, id, |page| {
            expect_page(&page, blk, SiftPageType::ExtList, id)?;
            let payload = page.payload();
            let hdr = SiftExtentListPageData::decode(payload)?;
            if hdr.magic != SIFT_EXTLIST_MAGIC || !page.sum_ok() {
                return Err(corrupt(format!(
                    "Block {blk}: the extent list of a part has the wrong magic or checksum."
                )));
            }
            let n = usize::from(hdr.nentries);
            let entries =
                payload.get(SiftExtentListPageData::HDR_SIZE..SiftExtentListPageData::HDR_SIZE + n * EXTENT_SIZE);
            match entries {
                Some(entries) if hdr.part_gen == part_gen && n > 0 && list.extents.len() + n <= expected => {
                    list.extents.extend(extents_at(entries));
                    Ok(hdr.next_blk)
                }
                _ => Err(corrupt(format!("Block {blk}: the extent list of part {part_gen} is damaged."))),
            }
        })?;
    }
    if list.extents.len() != expected {
        return Err(corrupt(format!(
            "The extent list of part {part_gen} holds {} extents, its header says {expected}.",
            list.extents.len()
        )));
    }
    Ok(list)
}
