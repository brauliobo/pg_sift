//! Affine extent/page ownership tokens and RAII rollback guard.

use core::fmt;

use crate::SiftError;

use super::{BlockNo, CommitProof, ExtentRange};

/// Affine ownership token for a newly allocated, not-yet-committed extent.
///
/// Deliberately does NOT implement `Copy` or `Clone`. Moving it into an
/// [`UncommittedExtentGuard`], a commit transition, or a release call prevents
/// double-free and use-after-release at compile time.
#[derive(Debug, Eq, PartialEq)]
#[must_use = "AllocatedExtent must be committed, leased, or explicitly released"]
pub struct AllocatedExtent {
    range: ExtentRange,
}

impl AllocatedExtent {
    pub fn new(start: BlockNo, nblocks: u32) -> Result<Self, SiftError> {
        Ok(Self {
            range: ExtentRange::new(start, nblocks)?,
        })
    }

    pub const fn from_range(range: ExtentRange) -> Self {
        Self { range }
    }

    #[inline]
    pub const fn start(&self) -> BlockNo {
        self.range.start
    }

    #[inline]
    pub const fn nblocks(&self) -> u32 {
        self.range.nblocks
    }

    #[inline]
    pub const fn range(&self) -> ExtentRange {
        self.range
    }

    #[inline]
    pub fn blocks(&self) -> impl ExactSizeIterator<Item = BlockNo> {
        self.range.blocks()
    }

    /// Consumes the token once a WAL commit has published the extent.
    #[inline]
    pub const fn into_committed(self, _proof: &CommitProof) -> ExtentRange {
        self.range
    }

    /// Moves a single-block allocated extent into a [`LeasedPage`] token.
    pub fn into_leased(self, slot: u32) -> Result<LeasedPage, SiftError> {
        if self.range.nblocks != 1 {
            return Err(SiftError::InvalidParam {
                msg: format!(
                    "only single-block extents can be leased (got {} blocks)",
                    self.range.nblocks
                ),
            });
        }
        Ok(LeasedPage {
            blkno: self.range.start,
            slot,
        })
    }

    /// Explicitly consumes the token during rollback/abort release.
    #[inline]
    pub const fn into_released(self) -> ExtentRange {
        self.range
    }
}

/// Affine ownership token for a single block currently held in an SHM lease slot.
///
/// Deliberately does NOT implement `Copy` or `Clone`.
#[derive(Debug, Eq, PartialEq)]
#[must_use = "LeasedPage must be committed, quarantined, or returned to the pool"]
pub struct LeasedPage {
    blkno: BlockNo,
    slot: u32,
}

impl LeasedPage {
    pub fn new(blkno: BlockNo, slot: u32) -> Result<Self, SiftError> {
        if !blkno.is_valid() {
            return Err(SiftError::InvalidParam {
                msg: "leased block number is invalid".to_owned(),
            });
        }
        Ok(Self { blkno, slot })
    }

    #[inline]
    pub const fn blkno(&self) -> BlockNo {
        self.blkno
    }

    #[inline]
    pub const fn slot(&self) -> u32 {
        self.slot
    }

    /// Consumes the lease once a WAL commit has published the page.
    #[inline]
    pub const fn into_committed(self, _proof: &CommitProof) -> BlockNo {
        self.blkno
    }

    /// Moves the leased block into MVCC quarantine until `safe_xid`.
    #[inline]
    pub const fn into_quarantined(self, safe_xid: u64) -> QuarantinedExtent {
        QuarantinedExtent {
            range: ExtentRange {
                start: self.blkno,
                nblocks: 1,
            },
            safe_xid,
        }
    }

    /// Consumes the token when returning the leased block to the pool/freelist.
    #[inline]
    pub const fn into_returned(self) -> (BlockNo, u32) {
        (self.blkno, self.slot)
    }
}

/// Affine ownership token for a retired extent awaiting MVCC/standby horizon
/// `>= safe_xid` before it may be reclaimed to the free list.
///
/// Deliberately does NOT implement `Copy` or `Clone`.
#[derive(Debug, Eq, PartialEq)]
#[must_use = "QuarantinedExtent must be reclaimed once horizon reaches safe_xid"]
pub struct QuarantinedExtent {
    range: ExtentRange,
    safe_xid: u64,
}

impl QuarantinedExtent {
    pub const fn from_range(range: ExtentRange, safe_xid: u64) -> Self {
        Self { range, safe_xid }
    }

    pub fn new(start: BlockNo, nblocks: u32, safe_xid: u64) -> Result<Self, SiftError> {
        Ok(Self {
            range: ExtentRange::new(start, nblocks)?,
            safe_xid,
        })
    }

    #[inline]
    pub const fn start(&self) -> BlockNo {
        self.range.start
    }

    #[inline]
    pub const fn nblocks(&self) -> u32 {
        self.range.nblocks
    }

    #[inline]
    pub const fn range(&self) -> ExtentRange {
        self.range
    }

    #[inline]
    pub const fn safe_xid(&self) -> u64 {
        self.safe_xid
    }

    #[inline]
    pub const fn is_reclaimable(&self, horizon_xid: u64) -> bool {
        horizon_xid >= self.safe_xid
    }

    /// Consumes the token and returns the reclaimable range ONLY if
    /// `horizon_xid >= safe_xid`; otherwise returns `Err(self)` intact.
    #[inline]
    pub fn try_reclaim(self, horizon_xid: u64) -> Result<ExtentRange, Self> {
        if horizon_xid >= self.safe_xid {
            Ok(self.range)
        } else {
            Err(self)
        }
    }
}

/// Rollback sink invoked by [`UncommittedExtentGuard`] on `Drop` if not disarmed.
pub trait ExtentReleaser {
    fn release_uncommitted_extent(&self, ext: AllocatedExtent);
    fn release_uncommitted_leased(&self, page: LeasedPage);
}

/// RAII rollback guard owning uncommitted [`AllocatedExtent`]s and [`LeasedPage`]s.
///
/// If dropped without calling [`Self::disarm`] (which requires a [`CommitProof`]
/// from a successful WAL commit), every tracked resource is automatically
/// released in reverse order.
pub struct UncommittedExtentGuard<'a, R: ExtentReleaser> {
    releaser: &'a R,
    extents: Vec<AllocatedExtent>,
    leased: Vec<LeasedPage>,
    armed: bool,
}

impl<R: ExtentReleaser> fmt::Debug for UncommittedExtentGuard<'_, R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UncommittedExtentGuard")
            .field("extents", &self.extents.len())
            .field("leased", &self.leased.len())
            .field("armed", &self.armed)
            .finish()
    }
}

impl<'a, R: ExtentReleaser> UncommittedExtentGuard<'a, R> {
    #[inline]
    pub fn new(releaser: &'a R) -> Self {
        Self {
            releaser,
            extents: Vec::new(),
            leased: Vec::new(),
            armed: true,
        }
    }

    /// Transfers ownership of an uncommitted extent into the guard.
    #[inline]
    pub fn track_extent(&mut self, ext: AllocatedExtent) {
        self.extents.push(ext);
    }

    /// Transfers ownership of an uncommitted leased page into the guard.
    #[inline]
    pub fn track_leased(&mut self, page: LeasedPage) {
        self.leased.push(page);
    }

    #[inline]
    pub fn tracked_extents(&self) -> usize {
        self.extents.len()
    }

    #[inline]
    pub fn tracked_leased(&self) -> usize {
        self.leased.len()
    }

    /// Disarms the guard after a verified WAL commit, returning the committed
    /// ranges and leased block numbers without invoking rollback release.
    pub fn disarm(mut self, proof: &CommitProof) -> (Vec<ExtentRange>, Vec<BlockNo>) {
        self.armed = false;
        let extents = self
            .extents
            .drain(..)
            .map(|e| e.into_committed(proof))
            .collect();
        let leased = self
            .leased
            .drain(..)
            .map(|p| p.into_committed(proof))
            .collect();
        (extents, leased)
    }
}

impl<R: ExtentReleaser> Drop for UncommittedExtentGuard<'_, R> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        while let Some(page) = self.leased.pop() {
            self.releaser.release_uncommitted_leased(page);
        }
        while let Some(ext) = self.extents.pop() {
            self.releaser.release_uncommitted_extent(ext);
        }
    }
}
