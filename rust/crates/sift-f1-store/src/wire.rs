#![forbid(unsafe_code)]

//! Format 1 core on-disk wire structures, page types, bounds, and byte cursors
//! (`dir_substrate` layer — strictly independent of `tomb` and F1 columnar modules).

use sift_host::{SIFT_PAGE_PAYLOAD, SiftError};

/// F1 metapage magic (`"SIFT"`).
pub const SIFT_MAGIC: u32 = 0x5349_4654;
/// Format major 1.
pub const SIFT_FORMAT_MAJOR: u16 = 1;
/// Latest Format 1 minor supported by this crate (`1.11`).
pub const SIFT_FORMAT_MINOR: u16 = 11;
pub const SIFT_FORMAT_MINOR_BM25_F21: u16 = 10;

pub const SIFT_DIRECTORY_BLKNO: u32 = 1;

pub const SIFT_KEYSTORE_META_FLAG: u32 = 0x0004_0000;

/// Offset of `maint_failed_at` in `SiftMetaPageData`.
pub const SIFT_META_BASE_SIZE: usize = 64;

pub(crate) const SIFT_BLK_SHIFT: u32 = 4;
pub const SIFT_BLK_PAGES: usize = 1 << SIFT_BLK_SHIFT;
pub use sift_abi::format::SIFT_OFFMASK_WORDS;
pub const MAX_HEAP_TUPLES_PER_PAGE: u16 = 291;

/// Directory and chain capacities (`src/core/f1/page.h`).
pub const SIFT_SEG_ENTRY_SIZE: usize = 56;
pub const SIFT_DIR_FLAT_MAX: usize = 128;
pub use sift_abi::format::MAX_DIRECTORY_SEGMENTS as SIFT_DIR_WIDE_MAX;
pub const SIFT_CHAIN_REF_SIZE: usize = 64;
pub(crate) const SIFT_CHAIN_ROOT_HDR_SIZE: usize = 16;
pub(crate) const SIFT_CHAIN_LEAF_HDR_SIZE: usize = 8;
pub const SIFT_CHAIN_ROOT_CAP: usize =
    (SIFT_PAGE_PAYLOAD - SIFT_CHAIN_ROOT_HDR_SIZE) / SIFT_CHAIN_REF_SIZE;
pub const SIFT_CHAIN_LEAF_CAP: usize =
    (SIFT_PAGE_PAYLOAD - SIFT_CHAIN_LEAF_HDR_SIZE) / SIFT_SEG_ENTRY_SIZE;

pub(crate) const SIFT_SEG_HEADER_BASE_SIZE: usize = 132;
pub(crate) const SIFT_EXTENT_SIZE: usize = 8;
pub const SIFT_MAX_EXTENTS: usize =
    (SIFT_PAGE_PAYLOAD - SIFT_SEG_HEADER_BASE_SIZE) / SIFT_EXTENT_SIZE;

/// Free extent & free list page constants.
pub(crate) const SIFT_FREE_EXTENT_SIZE: usize = 16;
pub(crate) const SIFT_FREELIST_HDR_SIZE: usize = 8;
pub const SIFT_FREELIST_CAP: usize =
    (SIFT_PAGE_PAYLOAD - SIFT_FREELIST_HDR_SIZE) / SIFT_FREE_EXTENT_SIZE;

// Compile-time guardrails matching C `include/core/f1/page.h` on-disk layout.
const _: () = assert!(SIFT_META_BASE_SIZE == 64);
const _: () = assert!(SIFT_SEG_ENTRY_SIZE == 56);
const _: () = assert!(SIFT_CHAIN_REF_SIZE == 64);
const _: () = assert!(SIFT_CHAIN_ROOT_HDR_SIZE == 16);
const _: () = assert!(SIFT_CHAIN_LEAF_HDR_SIZE == 8);
const _: () = assert!(SIFT_SEG_HEADER_BASE_SIZE == 132);
const _: () = assert!(SIFT_EXTENT_SIZE == 8);
const _: () = assert!(SIFT_FREE_EXTENT_SIZE == 16);
const _: () = assert!(SIFT_FREELIST_HDR_SIZE == 8);

pub use sift_abi::format::SIFT_BOUND_BYTES;

/// Format 1 page types (`src/core/sift.h`).
#[repr(u16)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum SiftPageType {
    Meta = 1,
    Directory = 2,
    SegHeader = 3,
    Data = 4,
    Live = 5,
    WbufHeader = 6,
    WbufData = 7,
    FreeList = 8,
    Free = 9,
    DirRoot = 10,
    DirLeaf = 11,
}

impl SiftPageType {
    pub const fn from_u16(raw: u16) -> Option<Self> {
        match raw {
            1 => Some(Self::Meta),
            2 => Some(Self::Directory),
            3 => Some(Self::SegHeader),
            4 => Some(Self::Data),
            5 => Some(Self::Live),
            6 => Some(Self::WbufHeader),
            7 => Some(Self::WbufData),
            8 => Some(Self::FreeList),
            9 => Some(Self::Free),
            10 => Some(Self::DirRoot),
            11 => Some(Self::DirLeaf),
            _ => None,
        }
    }
}

/// Segment entry kind (`src/core/f1/page.h`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum SiftSegKind {
    Immutable = 1,
    WbufOpen = 2,
    WbufSealed = 3,
    Tomb = 4,
    ValRun = 5,
}

impl SiftSegKind {
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            1 => Some(Self::Immutable),
            2 => Some(Self::WbufOpen),
            3 => Some(Self::WbufSealed),
            4 => Some(Self::Tomb),
            5 => Some(Self::ValRun),
            _ => None,
        }
    }
}

/// Helper to build a `SiftError::CorruptData`.
#[inline]
pub(crate) fn corrupt_data(msg: impl Into<String>) -> SiftError {
    SiftError::corrupt_data(msg)
}

pub use crate::wire_cursor::WireCursor;

pub use crate::bound::{SiftBound, SiftComp};

pub use sift_abi::align::{align4, align8};
