//! Zero-overhead RAII disk-write safety guards, affine extent/block ownership
//! tokens, and pre-commit in-RAM `PageValidator` hooks.
//!
//! All types in this module are 100% safe Rust (`#![forbid(unsafe_code)]`) and
//! enforce storage invariants with zero extra disk reads and zero extra WAL
//! bytes:
//! - Affine (non-`Copy`, non-`Clone`, `#[must_use]`) ownership tokens prevent
//!   extent double-free and uncommitted-extent leaks at compile time.
//! - `XlogGuard` (`XlogTx`) caps each generic-WAL record at
//!   [`MAX_GENERIC_XLOG_PAGES`] (4), runs [`PageValidator`] in RAM before
//!   staging or calling `xlog_finish`, and auto-aborts on `Drop` if uncommitted.
//! - [`CommitProof`] can only be minted by a successful [`XlogGuard::commit`],
//!   preventing callers from disarming rollback guards or promoting extents to
//!   live state without an actual WAL commit.

pub use sift_abi::format::SIFT_PAGE_PAYLOAD;
mod tokens;
mod validate;
mod xlog;

use core::fmt;

use sift_abi::SIFT_RS_BLCKSZ;

use crate::SiftError;

pub use tokens::{
    AllocatedExtent, ExtentReleaser, LeasedPage, QuarantinedExtent, UncommittedExtentGuard,
};
pub use validate::{
    NoopPageValidator, PageValidator, SiftPageValidator, check_sift_page_layout,
    check_sift_page_write, init_sift_page, set_page_used,
};
pub(crate) use validate::{page_pd_lower, page_pd_special, page_pd_upper};
pub use xlog::{XlogGuard, XlogSlot, XlogTx};

/// Maximum number of distinct pages allowed in a single PostgreSQL GenericXLog
/// record (`MAX_GENERIC_XLOG_PAGES` in `src/core/xlog.h`).
pub const MAX_GENERIC_XLOG_PAGES: usize = 4;

/// Byte offset of payload data after PostgreSQL `PageHeaderData` (`MAXALIGN(24)`).
pub const SIFT_PAGE_DATA_OFFSET: u16 = 24;

/// Size of `SiftPageOpaqueData` (`type: u16, flags: u16, part_id: u32, generation: u64`).
pub const SIFT_PAGE_OPAQUE_SIZE: u16 = 16;

/// Expected `pd_special` offset on every Sift page (`8192 - 16 = 8176`).
pub const SIFT_PAGE_SPECIAL_OFFSET: u16 = (SIFT_RS_BLCKSZ as u16) - SIFT_PAGE_OPAQUE_SIZE;

/// Page type constant for `SIFT_PT_FSM_META` (`src/core/page.h`), the only page
/// type permitted to store a fixed-size trailer between `pd_upper` and `pd_special`.
pub const SIFT_PT_FSM_META: u16 = 39;

/// Strongly-typed physical block number (`BlockNumber` in PostgreSQL).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash)]
#[repr(transparent)]
pub struct BlockNo(pub u32);

impl BlockNo {
    /// Sentinel invalid block number (`InvalidBlockNumber`).
    pub const INVALID: Self = Self(u32::MAX);

    /// Metapage block number (`SIFT_METAPAGE_BLKNO`).
    pub const META: Self = Self(0);

    #[inline]
    pub const fn new(raw: u32) -> Self {
        Self(raw)
    }

    #[inline]
    pub const fn as_u32(self) -> u32 {
        self.0
    }

    #[inline]
    pub const fn as_usize(self) -> usize {
        self.0 as usize
    }

    #[inline]
    pub const fn is_valid(self) -> bool {
        self.0 != u32::MAX
    }

    #[inline]
    pub const fn checked_add(self, offset: u32) -> Option<Self> {
        match self.0.checked_add(offset) {
            Some(next) if next != u32::MAX => Some(Self(next)),
            _ => None,
        }
    }
}

impl fmt::Display for BlockNo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "blk#{}", self.0)
    }
}

impl From<u32> for BlockNo {
    #[inline]
    fn from(raw: u32) -> Self {
        Self(raw)
    }
}

impl From<BlockNo> for u32 {
    #[inline]
    fn from(blk: BlockNo) -> Self {
        blk.0
    }
}

/// Non-owning descriptor of a contiguous block extent (`SiftExtent`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct ExtentRange {
    pub start: BlockNo,
    pub nblocks: u32,
}

impl ExtentRange {
    /// Creates a validated non-empty extent range `[start, start + nblocks)`.
    pub fn new(start: BlockNo, nblocks: u32) -> Result<Self, SiftError> {
        if nblocks == 0 {
            return Err(SiftError::InvalidParam {
                msg: "extent nblocks must be non-zero".to_owned(),
            });
        }
        if !start.is_valid() {
            return Err(SiftError::InvalidParam {
                msg: "extent start block is invalid".to_owned(),
            });
        }
        let end = start
            .as_u32()
            .checked_add(nblocks)
            .ok_or_else(|| SiftError::Range {
                msg: format!("extent [{}, +{}) overflows u32", start.as_u32(), nblocks),
            })?;
        if end == u32::MAX {
            return Err(SiftError::Range {
                msg: format!(
                    "extent [{}, +{}) reaches InvalidBlockNumber",
                    start.as_u32(),
                    nblocks
                ),
            });
        }
        Ok(Self { start, nblocks })
    }

    /// Creates a single-block extent range.
    pub fn single(blkno: BlockNo) -> Result<Self, SiftError> {
        Self::new(blkno, 1)
    }

    /// Exclusive end block number (`start + nblocks`).
    #[inline]
    pub const fn end_raw(self) -> u32 {
        self.start.0 + self.nblocks
    }

    #[inline]
    pub const fn contains(self, blkno: BlockNo) -> bool {
        blkno.0 >= self.start.0 && blkno.0 < self.start.0 + self.nblocks
    }

    #[inline]
    pub fn blocks(self) -> impl ExactSizeIterator<Item = BlockNo> {
        (self.start.0..self.start.0 + self.nblocks).map(BlockNo)
    }
}

/// Opaque identifier of an active generic-WAL transaction owned by a [`crate::Host`].
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct XlogHandle(pub u64);

/// Generic-WAL image mode for a registered page.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum XlogImageMode {
    /// Delta-logged modification against the existing page image.
    Delta,
    /// Full-page image (`GENERIC_XLOG_FULL_IMAGE`).
    FullImage,
}

/// Unforgeable proof returned exclusively by [`XlogGuard::commit`].
///
/// Affine (non-`Copy`, non-`Clone`, `#[must_use]`) so callers must consume or
/// inspect commit evidence when disarming rollback guards or promoting extents.
#[derive(Debug, Eq, PartialEq)]
#[must_use = "CommitProof attests a WAL commit and should disarm uncommitted guards"]
pub struct CommitProof {
    lsn: u64,
    pages_committed: u8,
}

impl CommitProof {
    #[inline]
    pub(crate) const fn new(lsn: u64, pages_committed: u8) -> Self {
        Self {
            lsn,
            pages_committed,
        }
    }

    /// WAL LSN assigned by the host when the transaction committed.
    #[inline]
    pub const fn lsn(&self) -> u64 {
        self.lsn
    }

    /// Number of dirty pages committed in the transaction (`0..=4`).
    #[inline]
    pub const fn pages_committed(&self) -> usize {
        self.pages_committed as usize
    }
}
