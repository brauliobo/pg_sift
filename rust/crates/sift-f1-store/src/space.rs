#![forbid(unsafe_code)]

//! Format 1 space reclamation, tail truncation (P7 / P7a), online shrink solver,
//! block relocation, and extent map inspection (`dir_substrate`).
//!
//! Mirrors `src/core/f1/space/{space.c,move.c}`, `src/core/f1/relocate.c`, and
//! `src/core/f1/inspect.c`.

use sift_abi::SIFT_RS_BLCKSZ;
use sift_host::{
    BlockNo, ExtentRange, Host, MAX_GENERIC_XLOG_PAGES, RelHandle, SiftError, SiftPageValidator,
    XlogGuard,
};

use crate::freelist::{FreelistAllocator, walk_freelist};
use crate::store::{DirSnapshot, read_dir, read_seghdr};
use crate::wire::{SIFT_DIRECTORY_BLKNO, SIFT_METAPAGE_BLKNO, SiftFreeExtent, SiftSegKind};

/// Default VACUUM truncation thresholds (`src/core/f1/space/space.c`).
pub const TRUNCATE_MIN_BLOCKS: u32 = 1000;
pub const TRUNCATE_FRACTION: u32 = 16;

/// Returns whether reclaiming `blocks` from a relation of `nblocks` is worthwhile.
#[inline]
pub const fn space_worth(blocks: u64, nblocks: u32) -> bool {
    blocks >= TRUNCATE_MIN_BLOCKS as u64
        || blocks.saturating_mul(TRUNCATE_FRACTION as u64) >= nblocks as u64
}

/// Relocation map mapping `old[i]` extents to `fresh[i]` extents (`SiftRelocMap`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RelocMap {
    old: Vec<ExtentRange>,
    fresh: Vec<ExtentRange>,
    /// Indices into `old`/`fresh` sorted by `old[i].start`.
    by_start: Vec<usize>,
}

impl RelocMap {
    pub fn new(old: Vec<ExtentRange>, fresh: Vec<ExtentRange>) -> Result<Self, SiftError> {
        if old.len() != fresh.len() {
            return Err(SiftError::InvalidParam {
                msg: "RelocMap old and fresh extent lists must have equal length".to_owned(),
            });
        }
        for (o, f) in old.iter().zip(fresh.iter()) {
            if o.nblocks != f.nblocks {
                return Err(SiftError::InvalidParam {
                    msg: "RelocMap extent lengths must match pairwise".to_owned(),
                });
            }
        }
        let mut by_start: Vec<usize> = (0..old.len()).collect();
        by_start.sort_by_key(|&i| old[i].start);
        Ok(Self {
            old,
            fresh,
            by_start,
        })
    }

    /// Maps `blk` from its old extent to its relocated destination block (or returns `blk` unchanged).
    pub fn relocate_block(&self, blk: BlockNo) -> BlockNo {
        if !blk.is_valid() || self.by_start.is_empty() {
            return blk;
        }
        let pos = self.by_start.partition_point(|&i| self.old[i].start <= blk);
        if pos == 0 {
            return blk;
        }
        let idx = self.by_start[pos - 1];
        if self.old[idx].contains(blk) {
            let off = blk.as_u32() - self.old[idx].start.as_u32();
            BlockNo::new(self.fresh[idx].start.as_u32() + off)
        } else {
            blk
        }
    }
}

/// Immutable snapshot of segment extents, chain blocks, and reusable free runs
/// used to bisect the target `keep` boundary for online shrink (`SiftShrinkLayout`).
#[derive(Clone, Debug, Default)]
pub struct ShrinkLayout {
    pub high_water: u32,
    pub seg_extents: Vec<ExtentRange>,
    pub chain_blocks: Vec<BlockNo>,
    pub reusable_free: Vec<ExtentRange>,
}

impl ShrinkLayout {
    pub fn build<H: Host>(
        host: &H,
        rel: RelHandle,
        snap: &DirSnapshot,
        horizon_xid: u64,
        space_exclusive: bool,
    ) -> Result<Self, SiftError> {
        let mut seg_extents = Vec::new();
        for seg in &snap.segs {
            if seg.seg_kind() == Some(SiftSegKind::Immutable) {
                seg_extents.push(ExtentRange::single(BlockNo::new(seg.header_blk))?);
                let hdr = read_seghdr(host, rel, seg)?;
                seg_extents.extend_from_slice(&hdr.extents);
                if hdr.live_npages > 0 {
                    seg_extents.push(ExtentRange::new(
                        BlockNo::new(hdr.live_first),
                        hdr.live_npages,
                    )?);
                }
            }
        }
        let chain_blocks = snap
            .chain
            .as_ref()
            .map(|c| c.blocks.clone())
            .unwrap_or_default();
        let (_, free_records) = walk_freelist(host, rel, &snap.meta)?;
        let mut reusable_free = Vec::new();
        for e in free_records {
            if space_exclusive || e.is_reusable(horizon_xid) {
                reusable_free.push(ExtentRange::new(BlockNo::new(e.start), e.nblocks)?);
            }
        }
        reusable_free.sort_by_key(|e| e.start);
        Ok(Self {
            high_water: snap.meta.high_water,
            seg_extents,
            chain_blocks,
            reusable_free,
        })
    }

    /// Number of segment and dirchain blocks lying at or above `keep`.
    pub fn shrink_above(&self, keep: BlockNo) -> u64 {
        let k = keep.as_u32();
        let mut total = 0u64;
        for ext in &self.seg_extents {
            if ext.end_raw() > k {
                let lo = ext.start.as_u32().max(k);
                total += u64::from(ext.end_raw() - lo);
            }
        }
        for &b in &self.chain_blocks {
            if b.as_u32() >= k {
                total += 1;
            }
        }
        total
    }

    /// Checks whether every extent/chain block at or above `keep` (plus `chain_spare`
    /// extra pages if any chain page moves) fits into reusable free space below `keep`.
    pub fn shrink_fits(&self, keep: BlockNo, chain_spare: u32) -> bool {
        let k = keep.as_u32();
        let mut avail: u64 = 0;
        for ext in &self.reusable_free {
            if ext.start.as_u32() < k {
                let hi = ext.end_raw().min(k);
                avail += u64::from(hi - ext.start.as_u32());
            }
        }
        let chain_moving = self.chain_blocks.iter().any(|b| b.as_u32() >= k);
        let need = self.shrink_above(keep)
            + if chain_moving {
                u64::from(chain_spare)
            } else {
                0
            };
        need <= avail
    }

    /// Bisects the smallest `keep` boundary in `[2, high_water]` where [`Self::shrink_fits`] holds.
    pub fn best_keep(&self, chain_spare: u32) -> BlockNo {
        let mut lo = 2u32;
        let mut hi = self.high_water;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.shrink_fits(BlockNo::new(mid), chain_spare) {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        BlockNo::new(lo)
    }
}

/// Copies a slice of `old` extents into reusable free blocks below `limit` (within `budget`
/// pages), WAL-logging every destination page via `XlogGuard`. Returns `(fresh_extents, copied_pages)`.
pub fn relocate_extents<H: Host>(
    host: &H,
    rel: RelHandle,
    old: &[ExtentRange],
    alloc: &mut FreelistAllocator,
    limit: u32,
    budget: u64,
    horizon_xid: u64,
) -> Result<Option<(Vec<ExtentRange>, u64)>, SiftError> {
    let total_pages: u64 = old.iter().map(|e| u64::from(e.nblocks)).sum();
    if total_pages == 0 || total_pages > budget {
        return Ok(None);
    }
    let mut fresh = Vec::with_capacity(old.len());
    let mut scratch = alloc.clone();
    for ext in old {
        let Some(dst) = scratch.take_below(ext.nblocks, ext.nblocks, limit, horizon_xid) else {
            return Ok(None);
        };
        fresh.push(dst);
    }
    // Copy page-by-page in batches of MAX_GENERIC_XLOG_PAGES.
    let mut pairs: Vec<(BlockNo, BlockNo)> = Vec::with_capacity(total_pages as usize);
    for (src_ext, dst_ext) in old.iter().zip(fresh.iter()) {
        for (s, d) in src_ext.blocks().zip(dst_ext.blocks()) {
            pairs.push((s, d));
        }
    }
    let mut buf = [0u8; SIFT_RS_BLCKSZ];
    for batch in pairs.chunks(MAX_GENERIC_XLOG_PAGES) {
        let mut tx = XlogGuard::start(host, rel)?;
        for &(src, dst) in batch {
            host.read_page(rel, src.as_u32(), &mut buf)?;
            let _slot = tx.register_full_page(dst, &buf)?;
        }
        let _proof = tx.commit(&SiftPageValidator)?;
    }
    *alloc = scratch;
    Ok(Some((fresh, total_pages)))
}

/// Computes the P7 (offline exclusive) or P7a (online horizon-gated) tail
/// truncation plan: remaining freelist records, new `high_water`, and blocks cut.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TruncatePlan {
    pub new_hwm: u32,
    pub cut_blocks: u32,
    pub kept_records: Vec<SiftFreeExtent>,
    pub dropped_fl_pages: Vec<BlockNo>,
}

pub fn plan_tail_truncate(
    hwm: u32,
    records: &[SiftFreeExtent],
    fl_pages: &[BlockNo],
    horizon_xid: u64,
    space_exclusive: bool,
) -> TruncatePlan {
    let mut alloc = FreelistAllocator::new(records.to_vec());
    alloc.space_exclusive = space_exclusive;
    let (new_hwm, cut_blocks) = alloc.tail_truncatable(hwm, fl_pages, horizon_xid);
    let kept_records = records
        .iter()
        .filter_map(|&e| {
            if e.start >= new_hwm {
                None
            } else if e.end() > new_hwm {
                Some(SiftFreeExtent {
                    start: e.start,
                    nblocks: new_hwm - e.start,
                    safexid: e.safexid,
                })
            } else {
                Some(e)
            }
        })
        .collect();
    let dropped_fl_pages = fl_pages
        .iter()
        .copied()
        .filter(|b| b.as_u32() >= new_hwm)
        .collect();
    TruncatePlan {
        new_hwm,
        cut_blocks,
        kept_records,
        dropped_fl_pages,
    }
}

/// Diagnostic extent map entry (`sift_store_extent_map`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExtentMapEntry {
    pub what: &'static str,
    pub generation: u64,
    pub start: BlockNo,
    pub nblocks: u64,
    pub pending: bool,
}

/// Walks metapage, directory, chain pages, segments, and freelist to produce an
/// ordered diagnostic extent map (`src/core/f1/inspect.c`).
pub fn store_extent_map<H: Host>(
    host: &H,
    rel: RelHandle,
    horizon_xid: u64,
) -> Result<Vec<ExtentMapEntry>, SiftError> {
    let snap = read_dir(host, rel, None)?;
    let mut out = vec![ExtentMapEntry {
        what: "metapage and directory",
        generation: 0,
        start: BlockNo::new(SIFT_METAPAGE_BLKNO),
        nblocks: u64::from(SIFT_DIRECTORY_BLKNO + 1),
        pending: false,
    }];
    if let Some(chain) = &snap.chain {
        for &b in &chain.blocks {
            out.push(ExtentMapEntry {
                what: "directory chain page",
                generation: u64::from(snap.version),
                start: b,
                nblocks: 1,
                pending: false,
            });
        }
    }
    for seg in &snap.segs {
        match seg.seg_kind() {
            Some(SiftSegKind::Immutable) => {
                out.push(ExtentMapEntry {
                    what: "segment header",
                    generation: seg.generation,
                    start: BlockNo::new(seg.header_blk),
                    nblocks: 1,
                    pending: false,
                });
                let hdr = read_seghdr(host, rel, seg)?;
                for ext in &hdr.extents {
                    out.push(ExtentMapEntry {
                        what: "segment extent",
                        generation: seg.generation,
                        start: ext.start,
                        nblocks: u64::from(ext.nblocks),
                        pending: false,
                    });
                }
                if hdr.live_npages > 0 {
                    out.push(ExtentMapEntry {
                        what: "liveness run",
                        generation: seg.generation,
                        start: BlockNo::new(hdr.live_first),
                        nblocks: u64::from(hdr.live_npages),
                        pending: false,
                    });
                }
            }
            Some(SiftSegKind::WbufOpen | SiftSegKind::WbufSealed | SiftSegKind::Tomb) => {
                out.push(ExtentMapEntry {
                    what: "write buffer header",
                    generation: seg.generation,
                    start: BlockNo::new(seg.header_blk),
                    nblocks: 1,
                    pending: false,
                });
                crate::store::walk_wbuf_lane_blocks(host, rel, seg, |blk| {
                    out.push(ExtentMapEntry {
                        what: "write buffer page",
                        generation: seg.generation,
                        start: BlockNo::new(blk),
                        nblocks: 1,
                        pending: false,
                    });
                    Ok(())
                })?;
            }
            Some(SiftSegKind::ValRun) => {
                out.push(ExtentMapEntry {
                    what: "valrun header",
                    generation: seg.generation,
                    start: BlockNo::new(seg.header_blk),
                    nblocks: 1,
                    pending: false,
                });
            }
            None => {}
        }
    }
    let (fl_pages, fl_records) = walk_freelist(host, rel, &snap.meta)?;
    for b in fl_pages {
        out.push(ExtentMapEntry {
            what: "free list page",
            generation: 0,
            start: b,
            nblocks: 1,
            pending: false,
        });
    }
    for e in fl_records {
        out.push(ExtentMapEntry {
            what: "free extent",
            generation: 0,
            start: BlockNo::new(e.start),
            nblocks: u64::from(e.nblocks),
            pending: !e.is_reusable(horizon_xid),
        });
    }
    Ok(out)
}
