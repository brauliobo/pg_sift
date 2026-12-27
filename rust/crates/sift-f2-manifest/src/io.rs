//! Page-chain I/O (`ChainReader`, `ChainWriter`), extent read stream
//! (`ExtentReadStream`, `SiftBlockReq`, `SiftCopySlice`), and cache-line-padded
//! work-stealing `UnitQueue` matching `src/core/f2/{chain_io,io_stream,unit_queue,walk}.{h,c}`.

use core::mem::size_of;
use core::sync::atomic::AtomicU64;
use std::collections::HashSet;

use sift_f2_wire::page::{BLCKSZ, PageReader, PageWriter, SIFT_PAGE_DATA_OFFSET, SiftPageType};
use sift_host::{BlockNo, Host, RelHandle, SiftError, check_interrupts};

use crate::le;

// ---------------------------------------------------------------------------
// Cycle-safe page-chain walker & reader (`ChainReader`)
// ---------------------------------------------------------------------------

/// Specification for reading and validating a linked chain of Format 2 pages.
#[derive(Copy, Clone, Debug)]
pub(crate) struct ChainReadSpec<'a> {
    pub what: &'a str,
    pub page_type: SiftPageType,
    /// Expected 4-byte magic at payload offset 0, or `0` to skip magic check.
    pub magic: u32,
    pub expected_gen: u64,
    pub expected_part_id: u32,
    /// Upper bound on pages in chain before declaring a cycle (`high_water` or generous cap).
    pub max_pages: usize,
}

/// Reads and validates a single Format 2 page (`sift_mf_read_image`).
pub(crate) fn read_checked_page<H: Host>(
    host: &H,
    rel: RelHandle,
    blk: BlockNo,
    page_type: SiftPageType,
    magic: u32,
    expected_gen: u64,
    expected_part_id: u32,
) -> Result<[u8; BLCKSZ], SiftError> {
    let mut page = [0u8; BLCKSZ];
    host.read_page(rel, blk.as_u32(), &mut page)?;
    let reader = PageReader::open(&page)?;
    reader.expect(page_type, expected_gen, expected_part_id)?;
    reader.verify_sum()?;
    if magic != 0 {
        let payload = reader.payload();
        if payload.len() < 4 || le::u32_at(payload, 0) != magic {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "Block {}: the magic or the checksum of the manifest page is wrong.",
                    blk.as_u32()
                ),
                detail: format!("expected magic 0x{magic:08x}"),
            });
        }
    }
    Ok(page)
}

/// Opens a `PageWriter` (fresh or existing), sets payload used length to `used`,
/// zeroes any shrinking tail on in-place rewrites, invokes `fill`, and seals CRC.
pub(crate) fn write_sealed_page<F>(
    img: &mut [u8; BLCKSZ],
    page_type: SiftPageType,
    generation: u64,
    part_id: u32,
    used: usize,
    full_init: bool,
    fill: F,
) -> Result<(), SiftError>
where
    F: FnOnce(&mut [u8]) -> Result<(), SiftError>,
{
    let mut pw = if full_init {
        PageWriter::init(img, page_type, generation, part_id)
    } else {
        PageWriter::from_existing(img)?
    };
    let prev_used = usize::from(pw.header().pd_lower) - SIFT_PAGE_DATA_OFFSET;
    pw.set_used(used)?;
    if !full_init && prev_used > used {
        pw.payload_area_mut()[used..prev_used].fill(0);
    }
    fill(pw.payload_area_mut())?;
    pw.seal()?;
    Ok(())
}

/// Formats and seals a page consisting of a fixed header followed by fixed-size entries.
#[allow(clippy::too_many_arguments)]
pub(crate) fn seal_entry_page<T, FH, FE>(
    img: &mut [u8; BLCKSZ],
    page_type: SiftPageType,
    generation: u64,
    part_id: u32,
    hdr_size: usize,
    item_size: usize,
    items: &[T],
    full_init: bool,
    encode_hdr: FH,
    mut encode_item: FE,
) -> Result<(), SiftError>
where
    FH: FnOnce(&mut [u8]) -> Result<(), SiftError>,
    FE: FnMut(&T, &mut [u8]) -> Result<(), SiftError>,
{
    let used = hdr_size + items.len() * item_size;
    write_sealed_page(
        img,
        page_type,
        generation,
        part_id,
        used,
        full_init,
        |area| {
            encode_hdr(&mut area[..hdr_size])?;
            for (i, item) in items.iter().enumerate() {
                let off = hdr_size + i * item_size;
                encode_item(item, &mut area[off..off + item_size])?;
            }
            Ok(())
        },
    )
}

/// Decodes `count` fixed-size entries starting at `hdr_size` inside `payload`.
pub(crate) fn decode_fixed_entries<T, F>(
    payload: &[u8],
    hdr_size: usize,
    item_size: usize,
    count: usize,
    mut decode: F,
) -> Result<Vec<T>, SiftError>
where
    F: FnMut(&[u8]) -> Result<T, SiftError>,
{
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let off = hdr_size + i * item_size;
        out.push(decode(&payload[off..off + item_size])?);
    }
    Ok(out)
}

/// Validates metapage root block and entry count for `ScopeDir` / `TierDir`.
pub(crate) fn validate_dir_root_count(
    root: BlockNo,
    count: u32,
    max_count: u32,
    items_what: &str,
    dir_what: &str,
) -> Result<bool, SiftError> {
    if !root.is_valid() {
        if count != 0 {
            return Err(SiftError::CorruptIndex {
                msg: format!("The metapage counts {count} {items_what} and names no {dir_what}."),
                detail: String::new(),
            });
        }
        return Ok(false);
    }
    if count == 0 || count > max_count {
        return Err(SiftError::CorruptIndex {
            msg: format!("The metapage counts {count} {items_what}."),
            detail: String::new(),
        });
    }
    Ok(true)
}

/// Cycle-safe reader for linked chains of Format 2 pages (`sift_f2_chain_read`).
#[derive(Debug)]
pub(crate) struct ChainReader<'a, H: Host> {
    host: &'a H,
    rel: RelHandle,
}

impl<'a, H: Host> ChainReader<'a, H> {
    pub const fn new(host: &'a H, rel: RelHandle) -> Self {
        Self { host, rel }
    }

    /// Walks a page chain starting at `head`, checking cycles, page opaque headers,
    /// CRC32C, and optional magic. `on_page` returns the next `BlockNo` (or `BlockNo::INVALID`).
    pub fn walk<F>(
        &self,
        head: BlockNo,
        spec: &ChainReadSpec<'_>,
        mut on_page: F,
    ) -> Result<usize, SiftError>
    where
        F: FnMut(BlockNo, &[u8; BLCKSZ]) -> Result<BlockNo, SiftError>,
    {
        let mut visited: HashSet<BlockNo> = HashSet::new();
        let mut blk = head;
        let mut count = 0usize;
        let limit = spec.max_pages.max(1);

        while blk.is_valid() {
            check_interrupts(self.host)?;
            if !visited.insert(blk) || count >= limit {
                return Err(SiftError::CorruptIndex {
                    msg: format!(
                        "{}: cycle or runaway chain detected at block {}",
                        spec.what,
                        blk.as_u32()
                    ),
                    detail: format!("visited {count} pages (limit {limit})"),
                });
            }
            let page = read_checked_page(
                self.host,
                self.rel,
                blk,
                spec.page_type,
                spec.magic,
                spec.expected_gen,
                spec.expected_part_id,
            )?;
            count += 1;
            blk = on_page(blk, &page)?;
        }
        Ok(count)
    }
}

// ---------------------------------------------------------------------------
// Multi-page full-image chain writer (`ChainWriter`)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// ExtentReadStream (`src/core/f2/io_stream.{h,c}`)
// ---------------------------------------------------------------------------

/// 16-byte resolved block read request (`SiftBlockReq`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftBlockReq {
    pub blkno: u32,
    pub logical_page: u32,
    pub slice_first: u32,
    pub slice_count: u16,
    pub tag: u16,
}

/// 8-byte payload slice copy descriptor (`SiftCopySlice`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct SiftCopySlice {
    pub page_off: u16,
    pub len: u16,
    pub dst_off: u32,
}

/// Metadata delivered alongside each page returned by [`ExtentReadStream`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SiftIoBufMeta {
    pub req_idx: u32,
    pub blkno: BlockNo,
}

const _: () = assert!(size_of::<SiftBlockReq>() == 16);
const _: () = assert!(size_of::<SiftCopySlice>() == 8);

// ---------------------------------------------------------------------------
// Cache-line-padded atomic UnitQueue (`src/core/f2/unit_queue.{h,c}`)
// ---------------------------------------------------------------------------

/// Fixed 256-byte wire/SHM size matching `SIFT_UNIT_QUEUE_BYTES`.
pub(crate) const SIFT_UNIT_QUEUE_BYTES: usize = 256;
const CACHE_LINE: usize = 64;

/// Lock-free work-stealing unit queue for parallel scans (`SiftUnitQueue`, 256 B).
#[repr(C)]
#[derive(Debug)]
pub(crate) struct UnitQueue {
    next: AtomicU64,
    _pad1: [u8; CACHE_LINE - size_of::<AtomicU64>()],
    nunits: u64,
    _pad2: [u8; SIFT_UNIT_QUEUE_BYTES - CACHE_LINE - size_of::<u64>()],
}

const _: () = assert!(size_of::<UnitQueue>() == SIFT_UNIT_QUEUE_BYTES);

impl UnitQueue {}

/// Advances an extent-cursor to the extent covering `first_lpage` (`sift_ios_begin_range`).
pub fn extent_stream_seek(pagestart: &[u64], first_lpage: u64) -> usize {
    let mut cur = 0usize;
    while cur + 1 < pagestart.len() && pagestart[cur + 1] <= first_lpage {
        cur += 1;
    }
    cur
}

/// Advances a linear extent read-stream cursor by one logical page (`io_stream.c:next_block`).
pub fn extent_stream_next_range(
    extents_start: &[u32],
    pagestart: &[u64],
    ext_cursor: &mut usize,
    cur_lpage: &mut u64,
    end_lpage: u64,
) -> Option<SiftIoBufMeta> {
    if *cur_lpage >= end_lpage || extents_start.is_empty() {
        return None;
    }
    let n = extents_start.len().min(pagestart.len());
    while *ext_cursor + 1 < n && pagestart[*ext_cursor + 1] <= *cur_lpage {
        *ext_cursor += 1;
    }
    if *ext_cursor >= n {
        return None;
    }
    let req_idx = *cur_lpage as u32;
    let blkno =
        BlockNo::new(extents_start[*ext_cursor] + (*cur_lpage - pagestart[*ext_cursor]) as u32);
    *cur_lpage += 1;
    Some(SiftIoBufMeta { req_idx, blkno })
}

/// Advances a request-list read-stream cursor by one request (`io_stream.c:next_block`).
pub fn extent_stream_next_req(
    reqs: &[SiftBlockReq],
    req_cursor: &mut usize,
) -> Option<SiftIoBufMeta> {
    if *req_cursor >= reqs.len() {
        return None;
    }
    let idx = *req_cursor;
    *req_cursor += 1;
    Some(SiftIoBufMeta {
        req_idx: idx as u32,
        blkno: BlockNo::new(reqs[idx].blkno),
    })
}

/// Maximum block number in `blks`, or `0` when empty (`meta.c:blk_last`).
pub fn max_block_no(blks: &[u32]) -> u32 {
    blks.iter().copied().max().unwrap_or(0)
}

/// Magic for indirect extent list pages (`SIFT_PT_EXTLIST`, `"EXT2"`).
pub(crate) const SIFT_EXTLIST_MAGIC: u32 = 0x4558_5432;
/// Header size of `SiftExtentListPageData` (24 bytes).
pub(crate) const SIFT_EXTLIST_HDR_SIZE: usize = 24;
/// Maximum `(start, nblocks)` extents per 8 KiB `SIFT_PT_EXTLIST` page.
pub const SIFT_EXTLIST_CAP: usize =
    (sift_f2_wire::page::SIFT_PAGE_PAYLOAD - SIFT_EXTLIST_HDR_SIZE) / 8;

/// Formats and seals one `SIFT_PT_EXTLIST` page (`core_ext_vis.rs:sift_rs_extlist_fill_page`).
pub fn format_extlist_page(
    img: &mut [u8; BLCKSZ],
    part_gen: u64,
    part_id: u32,
    extents: &[(u32, u32)],
    next_blk: u32,
) -> Result<(), SiftError> {
    if extents.len() > SIFT_EXTLIST_CAP {
        return Err(SiftError::InvalidParam {
            msg: format!(
                "extlist page overflow: {} > {SIFT_EXTLIST_CAP}",
                extents.len()
            ),
        });
    }
    let used = SIFT_EXTLIST_HDR_SIZE + extents.len() * 8;
    write_sealed_page(
        img,
        SiftPageType::ExtList,
        part_gen,
        part_id,
        used,
        true,
        |area| {
            le::put_u32_at(area, 0, SIFT_EXTLIST_MAGIC);
            le::put_u16_at(area, 4, extents.len() as u16);
            le::put_u16_at(area, 6, 0);
            le::put_u32_at(area, 8, 0);
            le::put_u32_at(area, 12, next_blk);
            le::put_u64_at(area, 16, part_gen);
            for (i, &(start, nblocks)) in extents.iter().enumerate() {
                let off = SIFT_EXTLIST_HDR_SIZE + i * 8;
                le::put_u32_at(area, off, start);
                le::put_u32_at(area, off + 4, nblocks);
            }
            Ok(())
        },
    )
}

/// Validates and decodes one `SIFT_PT_EXTLIST` page, returning `(next_blk, extents)`
/// (`core_ext_vis.rs:sift_rs_extlist_decode_page`).
pub fn decode_extlist_page(
    blk: u32,
    page: &[u8; BLCKSZ],
    part_gen: u64,
    remaining_cap: usize,
) -> Result<(u32, Vec<(u32, u32)>), SiftError> {
    let payload = &page[SIFT_PAGE_DATA_OFFSET..];
    let hdr_gen = le::u64_at(payload, 16);
    let cnt = usize::from(le::u16_at(payload, 4));
    let next_blk = le::u32_at(payload, 12);
    if hdr_gen != part_gen || cnt == 0 || cnt > SIFT_EXTLIST_CAP || cnt > remaining_cap {
        return Err(SiftError::CorruptIndex {
            msg: format!("Block {blk}: the extent list of part {part_gen} is damaged."),
            detail: String::new(),
        });
    }
    let mut out = Vec::with_capacity(cnt);
    for i in 0..cnt {
        let off = SIFT_EXTLIST_HDR_SIZE + i * 8;
        out.push((le::u32_at(payload, off), le::u32_at(payload, off + 4)));
    }
    Ok((next_blk, out))
}
