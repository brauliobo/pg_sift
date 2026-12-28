//! Lifecycle hook abstraction (`BlockLifecycleHooks`) and `FsmStats`.
//!
//! Provides zero-overhead `NoopLifecycle` for production `Host`s and O(1)
//! `ShadowDiskLifecycle` driving `sift_host::ShadowDisk` invariants.

use sift_host::{
    AllocatedExtent, BlockNo, BlockOwnerKind, CommitProof, ExtentRange, LeasedPage,
    QuarantinedExtent, SiftError,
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
