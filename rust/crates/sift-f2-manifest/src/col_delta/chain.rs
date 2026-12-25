//! `CDLT` & `CDDR` ver 1/2 page codecs, chain reads, and indexed promotion.

use sift_f2_fsm::{BlockLifecycleHooks, FsmEngine, FsmHorizons, xid_is_valid, xid_precedes};
use sift_f2_wire::page::{BLCKSZ, PageReader, PageWriter, SiftPageType};
use sift_host::{
    BlockNo, BlockOwnerKind, Host, RelHandle, SiftError, SiftPageValidator, XlogGuard,
};

use crate::io::{ChainReadSpec, ChainReader, ChainWriter, read_checked_page, seal_entry_page};
use crate::wire::{SIFT_CDLA_INDEXED_DIR, SiftColDeltaAnchor};

use super::{
    ColDeltaRecord, SIFT_CD_ATT_TID_REMAP, SIFT_CDD_FLAG_TID_ONLY, SIFT_CDD_FLAGS_KNOWN,
    SIFT_CDDIR_CHAIN_MASK, SIFT_CDDIR_ENTRY_SIZE, SIFT_CDDIR_FLAT_PAGES, SIFT_CDDIR_HDR_SIZE,
    SIFT_CDDIR_MAGIC, SIFT_CDDIR_MAX_ENTRIES, SIFT_CDDIR_VER_BASE, SIFT_CDDIR_VER_V2,
    SIFT_CDPG_KNOWN, SIFT_CDPG_LEAVES, SIFT_COL_DELTA_HDR_SIZE, SIFT_COL_DELTA_MAGIC,
    SIFT_COL_DELTA_PAGE_ROOM, SIFT_COL_DELTA_VERSION, SiftColDeltaDirEntry, SiftColDeltaDirHdr,
    SiftColDeltaPageData, cd_att_bit, cd_chain_mask, cd_part_bit, cd_tid_bit,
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
pub struct DecodedColDeltaDirPage {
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

/// Formats a `CDLT` page containing `records` linked to `prev_blk` at depth `chain_pages`.
#[allow(clippy::too_many_arguments)]
pub fn format_col_delta_page(
    img: &mut [u8; BLCKSZ],
    generation: u64,
    part_id: u32,
    prev_blk: BlockNo,
    chain_pages: u16,
    prev_chain_mask: u32,
    records: &[ColDeltaRecord],
) -> Result<SiftColDeltaDirEntry, SiftError> {
    let mut hdr = SiftColDeltaPageData {
        prev_blk: prev_blk.as_u32(),
        chain_pages,
        chain_mask: prev_chain_mask,
        ..SiftColDeltaPageData::default()
    };
    let mut body = Vec::new();
    let mut single_part_gen: Option<u64> = None;
    let mut mixed_parts = false;
    let mut gran_lo = u32::MAX;
    let mut gran_hi = 0u32;
    let mut tid_only = !records.is_empty();

    for r in records {
        let enc = r.encode()?;
        if body.len() + enc.len() > SIFT_COL_DELTA_PAGE_ROOM {
            return Err(SiftError::limit(
                "ColDelta records exceed single page capacity",
                "Split batch across multiple ColDelta pages.",
            ));
        }
        body.extend_from_slice(&enc);
        hdr.nentries = hdr.nentries.saturating_add(1);
        hdr.part_gen_bloom |= cd_part_bit(r.hdr.part_gen);
        hdr.tid_bloom |= cd_tid_bit(r.hdr.tid());
        let fxid = u64::from(r.hdr.xmin);
        if xid_is_valid(fxid) {
            if !xid_is_valid(hdr.min_xid) || xid_precedes(fxid, hdr.min_xid) {
                hdr.min_xid = fxid;
            }
            if !xid_is_valid(hdr.max_xid) || xid_precedes(hdr.max_xid, fxid) {
                hdr.max_xid = fxid;
            }
        }
        match single_part_gen {
            None => single_part_gen = Some(r.hdr.part_gen),
            Some(g) if g != r.hdr.part_gen => mixed_parts = true,
            Some(_) => {}
        }
        gran_lo = gran_lo.min(r.hdr.granule_id);
        gran_hi = gran_hi.max(r.hdr.granule_id);
        for c in &r.cols {
            hdr.attnum_bloom |= cd_att_bit(c.attnum);
            if c.attnum != SIFT_CD_ATT_TID_REMAP {
                tid_only = false;
                hdr.flags |= SIFT_CDPG_LEAVES;
            }
        }
    }
    hdr.chain_mask |= cd_chain_mask(hdr.attnum_bloom);

    let used = SIFT_COL_DELTA_HDR_SIZE + body.len();
    let mut pw = PageWriter::init(img, SiftPageType::ColDelta, generation, part_id);
    pw.set_used(used)?;
    {
        let area = pw.payload_area_mut();
        hdr.encode(&mut area[..SIFT_COL_DELTA_HDR_SIZE])?;
        area[SIFT_COL_DELTA_HDR_SIZE..used].copy_from_slice(&body);
    }
    pw.seal()?;

    Ok(SiftColDeltaDirEntry {
        blkno: BlockNo::INVALID.as_u32(),
        nrecs: hdr.nentries,
        flags: if tid_only { SIFT_CDD_FLAG_TID_ONLY } else { 0 },
        part_gen: if mixed_parts {
            0
        } else {
            single_part_gen.unwrap_or(0)
        },
        granule_lo: if records.is_empty() { 0 } else { gran_lo },
        granule_hi: if records.is_empty() { 0 } else { gran_hi },
        attnum_bloom: hdr.attnum_bloom,
    })
}

/// Decodes and validates a `CDLT` page (`sift_col_delta_page_check`).
pub fn decode_col_delta_page(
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

/// Formats a `CDDR` (v1 or v2) directory page into `img`.
#[allow(clippy::too_many_arguments)]
pub fn format_col_delta_dir_page(
    img: &mut [u8; BLCKSZ],
    generation: u64,
    part_id: u32,
    version: u16,
    next_dir_blk: BlockNo,
    pages_before: u32,
    prev_chain_mask: u32,
    min_xid: u64,
    max_xid: u64,
    entries: &[SiftColDeltaDirEntry],
    full_init: bool,
) -> Result<(), SiftError> {
    if entries.is_empty() || entries.len() > SIFT_CDDIR_MAX_ENTRIES {
        return Err(SiftError::InvalidParam {
            msg: format!("CDDR entry count {} out of bounds", entries.len()),
        });
    }
    let mut mask = prev_chain_mask;
    for e in entries {
        mask |= cd_chain_mask(e.attnum_bloom);
    }
    let hdr = SiftColDeltaDirHdr {
        magic: SIFT_CDDIR_MAGIC,
        version,
        flags: SIFT_CDDIR_CHAIN_MASK,
        crc32c: 0,
        part_id,
        nentries: entries.len() as u32,
        total_delta_pages: pages_before + entries.len() as u32,
        next_dir_blk: next_dir_blk.as_u32(),
        chain_mask: mask,
        min_xid,
        max_xid,
    };
    seal_entry_page(
        img,
        SiftPageType::ColDeltaDir,
        generation,
        part_id,
        SIFT_CDDIR_HDR_SIZE,
        SIFT_CDDIR_ENTRY_SIZE,
        entries,
        full_init,
        |b| hdr.encode(b),
        |e, b| e.encode(b),
    )
}

/// Decodes and validates a `CDDR` (v1 or v2) directory page (`sift_cddir_page_check`).
pub fn decode_col_delta_dir_page(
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

/// Appends one new `CDLT` page of `records` onto `anchor`, automatically promoting
/// flat chains to `CDDR` v2 once page count exceeds [`SIFT_CDDIR_FLAT_PAGES`] (4).
#[allow(clippy::too_many_arguments)]
pub fn append_col_delta_page<H: Host, L: BlockLifecycleHooks>(
    host: &H,
    rel: RelHandle,
    fsm: &FsmEngine<'_, H, L>,
    lifecycle: &L,
    horizons: &FsmHorizons,
    part_id: u32,
    anchor: &SiftColDeltaAnchor,
    records: &[ColDeltaRecord],
    data_gen: u64,
    dir_gen: u64,
) -> Result<(SiftColDeltaAnchor, Vec<BlockNo>), SiftError> {
    let cur = read_col_delta_chain(host, rel, part_id, anchor, None, 1024)?;
    let prev_data_blk = cur.pages.last().map_or(BlockNo::INVALID, |p| p.blk);
    let prev_mask = cur.pages.last().map_or(0, |p| p.hdr.chain_mask);
    let next_depth = anchor.npages.saturating_add(1);

    let data_ext = fsm.alloc_meta_page(horizons)?;
    let data_blk = data_ext.start();
    let mut data_img = [0u8; BLCKSZ];
    let mut new_dir_entry = format_col_delta_page(
        &mut data_img,
        data_gen,
        part_id,
        prev_data_blk,
        next_depth,
        prev_mask,
        records,
    )?;
    new_dir_entry.blkno = data_blk.as_u32();

    let writer = ChainWriter::new(host, rel);
    let mut created = writer.write_and_promote_pages(
        lifecycle,
        vec![(data_ext, data_img)],
        BlockOwnerKind::Manifest,
        data_gen,
    )?;

    let mut new_anchor = *anchor;
    new_anchor.npages = next_depth;
    for r in records {
        let fxid = u64::from(r.hdr.xmin);
        if xid_is_valid(fxid) {
            if !xid_is_valid(new_anchor.min_xid) || xid_precedes(fxid, new_anchor.min_xid) {
                new_anchor.min_xid = fxid;
            }
            if !xid_is_valid(new_anchor.max_xid) || xid_precedes(new_anchor.max_xid, fxid) {
                new_anchor.max_xid = fxid;
            }
        }
    }

    let was_indexed = (anchor.flags & SIFT_CDLA_INDEXED_DIR) != 0;
    if !was_indexed && usize::from(next_depth) <= SIFT_CDDIR_FLAT_PAGES {
        new_anchor.delta_head_blkno = data_blk.as_u32();
        return Ok((new_anchor, created));
    }

    // Indexed CDDR v2 path: promote flat chain or append to existing CDDR head.
    if !was_indexed {
        let mut entries = Vec::with_capacity(cur.pages.len() + 1);
        for dp in &cur.pages {
            entries.push(dir_entry_of_decoded(dp));
        }
        entries.push(new_dir_entry);
        let dir_ext = fsm.alloc_meta_page(horizons)?;
        let dir_blk = dir_ext.start();
        let mut dir_img = [0u8; BLCKSZ];
        format_col_delta_dir_page(
            &mut dir_img,
            dir_gen,
            part_id,
            SIFT_CDDIR_VER_V2,
            BlockNo::INVALID,
            0,
            0,
            new_anchor.min_xid,
            new_anchor.max_xid,
            &entries,
            true,
        )?;
        created.extend(writer.write_and_promote_pages(
            lifecycle,
            vec![(dir_ext, dir_img)],
            BlockOwnerKind::Manifest,
            dir_gen,
        )?);
        new_anchor.delta_head_blkno = dir_blk.as_u32();
        new_anchor.flags |= SIFT_CDLA_INDEXED_DIR;
    } else {
        let head_dir_blk = BlockNo::new(anchor.delta_head_blkno);
        let raw_dir = read_checked_page(
            host,
            rel,
            head_dir_blk,
            SiftPageType::ColDeltaDir,
            SIFT_CDDIR_MAGIC,
            0,
            part_id,
        )?;
        let dp = decode_col_delta_dir_page(&raw_dir, head_dir_blk, part_id)?;
        if dp.entries.len() < SIFT_CDDIR_MAX_ENTRIES {
            // In-place append on CDDR v2 head page via XlogGuard delta.
            let mut entries = dp.entries;
            entries.push(new_dir_entry);
            let pages_before = dp.hdr.total_delta_pages - (entries.len() as u32 - 1);
            let mut tx = XlogGuard::start(host, rel)?;
            let slot = tx.register_delta(head_dir_blk)?;
            format_col_delta_dir_page(
                tx.page_mut(slot),
                dp.page_gen,
                part_id,
                SIFT_CDDIR_VER_V2,
                BlockNo::new(dp.hdr.next_dir_blk),
                pages_before,
                dp.hdr.chain_mask,
                new_anchor.min_xid,
                new_anchor.max_xid,
                &entries,
                false,
            )?;
            let _ = tx.commit(&SiftPageValidator)?;
        } else {
            // Allocate a new CDDR head page linked to the full head_dir_blk.
            let dir_ext = fsm.alloc_meta_page(horizons)?;
            let dir_blk = dir_ext.start();
            let mut dir_img = [0u8; BLCKSZ];
            format_col_delta_dir_page(
                &mut dir_img,
                dir_gen,
                part_id,
                SIFT_CDDIR_VER_V2,
                head_dir_blk,
                dp.hdr.total_delta_pages,
                dp.hdr.chain_mask,
                new_anchor.min_xid,
                new_anchor.max_xid,
                &[new_dir_entry],
                true,
            )?;
            created.extend(writer.write_and_promote_pages(
                lifecycle,
                vec![(dir_ext, dir_img)],
                BlockOwnerKind::Manifest,
                dir_gen,
            )?);
            new_anchor.delta_head_blkno = dir_blk.as_u32();
        }
    }

    Ok((new_anchor, created))
}

fn dir_entry_of_decoded(dp: &DecodedColDeltaPage) -> SiftColDeltaDirEntry {
    let mut single_gen: Option<u64> = None;
    let mut mixed = false;
    let mut gran_lo = u32::MAX;
    let mut gran_hi = 0u32;
    let mut tid_only = !dp.records.is_empty();
    for r in &dp.records {
        match single_gen {
            None => single_gen = Some(r.hdr.part_gen),
            Some(g) if g != r.hdr.part_gen => mixed = true,
            Some(_) => {}
        }
        gran_lo = gran_lo.min(r.hdr.granule_id);
        gran_hi = gran_hi.max(r.hdr.granule_id);
        if r.cols.iter().any(|c| c.attnum != SIFT_CD_ATT_TID_REMAP) {
            tid_only = false;
        }
    }
    SiftColDeltaDirEntry {
        blkno: dp.blk.as_u32(),
        nrecs: dp.hdr.nentries,
        flags: if tid_only { SIFT_CDD_FLAG_TID_ONLY } else { 0 },
        part_gen: if mixed { 0 } else { single_gen.unwrap_or(0) },
        granule_lo: if dp.records.is_empty() { 0 } else { gran_lo },
        granule_hi: if dp.records.is_empty() { 0 } else { gran_hi },
        attnum_bloom: dp.hdr.attnum_bloom,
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
