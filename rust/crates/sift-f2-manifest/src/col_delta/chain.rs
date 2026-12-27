//! `CDLT` & `CDDR` ver 1/2 page codecs, chain reads, and indexed promotion.

use sift_f2_wire::page::{BLCKSZ, PageReader, SiftPageType};
use sift_host::{BlockNo, Host, RelHandle, SiftError};

use crate::io::{ChainReadSpec, ChainReader, read_checked_page};
use crate::wire::{SIFT_CDLA_INDEXED_DIR, SiftColDeltaAnchor};

use super::{
    ColDeltaRecord, SIFT_CDD_FLAGS_KNOWN, SIFT_CDDIR_CHAIN_MASK, SIFT_CDDIR_ENTRY_SIZE,
    SIFT_CDDIR_HDR_SIZE, SIFT_CDDIR_MAGIC, SIFT_CDDIR_MAX_ENTRIES, SIFT_CDDIR_VER_BASE,
    SIFT_CDDIR_VER_V2, SIFT_CDPG_KNOWN, SIFT_COL_DELTA_HDR_SIZE, SIFT_COL_DELTA_MAGIC,
    SIFT_COL_DELTA_VERSION, SiftColDeltaDirEntry, SiftColDeltaDirHdr, SiftColDeltaPageData,
};

// ---------------------------------------------------------------------------
// CDLT & CDDR page codecs + chain operations
// ---------------------------------------------------------------------------

/// Decoded `CDLT` data page.
#[derive(Clone, Debug, PartialEq)]
pub struct DecodedColDeltaPage {
    pub blk: BlockNo,
    pub page_gen: u64,
    pub hdr: SiftColDeltaPageData,
    pub records: Vec<ColDeltaRecord>,
}

/// Decoded `CDDR` directory page.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DecodedColDeltaDirPage {
    pub blk: BlockNo,
    pub page_gen: u64,
    pub hdr: SiftColDeltaDirHdr,
    pub entries: Vec<SiftColDeltaDirEntry>,
}

/// Pruning predicate for indexed `CDDR` reads (`SiftColDeltaPrune`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ColDeltaPrune {
    pub part_gen: u64,
    pub granule_range: Option<(u32, u32)>,
    pub attnum_bloom: u64,
}

impl ColDeltaPrune {
    pub fn matches(&self, e: &SiftColDeltaDirEntry) -> bool {
        if self.part_gen != 0 && e.part_gen != 0 && e.part_gen != self.part_gen {
            return false;
        }
        if let Some((lo, hi)) = self.granule_range
            && (e.granule_hi < lo || e.granule_lo > hi)
        {
            return false;
        }
        if self.attnum_bloom != 0 && (e.attnum_bloom & self.attnum_bloom) == 0 {
            return false;
        }
        true
    }
}

/// Decodes and validates a `CDLT` page (`sift_col_delta_page_check`).
pub(crate) fn decode_col_delta_page(
    page: &[u8; BLCKSZ],
    blk: BlockNo,
    expected_part_id: u32,
) -> Result<DecodedColDeltaPage, SiftError> {
    let reader = PageReader::open(page)?;
    reader.expect(SiftPageType::ColDelta, 0, expected_part_id)?;
    reader.verify_sum()?;
    let payload = reader.payload();
    let hdr = SiftColDeltaPageData::decode(payload)?;
    if hdr.magic != SIFT_COL_DELTA_MAGIC
        || hdr.version != SIFT_COL_DELTA_VERSION
        || (hdr.flags & !SIFT_CDPG_KNOWN) != 0
        || hdr.chain_pages == 0
    {
        return Err(SiftError::CorruptIndex {
            msg: format!("Block {}: invalid ColDelta page header.", blk.as_u32()),
            detail: String::new(),
        });
    }
    let mut records = Vec::with_capacity(usize::from(hdr.nentries));
    let mut off = SIFT_COL_DELTA_HDR_SIZE;
    for _ in 0..hdr.nentries {
        let (rec, len) = ColDeltaRecord::decode(&payload[off..])?;
        records.push(rec);
        off += len;
    }
    if off != payload.len() {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "Block {}: ColDelta page trailing bytes ({off} != {}).",
                blk.as_u32(),
                payload.len()
            ),
            detail: String::new(),
        });
    }
    Ok(DecodedColDeltaPage {
        blk,
        page_gen: reader.opaque().generation,
        hdr,
        records,
    })
}

/// Decodes and validates a `CDDR` (v1 or v2) directory page (`sift_cddir_page_check`).
pub(crate) fn decode_col_delta_dir_page(
    page: &[u8; BLCKSZ],
    blk: BlockNo,
    expected_part_id: u32,
) -> Result<DecodedColDeltaDirPage, SiftError> {
    let reader = PageReader::open(page)?;
    reader.expect(SiftPageType::ColDeltaDir, 0, expected_part_id)?;
    reader.verify_sum()?;
    let payload = reader.payload();
    let hdr = SiftColDeltaDirHdr::decode(payload)?;
    let n = hdr.nentries as usize;
    if hdr.magic != SIFT_CDDIR_MAGIC
        || (hdr.version != SIFT_CDDIR_VER_BASE && hdr.version != SIFT_CDDIR_VER_V2)
        || (hdr.flags & !SIFT_CDDIR_CHAIN_MASK) != 0
        || hdr.part_id != expected_part_id
        || n == 0
        || n > SIFT_CDDIR_MAX_ENTRIES
        || payload.len() != SIFT_CDDIR_HDR_SIZE + n * SIFT_CDDIR_ENTRY_SIZE
        || hdr.total_delta_pages < hdr.nentries
    {
        return Err(SiftError::CorruptIndex {
            msg: format!("Block {}: invalid ColDeltaDir page header.", blk.as_u32()),
            detail: String::new(),
        });
    }
    let mut entries = Vec::with_capacity(n);
    for i in 0..n {
        let off = SIFT_CDDIR_HDR_SIZE + i * SIFT_CDDIR_ENTRY_SIZE;
        let e = SiftColDeltaDirEntry::decode(&payload[off..off + SIFT_CDDIR_ENTRY_SIZE])?;
        if !BlockNo::new(e.blkno).is_valid() || (e.flags & !SIFT_CDD_FLAGS_KNOWN) != 0 {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "Block {}: ColDeltaDir entry {i} invalid (blkno={} flags=0x{:x}).",
                    blk.as_u32(),
                    e.blkno,
                    e.flags
                ),
                detail: String::new(),
            });
        }
        entries.push(e);
    }
    Ok(DecodedColDeltaDirPage {
        blk,
        page_gen: reader.opaque().generation,
        hdr,
        entries,
    })
}

/// Decoded column-delta chain (flat or indexed via `CDDR`), oldest data page first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ColDeltaChain {
    pub pages: Vec<DecodedColDeltaPage>,
    pub dir_blocks: Vec<BlockNo>,
    pub total_data_pages: usize,
}

/// Reads a column-delta chain (flat `CDLT` or indexed `CDDR`), optionally pruned by `prune`.
pub fn read_col_delta_chain<H: Host>(
    host: &H,
    rel: RelHandle,
    part_id: u32,
    anchor: &SiftColDeltaAnchor,
    prune: Option<&ColDeltaPrune>,
    max_pages: usize,
) -> Result<ColDeltaChain, SiftError> {
    if !anchor.has_chain() {
        return Ok(ColDeltaChain::default());
    }
    if !anchor.is_sane() {
        return Err(SiftError::CorruptIndex {
            msg: format!("Partition {part_id}: insane SiftColDeltaAnchor."),
            detail: String::new(),
        });
    }
    let limit = max_pages.max(usize::from(anchor.npages) + 16);

    let chain_reader = ChainReader::new(host, rel);
    let head = BlockNo::new(anchor.delta_head_blkno);

    if (anchor.flags & SIFT_CDLA_INDEXED_DIR) != 0 {
        let mut dir_pages = Vec::new();
        let mut dir_blocks = Vec::new();
        let spec = cd_chain_spec(
            "ColDeltaDir",
            SiftPageType::ColDeltaDir,
            SIFT_CDDIR_MAGIC,
            part_id,
            limit,
        );
        let _ = chain_reader.walk(head, &spec, |blk, raw| {
            let dp = decode_col_delta_dir_page(raw, blk, part_id)?;
            let next = BlockNo::new(dp.hdr.next_dir_blk);
            dir_blocks.push(blk);
            dir_pages.push(dp);
            Ok(next)
        })?;
        // Directory pages are linked newest -> oldest; entries within each page are oldest -> newest.
        dir_pages.reverse();
        let mut all_entries = Vec::new();
        let mut running = 0u32;
        for dp in &dir_pages {
            running += dp.hdr.nentries;
            if dp.hdr.total_delta_pages != running {
                return Err(SiftError::CorruptIndex {
                    msg: format!(
                        "Block {}: CDDR total_delta_pages {} != running {running}.",
                        dp.blk.as_u32(),
                        dp.hdr.total_delta_pages
                    ),
                    detail: String::new(),
                });
            }
            all_entries.extend_from_slice(&dp.entries);
        }
        if all_entries.len() != usize::from(anchor.npages) {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "Partition {part_id}: CDDR lists {} pages, anchor says {}.",
                    all_entries.len(),
                    anchor.npages
                ),
                detail: String::new(),
            });
        }
        let mut pages = Vec::new();
        for e in &all_entries {
            if let Some(p) = prune
                && !p.matches(e)
            {
                continue;
            }
            let dblk = BlockNo::new(e.blkno);
            let raw = read_checked_page(
                host,
                rel,
                dblk,
                SiftPageType::ColDelta,
                SIFT_COL_DELTA_MAGIC,
                0,
                part_id,
            )?;
            pages.push(decode_col_delta_page(&raw, dblk, part_id)?);
        }
        Ok(ColDeltaChain {
            pages,
            dir_blocks,
            total_data_pages: all_entries.len(),
        })
    } else {
        // Flat CDLT chain linked newest -> oldest via prev_blk.
        let mut pages = Vec::with_capacity(usize::from(anchor.npages));
        let mut expect_depth = anchor.npages;
        let spec = cd_chain_spec(
            "flat ColDelta chain",
            SiftPageType::ColDelta,
            SIFT_COL_DELTA_MAGIC,
            part_id,
            limit,
        );
        let _ = chain_reader.walk(head, &spec, |blk, raw| {
            let dp = decode_col_delta_page(raw, blk, part_id)?;
            if dp.hdr.chain_pages != expect_depth {
                return Err(SiftError::CorruptIndex {
                    msg: format!(
                        "Block {}: ColDelta depth {} != expected {expect_depth}.",
                        blk.as_u32(),
                        dp.hdr.chain_pages
                    ),
                    detail: String::new(),
                });
            }
            let prev = BlockNo::new(dp.hdr.prev_blk);
            expect_depth = expect_depth.saturating_sub(1);
            pages.push(dp);
            Ok(prev)
        })?;
        if pages.len() != usize::from(anchor.npages) {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "Partition {part_id}: flat ColDelta chain holds {} pages, anchor says {}.",
                    pages.len(),
                    anchor.npages
                ),
                detail: String::new(),
            });
        }
        pages.reverse();
        let total = pages.len();
        Ok(ColDeltaChain {
            pages,
            dir_blocks: Vec::new(),
            total_data_pages: total,
        })
    }
}

fn cd_chain_spec(
    what: &'static str,
    page_type: SiftPageType,
    magic: u32,
    expected_part_id: u32,
    max_pages: usize,
) -> ChainReadSpec<'static> {
    ChainReadSpec {
        what,
        page_type,
        magic,
        expected_gen: 0,
        expected_part_id,
        max_pages,
    }
}
