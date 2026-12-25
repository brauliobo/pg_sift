#![forbid(unsafe_code)]

//! Format 1 extent freelist & safexid-gated first-fit allocator (`dir_substrate`).
//!
//! Mirrors `src/core/f1/freelist/{freelist.c,alloc.c}`:
//! - Chained `SIFT_PT_FREELIST` pages rooted at `SiftMetaPage.freelist_head`.
//! - P3/P4 safexid-gated reuse (`safexid == 0 || safexid <= horizon_xid`).
//! - Recycling & adjacent extent coalescing.
//! - `FreeProfile` prefix-sum bisection for O(log N) free-below queries.

use sift_abi::SIFT_RS_BLCKSZ;
use sift_host::{
    BlockNo, ExtentRange, Host, RelHandle, SiftError, SiftPageValidator, XlogGuard, init_sift_page,
    set_page_used,
};

use crate::wire::{
    SIFT_FIRST_DATA_BLKNO, SIFT_FREE_EXTENT_SIZE, SIFT_FREELIST_CAP, SIFT_FREELIST_HDR_SIZE,
    SiftFreeExtent, SiftMetaPage, SiftPageType, WireCursor, check_f1_page, corrupt_index,
    page_data_mut, page_payload,
};

/// Decoded contents of one `SIFT_PT_FREELIST` page.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FreeListPage {
    pub next: u32,
    pub extents: Vec<SiftFreeExtent>,
}

impl FreeListPage {
    pub fn empty() -> Self {
        Self {
            next: BlockNo::INVALID.as_u32(),
            extents: Vec::new(),
        }
    }

    pub fn encode(&self) -> Result<Vec<u8>, SiftError> {
        if self.extents.len() > SIFT_FREELIST_CAP {
            return Err(SiftError::limit(
                format!(
                    "freelist page holds {} records (max {SIFT_FREELIST_CAP})",
                    self.extents.len()
                ),
                "Split free extents across multiple freelist pages.",
            ));
        }
        let mut out =
            Vec::with_capacity(SIFT_FREELIST_HDR_SIZE + self.extents.len() * SIFT_FREE_EXTENT_SIZE);
        out.extend_from_slice(&self.next.to_le_bytes());
        out.extend_from_slice(&(self.extents.len() as u32).to_le_bytes());
        for ext in &self.extents {
            ext.encode(&mut out);
        }
        Ok(out)
    }

    pub fn decode(bytes: &[u8], hwm: u32) -> Result<Self, SiftError> {
        if bytes.len() < SIFT_FREELIST_HDR_SIZE {
            return Err(corrupt_index("freelist page payload truncated"));
        }
        let mut c = WireCursor::new(bytes);
        let next = c.read_u32()?;
        let n = c.read_u32()? as usize;
        let expected = SIFT_FREELIST_HDR_SIZE + n * SIFT_FREE_EXTENT_SIZE;
        if n > SIFT_FREELIST_CAP || bytes.len() != expected {
            return Err(corrupt_index(format!(
                "freelist page holds {n} records in {} bytes (expected {expected})",
                bytes.len()
            )));
        }
        let mut extents = Vec::with_capacity(n);
        for _ in 0..n {
            let ext = SiftFreeExtent::decode(&mut c)?;
            if ext.nblocks == 0
                || ext.start < SIFT_FIRST_DATA_BLKNO
                || u64::from(ext.start) + u64::from(ext.nblocks) > u64::from(hwm)
            {
                return Err(corrupt_index(format!(
                    "freelist record {}+{} lies outside [2, {hwm})",
                    ext.start, ext.nblocks
                )));
            }
            extents.push(ext);
        }
        Ok(Self { next, extents })
    }

    pub fn write_to_page(&self, page: &mut [u8; SIFT_RS_BLCKSZ]) -> Result<(), SiftError> {
        let bytes = self.encode()?;
        init_sift_page(page, SiftPageType::FreeList as u16, 0, 0, 0);
        page_data_mut(page)[..bytes.len()].copy_from_slice(&bytes);
        set_page_used(page, bytes.len() as u16)
    }
}

/// Summary statistics over a freelist chain (`SiftFreeStats`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct FreeStats {
    pub pages: u64,
    pub records: u64,
    pub blocks: u64,
    pub reusable: u64,
    pub largest: u64,
}

/// Prefix-sum profile of reusable runs (`SiftFreeProfile`) for O(log N) bisection.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FreeProfile {
    pub min_run: u32,
    pub starts: Vec<u32>,
    pub ends: Vec<u32>,
    pub before: Vec<u64>,
}

impl FreeProfile {
    pub fn build(records: &[SiftFreeExtent], min_run: u32, horizon_xid: u64) -> Self {
        let mut usable: Vec<SiftFreeExtent> = records
            .iter()
            .copied()
            .filter(|e| e.nblocks >= min_run && e.is_reusable(horizon_xid))
            .collect();
        usable.sort_by_key(|e| e.start);

        let mut starts = Vec::with_capacity(usable.len());
        let mut ends = Vec::with_capacity(usable.len());
        let mut before = Vec::with_capacity(usable.len() + 1);
        let mut acc = 0u64;
        before.push(0);
        for e in usable {
            starts.push(e.start);
            ends.push(e.end());
            acc += u64::from(e.nblocks);
            before.push(acc);
        }
        Self {
            min_run,
            starts,
            ends,
            before,
        }
    }

    /// Reusable blocks in runs of at least `min_run` lying below `limit`.
    pub fn free_below(&self, limit: u32) -> u64 {
        let idx = self.starts.partition_point(|&s| s < limit);
        if idx == 0 {
            return 0;
        }
        let mut total = self.before[idx];
        let last = idx - 1;
        if self.ends[last] > limit {
            let cut = self.ends[last] - limit;
            let kept = limit - self.starts[last];
            if kept < self.min_run {
                total -= u64::from(self.ends[last] - self.starts[last]);
            } else {
                total -= u64::from(cut);
            }
        }
        total
    }
}

/// Walks the `SIFT_PT_FREELIST` chain from `meta.freelist_head`, validating
/// every page and detecting cycles or out-of-range links.
pub fn walk_freelist<H: Host>(
    host: &H,
    rel: RelHandle,
    meta: &SiftMetaPage,
) -> Result<(Vec<BlockNo>, Vec<SiftFreeExtent>), SiftError> {
    let mut page_blocks = Vec::new();
    let mut records = Vec::new();
    let mut blk = meta.freelist_head;
    let mut hops = 0u32;
    let mut raw = [0u8; SIFT_RS_BLCKSZ];

    while blk != BlockNo::INVALID.as_u32() {
        if blk < SIFT_FIRST_DATA_BLKNO || blk >= meta.high_water || hops >= meta.high_water {
            return Err(corrupt_index(format!(
                "freelist chain reaches invalid block {blk} after {hops} hops (hwm={})",
                meta.high_water
            )));
        }
        host.read_page(rel, blk, &mut raw)?;
        let _ = check_f1_page(BlockNo::new(blk), &raw, SiftPageType::FreeList, 0)?;
        let fl = FreeListPage::decode(page_payload(&raw)?, meta.high_water)?;
        page_blocks.push(BlockNo::new(blk));
        records.extend_from_slice(&fl.extents);
        blk = fl.next;
        hops += 1;
    }
    Ok((page_blocks, records))
}

/// Computes [`FreeStats`] over the freelist chain for `horizon_xid`.
pub fn freelist_stats(
    pages: usize,
    records: &[SiftFreeExtent],
    horizon_xid: u64,
    space_exclusive: bool,
) -> FreeStats {
    let mut st = FreeStats {
        pages: pages as u64,
        ..FreeStats::default()
    };
    for &e in records {
        st.records += 1;
        st.blocks += u64::from(e.nblocks);
        st.largest = st.largest.max(u64::from(e.nblocks));
        if space_exclusive || e.is_reusable(horizon_xid) {
            st.reusable += u64::from(e.nblocks);
        }
    }
    st
}

/// Counts reusable free blocks below `limit` in runs of at least `min_run`.
pub fn free_below(
    records: &[SiftFreeExtent],
    limit: u32,
    min_run: u32,
    horizon_xid: u64,
    space_exclusive: bool,
) -> u64 {
    let mut total = 0u64;
    for &e in records {
        if e.start >= limit || e.nblocks < min_run {
            continue;
        }
        if !space_exclusive && !e.is_reusable(horizon_xid) {
            continue;
        }
        let below = e.nblocks.min(limit - e.start);
        if below >= min_run {
            total += u64::from(below);
        }
    }
    total
}

/// Clears `safexid` on every record past `horizon_xid` and coalesces adjacent
/// reusable records (`sift_recycle`). Returns the count of records made reusable.
pub fn recycle_and_coalesce(records: &mut Vec<SiftFreeExtent>, horizon_xid: u64) -> usize {
    let mut recycled = 0usize;
    for e in records.iter_mut() {
        if e.safexid != 0 && e.safexid <= horizon_xid {
            e.safexid = 0;
            recycled += 1;
        }
    }
    records.sort_by_key(|e| (e.start, e.safexid));
    let mut out: Vec<SiftFreeExtent> = Vec::with_capacity(records.len());
    for e in records.drain(..) {
        if e.nblocks == 0 {
            continue;
        }
        if let Some(prev) = out.last_mut()
            && prev.safexid == 0
            && e.safexid == 0
            && prev.end() == e.start
        {
            prev.nblocks += e.nblocks;
            continue;
        }
        out.push(e);
    }
    *records = out;
    recycled
}

/// Validates that no two free extents overlap and none lie outside `[2, hwm)`.
pub fn verify_freelist_extents(records: &[SiftFreeExtent], hwm: u32) -> Result<(), SiftError> {
    let mut sorted = records.to_vec();
    sorted.sort_by_key(|e| e.start);
    let mut prev_end = SIFT_FIRST_DATA_BLKNO;
    for e in sorted {
        if e.nblocks == 0 || e.start < SIFT_FIRST_DATA_BLKNO || e.end() > hwm {
            return Err(corrupt_index(format!(
                "freelist extent {}+{} out of bounds [2, {hwm})",
                e.start, e.nblocks
            )));
        }
        if e.start < prev_end {
            return Err(corrupt_index(format!(
                "overlapping freelist extents around block {}",
                e.start
            )));
        }
        prev_end = e.end();
    }
    Ok(())
}

/// In-memory freelist allocator matching P3/P4 first-fit semantics.
#[derive(Clone, Debug, Default)]
pub struct FreelistAllocator {
    pub records: Vec<SiftFreeExtent>,
    pub space_exclusive: bool,
}

impl FreelistAllocator {
    pub fn new(records: Vec<SiftFreeExtent>) -> Self {
        Self {
            records,
            space_exclusive: false,
        }
    }

    /// First-fit reusable extent of exact `nblocks` (splitting a larger run).
    /// Returns `None` if no reusable run can satisfy `nblocks`.
    pub fn take_first_fit(&mut self, nblocks: u32, horizon_xid: u64) -> Option<ExtentRange> {
        if nblocks == 0 {
            return None;
        }
        for i in 0..self.records.len() {
            let e = self.records[i];
            if e.nblocks >= nblocks && (self.space_exclusive || e.is_reusable(horizon_xid)) {
                let start = BlockNo::new(e.start);
                if e.nblocks == nblocks {
                    self.records.remove(i);
                } else {
                    self.records[i].start += nblocks;
                    self.records[i].nblocks -= nblocks;
                }
                return ExtentRange::new(start, nblocks).ok();
            }
        }
        None
    }

    /// Lowest reusable run below `limit` of length `min_run..=want` (`sift_wt_reserve_below`).
    pub fn take_below(
        &mut self,
        want: u32,
        min_run: u32,
        limit: u32,
        horizon_xid: u64,
    ) -> Option<ExtentRange> {
        if want == 0 || min_run == 0 || min_run > want {
            return None;
        }
        let mut best: Option<(usize, u32, u32)> = None;
        for (i, &e) in self.records.iter().enumerate() {
            if e.start >= limit || (!self.space_exclusive && !e.is_reusable(horizon_xid)) {
                continue;
            }
            let avail = e.nblocks.min(limit - e.start);
            if avail < min_run {
                continue;
            }
            let take = avail.min(want);
            match best {
                None => best = Some((i, e.start, take)),
                Some((_, best_start, _)) if e.start < best_start => best = Some((i, e.start, take)),
                _ => {}
            }
        }
        let (idx, start, take) = best?;
        if self.records[idx].nblocks == take {
            self.records.remove(idx);
        } else {
            self.records[idx].start += take;
            self.records[idx].nblocks -= take;
        }
        ExtentRange::new(BlockNo::new(start), take).ok()
    }

    /// Releases an extent with `safexid` (0 if `immediate` or `space_exclusive`).
    pub fn release(&mut self, range: ExtentRange, safexid: u64, immediate: bool) {
        let effective_xid = if immediate || self.space_exclusive {
            0
        } else {
            safexid
        };
        self.records.push(SiftFreeExtent {
            start: range.start.as_u32(),
            nblocks: range.nblocks,
            safexid: effective_xid,
        });
    }

    /// Recycles records past `horizon_xid` and coalesces adjacent reusable extents.
    pub fn recycle(&mut self, horizon_xid: u64) -> usize {
        if self.space_exclusive {
            recycle_and_coalesce(&mut self.records, u64::MAX)
        } else {
            recycle_and_coalesce(&mut self.records, horizon_xid)
        }
    }

    /// Computes how many blocks at the tail `[new_hwm, hwm)` are free & reusable
    /// (including `fl_pages` that sit in the tail) and returns `(new_hwm, cut_blocks)`.
    pub fn tail_truncatable(&self, hwm: u32, fl_pages: &[BlockNo], horizon_xid: u64) -> (u32, u32) {
        let mut runs: Vec<(u32, u32)> = self
            .records
            .iter()
            .filter(|e| self.space_exclusive || e.is_reusable(horizon_xid))
            .map(|e| (e.start, e.end()))
            .collect();
        for &b in fl_pages {
            runs.push((b.as_u32(), b.as_u32() + 1));
        }
        runs.sort_by_key(|&(s, _)| s);
        let mut cursor = hwm;
        for &(s, e) in runs.iter().rev() {
            if e >= cursor && s < cursor {
                cursor = s;
            }
        }
        cursor = cursor.max(SIFT_FIRST_DATA_BLKNO);
        (cursor, hwm.saturating_sub(cursor))
    }
}

/// Persists a freelist chain across `fl_blocks` via `XlogGuard` transactions
/// (each page full-image logged before it becomes reachable, honoring P1).
pub fn write_freelist_chain<H: Host>(
    host: &H,
    rel: RelHandle,
    records: &[SiftFreeExtent],
    fl_blocks: &[BlockNo],
) -> Result<u32, SiftError> {
    let needed_pages = if records.is_empty() {
        0
    } else {
        records.len().div_ceil(SIFT_FREELIST_CAP)
    };
    if fl_blocks.len() < needed_pages {
        return Err(SiftError::InvalidParam {
            msg: format!(
                "need {needed_pages} freelist blocks, only {} supplied",
                fl_blocks.len()
            ),
        });
    }
    if needed_pages == 0 {
        return Ok(BlockNo::INVALID.as_u32());
    }
    // Write in batches of up to 4 pages per XlogGuard (MAX_GENERIC_XLOG_PAGES).
    let mut i = 0usize;
    while i < needed_pages {
        let end = (i + sift_host::MAX_GENERIC_XLOG_PAGES).min(needed_pages);
        let mut tx = XlogGuard::start(host, rel)?;
        for idx in i..end {
            let chunk_start = idx * SIFT_FREELIST_CAP;
            let chunk_end = (chunk_start + SIFT_FREELIST_CAP).min(records.len());
            let next = if idx + 1 < needed_pages {
                fl_blocks[idx + 1].as_u32()
            } else {
                BlockNo::INVALID.as_u32()
            };
            let fl = FreeListPage {
                next,
                extents: records[chunk_start..chunk_end].to_vec(),
            };
            let slot = tx.register_full(fl_blocks[idx])?;
            fl.write_to_page(tx.page_mut(slot))?;
        }
        let _proof = tx.commit(&SiftPageValidator)?;
        i = end;
    }
    Ok(fl_blocks[0].as_u32())
}
