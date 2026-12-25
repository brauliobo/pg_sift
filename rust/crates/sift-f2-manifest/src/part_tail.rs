//! Mutable per-partition `PartTail` (`PTAL` ver 1/2) pages, `SiftL0Bounds`
//! widening/containment, in-place WAL updates, and tail block relocation/rehoming.
//!
//! Mirrors `src/core/f2/manifest/{tail.h,tail.c,tail_xlog.c}` and `src/col/f2/tail_rehome.c`.

use core::cmp::Ordering;

use sift_f2_fsm::{BlockLifecycleHooks, FsmEngine, FsmHorizons};
use sift_f2_wire::page::{BLCKSZ, PageReader, PageWriter, SIFT_PAGE_DATA_OFFSET, SiftPageType};
use sift_host::{
    BlockNo, BlockOwnerKind, CommitProof, Host, RelHandle, SiftError, SiftPageValidator, XlogGuard,
};

use crate::bounds::{ZERO_BOUND, bound_cmp};
use crate::io::{ChainWriter, read_checked_page};
use crate::wire::{
    SIFT_L0B_FLAGS_KNOWN, SIFT_L0B_HAS_KEYS, SIFT_L0B_HAS_TIME0, SIFT_L0B_HAS_TIME1,
    SIFT_L0B_NONEMPTY, SIFT_PART_TAIL_LEGACY_SIZE, SIFT_PART_TAIL_MAGIC, SIFT_PART_TAIL_SIZE,
    SIFT_PART_TAIL_VER, SIFT_PART_TAIL_VER_LEGACY, SIFT_PARTENTRY_HAS_COL_DELTA,
    SiftColDeltaAnchor, SiftL0Bounds, SiftPartTailPageData, SiftPartitionEntry,
};

/// Hydrated per-partition mutable tail view (`SiftPartTailView`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PartTailView {
    pub tail_blk: BlockNo,
    pub tail_gen: u64,
    pub tail_seq: u64,
    pub tail_ver: u16,
    pub l0_head: BlockNo,
    pub l0_pages: u32,
    pub l0_rows: u64,
    pub pd_head: BlockNo,
    pub pd_pages: u32,
    pub pd_recs: u64,
    pub col_delta: SiftColDeltaAnchor,
    pub l0_bounds: SiftL0Bounds,
    pub tail_backed: bool,
    pub has_col_delta: bool,
}

impl Default for PartTailView {
    fn default() -> Self {
        Self::empty(true)
    }
}

impl PartTailView {
    pub fn empty(tail_backed: bool) -> Self {
        Self {
            tail_blk: BlockNo::INVALID,
            tail_gen: 0,
            tail_seq: 0,
            tail_ver: SIFT_PART_TAIL_VER,
            l0_head: BlockNo::INVALID,
            l0_pages: 0,
            l0_rows: 0,
            pd_head: BlockNo::INVALID,
            pd_pages: 0,
            pd_recs: 0,
            col_delta: SiftColDeltaAnchor::none(),
            l0_bounds: SiftL0Bounds::empty(),
            tail_backed,
            has_col_delta: false,
        }
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        !self.l0_head.is_valid() && !self.pd_head.is_valid() && !self.col_delta.has_chain()
    }

    pub fn to_page_data(&self) -> SiftPartTailPageData {
        SiftPartTailPageData {
            magic: SIFT_PART_TAIL_MAGIC,
            version: if self.tail_ver == SIFT_PART_TAIL_VER_LEGACY {
                SIFT_PART_TAIL_VER_LEGACY
            } else {
                SIFT_PART_TAIL_VER
            },
            flags: 0,
            crc32c: 0,
            reserved: 0,
            tail_seq: self.tail_seq.max(1),
            l0_head: self.l0_head.as_u32(),
            l0_pages: self.l0_pages,
            l0_rows: self.l0_rows,
            pd_head: self.pd_head.as_u32(),
            pd_pages: self.pd_pages,
            pd_recs: self.pd_recs,
            col_delta: self.col_delta,
            l0_bounds: self.l0_bounds,
        }
    }
}

// ---------------------------------------------------------------------------
// SiftL0Bounds algebra (`sift_l0_bounds_widen`, `sift_l0_bounds_contains`)
// ---------------------------------------------------------------------------

/// Widens `cur` with `add` (`sift_l0_bounds_widen`).
pub fn l0_bounds_widen(has_existing: bool, cur: &SiftL0Bounds, add: &SiftL0Bounds) -> SiftL0Bounds {
    if !has_existing || (cur.flags & SIFT_L0B_NONEMPTY) == 0 {
        return *add;
    }
    if (add.flags & SIFT_L0B_NONEMPTY) == 0 {
        return *cur;
    }
    let mut out = *cur;
    out.flags |= SIFT_L0B_NONEMPTY;

    // Keys: preserve coverage only when both cover keys under the same key_sig.
    if (cur.flags & SIFT_L0B_HAS_KEYS) != 0
        && (add.flags & SIFT_L0B_HAS_KEYS) != 0
        && cur.key_sig == add.key_sig
    {
        if bound_cmp(&add.key_lo, &out.key_lo) == Ordering::Less {
            out.key_lo = add.key_lo;
        }
        if bound_cmp(&add.key_hi, &out.key_hi) == Ordering::Greater {
            out.key_hi = add.key_hi;
        }
    } else {
        out.flags &= !SIFT_L0B_HAS_KEYS;
        out.key_lo = ZERO_BOUND;
        out.key_hi = ZERO_BOUND;
    }

    // Time bounds for slots 0 and 1.
    for (slot, bit) in [(0usize, SIFT_L0B_HAS_TIME0), (1usize, SIFT_L0B_HAS_TIME1)] {
        if (cur.flags & bit) != 0 && (add.flags & bit) != 0 {
            if add.time_min[slot] <= add.time_max[slot] {
                out.time_min[slot] = out.time_min[slot].min(add.time_min[slot]);
                out.time_max[slot] = out.time_max[slot].max(add.time_max[slot]);
            }
        } else {
            out.flags &= !bit;
            out.time_min[slot] = i64::MAX;
            out.time_max[slot] = i64::MIN;
        }
    }
    out
}

/// Returns `true` when `cur` already encloses `add` (`sift_l0_bounds_contains`).
pub fn l0_bounds_contains(cur: &SiftL0Bounds, add: &SiftL0Bounds) -> bool {
    if (add.flags & SIFT_L0B_NONEMPTY) == 0 {
        return true;
    }
    if (cur.flags & SIFT_L0B_NONEMPTY) == 0 {
        return false;
    }
    if (cur.flags & SIFT_L0B_HAS_KEYS) != 0
        && ((add.flags & SIFT_L0B_HAS_KEYS) == 0
            || cur.key_sig != add.key_sig
            || bound_cmp(&add.key_lo, &cur.key_lo) == Ordering::Less
            || bound_cmp(&add.key_hi, &cur.key_hi) == Ordering::Greater)
    {
        return false;
    }
    for (slot, bit) in [(0usize, SIFT_L0B_HAS_TIME0), (1usize, SIFT_L0B_HAS_TIME1)] {
        if (cur.flags & bit) != 0 {
            if (add.flags & bit) == 0 {
                return false;
            }
            if add.time_min[slot] <= add.time_max[slot]
                && (add.time_min[slot] < cur.time_min[slot]
                    || add.time_max[slot] > cur.time_max[slot])
            {
                return false;
            }
        }
    }
    true
}

// ---------------------------------------------------------------------------
// PTAL page encode / decode / validate
// ---------------------------------------------------------------------------

/// Formats a full 8 KiB `SIFT_PT_PART_TAIL` (`PTAL` v1 or v2) page image.
pub fn format_part_tail_page(
    img: &mut [u8; BLCKSZ],
    generation: u64,
    part_id: u32,
    data: &SiftPartTailPageData,
    full_init: bool,
) -> Result<u32, SiftError> {
    if data.version != SIFT_PART_TAIL_VER_LEGACY && data.version != SIFT_PART_TAIL_VER {
        return Err(SiftError::InvalidParam {
            msg: format!("unsupported PTAL version {}", data.version),
        });
    }
    if !data.col_delta.is_sane() {
        return Err(SiftError::InvalidParam {
            msg: "PartTail contains an invalid SiftColDeltaAnchor".to_owned(),
        });
    }
    if data.version == SIFT_PART_TAIL_VER && (data.l0_bounds.flags & !SIFT_L0B_FLAGS_KNOWN) != 0 {
        return Err(SiftError::InvalidParam {
            msg: format!("unknown SiftL0Bounds flags 0x{:x}", data.l0_bounds.flags),
        });
    }

    let mut pw = if full_init {
        PageWriter::init(img, SiftPageType::PartTail, generation, part_id)
    } else {
        PageWriter::from_existing(img)?
    };
    let used = data.wire_size();
    let prev_used = usize::from(pw.header().pd_lower) - SIFT_PAGE_DATA_OFFSET;
    pw.set_used(used)?;
    if prev_used > used {
        pw.payload_area_mut()[used..prev_used].fill(0);
    }
    {
        let area = pw.payload_area_mut();
        let written = data.encode(&mut area[..used])?;
        debug_assert_eq!(written, used);
    }
    pw.seal()
}

/// Validates and decodes an 8 KiB `SIFT_PT_PART_TAIL` page (`sift_part_tail_page_check`).
pub fn decode_part_tail_page(
    page: &[u8; BLCKSZ],
    blk: BlockNo,
    expected_part_id: u32,
) -> Result<PartTailView, SiftError> {
    let reader = PageReader::open(page)?;
    reader.expect(SiftPageType::PartTail, 0, expected_part_id)?;
    reader.verify_sum()?;

    let payload = reader.payload();
    let data = SiftPartTailPageData::decode(payload)?;
    if data.magic != SIFT_PART_TAIL_MAGIC {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "Block {}: PartTail magic 0x{:08x} mismatch.",
                blk.as_u32(),
                data.magic
            ),
            detail: String::new(),
        });
    }
    let expect_used = match data.version {
        SIFT_PART_TAIL_VER_LEGACY => SIFT_PART_TAIL_LEGACY_SIZE,
        SIFT_PART_TAIL_VER => SIFT_PART_TAIL_SIZE,
        other => {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "Block {}: unsupported PartTail version {other}.",
                    blk.as_u32()
                ),
                detail: String::new(),
            });
        }
    };
    if payload.len() != expect_used || data.flags != 0 || data.reserved != 0 {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "Block {}: PartTail header invalid (used={} expected={expect_used} flags={}).",
                blk.as_u32(),
                payload.len(),
                data.flags
            ),
            detail: String::new(),
        });
    }
    if !data.col_delta.is_sane() {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "Block {}: PartTail column delta anchor invalid.",
                blk.as_u32()
            ),
            detail: String::new(),
        });
    }
    if data.version == SIFT_PART_TAIL_VER && (data.l0_bounds.flags & !SIFT_L0B_FLAGS_KNOWN) != 0 {
        return Err(SiftError::CorruptIndex {
            msg: format!("Block {}: PartTail L0 bounds flags invalid.", blk.as_u32()),
            detail: String::new(),
        });
    }

    Ok(PartTailView {
        tail_blk: blk,
        tail_gen: reader.opaque().generation,
        tail_seq: data.tail_seq,
        tail_ver: data.version,
        l0_head: BlockNo::new(data.l0_head),
        l0_pages: data.l0_pages,
        l0_rows: data.l0_rows,
        pd_head: BlockNo::new(data.pd_head),
        pd_pages: data.pd_pages,
        pd_recs: data.pd_recs,
        col_delta: data.col_delta,
        l0_bounds: data.l0_bounds,
        tail_backed: true,
        has_col_delta: data.col_delta.has_chain(),
    })
}

/// Reads the `PartTailView` for `entry` (handles both legacy and tail-backed entries).
pub fn read_part_tail<H: Host>(
    host: &H,
    rel: RelHandle,
    entry: &SiftPartitionEntry,
) -> Result<PartTailView, SiftError> {
    if !entry.is_tail_backed() {
        return Ok(PartTailView {
            tail_blk: BlockNo::INVALID,
            tail_gen: 0,
            tail_seq: 0,
            tail_ver: 0,
            l0_head: BlockNo::new(entry.l0_slab_blk),
            l0_pages: 0,
            l0_rows: 0,
            pd_head: BlockNo::new(entry.pend_del_blk),
            pd_pages: 0,
            pd_recs: 0,
            col_delta: SiftColDeltaAnchor::none(),
            l0_bounds: SiftL0Bounds::empty(),
            tail_backed: false,
            has_col_delta: (entry.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0,
        });
    }
    let tail_blk = entry.disk_tail_blk();
    if !tail_blk.is_valid() {
        return Ok(PartTailView::empty(true));
    }
    let page = read_checked_page(
        host,
        rel,
        tail_blk,
        SiftPageType::PartTail,
        SIFT_PART_TAIL_MAGIC,
        0,
        entry.part_id as u32,
    )?;
    decode_part_tail_page(&page, tail_blk, entry.part_id as u32)
}

/// Allocates and initializes a new `PTAL` page via `FsmEngine` + `XlogGuard`.
pub fn alloc_and_write_part_tail<H: Host, L: BlockLifecycleHooks>(
    host: &H,
    rel: RelHandle,
    fsm: &FsmEngine<'_, H, L>,
    lifecycle: &L,
    horizons: &FsmHorizons,
    generation: u64,
    part_id: u32,
    data: &SiftPartTailPageData,
) -> Result<BlockNo, SiftError> {
    let ext = fsm.alloc_meta_page(horizons)?;
    let mut img = [0u8; BLCKSZ];
    format_part_tail_page(&mut img, generation, part_id, data, true)?;
    let writer = ChainWriter::new(host, rel);
    let written = writer.write_and_promote_pages(
        lifecycle,
        vec![(ext, img)],
        BlockOwnerKind::Manifest,
        generation,
    )?;
    Ok(written[0])
}

/// Updates an existing `PTAL` page in place via `XlogGuard` delta logging
/// (incrementing `tail_seq`), avoiding CoW rewrites of `PartList`/`PartDir`.
pub fn update_part_tail_in_place<H: Host>(
    host: &H,
    rel: RelHandle,
    tail_blk: BlockNo,
    part_id: u32,
    mutate: impl FnOnce(&mut SiftPartTailPageData),
) -> Result<(SiftPartTailPageData, CommitProof), SiftError> {
    let mut tx = XlogGuard::start(host, rel)?;
    let slot = tx.register_delta(tail_blk)?;
    let view = decode_part_tail_page(tx.page(slot), tail_blk, part_id)?;
    let mut data = view.to_page_data();
    mutate(&mut data);
    data.tail_seq = data.tail_seq.saturating_add(1);
    format_part_tail_page(tx.page_mut(slot), view.tail_gen, part_id, &data, false)?;
    let proof = tx.commit(&SiftPageValidator)?;
    Ok((data, proof))
}

/// Widens `l0_bounds` in place on an existing `PTAL` v2 page if not already contained.
pub fn widen_part_tail_l0_bounds<H: Host>(
    host: &H,
    rel: RelHandle,
    tail_blk: BlockNo,
    part_id: u32,
    add: &SiftL0Bounds,
) -> Result<Option<CommitProof>, SiftError> {
    let page = read_checked_page(
        host,
        rel,
        tail_blk,
        SiftPageType::PartTail,
        SIFT_PART_TAIL_MAGIC,
        0,
        part_id,
    )?;
    let view = decode_part_tail_page(&page, tail_blk, part_id)?;
    if view.tail_ver < SIFT_PART_TAIL_VER || l0_bounds_contains(&view.l0_bounds, add) {
        return Ok(None);
    }
    let (_, proof) = update_part_tail_in_place(host, rel, tail_blk, part_id, |d| {
        d.l0_bounds = l0_bounds_widen(true, &d.l0_bounds, add);
    })?;
    Ok(Some(proof))
}

/// Copies an existing `PTAL` page to a newly allocated lower metadata page
/// (used when shrinking the relation tail; caller swaps the partition entry
/// atomically and retires `old_tail_blk` via `FsmEngine::retire_structural`).
pub fn relocate_part_tail<H: Host, L: BlockLifecycleHooks>(
    host: &H,
    rel: RelHandle,
    fsm: &FsmEngine<'_, H, L>,
    lifecycle: &L,
    horizons: &FsmHorizons,
    old_tail_blk: BlockNo,
    part_id: u32,
    new_gen: u64,
) -> Result<BlockNo, SiftError> {
    let page = read_checked_page(
        host,
        rel,
        old_tail_blk,
        SiftPageType::PartTail,
        SIFT_PART_TAIL_MAGIC,
        0,
        part_id,
    )?;
    let view = decode_part_tail_page(&page, old_tail_blk, part_id)?;
    let mut data = view.to_page_data();
    data.tail_seq = data.tail_seq.saturating_add(1);
    alloc_and_write_part_tail(host, rel, fsm, lifecycle, horizons, new_gen, part_id, &data)
}

/// Validates the payload fields of an already-checksummed `PTAL` page buffer,
/// returning the exact diagnostic string on corruption (`sift_part_tail_page_check`).
pub fn validate_part_tail_payload(page: &[u8; BLCKSZ]) -> Result<(), &'static str> {
    let Ok(reader) = PageReader::open(page) else {
        return Err("a partition tail page has an unexpected payload length");
    };
    let payload = reader.payload();
    if payload.len() < SIFT_PART_TAIL_LEGACY_SIZE {
        return Err("a partition tail page has an unexpected payload length");
    }
    let Ok(pt) = SiftPartTailPageData::decode(payload) else {
        return Err("a partition tail page has an unexpected payload length");
    };
    if pt.magic != SIFT_PART_TAIL_MAGIC
        || (pt.version != SIFT_PART_TAIL_VER && pt.version != SIFT_PART_TAIL_VER_LEGACY)
        || pt.flags != 0
        || pt.reserved != 0
        || pt.tail_seq == 0
    {
        return Err("a partition tail page has a header this format does not have");
    }
    let expect_used = if pt.version >= SIFT_PART_TAIL_VER {
        SIFT_PART_TAIL_SIZE
    } else {
        SIFT_PART_TAIL_LEGACY_SIZE
    };
    if payload.len() != expect_used {
        return Err("a partition tail page has an unexpected payload length");
    }
    if !pt.col_delta.is_sane() {
        return Err("a partition tail page has an invalid column delta anchor");
    }
    if !BlockNo::new(pt.l0_head).is_valid() && (pt.l0_pages != 0 || pt.l0_rows != 0) {
        return Err("a partition tail page counts L0 pages or rows without an L0 slab");
    }
    if pt.version >= SIFT_PART_TAIL_VER {
        if (pt.l0_bounds.flags & !SIFT_L0B_FLAGS_KNOWN) != 0 {
            return Err("a partition tail page has unknown L0 bounds flags");
        }
        if !BlockNo::new(pt.l0_head).is_valid() && pt.l0_bounds.flags != 0 {
            return Err("a partition tail page carries L0 bounds without an L0 slab");
        }
    }
    if !BlockNo::new(pt.pd_head).is_valid() && (pt.pd_pages != 0 || pt.pd_recs != 0) {
        return Err("a partition tail page counts pending delete pages or records without a chain");
    }
    Ok(())
}
