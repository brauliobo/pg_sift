//! `PartList` (`PLST`) checkpoint chains, Format 2.1 append-only delta log
//! pages (`SIFT_PARTLIST_FLAG_DELTA`, max depth 64), trailing `SiftColDeltaAnchor`,
//! and partition entry folding (`fold_entry` / `fold_add`).
//!
//! Mirrors `src/core/f2/manifest/{partlist.c,log.c,part_edit.c}`.

use sift_f2_fsm::{BlockLifecycleHooks, FsmEngine, FsmHorizons, xid_is_valid, xid_precedes};
use sift_f2_wire::page::{BLCKSZ, PageReader, PageWriter, SIFT_PAGE_PAYLOAD, SiftPageType};
use sift_host::{BlockNo, BlockOwnerKind, Host, RelHandle, SiftError, check_interrupts};

use crate::io::{ChainWriter, read_checked_page};
use crate::le;
use crate::partlist_stream::{peek_partlist_head_with, read_partlist_with};
use crate::wire::{
    SIFT_COL_DELTA_ANCHOR_SIZE, SIFT_MANIFEST_TIME_COLS, SIFT_PART_EXT_REMOTE,
    SIFT_PART_FLAG_BUILT, SIFT_PART_FLAG_PACKED_SLOT, SIFT_PART_FLAG_TIME_HOT, SIFT_PARTDESC_SIZE,
    SIFT_PARTENTRY_HAS_TIME0, SIFT_PARTENTRY_HAS_TIME1, SIFT_PARTLIST_CAP,
    SIFT_PARTLIST_DELTA_HDR_SIZE, SIFT_PARTLIST_FLAG_COL_DELTA, SIFT_PARTLIST_FLAG_DELTA,
    SIFT_PARTLIST_FLAG_GRANULES, SIFT_PARTLIST_HDR_SIZE, SIFT_PARTLIST_MAGIC, SiftColDeltaAnchor,
    SiftPartDesc, SiftPartListDeltaHdr, SiftPartListPageData, SiftPartitionEntry,
};

const SIFT_COMPACT_FLOOR_BYTES: u64 = 256 * 1024;
const SIFT_PACKED_SLOT_MAX_BYTES: u64 = 2000;

/// Result of reading a partition's `PartList` (checkpoint + optional delta chain).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PartListRead {
    pub parts: Vec<SiftPartDesc>,
    pub anchor: SiftColDeltaAnchor,
    pub blocks: Vec<BlockNo>,
    pub delta_depth: u16,
    pub pages_read: usize,
}

/// Computes body byte length of a `PartList` delta page before optional anchor.
#[inline]
pub const fn delta_body_bytes(ndrop: usize, nadd: usize, nupdate: usize) -> usize {
    SIFT_PARTLIST_HDR_SIZE
        + SIFT_PARTLIST_DELTA_HDR_SIZE
        + ndrop * 8
        + (nadd + nupdate) * SIFT_PARTDESC_SIZE
}

/// Returns `true` if a Format 2.1 delta page can fit `(ndrop, nadd, nupdate)` and optional anchor.
#[inline]
pub const fn delta_fits(ndrop: usize, nadd: usize, nupdate: usize, has_anchor: bool) -> bool {
    if ndrop > u16::MAX as usize
        || nadd > u16::MAX as usize
        || nupdate > u16::MAX as usize
        || nadd + nupdate > u16::MAX as usize
    {
        return false;
    }
    let anchor_bytes = if has_anchor {
        SIFT_COL_DELTA_ANCHOR_SIZE
    } else {
        0
    };
    delta_body_bytes(ndrop, nadd, nupdate) + anchor_bytes <= SIFT_PAGE_PAYLOAD
}

/// Decodes and validates the trailing `SiftColDeltaAnchor` from a `PLST` page (checkpoint or delta).
pub fn decode_partlist_anchor(
    hdr: &SiftPartListPageData,
    payload: &[u8],
) -> Result<SiftColDeltaAnchor, SiftError> {
    if (hdr.flags & SIFT_PARTLIST_FLAG_COL_DELTA) == 0 {
        return Ok(SiftColDeltaAnchor::none());
    }
    let at = if (hdr.flags & SIFT_PARTLIST_FLAG_DELTA) != 0 {
        let dh = decode_delta_hdr(hdr, payload)?;
        delta_body_bytes(
            usize::from(dh.ndrop),
            usize::from(dh.nadd),
            usize::from(dh.nupdate),
        )
    } else {
        if (hdr.flags & SIFT_PARTLIST_FLAG_GRANULES) == 0 {
            return Err(SiftError::unsupported(
                "legacy 224-byte part descriptors are retired",
                "REINDEX the index to rebuild it in Format 2.3+.",
            ));
        }
        SIFT_PARTLIST_HDR_SIZE + usize::from(hdr.nparts) * SIFT_PARTDESC_SIZE
    };
    if payload.len() < at + SIFT_COL_DELTA_ANCHOR_SIZE {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "The part list of partition {} says it has a column delta anchor and is too short to hold it.",
                hdr.part_id
            ),
            detail: format!(
                "used={} < {}",
                payload.len(),
                at + SIFT_COL_DELTA_ANCHOR_SIZE
            ),
        });
    }
    let anchor = SiftColDeltaAnchor::decode(&payload[at..at + SIFT_COL_DELTA_ANCHOR_SIZE])?;
    if !anchor.is_sane() {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "The column delta anchor of partition {} is not one of this format.",
                hdr.part_id
            ),
            detail: String::new(),
        });
    }
    Ok(anchor)
}

pub(crate) fn decode_delta_hdr(
    hdr: &SiftPartListPageData,
    payload: &[u8],
) -> Result<SiftPartListDeltaHdr, SiftError> {
    if payload.len() < SIFT_PARTLIST_HDR_SIZE + SIFT_PARTLIST_DELTA_HDR_SIZE {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "The delta part list of partition {} is truncated.",
                hdr.part_id
            ),
            detail: String::new(),
        });
    }
    let dh = SiftPartListDeltaHdr::decode(
        &payload[SIFT_PARTLIST_HDR_SIZE..SIFT_PARTLIST_HDR_SIZE + SIFT_PARTLIST_DELTA_HDR_SIZE],
    )?;
    let body = delta_body_bytes(
        usize::from(dh.ndrop),
        usize::from(dh.nadd),
        usize::from(dh.nupdate),
    );
    if u32::from(dh.nadd) + u32::from(dh.nupdate) != u32::from(hdr.nparts) || body > payload.len() {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "The delta part list of partition {} has inconsistent counts.",
                hdr.part_id
            ),
            detail: format!(
                "nadd={} nupdate={} nparts={} body={} used={}",
                dh.nadd,
                dh.nupdate,
                hdr.nparts,
                body,
                payload.len()
            ),
        });
    }
    Ok(dh)
}

/// Peeks the head `PLST` page of a partition to obtain its delta depth and anchor.
pub fn peek_partlist_head<H: Host>(
    host: &H,
    rel: RelHandle,
    entry: &SiftPartitionEntry,
) -> Result<(u16, SiftColDeltaAnchor, usize), SiftError> {
    let mut reader = |blk, pt, magic, g, pid, buf: &mut [u8; BLCKSZ]| {
        *buf = read_checked_page(host, rel, blk, pt, magic, g, pid)?;
        Ok(())
    };
    let (depth, anchor, pages, _) = peek_partlist_head_with(entry, &mut reader)?;
    Ok((depth, anchor, pages))
}

/// Reads the full `PartList` (checkpoint chain and any prepended Format 2.1 delta
/// pages) for `entry`, verifying counts, generations, CRCs, and absence of cycles.
pub fn read_partlist<H: Host>(
    host: &H,
    rel: RelHandle,
    entry: &SiftPartitionEntry,
    max_pages: usize,
) -> Result<PartListRead, SiftError> {
    let mut reader = |blk, pt, magic, g, pid, buf: &mut [u8; BLCKSZ]| {
        check_interrupts(host)?;
        *buf = read_checked_page(host, rel, blk, pt, magic, g, pid)?;
        Ok(())
    };
    let res = read_partlist_with(
        entry,
        max_pages.min(u32::MAX as usize) as u32,
        None,
        &mut reader,
    )?;
    Ok(PartListRead {
        parts: res.parts,
        anchor: res.anchor,
        blocks: res.blocks,
        delta_depth: res.delta_depth,
        pages_read: res.pages_read,
    })
}

/// Formats one checkpoint `PLST` page into `img`.
pub fn format_partlist_checkpoint_page(
    img: &mut [u8; BLCKSZ],
    part_id: u64,
    generation: u64,
    parts: &[SiftPartDesc],
    next_blk: BlockNo,
    anchor: Option<&SiftColDeltaAnchor>,
) -> Result<(), SiftError> {
    if parts.len() > SIFT_PARTLIST_CAP {
        return Err(SiftError::InvalidParam {
            msg: format!(
                "part list checkpoint page count {} exceeds cap {SIFT_PARTLIST_CAP}",
                parts.len()
            ),
        });
    }
    let has_anchor = anchor.is_some_and(SiftColDeltaAnchor::has_chain);
    let mut flags = SIFT_PARTLIST_FLAG_GRANULES;
    if has_anchor {
        flags |= SIFT_PARTLIST_FLAG_COL_DELTA;
    }
    let hdr = SiftPartListPageData {
        magic: SIFT_PARTLIST_MAGIC,
        nparts: parts.len() as u16,
        flags,
        crc32c: 0,
        next_blk: next_blk.as_u32(),
        part_id,
        manifest_gen: generation,
    };
    let mut pw = PageWriter::init(img, SiftPageType::PartList, generation, part_id as u32);
    let mut used = SIFT_PARTLIST_HDR_SIZE + parts.len() * SIFT_PARTDESC_SIZE;
    if has_anchor {
        used += SIFT_COL_DELTA_ANCHOR_SIZE;
    }
    pw.set_used(used)?;
    {
        let area = pw.payload_area_mut();
        hdr.encode(&mut area[..SIFT_PARTLIST_HDR_SIZE])?;
        for (i, p) in parts.iter().enumerate() {
            let off = SIFT_PARTLIST_HDR_SIZE + i * SIFT_PARTDESC_SIZE;
            p.encode(&mut area[off..off + SIFT_PARTDESC_SIZE])?;
        }
        if let Some(a) = anchor
            && a.has_chain()
        {
            let off = SIFT_PARTLIST_HDR_SIZE + parts.len() * SIFT_PARTDESC_SIZE;
            a.encode(&mut area[off..off + SIFT_COL_DELTA_ANCHOR_SIZE])?;
        }
    }
    pw.seal()?;
    Ok(())
}

/// Formats one Format 2.1 append-only `PLST` delta page into `img`.
#[allow(clippy::too_many_arguments)]
pub fn format_partlist_delta_page(
    img: &mut [u8; BLCKSZ],
    part_id: u64,
    generation: u64,
    prev_blk: BlockNo,
    prev_gen: u64,
    delta_depth: u16,
    drop_gens: &[u64],
    add_parts: &[SiftPartDesc],
    update_parts: &[SiftPartDesc],
    anchor: Option<&SiftColDeltaAnchor>,
) -> Result<(), SiftError> {
    let has_anchor = anchor.is_some_and(SiftColDeltaAnchor::has_chain);
    if !delta_fits(
        drop_gens.len(),
        add_parts.len(),
        update_parts.len(),
        has_anchor,
    ) {
        return Err(SiftError::InvalidParam {
            msg: "PartList delta payload exceeds one page".to_owned(),
        });
    }
    let mut flags = SIFT_PARTLIST_FLAG_GRANULES | SIFT_PARTLIST_FLAG_DELTA;
    if has_anchor {
        flags |= SIFT_PARTLIST_FLAG_COL_DELTA;
    }
    let hdr = SiftPartListPageData {
        magic: SIFT_PARTLIST_MAGIC,
        nparts: (add_parts.len() + update_parts.len()) as u16,
        flags,
        crc32c: 0,
        next_blk: prev_blk.as_u32(),
        part_id,
        manifest_gen: generation,
    };
    let dh = SiftPartListDeltaHdr {
        prev_gen,
        delta_depth,
        ndrop: drop_gens.len() as u16,
        nadd: add_parts.len() as u16,
        nupdate: update_parts.len() as u16,
        pad: [0u32; 4],
    };
    let body = delta_body_bytes(drop_gens.len(), add_parts.len(), update_parts.len());
    let used = body
        + if has_anchor {
            SIFT_COL_DELTA_ANCHOR_SIZE
        } else {
            0
        };
    let mut pw = PageWriter::init(img, SiftPageType::PartList, generation, part_id as u32);
    pw.set_used(used)?;
    {
        let area = pw.payload_area_mut();
        hdr.encode(&mut area[..SIFT_PARTLIST_HDR_SIZE])?;
        dh.encode(
            &mut area
                [SIFT_PARTLIST_HDR_SIZE..SIFT_PARTLIST_HDR_SIZE + SIFT_PARTLIST_DELTA_HDR_SIZE],
        )?;
        let mut off = SIFT_PARTLIST_HDR_SIZE + SIFT_PARTLIST_DELTA_HDR_SIZE;
        for &g in drop_gens {
            le::put_u64_at(area, off, g);
            off += 8;
        }
        for p in add_parts {
            p.encode(&mut area[off..off + SIFT_PARTDESC_SIZE])?;
            off += SIFT_PARTDESC_SIZE;
        }
        for p in update_parts {
            p.encode(&mut area[off..off + SIFT_PARTDESC_SIZE])?;
            off += SIFT_PARTDESC_SIZE;
        }
        if let Some(a) = anchor
            && a.has_chain()
        {
            a.encode(&mut area[off..off + SIFT_COL_DELTA_ANCHOR_SIZE])?;
        }
    }
    pw.seal()?;
    Ok(())
}

/// Writes a full checkpoint `PartList` chain via `FsmEngine` + `ChainWriter`.
#[allow(clippy::too_many_arguments)]
pub fn write_partlist_checkpoint<H: Host, L: BlockLifecycleHooks>(
    host: &H,
    rel: RelHandle,
    fsm: &FsmEngine<'_, H, L>,
    lifecycle: &L,
    horizons: &FsmHorizons,
    part_id: u64,
    generation: u64,
    parts: &[SiftPartDesc],
    anchor: Option<&SiftColDeltaAnchor>,
) -> Result<(BlockNo, Vec<BlockNo>), SiftError> {
    if parts.is_empty() {
        return Ok((BlockNo::INVALID, Vec::new()));
    }
    let writer = ChainWriter::new(host, rel);
    writer.write_chain_with_fsm(
        fsm,
        lifecycle,
        horizons,
        parts.len(),
        SIFT_PARTLIST_CAP,
        BlockOwnerKind::Manifest,
        generation,
        |img, from, cnt, next| {
            let page_anchor = if from == 0 { anchor } else { None };
            format_partlist_checkpoint_page(
                img,
                part_id,
                generation,
                &parts[from..from + cnt],
                next,
                page_anchor,
            )
        },
    )
}

/// Writes a single Format 2.1 delta `PartList` page prepended onto `(prev_blk, prev_gen)`.
#[allow(clippy::too_many_arguments)]
pub fn write_partlist_delta<H: Host, L: BlockLifecycleHooks>(
    host: &H,
    rel: RelHandle,
    fsm: &FsmEngine<'_, H, L>,
    lifecycle: &L,
    horizons: &FsmHorizons,
    part_id: u64,
    generation: u64,
    prev_blk: BlockNo,
    prev_gen: u64,
    delta_depth: u16,
    drop_gens: &[u64],
    add_parts: &[SiftPartDesc],
    update_parts: &[SiftPartDesc],
    anchor: Option<&SiftColDeltaAnchor>,
) -> Result<BlockNo, SiftError> {
    let ext = fsm.alloc_meta_page(horizons)?;
    let mut img = [0u8; BLCKSZ];
    format_partlist_delta_page(
        &mut img,
        part_id,
        generation,
        prev_blk,
        prev_gen,
        delta_depth,
        drop_gens,
        add_parts,
        update_parts,
        anchor,
    )?;
    let writer = ChainWriter::new(host, rel);
    let written = writer.write_and_promote_pages(
        lifecycle,
        vec![(ext, img)],
        BlockOwnerKind::Manifest,
        generation,
    )?;
    Ok(written[0])
}

// ---------------------------------------------------------------------------
// Partition summary folding (`sift_mf_fold_entry`, `sift_mf_fold_add`)
// ---------------------------------------------------------------------------

/// Normal-XID minimum helper matching `sift_mf_older_active` (xid >= 3 is normal).
#[inline]
pub const fn older_active_xid(a: u64, xid: u64) -> u64 {
    let is_normal = (xid as u32) >= 3;
    if is_normal && (!xid_is_valid(a) || xid_precedes(xid, a)) {
        xid
    } else {
        a
    }
}

/// Folds `parts` into a freshly reset `SiftPartitionEntry` (`sift_mf_fold_entry`).
pub fn fold_entry(entry: &mut SiftPartitionEntry, parts: &[SiftPartDesc]) {
    entry.reset_no_parts();
    fold_add(entry, parts);
}

/// Incrementally folds additional `parts` into `entry` (`sift_mf_fold_add`).
pub fn fold_add(entry: &mut SiftPartitionEntry, parts: &[SiftPartDesc]) {
    let mut l1_count = entry.l1_count();
    let mut small_l1 = entry.small_l1_count();
    let mut hot_part = entry.has_hot_part();
    let mut pack_count = entry.pack_count();

    for p in parts {
        entry.nparts = entry.nparts.saturating_add(1);
        entry.total_rows = entry.total_rows.saturating_add(p.nrows);
        entry.total_dead = entry.total_dead.saturating_add(p.ndead);
        entry.total_bytes = entry.total_bytes.saturating_add(p.nbytes);

        if p.level == 0 {
            entry.l0_count = entry.l0_count.saturating_add(1);
        } else if p.level == 1 {
            l1_count = l1_count.saturating_add(1);
            // Mirrors C `sift_part_small`: non-consolidated (not BUILT) and `< 256 KiB`.
            if (p.flags & (SIFT_PART_FLAG_BUILT as u16)) == 0 && p.nbytes < SIFT_COMPACT_FLOOR_BYTES
            {
                small_l1 = small_l1.saturating_add(1);
            }
        }
        // Mirrors C `sift_part_packable`: non-remote and either already packed or small non-L0.
        if (p.ext_flags & SIFT_PART_EXT_REMOTE) == 0
            && ((p.flags & (SIFT_PART_FLAG_PACKED_SLOT as u16)) != 0
                || (p.level > 0 && p.nbytes <= SIFT_PACKED_SLOT_MAX_BYTES))
        {
            pack_count = pack_count.saturating_add(1);
        }
        if (p.flags & (SIFT_PART_FLAG_TIME_HOT as u16)) != 0 {
            hot_part = true;
        }
        if xid_is_valid(p.min_xid)
            && (!xid_is_valid(entry.min_xid) || xid_precedes(p.min_xid, entry.min_xid))
        {
            entry.min_xid = p.min_xid;
        }
        let hi = if xid_is_valid(p.dv_max_xid)
            && (!xid_is_valid(p.max_xid) || xid_precedes(p.max_xid, p.dv_max_xid))
        {
            p.dv_max_xid
        } else {
            p.max_xid
        };
        if xid_is_valid(hi) && (!xid_is_valid(entry.max_xid) || xid_precedes(entry.max_xid, hi)) {
            entry.max_xid = hi;
        }
        for slot in 0..SIFT_MANIFEST_TIME_COLS {
            let entry_flag = if slot == 0 {
                SIFT_PARTENTRY_HAS_TIME0
            } else {
                SIFT_PARTENTRY_HAS_TIME1
            };
            let part_flag = if slot == 0 {
                crate::wire::SIFT_PART_FLAG_HAS_TIME0 as u16
            } else {
                crate::wire::SIFT_PART_FLAG_HAS_TIME1 as u16
            };
            if (entry.flags & entry_flag) == 0 {
                continue;
            }
            if (p.flags & part_flag) != 0 {
                entry.time_min[slot] = entry.time_min[slot].min(p.time_min[slot]);
                entry.time_max[slot] = entry.time_max[slot].max(p.time_max[slot]);
            } else {
                entry.flags &= !entry_flag;
                entry.time_min[slot] = i64::MIN;
                entry.time_max[slot] = i64::MAX;
            }
        }
    }
    entry.set_l1_summary(l1_count, small_l1, hot_part);
    entry.set_pack_count(pack_count);
    entry.refresh_hot_active();
}

/// Decodes the trailing `SiftColDeltaAnchor` directly from an 8 KiB `PLST` page buffer
/// (`sift_mf_partlist_anchor` in `log.c`).
pub fn decode_partlist_anchor_from_page(
    page: &[u8; BLCKSZ],
) -> Result<SiftColDeltaAnchor, SiftError> {
    let reader = PageReader::open(page)?;
    let payload = reader.payload();
    let hdr = SiftPartListPageData::decode(payload)?;
    decode_partlist_anchor(&hdr, payload)
}

/// Decodes and validates all checkpoint `SiftPartDesc` entries from an 8 KiB `PLST`
/// page buffer (`sift_mf_decode_parts` in `partlist.c`).
pub fn decode_checkpoint_parts_from_page(
    page: &[u8; BLCKSZ],
) -> Result<Vec<SiftPartDesc>, SiftError> {
    let reader = PageReader::open(page)?;
    let payload = reader.payload();
    let hdr = SiftPartListPageData::decode(payload)?;
    if (hdr.flags & SIFT_PARTLIST_FLAG_GRANULES) == 0 {
        return Err(SiftError::unsupported(
            "legacy 224-byte part descriptors are retired",
            "REINDEX the index to rebuild it in Format 2.3.",
        ));
    }
    let need = SIFT_PARTLIST_HDR_SIZE + usize::from(hdr.nparts) * SIFT_PARTDESC_SIZE;
    if payload.len() < need {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "The part list of partition {} is too short for its descriptors.",
                hdr.part_id
            ),
            detail: format!("used={} < need={need}", payload.len()),
        });
    }
    let mut out = Vec::with_capacity(usize::from(hdr.nparts));
    for i in 0..usize::from(hdr.nparts) {
        let off = SIFT_PARTLIST_HDR_SIZE + i * SIFT_PARTDESC_SIZE;
        out.push(SiftPartDesc::decode(
            &payload[off..off + SIFT_PARTDESC_SIZE],
        )?);
    }
    Ok(out)
}
