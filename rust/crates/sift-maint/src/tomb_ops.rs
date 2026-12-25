//! Safe-Rust tombstone log state machines, visibility classification, pair-journal
//! directory validation/caching, multi-way run merge heap, and lane predicates
//! (`src/core/f1/lane_tomb_pg*.c` -> `sift-maint`).

use crate::tomb_alg::{TOMB_LOCK_KIND, TombRec};
use sift_abi::pg::FROZEN_XID;
use sift_abi::xid::xid_follows;
use sift_abi::xid::xid_is_normal;
use sift_abi::xid::xid_precedes;

pub const SIFT_TOMB_DELETE: u16 = 1;
pub const SIFT_TOMB_UPDATE: u16 = 2;
pub const SIFT_TOMB_LOCK: u16 = TOMB_LOCK_KIND;
pub const SIFT_TOMB_KEYCHG: u16 = 4;
pub const SIFT_TOMB_KEYADD: u16 = 5;
pub const SIFT_TOMB_DVEC: u16 = 6;
pub const SIFT_TOMB_DVEC_BODY: u16 = 7;

pub const SIFT_TOMB_HOT: u16 = 0x0001;
pub const SIFT_TOMB_TAG_SHIFT: u16 = 2;
pub const SIFT_TOMB_TAG_MAX: u16 = 0x3FFF;
pub const SIFT_TOMB_ENTRY_BYTES: u64 = 64;
pub const SIFT_TOMB_CAP: usize = 254;
pub const SIFT_TOMB_MEMO: usize = 4;
pub const SIFT_MAX_OFFSET: u32 = 291;

pub const SIFT_PJ_SUM_UNTAGGED: u32 = 0x0001;
pub const SIFT_PJ_SUM_WIDE_XID: u32 = 0x0002;
pub const SIFT_PJDIR_MAGIC: u32 = 0x504A_4431;
pub const SIFT_PJDIR_VERSION: u16 = 1;
pub const SIFT_PJDIR_V2_MAGIC: u32 = 0x504A_4432;
pub const SIFT_PJDIR_V2_VERSION: u16 = 2;
pub const SIFT_WBUFPAGE_PJDIR: u16 = 0x0040;
pub const SIFT_WBUFPAGE_SEALED: u16 = 0x0001;
pub const SIFT_PT_WBUFDATA: u16 = 7;
pub use sift_abi::format::SIFT_PAGE_PAYLOAD;
pub const SIFT_PJDIR_INIT: u32 = 16;
pub const SIFT_PJDIR_V2_INIT: u32 = 24;
pub const SIFT_PJDIR_SUMMARY_BYTES: u32 = 56;
pub const SIFT_PJDIR_CAP: u32 =
    (SIFT_PAGE_PAYLOAD as u32 - SIFT_PJDIR_INIT) / SIFT_PJDIR_SUMMARY_BYTES;
pub const SIFT_PJDIR_V2_CAP: u32 =
    (SIFT_PAGE_PAYLOAD as u32 - SIFT_PJDIR_V2_INIT) / SIFT_PJDIR_SUMMARY_BYTES;

pub const SNAPSHOT_MVCC: i32 = 0;
pub const SNAPSHOT_SELF: i32 = 1;
pub const SNAPSHOT_ANY: i32 = 2;
pub const SNAPSHOT_DIRTY: i32 = 4;
pub const SNAPSHOT_NON_VACUUMABLE: i32 = 6;

pub const XID_UNKNOWN: i32 = 0;
pub const XID_COMMITTED: i32 = 1;
pub const XID_OPEN: i32 = 2;
pub const XID_ABORTED: i32 = 3;

pub const VERDICT_KEEPS: i32 = 0;
pub const VERDICT_DELETES: i32 = 1;
pub const VERDICT_UNKNOWN: i32 = 2;

#[inline]
pub const fn is_journal_kind(kind: u16) -> bool {
    kind == SIFT_TOMB_KEYCHG || kind == SIFT_TOMB_KEYADD
}

/// Memory budget and chunk sizing for `tomb_sync_impl`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct TombSyncBudget {
    pub batch_budget: u64,
    pub working: u64,
    pub limit: u64,
    pub chunk: u64,
}

/// Computes sync batch memory budget, spill threshold, and chunk size.
pub const fn compute_sync_budget(
    cache_limit_bytes: u64,
    work_mem_kb: u64,
    maint_kb: u64,
    written: u64,
    maint: bool,
    spill: bool,
) -> TombSyncBudget {
    let mem_kb = if maint && spill {
        maint_kb
    } else {
        work_mem_kb
    };
    let half_mem = mem_kb.saturating_mul(1024) / 2;
    let batch_budget = if cache_limit_bytes < half_mem {
        cache_limit_bytes
    } else {
        half_mem
    };
    let working = batch_budget / SIFT_TOMB_ENTRY_BYTES;
    let limit = if maint || written > working {
        working
    } else {
        cache_limit_bytes / SIFT_TOMB_ENTRY_BYTES
    };
    let chunk = if spill {
        let q = working / 4;
        if q > 1 { q } else { 1 }
    } else {
        u32::MAX as u64
    };
    TombSyncBudget {
        batch_budget,
        working,
        limit,
        chunk,
    }
}

/// Decision for merging a sorted tombstone batch into `ents` vs `recent` and spilling.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct TombMergePlan {
    pub into_main: bool,
    pub flatten_after: bool,
    pub spill_after: bool,
}

/// Plans whether `batch_len` sorted entries go straight to `ents` or into `recent`.
pub const fn plan_tomb_merge(
    nents: u32,
    nrecent: u32,
    batch_len: u32,
    spill: bool,
    limit: u64,
) -> TombMergePlan {
    let into_main = nents == 0 && nrecent == 0 && batch_len > 512;
    let new_nents = if into_main {
        nents.saturating_add(batch_len)
    } else {
        nents
    };
    let new_nrecent = if into_main {
        nrecent
    } else {
        nrecent.saturating_add(batch_len)
    };
    let quarter = new_nents / 4;
    let threshold = if quarter > 512 { quarter } else { 512 };
    let flatten_after = !into_main && new_nrecent > threshold;
    let total = (new_nents as u64) + (new_nrecent as u64);
    let spill_after = spill && total > limit;
    TombMergePlan {
        into_main,
        flatten_after,
        spill_after,
    }
}

/// Computes next growth capacity matching `Max(floor, Max(cap * 2, needed))`.
pub const fn grow_cap(cur_cap: u32, needed: u32, floor: u32) -> u32 {
    let doubled = cur_cap.saturating_mul(2);
    let m = if doubled > needed { doubled } else { needed };
    if m > floor { m } else { floor }
}

/// Scans a freshly read tombstone batch for DVEC stats and HOT update links.
pub fn scan_tomb_batch<T>(
    batch: &[T],
    cur_dv_oldest: u32,
    mut on_hot: impl FnMut(u64, u64),
) -> (u64, u32)
where
    T: TombRec + TombExtra,
{
    let mut dvecs = 0u64;
    let mut dv_oldest = cur_dv_oldest;
    for e in batch {
        if e.tomb_kind() == SIFT_TOMB_DVEC {
            dvecs += 1;
            let xid = e.tomb_xid();
            if xid_is_normal(xid) && (!xid_is_normal(dv_oldest) || xid_precedes(xid, dv_oldest)) {
                dv_oldest = xid;
            }
        } else if e.tomb_kind() == SIFT_TOMB_UPDATE && (e.tomb_flags() & SIFT_TOMB_HOT) != 0 {
            on_hot(e.tomb_succ(), e.tomb_key());
        }
    }
    (dvecs, dv_oldest)
}

/// Additional fields beyond `TombRec` for full tombstone processing.
pub trait TombExtra {
    fn tomb_cid(&self) -> u32;
    fn tomb_succ(&self) -> u64;
    fn tomb_flags(&self) -> u16;
}

/// Checks if `ent` is already present in `existing` (matching `(xid, cid, kind, succ)`).
pub fn tomb_followed_dup<T: TombRec + TombExtra>(existing: &[T], ent: &T) -> bool {
    existing.iter().any(|h| {
        h.tomb_xid() == ent.tomb_xid()
            && h.tomb_cid() == ent.tomb_cid()
            && h.tomb_kind() == ent.tomb_kind()
            && h.tomb_succ() == ent.tomb_succ()
    })
}

/// Classifies MVCC tombstone verdict from host-probed XID status.
pub const fn classify_mvcc_verdict(
    is_current: bool,
    cid: u32,
    curcid: u32,
    in_mvcc_snap: bool,
    clog_committed: bool,
    clog_known: bool,
) -> i32 {
    if is_current {
        if cid < curcid {
            VERDICT_DELETES
        } else {
            VERDICT_KEEPS
        }
    } else if in_mvcc_snap {
        VERDICT_KEEPS
    } else if clog_committed {
        VERDICT_DELETES
    } else if clog_known {
        VERDICT_KEEPS
    } else {
        VERDICT_UNKNOWN
    }
}

/// Sets the offset bit for `key` in `mask`, returning `Err((off, blk))` on invalid heap offset.
#[inline]
pub fn tomb_mask_offset(mask: &mut [u64], key: u64) -> Result<(), (u32, u32)> {
    let off = (key & 0xFFFF) as u32;
    if off == 0 || off > SIFT_MAX_OFFSET {
        return Err((off, (key >> 16) as u32));
    }
    let idx = ((off - 1) / 64) as usize;
    let bit = (off - 1) % 64;
    if idx < mask.len() {
        mask[idx] |= 1u64 << bit;
    }
    Ok(())
}

/// Marks HOT update offsets for entries in `slice[from..]` with `key <= hi`.
pub fn mark_hot_offsets<T: TombRec + TombExtra>(
    slice: &[T],
    from: usize,
    hi: u64,
    mask: &mut [u64],
) -> Result<(), (u32, u32)> {
    for e in slice.iter().skip(from) {
        if e.tomb_key() > hi {
            break;
        }
        if e.tomb_kind() == SIFT_TOMB_UPDATE && (e.tomb_flags() & SIFT_TOMB_HOT) != 0 {
            tomb_mask_offset(mask, e.tomb_key())?;
        }
    }
    Ok(())
}

/// Scans `slice` and marks deleted blocks in `mask` (or returns early when `mask` is `None`).
pub fn mark_deleted_blocks<T: TombRec>(
    slice: &[T],
    first: u32,
    mut mask: Option<&mut [u64]>,
    mut verdict_fn: impl FnMut(&T) -> i32,
) -> bool {
    let mut any = false;
    for e in slice {
        if e.tomb_kind() == SIFT_TOMB_LOCK || verdict_fn(e) == VERDICT_KEEPS {
            continue;
        }
        let Some(ref mut m) = mask else {
            return true;
        };
        any = true;
        let rel_blk = ((e.tomb_key() >> 16) as u32).wrapping_sub(first) as usize;
        let word = rel_blk / 64;
        if word < m.len() {
            m[word] |= 1u64 << (rel_blk % 64);
        }
    }
    any
}

/// Checks if any entry in `slice` deletes a page whose bit is set in `pages`.
pub fn has_deleted_in<T: TombRec>(
    slice: &[T],
    first: u32,
    pages: &[u64],
    mut verdict_fn: impl FnMut(&T) -> i32,
) -> bool {
    for e in slice {
        if e.tomb_kind() == SIFT_TOMB_LOCK {
            continue;
        }
        let b = ((e.tomb_key() >> 16) as u32).wrapping_sub(first) as usize;
        let word = b / 64;
        if word < pages.len()
            && ((pages[word] >> (b % 64)) & 1) != 0
            && verdict_fn(e) != VERDICT_KEEPS
        {
            return true;
        }
    }
    false
}

/// Marks deleted offsets in `mask`, returning `Ok(false)` if any entry has `VERDICT_UNKNOWN`.
pub fn mark_deleted_offsets<T: TombRec>(
    slice: &[T],
    mask: &mut [u64],
    mut verdict_fn: impl FnMut(&T) -> i32,
) -> Result<bool, (u32, u32)> {
    for e in slice {
        if e.tomb_kind() == SIFT_TOMB_LOCK {
            continue;
        }
        let v = verdict_fn(e);
        if v == VERDICT_UNKNOWN {
            return Ok(false);
        }
        if v == VERDICT_DELETES {
            tomb_mask_offset(mask, e.tomb_key())?;
        }
    }
    Ok(true)
}

/// Pair journal page summary (56 bytes wire equivalent).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PairJournalSummary {
    pub block: u32,
    pub next: u32,
    pub min_xid: u32,
    pub max_xid: u32,
    pub nent: u16,
    pub jcount: u16,
    pub flags: u32,
    pub tag_bits: [u64; 4],
}

/// Computes a `PairJournalSummary` over a page's tombstone entries.
pub fn build_journal_summary<T: TombRec + TombExtra>(
    block: u32,
    next: u32,
    entries: &[T],
) -> PairJournalSummary {
    let mut s = PairJournalSummary {
        block,
        next,
        nent: entries.len() as u16,
        ..PairJournalSummary::default()
    };
    for entry in entries {
        if !is_journal_kind(entry.tomb_kind()) {
            continue;
        }
        s.jcount = s.jcount.saturating_add(1);
        let xid = entry.tomb_xid();
        if xid_is_normal(xid) {
            if !xid_is_normal(s.min_xid) {
                s.min_xid = xid;
                s.max_xid = xid;
            } else {
                if xid_precedes(xid, s.min_xid) {
                    s.min_xid = xid;
                }
                if xid_follows(xid, s.max_xid) {
                    s.max_xid = xid;
                }
                if s.max_xid.wrapping_sub(s.min_xid) >= (1u32 << 30) {
                    s.flags |= SIFT_PJ_SUM_WIDE_XID;
                }
            }
        } else {
            s.flags |= SIFT_PJ_SUM_WIDE_XID;
        }
        let tag = (entry.tomb_flags() >> SIFT_TOMB_TAG_SHIFT) & SIFT_TOMB_TAG_MAX;
        if tag == 0 {
            s.flags |= SIFT_PJ_SUM_UNTAGGED;
            s.tag_bits = [u64::MAX; 4];
        } else if (s.flags & SIFT_PJ_SUM_UNTAGGED) == 0 {
            let b = usize::from(tag & 255);
            s.tag_bits[b >> 6] |= 1u64 << (b & 63);
        }
    }
    s
}

/// Evaluates pair-journal page pruning predicate on `sum`.
pub fn should_skip_journal_page(
    xmin: u32,
    has_tags: bool,
    tag_bits: Option<&[u64; 4]>,
    s: &PairJournalSummary,
) -> bool {
    if s.jcount == 0 {
        return true;
    }
    if has_tags
        && (s.flags & SIFT_PJ_SUM_UNTAGGED) == 0
        && let Some(wt) = tag_bits
    {
        let overlap = (wt[0] & s.tag_bits[0])
            | (wt[1] & s.tag_bits[1])
            | (wt[2] & s.tag_bits[2])
            | (wt[3] & s.tag_bits[3]);
        if overlap == 0 {
            return true;
        }
    }
    (s.flags & SIFT_PJ_SUM_WIDE_XID) == 0
        && xid_is_normal(xmin)
        && xid_is_normal(s.min_xid)
        && xid_is_normal(s.max_xid)
        && s.max_xid.wrapping_sub(s.min_xid) < (1u32 << 30)
        && xid_precedes(s.min_xid, xmin)
        && xid_precedes(s.max_xid, xmin)
}

/// Compares two tombstone completeness channel records.
pub const fn tomb_chan_same(
    old_flags: u32,
    old_base: u32,
    old_witness: [u32; 2],
    new_flags: u32,
    new_base: u32,
    new_witness: [u32; 2],
) -> bool {
    old_flags == new_flags
        && old_witness[0] == new_witness[0]
        && old_witness[1] == new_witness[1]
        && (old_base == new_base || new_base == FROZEN_XID)
}

/// Validation result for a pair-journal directory page header.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PjdirError {
    Damaged,
    BadChecksum,
}

/// Validates pair-journal directory page header fields; returns `Ok(is_v2)`.
pub const fn validate_pjdir_header(
    used: u32,
    head_flags: u16,
    magic: u32,
    version: u16,
    nrecs: u16,
    v2_crc_ok: bool,
) -> Result<bool, PjdirError> {
    if used < SIFT_PJDIR_INIT || (head_flags & SIFT_WBUFPAGE_PJDIR) == 0 {
        return Err(PjdirError::Damaged);
    }
    let v2 = if magic == SIFT_PJDIR_V2_MAGIC && version == SIFT_PJDIR_V2_VERSION {
        true
    } else if magic == SIFT_PJDIR_MAGIC && version == SIFT_PJDIR_VERSION {
        false
    } else {
        return Err(PjdirError::Damaged);
    };
    let isz = if v2 {
        SIFT_PJDIR_V2_INIT
    } else {
        SIFT_PJDIR_INIT
    };
    let cap = if v2 {
        SIFT_PJDIR_V2_CAP
    } else {
        SIFT_PJDIR_CAP
    };
    if used < isz || (nrecs as u32) > cap || used < isz + (nrecs as u32) * SIFT_PJDIR_SUMMARY_BYTES
    {
        return Err(PjdirError::Damaged);
    }
    if v2 && !v2_crc_ok {
        return Err(PjdirError::BadChecksum);
    }
    Ok(v2)
}

/// Binary min-heap operations over run indices ordered by `(head_key(run), run)`.
pub fn run_heap_sift_down(heap: &mut [u32], mut idx: usize, mut key_of: impl FnMut(u32) -> u64) {
    let n = heap.len();
    loop {
        let left = 2 * idx + 1;
        if left >= n {
            break;
        }
        let right = left + 1;
        let mut best = left;
        if right < n {
            let kl = key_of(heap[left]);
            let kr = key_of(heap[right]);
            if kr < kl || (kr == kl && heap[right] < heap[left]) {
                best = right;
            }
        }
        let ki = key_of(heap[idx]);
        let kb = key_of(heap[best]);
        if kb < ki || (kb == ki && heap[best] < heap[idx]) {
            heap.swap(idx, best);
            idx = best;
        } else {
            break;
        }
    }
}

/// Heapifies `heap` in place using `run_heap_sift_down`.
pub fn run_heap_build(heap: &mut [u32], mut key_of: impl FnMut(u32) -> u64) {
    let n = heap.len();
    if n <= 1 {
        return;
    }
    for i in (0..(n / 2)).rev() {
        run_heap_sift_down(heap, i, &mut key_of);
    }
}

/// Checks if a write-buffer data page is an open tail of `want_gen`.
pub const fn lane_is_open_tail(
    page_is_new: bool,
    ptype: u16,
    pgen: u64,
    want_gen: u64,
    flags: u16,
) -> bool {
    !page_is_new
        && ptype == SIFT_PT_WBUFDATA
        && pgen == want_gen
        && (flags & SIFT_WBUFPAGE_SEALED) == 0
}

/// Checks whether `seal_open` should seal the active write buffer segment.
pub const fn lane_should_seal(
    rotate: bool,
    force: bool,
    npages: u32,
    limit: u32,
    has_records: bool,
) -> bool {
    rotate || ((force || npages >= limit) && has_records)
}

/// Checks whether a chain walk exceeded the safe cycle bound (`steps > 1024 && steps > nblocks`).
pub const fn chain_step_is_cycle(steps: u32, nblocks: u32, floor: u32) -> bool {
    steps > floor && steps > nblocks
}

pub const SIFT_PAGE_DATA_OFF: usize = 24;
pub const SEGHDR_LIVE_FIRST_OFF: usize = 44;
pub const SEGHDR_LIVE_NPAGES_OFF: usize = 48;
pub const SEGHDR_NEXTENTS_OFF: usize = 128;
pub const SEGHDR_EXTENTS_OFF: usize = 132;
pub const PAGE_PD_LOWER_OFF: usize = 12;

#[inline]
fn read_u16_ne(buf: &[u8], off: usize) -> u16 {
    u16::from_ne_bytes([buf[off], buf[off + 1]])
}

#[inline]
fn write_u16_ne(buf: &mut [u8], off: usize, val: u16) {
    buf[off..off + 2].copy_from_slice(&val.to_ne_bytes());
}

#[inline]
fn read_u32_ne(buf: &[u8], off: usize) -> u32 {
    u32::from_ne_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

#[inline]
fn write_u32_ne(buf: &mut [u8], off: usize, val: u32) {
    buf[off..off + 4].copy_from_slice(&val.to_ne_bytes());
}

/// Decoded `SiftSegHeaderData` header summary from an 8 KiB page buffer.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SegHdrInfo {
    pub nextents: u32,
    pub live_first: u32,
    pub live_npages: u32,
    pub used: u32,
    pub ext_off: u32,
}

/// Reads `SiftSegHeaderData` metadata and extents from an 8 KiB page buffer.
pub fn seghdr_read_info(page: &[u8; 8192], extents_out: &mut [(u32, u32)]) -> SegHdrInfo {
    let base = SIFT_PAGE_DATA_OFF;
    let nextents = read_u32_ne(page, base + SEGHDR_NEXTENTS_OFF);
    let live_first = read_u32_ne(page, base + SEGHDR_LIVE_FIRST_OFF);
    let live_npages = read_u32_ne(page, base + SEGHDR_LIVE_NPAGES_OFF);
    let pd_lower = read_u16_ne(page, PAGE_PD_LOWER_OFF) as u32;
    let used = pd_lower.saturating_sub(SIFT_PAGE_DATA_OFF as u32);
    let max_ext = extents_out.len();
    if (nextents as usize) <= max_ext {
        for (i, dst) in extents_out.iter_mut().take(nextents as usize).enumerate() {
            let off = base + SEGHDR_EXTENTS_OFF + i * 8;
            dst.0 = read_u32_ne(page, off);
            dst.1 = read_u32_ne(page, off + 4);
        }
    }
    SegHdrInfo {
        nextents,
        live_first,
        live_npages,
        used,
        ext_off: SEGHDR_EXTENTS_OFF as u32,
    }
}

/// Rewrites `SiftSegHeaderData` extents (preserving optional mirror tail) in an 8 KiB page buffer.
pub fn seghdr_rewrite_extents(
    page: &mut [u8; 8192],
    new_ext: &[(u32, u32)],
    set_live: bool,
    new_live_first: u32,
) {
    let base = SIFT_PAGE_DATA_OFF;
    let old_nextents = read_u32_ne(page, base + SEGHDR_NEXTENTS_OFF) as usize;
    let pd_lower = read_u16_ne(page, PAGE_PD_LOWER_OFF) as usize;
    let old_used = pd_lower.saturating_sub(base);
    let old_ext_end = SEGHDR_EXTENTS_OFF + old_nextents * 8;
    let mut tail_len = old_used.saturating_sub(old_ext_end);
    if set_live {
        write_u32_ne(page, base + SEGHDR_LIVE_FIRST_OFF, new_live_first);
    }
    let nlist = new_ext.len();
    if SEGHDR_EXTENTS_OFF + nlist * 8 + tail_len > SIFT_PAGE_PAYLOAD {
        tail_len = 0;
    }
    let mut tail = Vec::new();
    if tail_len > 0 {
        let src = base + old_ext_end;
        tail.extend_from_slice(&page[src..src + tail_len]);
    }
    write_u32_ne(page, base + SEGHDR_NEXTENTS_OFF, nlist as u32);
    for (i, &(start, nblocks)) in new_ext.iter().enumerate() {
        let off = base + SEGHDR_EXTENTS_OFF + i * 8;
        write_u32_ne(page, off, start);
        write_u32_ne(page, off + 4, nblocks);
    }
    if tail_len > 0 {
        let dst = base + SEGHDR_EXTENTS_OFF + nlist * 8;
        page[dst..dst + tail_len].copy_from_slice(&tail);
    }
    let new_used = SEGHDR_EXTENTS_OFF + nlist * 8 + tail_len;
    write_u16_ne(page, PAGE_PD_LOWER_OFF, (base + new_used) as u16);
}
