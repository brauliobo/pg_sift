//! Bit-51 (`SIFT_F24_FSM_STRUCT_HEAD`) structural reclaim queue state machine,
//! standby replay fence recording, and `SiftXlStructReuse` WAL record codec
//! (`src/core/f2/fsm/{struct_queue.c,struct_xlog.c}`).

use sift_f2_wire::caps::{SIFT_F2_FMT_2_4, SIFT_F24_FSM_STRUCT_HEAD};
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET};
use sift_host::{BlockNo, ExtentRange, Host, RelHandle, SiftError};

use crate::pages::{FsmListPage, FsmRootPage};
use crate::wire::{
    SIFT_FSM_CLASS_QUEUE, SIFT_FSM_CLASS_STRUCT_Q, SIFT_FSM_EXTENT_SIZE, SIFT_FSM_PAGE_CAP,
    SIFT_FSM_PAGE_DIRECTORY, SIFT_FSM_PAGE_HDR_SIZE, SIFT_FSM_PAGE_STRUCT_BATCH,
    SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES, SiftFsmExtent, SiftFsmPageHeader, SiftFsmStructFence,
    le_u32, put_le_u32,
};

/// Explicit exhaustive state machine decision for draining the head page of
/// `SIFT_FSM_CLASS_STRUCT_Q` (`reclaim_head` in `struct_queue.c`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum StructQueueDrainDecision {
    /// Structural queue is empty (or head page has 0 entries and cannot be unlinked).
    Empty,
    /// Head entry's `retire_epoch > oldest - 1`: blocked by an active structural reader.
    BlockedByReader { first_epoch: u64, through: u64 },
    /// Standby replay LSN has not yet reached the recorded replay fence.
    BlockedByReplay {
        fence: SiftFsmStructFence,
        replayed_lsn: u64,
        freshly_fenced: bool,
    },
    /// Partial head drain is eligible and Format 2.4+ allows bit-51 (`SIFT_F24_FSM_STRUCT_HEAD`),
    /// which is not yet set in Block 0 `compat_flags`.
    ///
    /// Preserves the exact `2f1565e992` fix: emitted EVEN when `freshly_fenced == true`
    /// so long as `through > 0` and partial drain is needed!
    NeedHeadCapBit51 { through: u64, freshly_fenced: bool },
    /// Ready to drain `reclaimable` entries from the head page.
    Drain {
        through: u64,
        reclaimable: usize,
        unlink_head: bool,
        advance_head_pad: bool,
        freshly_fenced: bool,
        fence: Option<SiftFsmStructFence>,
    },
}

/// Records or updates the structural replay fence on `root` (`record_replay_fence`).
///
/// Returns `true` if the fence was freshly recorded/updated (lowering `pd_upper`
/// to `24 + SIFT_FSM_STRUCT_FENCE_OFF`).
pub fn record_replay_fence(
    root: &mut FsmRootPage,
    head_page: &FsmListPage,
    root_lsn: u64,
    page_lsn: u64,
    replayed_lsn: u64,
) -> bool {
    let Some(first_entry) = head_page.entries.first() else {
        return false;
    };
    let first_epoch = first_entry.fence;
    if root.has_replay_fence && first_epoch <= root.fence.epoch {
        return false;
    }
    root.has_replay_fence = true;
    let is_detached = (head_page.flags & SIFT_FSM_PAGE_STRUCT_BATCH) != 0;
    if !is_detached && root_lsn > replayed_lsn {
        let last_epoch = head_page
            .entries
            .last()
            .map(|e| e.fence)
            .unwrap_or(first_epoch);
        root.fence = SiftFsmStructFence {
            epoch: last_epoch,
            lsn: page_lsn,
        };
    } else {
        root.fence = SiftFsmStructFence {
            epoch: root.struct_queue.struct_epoch,
            lsn: root_lsn,
        };
    }
    true
}

/// Evaluates the exact `reclaim_head` decision on a structural queue head page.
///
/// Mirrors `struct_queue.c:reclaim_head()` including:
/// - Standby replay fencing (`record_replay_fence`)
/// - Bit-51 (`SIFT_F24_FSM_STRUCT_HEAD`) activation check even when freshly fenced
/// - Partial head offset advance (`pad += n`) vs legacy in-place compaction (`memmove`)
#[allow(clippy::too_many_arguments)]
pub fn evaluate_struct_head_drain(
    root: &FsmRootPage,
    head_page: &FsmListPage,
    head_blk: BlockNo,
    limit: usize,
    oldest_reader_epoch: u64,
    replayed_lsn: u64,
    root_lsn: u64,
    drain_tail: bool,
    f24_ext_write_allowed: bool,
    format_version: u16,
    meta_format_minor: u16,
    meta_compat_flags: u64,
) -> StructQueueDrainDecision {
    if !BlockNo::new(root.struct_queue.head).is_valid() {
        return StructQueueDrainDecision::Empty;
    }
    let nentries = head_page.entries.len();
    let f24_head_ok = f24_ext_write_allowed
        && format_version >= SIFT_F2_FMT_2_4
        && meta_format_minor >= SIFT_F2_FMT_2_4;
    let allow_head = f24_head_ok && (meta_compat_flags & SIFT_F24_FSM_STRUCT_HEAD) != 0;

    let mut through = oldest_reader_epoch.saturating_sub(1);
    let mut freshly_fenced = false;
    let mut active_fence = if root.has_replay_fence {
        Some(root.fence)
    } else {
        None
    };

    if nentries > 0 {
        let first_epoch = head_page.entries[0].fence;
        if first_epoch > through {
            return StructQueueDrainDecision::BlockedByReader {
                first_epoch,
                through,
            };
        }
        if replayed_lsn != u64::MAX {
            let mut sim_root = root.clone();
            freshly_fenced = record_replay_fence(
                &mut sim_root,
                head_page,
                root_lsn,
                head_page.page_lsn,
                replayed_lsn,
            );
            active_fence = Some(sim_root.fence);
            through = if sim_root.fence.lsn <= replayed_lsn {
                through.min(sim_root.fence.epoch)
            } else {
                0
            };
            if through == 0 {
                return StructQueueDrainDecision::BlockedByReplay {
                    fence: sim_root.fence,
                    replayed_lsn,
                    freshly_fenced,
                };
            }
        }
    }

    // Exact bit-51 partial-drain activation check (even when `freshly_fenced == true`!).
    if !allow_head
        && f24_head_ok
        && nentries > 1
        && through > 0
        && head_page.entries[0].fence <= through
        && (limit < nentries
            || nentries > SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES as usize
            || head_page.entries[nentries - 1].fence > through)
    {
        return StructQueueDrainDecision::NeedHeadCapBit51 {
            through,
            freshly_fenced,
        };
    }

    let cap = limit.min(SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES as usize);
    let mut reclaimable = 0usize;
    if through > 0 {
        while reclaimable < nentries && reclaimable < cap {
            if head_page.entries[reclaimable].fence <= through {
                reclaimable += 1;
            } else {
                break;
            }
        }
    }

    let unlink_head = reclaimable < limit
        && reclaimable == nentries
        && (drain_tail || root.struct_queue.tail != head_blk.as_u32());

    if reclaimable == 0 && !unlink_head && !freshly_fenced {
        return StructQueueDrainDecision::Empty;
    }

    let remaining = nentries - reclaimable;
    let advance_head_pad = remaining > 0 && allow_head;

    StructQueueDrainDecision::Drain {
        through,
        reclaimable,
        unlink_head,
        advance_head_pad,
        freshly_fenced,
        fence: active_fence,
    }
}

/// Appends retired structural blocks to a structural queue page, compacting any
/// non-zero bit-51 logical head offset if space requires it or Format 2.4 ext
/// writes are disallowed (`append_entries` in `struct_queue.c`).
pub fn append_struct_entries(
    page: &mut FsmListPage,
    blocks: &[BlockNo],
    retire_epoch: u64,
    f24_ext_write_allowed: bool,
    format_version: u16,
) -> Result<(), SiftError> {
    if page.size_class != SIFT_FSM_CLASS_STRUCT_Q {
        return Err(SiftError::InvalidParam {
            msg: "append_struct_entries requires SIFT_FSM_CLASS_STRUCT_Q page".to_owned(),
        });
    }
    if page.entries.len() + blocks.len() > SIFT_FSM_PAGE_CAP {
        return Err(SiftError::InvalidParam {
            msg: format!(
                "structural queue page full ({} + {} > {SIFT_FSM_PAGE_CAP})",
                page.entries.len(),
                blocks.len()
            ),
        });
    }
    if page.struct_head > 0
        && ((page.struct_head as usize) + page.entries.len() + blocks.len() > SIFT_FSM_PAGE_CAP
            || !f24_ext_write_allowed
            || format_version < SIFT_F2_FMT_2_4)
    {
        page.struct_head = 0;
    }
    for &blk in blocks {
        page.entries
            .push(SiftFsmExtent::new(blk.as_u32(), 1, retire_epoch));
    }
    Ok(())
}

/// Walks and validates the entire structural reclaim queue (`sift_fsm_walk_struct_queue`).
///
/// Returns `(entries, list_page_blocks)`.
pub fn walk_struct_queue<H: Host>(
    host: &H,
    rel: RelHandle,
    root: &FsmRootPage,
    max_pages: usize,
) -> Result<(Vec<SiftFsmExtent>, Vec<BlockNo>), SiftError> {
    let q = &root.struct_queue;
    if root.has_replay_fence && root.fence.epoch > q.struct_epoch {
        return Err(SiftError::CorruptIndex {
            msg: "The structural queue disagrees with the allocator root.".to_owned(),
            detail: format!(
                "replay fence epoch {} > struct_epoch {}",
                root.fence.epoch, q.struct_epoch
            ),
        });
    }
    if q.reserved != 0 || u64::from(q.extents) != q.blocks {
        return Err(SiftError::CorruptIndex {
            msg: "The structural queue disagrees with the allocator root.".to_owned(),
            detail: format!(
                "extents={} blocks={} reserved={}",
                q.extents, q.blocks, q.reserved
            ),
        });
    }

    let mut entries = Vec::new();
    let mut pages = Vec::new();
    let mut tail = BlockNo::INVALID;
    let mut cur = BlockNo::new(q.head);
    let mut buf = [0u8; BLCKSZ];

    while cur.is_valid() {
        if pages.len() >= max_pages {
            return Err(SiftError::CorruptIndex {
                msg: "An allocator list loops.".to_owned(),
                detail: "structural queue exceeded relation block count".to_owned(),
            });
        }
        host.read_page(rel, cur.as_u32(), &mut buf)?;
        let list = FsmListPage::decode(&buf, SIFT_FSM_CLASS_STRUCT_Q)?;
        entries.extend_from_slice(&list.entries);
        pages.push(cur);
        tail = cur;
        cur = BlockNo::new(list.next_blk);
    }

    if tail.as_u32() != q.tail || entries.len() != q.extents as usize {
        return Err(SiftError::CorruptIndex {
            msg: "The structural queue disagrees with the allocator root.".to_owned(),
            detail: format!(
                "walked tail={} (root {}), entries={} (root {})",
                tail.as_u32(),
                q.tail,
                entries.len(),
                q.extents
            ),
        });
    }

    let mut prev_epoch = 0u64;
    for e in &entries {
        if e.nblocks != 1 || e.fence == 0 || e.fence < prev_epoch || e.fence > q.struct_epoch {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "The structural queue entry for block {} is invalid.",
                    e.start
                ),
                detail: format!(
                    "nblocks={} epoch={} prev={} max={}",
                    e.nblocks, e.fence, prev_epoch, q.struct_epoch
                ),
            });
        }
        prev_epoch = e.fence;
    }

    Ok((entries, pages))
}

/// Wire codec for `SiftXlStructReuse` (`src/core/f2/fsm/struct_xlog.c`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StructReuseRecord {
    pub spc_oid: u32,
    pub db_oid: u32,
    pub rel_number: u32,
    pub blocks: Vec<BlockNo>,
}

impl StructReuseRecord {
    pub const HEADER_SIZE: usize = 12;

    pub fn encode(&self) -> Result<Vec<u8>, SiftError> {
        if self.blocks.is_empty() || self.blocks.len() > SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES as usize
        {
            return Err(SiftError::InvalidParam {
                msg: format!(
                    "invalid SiftXlStructReuse block count {}",
                    self.blocks.len()
                ),
            });
        }
        let mut out = vec![0u8; Self::HEADER_SIZE + self.blocks.len() * 4];
        put_le_u32(&mut out, 0, self.spc_oid);
        put_le_u32(&mut out, 4, self.db_oid);
        put_le_u32(&mut out, 8, self.rel_number);
        for (i, blk) in self.blocks.iter().enumerate() {
            put_le_u32(&mut out, Self::HEADER_SIZE + i * 4, blk.as_u32());
        }
        Ok(out)
    }

    pub fn decode(data: &[u8]) -> Result<Self, SiftError> {
        let max_bytes = Self::HEADER_SIZE + (SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES as usize) * 4;
        if data.len() <= Self::HEADER_SIZE
            || data.len() > max_bytes
            || !(data.len() - Self::HEADER_SIZE).is_multiple_of(4)
        {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "sift structural reuse: invalid record length {}",
                    data.len()
                ),
                detail: String::new(),
            });
        }
        let count = (data.len() - Self::HEADER_SIZE) / 4;
        let mut blocks = Vec::with_capacity(count);
        for i in 0..count {
            blocks.push(BlockNo::new(le_u32(data, Self::HEADER_SIZE + i * 4)));
        }
        Ok(Self {
            spc_oid: le_u32(data, 0),
            db_oid: le_u32(data, 4),
            rel_number: le_u32(data, 8),
            blocks,
        })
    }
}

/// Validates walked structural queue entries against `struct_epoch` (`sift_fsm_walk_struct_queue`).
pub fn validate_struct_queue_entries(
    entries: &[SiftFsmExtent],
    struct_epoch: u64,
) -> Result<(), SiftError> {
    let mut prev_epoch = 0u64;
    for e in entries {
        if e.nblocks != 1 || e.fence == 0 || e.fence < prev_epoch || e.fence > struct_epoch {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "The structural queue entry for block {} is invalid.",
                    e.start
                ),
                detail: format!(
                    "nblocks={} epoch={} prev={} max={struct_epoch}",
                    e.nblocks, e.fence, prev_epoch
                ),
            });
        }
        prev_epoch = e.fence;
    }
    Ok(())
}

/// Appends `ext` into a raw `SiftFsmPageData` buffer (quarantine or structural queue),
/// compacting any bit-51 logical head offset when required, summarizing queue pages,
/// and sealing the page (`append_entries` in `struct_queue.c`).
///
/// Works on both freshly initialized (unsealed) and already-sealed pages.
/// Returns `true` if `size_class == SIFT_FSM_CLASS_QUEUE` (so callers can record
/// the `fsm_queue_summarize` phase visit).
pub fn append_entries_to_page_buf(
    page: &mut [u8; BLCKSZ],
    ext: &[ExtentRange],
    fence: u64,
    f24_ext_write_allowed: bool,
    format_version: u16,
) -> Result<bool, SiftError> {
    let hdr = SiftFsmPageHeader::decode(&page[SIFT_PAGE_DATA_OFFSET..])?;
    let structural = hdr.size_class == SIFT_FSM_CLASS_STRUCT_Q;
    let is_queue = hdr.size_class == SIFT_FSM_CLASS_QUEUE;
    let old_n = hdr.nentries as usize;
    if old_n + ext.len() > SIFT_FSM_PAGE_CAP {
        return Err(SiftError::InvalidParam {
            msg: format!(
                "append_entries_to_page_buf: {} + {} exceeds capacity {SIFT_FSM_PAGE_CAP}",
                old_n,
                ext.len()
            ),
        });
    }
    let old_head = if structural { hdr.pad as usize } else { 0 };
    if old_head + old_n > SIFT_FSM_PAGE_CAP {
        return Err(SiftError::CorruptIndex {
            msg: "structural queue head offset exceeds page capacity".to_owned(),
            detail: format!("head={old_head} nentries={old_n}"),
        });
    }
    let mut entries = Vec::with_capacity(old_n + ext.len());
    for i in 0..old_n {
        let off =
            SIFT_PAGE_DATA_OFFSET + SIFT_FSM_PAGE_HDR_SIZE + (old_head + i) * SIFT_FSM_EXTENT_SIZE;
        entries.push(SiftFsmExtent::decode(
            &page[off..off + SIFT_FSM_EXTENT_SIZE],
        )?);
    }
    let mut struct_head = old_head as u32;
    if structural
        && struct_head > 0
        && ((struct_head as usize) + old_n + ext.len() > SIFT_FSM_PAGE_CAP
            || !f24_ext_write_allowed
            || format_version < SIFT_F2_FMT_2_4)
    {
        struct_head = 0;
    }
    for &r in ext {
        if structural && r.nblocks != 1 {
            return Err(SiftError::InvalidParam {
                msg: format!("structural queue entry must be 1 block, got {}", r.nblocks),
            });
        }
        entries.push(SiftFsmExtent::new(r.start.as_u32(), r.nblocks, fence));
    }
    let directory = if (hdr.flags & SIFT_FSM_PAGE_DIRECTORY) != 0 {
        let dir_off = SIFT_PAGE_DATA_OFFSET + SIFT_FSM_PAGE_HDR_SIZE + old_n * SIFT_FSM_EXTENT_SIZE;
        Some(crate::wire::SiftQueueDirectory::decode(&page[dir_off..])?)
    } else {
        None
    };
    let mut list_page = FsmListPage {
        size_class: hdr.size_class,
        flags: hdr.flags,
        next_blk: hdr.next_blk,
        struct_head,
        entries,
        directory,
        raw_pad: 0,
        page_lsn: 0,
    };
    list_page.encode_into(page, false)?;
    Ok(is_queue)
}
