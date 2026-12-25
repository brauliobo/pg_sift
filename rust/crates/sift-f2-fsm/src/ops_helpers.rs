//! Pure `#![forbid(unsafe_code)]` FSM allocation, class-selection,
//! slab-directory indexing, quarantine compaction/MVCC-release, and sweep
//! state-machine algorithms (`src/core/f2/fsm/{fsm,reclaim,chain,sweep}.c`).

use sift_f2_wire::page::{BLCKSZ, PageWriter, SIFT_PAGE_DATA_OFFSET, SiftPageType};
use sift_host::{BlockNo, ExtentRange, SiftError};

use crate::pages::{FsmChainPage, FsmListPage, FsmRootPage};
use crate::quarantine::quarantine_note;
use crate::slab::{
    meta_below_reserve_raw, root_may_recycle, slab_has_free, slab_init, slab_is_partial,
    slab_mark_allocated,
};
use crate::wire::{
    SIFT_FSM_CHAIN_HDR_SIZE, SIFT_FSM_CHAIN_MAGIC, SIFT_FSM_CHAIN_SLAB_ARRAY_OFF,
    SIFT_FSM_CLASS_QUEUE, SIFT_FSM_EXTENT_SIZE, SIFT_FSM_MAGIC, SIFT_FSM_MAX_EXTENT,
    SIFT_FSM_NCLASSES, SIFT_FSM_PAGE_DIRECTORY, SIFT_FSM_PAGE_HDR_SIZE, SIFT_FSM_QUEUE_CAP,
    SIFT_FSM_REUSE_PIECES, SIFT_FSM_SLAB_SIZE, SIFT_FSM_SMALL_CLASS, SIFT_FSM_SMALL_PIECES,
    SIFT_FSM_STRUCT_OFF, SIFT_QUEUE_DIRECTORY_SIZE, SiftFsmExtent, SiftFsmMetaPageData,
    SiftFsmPageHeader, SiftFsmRootV2, SiftFsmSlab, SiftQueueDirectory, class_blocks, class_ceil,
    class_floor,
};

/// Chooses the best free-list class `>= want_cls` from per-class lowest-extent starts
/// (`fsm.c:lowest_class`). `lowest_starts[k]` is `BlockNo::INVALID` when class `k` is empty.
pub fn choose_lowest_class(
    want_cls: usize,
    best_fit: bool,
    lowest_starts: &[u32; SIFT_FSM_NCLASSES],
) -> usize {
    let mut best_id = SIFT_FSM_NCLASSES;
    let mut best_start = BlockNo::INVALID.as_u32();
    for (k, &start) in lowest_starts.iter().enumerate().skip(want_cls) {
        if start == BlockNo::INVALID.as_u32() {
            continue;
        }
        if best_id == SIFT_FSM_NCLASSES || start < best_start {
            best_id = k;
            if best_fit {
                break;
            }
            best_start = start;
        }
    }
    best_id
}

/// Evaluates root metadata summary flags (`queued`, `struct_pending`, `reusable`,
/// `may_recycle`, `below_reserve`) from an 8 KiB Block 1 root page (`fsm.c:lowest_class`).
pub fn root_alloc_summary(
    root_buf: &[u8; BLCKSZ],
) -> Result<(bool, bool, u64, bool, bool), SiftError> {
    let root = FsmRootPage::decode(root_buf)?;
    let queued = root.meta.quarantine_extents > 0;
    let struct_pending = root.struct_queue.blocks > 0;
    let reusable = root.meta.reusable_blocks();
    let may_recycle = root_may_recycle(&root);
    let below_reserve = meta_below_reserve_raw(
        root.meta.meta_free_count,
        root.slabs.len() as u32,
        root.meta.quarantine_extents,
        root.struct_queue.blocks,
    );
    Ok((queued, struct_pending, reusable, may_recycle, below_reserve))
}

/// Chooses the lowest-address largest fitting piece below `max_blk` (`fsm.c:find_below`).
/// Returns `Some((take_blocks, from_class))`.
pub fn choose_below_extent(
    npages: u64,
    max_blk: u32,
    one_run: bool,
    last: bool,
    lowest_starts: &[u32; SIFT_FSM_NCLASSES],
) -> Option<(u32, usize)> {
    let want = npages.min(u64::from(SIFT_FSM_MAX_EXTENT)) as u32;
    let whole = class_ceil(want).ok()?;
    let mut start = BlockNo::INVALID.as_u32();
    let mut best: Option<(u32, usize)> = None;

    let floor_j = class_floor(u64::from(want));
    for j in (0..=floor_j).rev() {
        let j_blks = class_blocks(j);
        if best.is_some() || (last && u64::from(j_blks) != npages) {
            break;
        }
        for (k, &run) in lowest_starts.iter().enumerate().skip(j) {
            if run != BlockNo::INVALID.as_u32()
                && run < start
                && u64::from(run) + u64::from(j_blks) <= u64::from(max_blk)
            {
                start = run;
                best = Some((j_blks, k));
            }
        }
    }
    if (one_run || last) && u64::from(want) == npages && want < class_blocks(whole) {
        for (k, &run) in lowest_starts.iter().enumerate().skip(whole) {
            if run != BlockNo::INVALID.as_u32()
                && u64::from(run) + u64::from(want) <= u64::from(max_blk)
                && (best.is_none() || run <= start)
            {
                start = run;
                best = Some((want, k));
            }
        }
    }
    best
}

/// Evaluates whether multi-extent reuse should serve from smaller class `j < cls`
/// (`fsm.c:reuse_class`). Returns `Some((small_class, from_class))`.
pub fn choose_reuse_class(
    nblocks: u64,
    minimum: u32,
    cls: usize,
    reusable: u64,
    best_fit: bool,
    lowest_starts: &[u32; SIFT_FSM_NCLASSES],
) -> Option<(usize, usize)> {
    for j in (0..cls).rev() {
        let j_blks = class_blocks(j);
        if j_blks < minimum {
            break;
        }
        let from = choose_lowest_class(j, best_fit, lowest_starts);
        let pieces = if j < SIFT_FSM_SMALL_CLASS {
            SIFT_FSM_SMALL_PIECES
        } else {
            SIFT_FSM_REUSE_PIECES
        };
        if from < SIFT_FSM_NCLASSES
            && (reusable >= nblocks || nblocks <= u64::from(pieces) * u64::from(j_blks))
        {
            return Some((j, from));
        }
    }
    None
}

/// Pops the last extent from a list head page buffer, zeroing its vacated slot,
/// sealing the page, and returning `(popped_extent, emptied_next_blk)` (`fsm.c:sift_fsm_pop_class_in`).
pub fn pop_list_head_in_buf(
    page: &mut [u8; BLCKSZ],
    cls: u16,
) -> Result<(SiftFsmExtent, Option<u32>), SiftError> {
    let mut lp = FsmListPage::decode(page, cls)?;
    let Some(ext) = lp.entries.pop() else {
        return Err(SiftError::CorruptIndex {
            msg: format!("The allocator has no free extent of class {cls}."),
            detail: String::new(),
        });
    };
    let emptied_next = if lp.entries.is_empty() {
        Some(lp.next_blk)
    } else {
        None
    };
    lp.encode_into(page, false)?;
    Ok((ext, emptied_next))
}

/// Initializes a blank FSM list page buffer (`fsm.c:sift_fsm_init_list_page`).
pub fn init_list_page_buf(page: &mut [u8; BLCKSZ], size_class: u16, flags: u16, next_blk: u32) {
    let _ = PageWriter::init(page, SiftPageType::FsmPage, 0, 0);
    let hdr = SiftFsmPageHeader {
        magic: SIFT_FSM_MAGIC,
        flags,
        size_class,
        crc32c: 0,
        nentries: 0,
        next_blk,
        pad: 0,
    };
    let _ = hdr
        .encode(&mut page[SIFT_PAGE_DATA_OFFSET..SIFT_PAGE_DATA_OFFSET + SIFT_FSM_PAGE_HDR_SIZE]);
}

/// Seals Block 1 FSM root page in-place (`fsm.c:sift_fsm_root_seal`).
pub fn seal_root_page_buf(page: &mut [u8; BLCKSZ]) {
    let fence_upper = (SIFT_PAGE_DATA_OFFSET + crate::wire::SIFT_FSM_STRUCT_FENCE_OFF) as u16;
    let cur_upper = u16::from_ne_bytes([page[14], page[15]]);
    if cur_upper != fence_upper {
        let struct_upper = (SIFT_PAGE_DATA_OFFSET + SIFT_FSM_STRUCT_OFF) as u16;
        page[14..16].copy_from_slice(&struct_upper.to_ne_bytes());
    }
    let nslabs = u32::from_le_bytes([
        page[SIFT_PAGE_DATA_OFFSET + crate::wire::SIFT_FSM_SLABS_OFF],
        page[SIFT_PAGE_DATA_OFFSET + crate::wire::SIFT_FSM_SLABS_OFF + 1],
        page[SIFT_PAGE_DATA_OFFSET + crate::wire::SIFT_FSM_SLABS_OFF + 2],
        page[SIFT_PAGE_DATA_OFFSET + crate::wire::SIFT_FSM_SLABS_OFF + 3],
    ]) as usize;
    let used = crate::wire::SIFT_FSM_SLAB_ARRAY_OFF + nslabs * SIFT_FSM_SLAB_SIZE;
    let lower = (SIFT_PAGE_DATA_OFFSET + used) as u16;
    page[12..14].copy_from_slice(&lower.to_ne_bytes());
    seal_page_crc(page);
}

/// Seals a `SIFT_PT_FSM_SLABS` chain page in-place (`chain.c:sift_fsm_slab_page_seal`).
pub fn seal_chain_page_buf(page: &mut [u8; BLCKSZ]) {
    let nslabs = u32::from_le_bytes([
        page[SIFT_PAGE_DATA_OFFSET + SIFT_FSM_CHAIN_HDR_SIZE],
        page[SIFT_PAGE_DATA_OFFSET + SIFT_FSM_CHAIN_HDR_SIZE + 1],
        page[SIFT_PAGE_DATA_OFFSET + SIFT_FSM_CHAIN_HDR_SIZE + 2],
        page[SIFT_PAGE_DATA_OFFSET + SIFT_FSM_CHAIN_HDR_SIZE + 3],
    ]) as usize;
    let used = SIFT_FSM_CHAIN_SLAB_ARRAY_OFF + nslabs * SIFT_FSM_SLAB_SIZE;
    let lower = (SIFT_PAGE_DATA_OFFSET + used) as u16;
    page[12..14].copy_from_slice(&lower.to_ne_bytes());
    seal_page_crc(page);
}

/// Formats and seals a brand-new `FSLB` chain page at `start` (`chain.c:chain_page_new`).
pub fn init_chain_page_buf(
    page: &mut [u8; BLCKSZ],
    start: BlockNo,
    nblocks: u32,
) -> Result<(), SiftError> {
    let mut slab = slab_init(start, nblocks)?;
    slab_mark_allocated(&mut slab, start)?;
    let cp = FsmChainPage {
        chain: 0,
        slabs: vec![slab],
    };
    let _ = cp.encode_into(page, true)?;
    Ok(())
}

/// Checks whether a quarantined `safexid` has matured (`reclaim.c:xid_matured`).
#[inline]
pub fn fsm_xid_matured(
    safexid: u64,
    exclusive: bool,
    standby_horizon: u64,
    vacuum_reading: bool,
    horizon: u64,
    lag: u64,
) -> bool {
    crate::quarantine::xid_matured(
        exclusive,
        standby_horizon,
        horizon,
        lag,
        vacuum_reading,
        safexid,
    )
}

/// Total extents across all free classes and quarantine (`reclaim.c:list_extents`).
pub fn total_list_extents(m: &SiftFsmMetaPageData) -> u64 {
    let mut n = u64::from(m.quarantine_extents);
    for &c in &m.class_free_extents {
        n += u64::from(c);
    }
    n
}

/// True when the complete lists fit in one bounded repack pass (`reclaim.c:fits_repack`).
pub fn fits_bounded_repack(m: &SiftFsmMetaPageData) -> bool {
    const RECLAIM_REPACK_EXTENTS: u64 = 32;
    total_list_extents(m) <= RECLAIM_REPACK_EXTENTS
        && m.quarantine_blocks <= RECLAIM_REPACK_EXTENTS * u64::from(SIFT_FSM_MAX_EXTENT)
}

/// Compacts surviving non-zero entries on a quarantine page in-place, preserving its
/// trailing `SiftQueueDirectory` (`reclaim.c:compact_queue`). Returns `true` if any
/// eligible entry remains or the page is now empty.
pub fn compact_queue_page_buf(
    page: &mut [u8; BLCKSZ],
    eligible: &mut [bool],
) -> Result<bool, SiftError> {
    let hdr = SiftFsmPageHeader::decode(&page[SIFT_PAGE_DATA_OFFSET..])?;
    let old_n = hdr.nentries as usize;
    let dir_off = SIFT_PAGE_DATA_OFFSET + SIFT_FSM_PAGE_HDR_SIZE + old_n * SIFT_FSM_EXTENT_SIZE;
    let dir = SiftQueueDirectory::decode(&page[dir_off..dir_off + SIFT_QUEUE_DIRECTORY_SIZE])?;
    let mut kept = Vec::with_capacity(old_n);
    let mut more = false;
    let mut w = 0usize;
    for i in 0..old_n {
        let off = SIFT_PAGE_DATA_OFFSET + SIFT_FSM_PAGE_HDR_SIZE + i * SIFT_FSM_EXTENT_SIZE;
        let e = SiftFsmExtent::decode(&page[off..off + SIFT_FSM_EXTENT_SIZE])?;
        if e.nblocks > 0 {
            kept.push(e);
            more |= eligible[i];
            eligible[w] = eligible[i];
            w += 1;
        }
    }
    let mut lp = FsmListPage {
        flags: hdr.flags | SIFT_FSM_PAGE_DIRECTORY,
        size_class: SIFT_FSM_CLASS_QUEUE,
        next_blk: hdr.next_blk,
        struct_head: 0,
        entries: kept,
        directory: Some(dir),
        raw_pad: 0,
        page_lsn: 0,
    };
    lp.encode_into(page, false)?;
    Ok(more || w == 0)
}

/// Appends MVCC-released extents into a locked quarantine head page and updates root
/// counters and `SiftFsmRootV2` min-safexid summary (`reclaim.c:sift_fsm_release_mvcc_in`).
pub fn append_mvcc_release_in_buf(
    root_buf: &mut [u8; BLCKSZ],
    head_buf: &mut [u8; BLCKSZ],
    extents: &[ExtentRange],
    safexid: u64,
) -> Result<(), SiftError> {
    let hdr = SiftFsmPageHeader::decode(&head_buf[SIFT_PAGE_DATA_OFFSET..])?;
    let old_n = hdr.nentries as usize;
    if old_n + extents.len() > SIFT_FSM_QUEUE_CAP {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "The queue of released extents has no room for {}: no room was made for them.",
                extents.len()
            ),
            detail: String::new(),
        });
    }
    let dir = if (hdr.flags & SIFT_FSM_PAGE_DIRECTORY) != 0 {
        let dir_off = SIFT_PAGE_DATA_OFFSET + SIFT_FSM_PAGE_HDR_SIZE + old_n * SIFT_FSM_EXTENT_SIZE;
        SiftQueueDirectory::decode(&head_buf[dir_off..dir_off + SIFT_QUEUE_DIRECTORY_SIZE])?
    } else {
        SiftQueueDirectory {
            after: BlockNo::INVALID.as_u32(),
            right: BlockNo::INVALID.as_u32(),
            ..SiftQueueDirectory::default()
        }
    };
    let mut entries = Vec::with_capacity(old_n + extents.len());
    for i in 0..old_n {
        let off = SIFT_PAGE_DATA_OFFSET + SIFT_FSM_PAGE_HDR_SIZE + i * SIFT_FSM_EXTENT_SIZE;
        entries.push(SiftFsmExtent::decode(
            &head_buf[off..off + SIFT_FSM_EXTENT_SIZE],
        )?);
    }
    let mut added_blocks = 0u64;
    for &e in extents {
        entries.push(SiftFsmExtent::new(e.start.as_u32(), e.nblocks, safexid));
        added_blocks += u64::from(e.nblocks);
    }
    let mut lp = FsmListPage {
        flags: hdr.flags | SIFT_FSM_PAGE_DIRECTORY,
        size_class: SIFT_FSM_CLASS_QUEUE,
        next_blk: hdr.next_blk,
        struct_head: 0,
        entries,
        directory: Some(dir),
        raw_pad: 0,
        page_lsn: 0,
    };
    lp.encode_into(head_buf, false)?;

    let mut meta = SiftFsmMetaPageData::decode(
        &root_buf[SIFT_PAGE_DATA_OFFSET..SIFT_PAGE_DATA_OFFSET + crate::wire::SIFT_FSM_META_SIZE],
    )?;
    meta.quarantine_blocks += added_blocks;
    meta.quarantine_extents += extents.len() as u32;
    meta.encode(
        &mut root_buf
            [SIFT_PAGE_DATA_OFFSET..SIFT_PAGE_DATA_OFFSET + crate::wire::SIFT_FSM_META_SIZE],
    )?;
    if meta.version == crate::wire::SIFT_FSM_VERSION {
        let v2_lo = SIFT_PAGE_DATA_OFFSET + crate::wire::SIFT_FSM_ROOT_V2_OFF;
        let v2_hi = SIFT_PAGE_DATA_OFFSET + crate::wire::SIFT_FSM_STAMP_OFF;
        let mut v2 = SiftFsmRootV2::decode(&root_buf[v2_lo..v2_hi])?;
        for _ in 0..extents.len() {
            quarantine_note(&mut v2, safexid);
        }
        v2.encode(&mut root_buf[v2_lo..v2_hi])?;
    }
    seal_root_page_buf(root_buf);
    Ok(())
}

/// Builds sorted permutation indices and O(1) free/partial slab bitmaps for
/// `SiftFsmSlabDir` (`chain.c:index_slabs`).
pub fn build_slab_dir_index(
    slabs: &[(SiftFsmSlab, i32, bool)],
) -> (Vec<usize>, Vec<u64>, Vec<u64>, i32, i32) {
    let n = slabs.len();
    let mut order: Vec<usize> = (0..n).collect();
    if n > 1
        && !order
            .windows(2)
            .all(|w| slabs[w[0]].0.start <= slabs[w[1]].0.start)
    {
        order.sort_by_key(|&i| slabs[i].0.start);
    }
    let words = n.div_ceil(64).max(1);
    let mut has_free_bits = vec![0u64; words];
    let mut has_partial_bits = vec![0u64; words];
    let mut lowest_free = -1i32;
    let mut lowest_partial = -1i32;
    for (pos, &orig_idx) in order.iter().enumerate() {
        let (ref s, _, chain_host) = slabs[orig_idx];
        if slab_has_free(s) {
            has_free_bits[pos >> 6] |= 1u64 << (pos & 63);
            if lowest_free < 0 {
                lowest_free = pos as i32;
            }
            if slab_is_partial(s, chain_host) {
                has_partial_bits[pos >> 6] |= 1u64 << (pos & 63);
                if lowest_partial < 0 {
                    lowest_partial = pos as i32;
                }
            }
        }
    }
    (
        order,
        has_free_bits,
        has_partial_bits,
        lowest_free,
        lowest_partial,
    )
}

/// Binary searches sorted `(start, nblocks)` slab ranges for `blk` (`chain.c:sift_fsm_dir_find`).
pub fn find_slab_in_sorted(ranges: &[(u32, u32)], blk: u32) -> Option<usize> {
    let mut lo = 0usize;
    let mut hi = ranges.len();
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let (start, nblocks) = ranges[mid];
        if blk < start {
            hi = mid;
        } else if blk >= start.saturating_add(nblocks) {
            lo = mid + 1;
        } else {
            return Some(mid);
        }
    }
    None
}

/// Extracts all contiguous free-block runs `(start, nblocks)` from `slab` (`block_walk.c:walk_allocator`).
pub fn slab_free_runs(slab: &SiftFsmSlab) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    let mut run = 0u32;
    for b in 0..=slab.nblocks {
        let is_free = b < slab.nblocks && (slab.free[(b / 64) as usize] & (1u64 << (b % 64))) != 0;
        if is_free {
            run += 1;
        } else if run > 0 {
            out.push((slab.start + b - run, run));
            run = 0;
        }
    }
    out
}

/// Attempts to coalesce `(start, nblocks)` into `last` if adjacent (`sweep.c:hold`).
/// Returns `true` if merged into `last`, or `false` if caller must emit `last` and replace it.
pub fn sweep_coalesce_adjacent(
    has_last: bool,
    last: &mut (u32, u32),
    start: u32,
    nblocks: u32,
) -> bool {
    if has_last
        && nblocks > 0
        && last.1 > 0
        && last.1 <= u32::MAX - nblocks
        && (u64::from(last.0) + u64::from(last.1) == u64::from(start)
            || u64::from(start) + u64::from(nblocks) == u64::from(last.0))
    {
        last.0 = last.0.min(start);
        last.1 += nblocks;
        true
    } else {
        false
    }
}

/// Helper to recompute and write the page CRC32C into a raw 8 KiB Format 2 page.
fn seal_page_crc(page: &mut [u8; BLCKSZ]) {
    use sift_f2_wire::page::{Crc32cHasher, SIFT_PAGE_CRC_FROM, SIFT_PAGE_CRC_OFF};
    let lower = u16::from_ne_bytes([page[12], page[13]]) as usize;
    let upper = u16::from_ne_bytes([page[14], page[15]]) as usize;
    let special = u16::from_ne_bytes([page[16], page[17]]) as usize;
    let used = lower.saturating_sub(SIFT_PAGE_DATA_OFFSET);
    let mut h = Crc32cHasher::new();
    if used >= SIFT_PAGE_CRC_FROM && SIFT_PAGE_DATA_OFFSET + used <= BLCKSZ {
        h.update(&page[SIFT_PAGE_DATA_OFFSET + SIFT_PAGE_CRC_FROM..SIFT_PAGE_DATA_OFFSET + used]);
    }
    if upper <= special && special <= BLCKSZ {
        h.update(&page[upper..special]);
    }
    let crc = h.finalize();
    let off = SIFT_PAGE_DATA_OFFSET + SIFT_PAGE_CRC_OFF;
    page[off..off + 4].copy_from_slice(&crc.to_ne_bytes());
}

/// Validates a `SIFT_PT_FSM_META` root page (`fsm.c:sift_fsm_check_root`).
pub fn check_root_page_buf(page: &[u8; BLCKSZ]) -> Result<(), SiftError> {
    let _ = FsmRootPage::decode(page)?;
    Ok(())
}

/// Checks `class_ceil` for `nblocks` (`fsm.c:class_ceil`).
pub fn fsm_class_ceil(nblocks: u32) -> Result<i32, SiftError> {
    class_ceil(nblocks).map(|c| c as i32)
}

/// Helper to keep unused `SIFT_FSM_CHAIN_MAGIC` warning-free while checking magic.
#[inline]
pub const fn fsm_chain_magic() -> u32 {
    SIFT_FSM_CHAIN_MAGIC
}

/// Helper matching `SiftFsmRootV2` decay after promoted entries (`reclaim.c:promote_entries`).
pub fn apply_promoted_to_root(
    meta: &mut SiftFsmMetaPageData,
    v2: &mut SiftFsmRootV2,
    q_extents: &mut [SiftFsmExtent],
    slots: &[usize],
    promoted_blocks: &[u32],
) {
    for (&slot, &nblocks) in slots.iter().zip(promoted_blocks) {
        let e = &mut q_extents[slot];
        e.start = e.start.wrapping_add(nblocks);
        e.nblocks = e.nblocks.saturating_sub(nblocks);
        meta.quarantine_blocks = meta.quarantine_blocks.saturating_sub(u64::from(nblocks));
        if e.nblocks == 0 {
            meta.quarantine_extents = meta.quarantine_extents.saturating_sub(1);
            if v2.quarantine_min_safexid == e.fence {
                v2.quarantine_min_count = v2.quarantine_min_count.saturating_sub(1);
            }
        }
    }
}
