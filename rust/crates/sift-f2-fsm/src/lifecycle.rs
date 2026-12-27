//! Lifecycle hook abstraction (`BlockLifecycleHooks`) and `FsmStats`.
//!
//! Provides zero-overhead `NoopLifecycle` for production `Host`s and O(1)
//! `ShadowDiskLifecycle` driving `sift_host::ShadowDisk` invariants.

use sift_host::{
    AllocatedExtent, BlockNo, BlockOwnerKind, BlockState, CommitProof, ExtentRange, ExtentReleaser,
    LeasedPage, QuarantinedExtent, RelHandle, ShadowDisk, SiftError, SiftPageValidator, XlogGuard,
};

use crate::wire::SIFT_FSM_NCLASSES;

/// Lifecycle hook bridge allowing `FsmEngine` to run with zero overhead on
/// production `Host`s (`NoopLifecycle`) or with O(1) per-block verification on
/// `sift_host::ShadowDisk` (`ShadowDiskLifecycle`).
pub trait BlockLifecycleHooks {
    fn on_alloc_blocks(&self, range: ExtentRange) -> Result<AllocatedExtent, SiftError>;
    fn on_promote_live(
        &self,
        ext: AllocatedExtent,
        proof: &CommitProof,
        kind: BlockOwnerKind,
        generation: u64,
    ) -> ExtentRange;
    fn on_lease_allocated(&self, ext: AllocatedExtent, slot: u32) -> Result<LeasedPage, SiftError>;
    fn on_return_leased(&self, page: LeasedPage);
    fn on_release_uncommitted(&self, ext: AllocatedExtent);
    fn on_quarantine_extent(&self, range: ExtentRange, safe_xid: u64) -> QuarantinedExtent;
    fn on_quarantine_leased(&self, leased: LeasedPage, safe_xid: u64) -> QuarantinedExtent;
    fn on_free_quarantined_block(&self, blk: BlockNo);
    fn on_retire_internal_page(&self, blk: BlockNo) -> Result<(), SiftError>;
    fn on_mark_new_free_blocks(&self, range: ExtentRange) -> Result<(), SiftError>;
    fn on_sweep_orphan_block(
        &self,
        blk: BlockNo,
        quarantine_xid: Option<u64>,
    ) -> Result<(), SiftError>;
    fn physical_nblocks(&self, fallback: u32) -> u32;
}

/// Zero-overhead lifecycle adapter for production PostgreSQL / `MemHost`.
#[derive(Copy, Clone, Debug, Default)]
pub struct NoopLifecycle;

impl BlockLifecycleHooks for NoopLifecycle {
    #[inline]
    fn on_alloc_blocks(&self, range: ExtentRange) -> Result<AllocatedExtent, SiftError> {
        Ok(AllocatedExtent::from_range(range))
    }

    #[inline]
    fn on_promote_live(
        &self,
        ext: AllocatedExtent,
        proof: &CommitProof,
        _kind: BlockOwnerKind,
        _generation: u64,
    ) -> ExtentRange {
        ext.into_committed(proof)
    }

    #[inline]
    fn on_lease_allocated(&self, ext: AllocatedExtent, slot: u32) -> Result<LeasedPage, SiftError> {
        ext.into_leased(slot)
    }

    #[inline]
    fn on_return_leased(&self, page: LeasedPage) {
        let _ = page.into_returned();
    }

    #[inline]
    fn on_release_uncommitted(&self, ext: AllocatedExtent) {
        let _ = ext.into_released();
    }

    #[inline]
    fn on_quarantine_extent(&self, range: ExtentRange, safe_xid: u64) -> QuarantinedExtent {
        QuarantinedExtent::from_range(range, safe_xid)
    }

    #[inline]
    fn on_quarantine_leased(&self, leased: LeasedPage, safe_xid: u64) -> QuarantinedExtent {
        leased.into_quarantined(safe_xid)
    }

    #[inline]
    fn on_free_quarantined_block(&self, _blk: BlockNo) {}

    #[inline]
    fn on_retire_internal_page(&self, _blk: BlockNo) -> Result<(), SiftError> {
        Ok(())
    }

    #[inline]
    fn on_mark_new_free_blocks(&self, _range: ExtentRange) -> Result<(), SiftError> {
        Ok(())
    }

    #[inline]
    fn on_sweep_orphan_block(
        &self,
        _blk: BlockNo,
        _quarantine_xid: Option<u64>,
    ) -> Result<(), SiftError> {
        Ok(())
    }

    #[inline]
    fn physical_nblocks(&self, fallback: u32) -> u32 {
        fallback
    }
}

/// O(1) verified lifecycle adapter driving `sift_host::ShadowDisk`.
#[derive(Copy, Clone, Debug)]
pub struct ShadowDiskLifecycle<'a> {
    disk: &'a ShadowDisk,
}

impl<'a> ShadowDiskLifecycle<'a> {
    #[inline]
    pub const fn new(disk: &'a ShadowDisk) -> Self {
        Self { disk }
    }
}

impl BlockLifecycleHooks for ShadowDiskLifecycle<'_> {
    fn on_alloc_blocks(&self, range: ExtentRange) -> Result<AllocatedExtent, SiftError> {
        self.disk.alloc_extent_at(range.start, range.nblocks)
    }

    fn on_promote_live(
        &self,
        ext: AllocatedExtent,
        proof: &CommitProof,
        kind: BlockOwnerKind,
        generation: u64,
    ) -> ExtentRange {
        self.disk.promote_to_live(ext, proof, kind, generation)
    }

    fn on_lease_allocated(&self, ext: AllocatedExtent, slot: u32) -> Result<LeasedPage, SiftError> {
        self.disk.lease_allocated(ext, slot)
    }

    fn on_return_leased(&self, page: LeasedPage) {
        self.disk.release_uncommitted_leased(page);
    }

    fn on_release_uncommitted(&self, ext: AllocatedExtent) {
        self.disk.release_uncommitted_extent(ext);
    }

    fn on_quarantine_extent(&self, range: ExtentRange, safe_xid: u64) -> QuarantinedExtent {
        self.disk.quarantine_extent(range, safe_xid)
    }

    fn on_quarantine_leased(&self, leased: LeasedPage, safe_xid: u64) -> QuarantinedExtent {
        self.disk.quarantine_leased(leased, safe_xid)
    }

    fn on_free_quarantined_block(&self, blk: BlockNo) {
        self.disk.free_block(blk);
    }

    fn on_retire_internal_page(&self, blk: BlockNo) -> Result<(), SiftError> {
        let q = self.disk.quarantine_extent(ExtentRange::single(blk)?, 0);
        let _ = self.disk.reclaim_quarantined(q, 0);
        Ok(())
    }

    fn on_mark_new_free_blocks(&self, range: ExtentRange) -> Result<(), SiftError> {
        let ext = self.disk.alloc_extent_at(range.start, range.nblocks)?;
        self.disk.release_uncommitted_extent(ext);
        Ok(())
    }

    fn on_sweep_orphan_block(
        &self,
        blk: BlockNo,
        quarantine_xid: Option<u64>,
    ) -> Result<(), SiftError> {
        match (self.disk.block_state(blk), quarantine_xid) {
            (BlockState::AllocatedUncommitted, _) => {
                self.disk.free_block(blk);
                if let Some(xid) = quarantine_xid {
                    let ext = self.disk.alloc_extent_at(blk, 1)?;
                    let mut tx = XlogGuard::start(self.disk, RelHandle::null())?;
                    let s = tx.register_full(blk)?;
                    sift_host::init_sift_page(tx.page_mut(s), 4, 0, 0, 0);
                    let proof = tx.commit(&SiftPageValidator)?;
                    let range = self
                        .disk
                        .promote_to_live(ext, &proof, BlockOwnerKind::PartData, 0);
                    let _ = self.disk.quarantine_extent(range, xid);
                }
            }
            (BlockState::Live { .. } | BlockState::Leased { .. }, Some(xid)) => {
                let _ = self.disk.quarantine_extent(ExtentRange::single(blk)?, xid);
            }
            (BlockState::Live { .. } | BlockState::Leased { .. }, None) => {
                let q = self.disk.quarantine_extent(ExtentRange::single(blk)?, 0);
                let _ = self.disk.reclaim_quarantined(q, 0);
            }
            _ => {
                self.disk.free_block(blk);
            }
        }
        Ok(())
    }

    fn physical_nblocks(&self, _fallback: u32) -> u32 {
        self.disk.nblocks()
    }
}

/// Statistics returned by `FsmEngine::check` and `FsmEngine::stats_fast` (`SiftFsmStats`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct FsmStats {
    pub class_blocks: [u64; SIFT_FSM_NCLASSES],
    pub class_extents: [u32; SIFT_FSM_NCLASSES],
    pub meta_free: u64,
    pub meta_total: u64,
    pub struct_pending_blocks: u64,
    pub meta_idle: u64,
    pub quarantine_blocks: u64,
    pub tail_blocks: u64,
    pub quarantine_extents: u32,
    pub pages: u32,
}
