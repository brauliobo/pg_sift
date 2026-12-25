//! Derived ledger V0..V4 root headers, strongly-typed `EpochKey` / `SortedEpochs<'a>`,
//! V4 leaf/slice/compact-part wire codecs, `EpochTree` (`PGE1`..`PGE3`), and
//! re-exported `TRME` ver 1/2 `TransformLog` wire types matching
//! `src/col/f2/derived/ledger_dir_int.h`, `ledger_epochs.c`, `ledger_dir_v4.c`,
//! and `src/col/f2/compact/transform_log.h`.

use core::cmp::Ordering;

use sift_host::SiftError;

use crate::le;
use crate::page::{Crc32cHasher, SIFT_PAGE_PAYLOAD};

pub use crate::transform_log::*;

// ---------------------------------------------------------------------------
// Magics, Flags & Capacities (`src/col/f2/derived/ledger_dir_int.h`, `ledger_epochs.c`)
// ---------------------------------------------------------------------------

pub const GRANULE_DIR_MAGIC: u32 = 0x5047_4431; // "PGD1" (V0/V1)
pub const KEYED_DIR_MAGIC: u32 = 0x5047_4432; // "PGD2" (V2)
pub const DERIVED_DIR_V3_MAGIC: u32 = 0x5047_4433; // "PGD3" (V3)
pub const DERIVED_DIR_V4_MAGIC: u32 = 0x5047_4434; // "PGD4" (V4, Format 2.5 bit 59)

pub const EPOCH_MAGIC: u32 = 0x5047_4531; // "PGE1" (forward chain)
pub const EPOCH_REV_MAGIC: u32 = 0x5047_4532; // "PGE2" (reverse chain)
pub const EPOCH_TREE_MAGIC: u32 = 0x5047_4533; // "PGE3" (Format 2.5 CoW B-tree)

pub const KEYED_LINK_MODE: u8 = 0x80;
pub const HAS_DV_LINK_MODE: u8 = 0x40;
pub const RESUME_LINK_MODE: u8 = 0x20;
pub const HAS_LOOKUP_CERT_MODE: u8 = 0x10;
pub const V2_LINK_MODE_FLAGS: u8 =
    KEYED_LINK_MODE | HAS_DV_LINK_MODE | RESUME_LINK_MODE | HAS_LOOKUP_CERT_MODE;

pub const DERIVED_ROOT_V3_HAS_VALIDATED: u32 = 1u32 << 0;
pub const DERIVED_ROOT_V3_HAS_RESUME: u32 = 1u32 << 1;
pub const DERIVED_ROOT_V3_HAS_LOOKUP_CERT: u32 = 1u32 << 2;
pub const DERIVED_ROOT_V3_HAS_DV: u32 = 1u32 << 3;
pub const DERIVED_ROOT_V3_HAS_CORR_ACK: u32 = 1u32 << 4;
pub const DERIVED_ROOT_V3_HAS_DIAG: u32 = 1u32 << 5;
pub const DERIVED_ROOT_V3_DIAG_VERSION: u32 = 1;
pub const DERIVED_ROOT_V3_KNOWN_FLAGS: u32 = DERIVED_ROOT_V3_HAS_VALIDATED
    | DERIVED_ROOT_V3_HAS_RESUME
    | DERIVED_ROOT_V3_HAS_LOOKUP_CERT
    | DERIVED_ROOT_V3_HAS_DV
    | DERIVED_ROOT_V3_HAS_CORR_ACK
    | DERIVED_ROOT_V3_HAS_DIAG;

pub const V4_LEAF_FLAG_LZ4: u16 = 1u16 << 0;
pub const EPOCH_TREE_FLAG_LZ4: u16 = 1u16 << 0;

pub const DERIVED_SLICE_FULL_PART: u16 = 1u16 << 0;
pub const DERIVED_SLICE_HAS_STAMPS: u16 = 1u16 << 1;
pub const DERIVED_SLICE_NO_PART: u16 = u16::MAX;

pub const SIFT_DERIVED_RESUME_HAS_TARGET: u32 = 1u32 << 31;
pub const SIFT_DERIVED_RESUME_TARGET_MASK: u32 = 0x7FFF_FFFF;

pub const GRANULE_DIR_LEVELS: usize = 4;
pub const LOOKUP_CERT_BYTES: usize = 2 * SiftConnStamp::WIRE_SIZE; // 32
pub const SIFT_DERIVED_RECORD_WIRE_SIZE: usize = 384;
pub const SIFT_PART_DESC_WIRE_SIZE: usize = 312;

pub const DIR_HEADER: usize = GranuleDirPageHdr::WIRE_SIZE; // 64
pub const LEAF_CAP: usize = (SIFT_PAGE_PAYLOAD - DIR_HEADER) / SIFT_DERIVED_RECORD_WIRE_SIZE;
pub const V4_LEAF_PAYLOAD: usize = SIFT_PAGE_PAYLOAD - DIR_HEADER - DerivedV4LeafHeader::WIRE_SIZE;
pub const V4_ROOT_LEAF_PAYLOAD: usize =
    SIFT_PAGE_PAYLOAD - DIR_HEADER - DerivedRootV4::WIRE_SIZE - DerivedV4LeafHeader::WIRE_SIZE;
pub const V4_LEAF_CAP: usize = V4_LEAF_PAYLOAD / SiftDerivedSliceRecord::WIRE_SIZE;
pub const V4_LEAF_LZ4_CAP: usize = 576;
pub const CERT_ROOT_LEAF_CAP: usize =
    (SIFT_PAGE_PAYLOAD - DIR_HEADER - SiftDerivedWatermark::WIRE_SIZE - LOOKUP_CERT_BYTES)
        / SIFT_DERIVED_RECORD_WIRE_SIZE;
pub const V3_ROOT_LEAF_CAP: usize =
    (SIFT_PAGE_PAYLOAD - DIR_HEADER - DerivedRootV3::WIRE_SIZE) / SIFT_DERIVED_RECORD_WIRE_SIZE;
pub const BRANCH_CAP: usize = (SIFT_PAGE_PAYLOAD - DIR_HEADER) / 4;
pub const KEYED_BRANCH_CAP: usize =
    (SIFT_PAGE_PAYLOAD - DIR_HEADER - SiftDerivedWatermark::WIRE_SIZE) / 4;
pub const CERT_BRANCH_CAP: usize =
    (SIFT_PAGE_PAYLOAD - DIR_HEADER - SiftDerivedWatermark::WIRE_SIZE - LOOKUP_CERT_BYTES) / 4;
pub const V3_BRANCH_CAP: usize =
    (SIFT_PAGE_PAYLOAD - DIR_HEADER - DerivedRootV3::WIRE_SIZE) / DerivedBranchEntry::WIRE_SIZE;
pub const V4_BRANCH_CAP: usize =
    (SIFT_PAGE_PAYLOAD - DIR_HEADER - DerivedRootV4::WIRE_SIZE) / DerivedBranchEntry::WIRE_SIZE;

pub const EPOCH_CAP: usize =
    (SIFT_PAGE_PAYLOAD - EpochPageHdr::WIRE_SIZE) / SiftDerivedEpoch::WIRE_SIZE;
pub const EPOCH_TREE_HDR: usize = EpochTreePageHdr::WIRE_SIZE;
pub const EPOCH_TREE_PAYLOAD: usize = SIFT_PAGE_PAYLOAD - EPOCH_TREE_HDR;
pub const EPOCH_TREE_LEAF_CAP: usize = EPOCH_TREE_PAYLOAD / SiftDerivedEpoch::WIRE_SIZE;
pub const EPOCH_TREE_LZ4_CAP: usize = 1024;
pub const EPOCH_TREE_BRANCH_CAP: usize = EPOCH_TREE_PAYLOAD / EpochBranchEntry::WIRE_SIZE;
pub const EPOCH_TREE_LEVELS: usize = 3;

const _: () = assert!(V4_LEAF_CAP >= 168);
const _: () = assert!(V4_BRANCH_CAP <= V3_BRANCH_CAP);
const _: () = assert!(EPOCH_TREE_LEAF_CAP == 254);

// ---------------------------------------------------------------------------
// Connection Stamp, Watermark, Resume Cursor, Epoch & EpochKey
// ---------------------------------------------------------------------------

/// 16-byte connection stamp mirroring `SiftConnStamp` in `src/col/api/meta.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftConnStamp {
    pub lineage: u64,
    pub xmin: u32,
    pub reserved: u32,
}

crate::impl_wire_codec!(
    SiftConnStamp,
    size = 16,
    fields = [lineage: u64 => 0, xmin: u32 => 8, reserved: u32 => 12]
);

/// 16-byte validation watermark mirroring `SiftDerivedWatermark`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftDerivedWatermark {
    pub version: u64,
    pub head: u32,
    pub count: u32,
}

crate::impl_wire_codec!(
    SiftDerivedWatermark,
    size = 16,
    fields = [version: u64 => 0, head: u32 => 8, count: u32 => 12]
);

/// 16-byte incremental refresh resume cursor mirroring `SiftDerivedResumeCursor`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftDerivedResumeCursor {
    pub src_gen: u64,
    pub granule: u32,
    pub flags: u32,
}

crate::impl_wire_codec!(
    SiftDerivedResumeCursor,
    size = 16,
    fields = [src_gen: u64 => 0, granule: u32 => 8, flags: u32 => 12]
);

impl SiftDerivedResumeCursor {
    #[inline]
    pub const fn target(&self) -> u64 {
        if self.src_gen == 0 || (self.flags & SIFT_DERIVED_RESUME_HAS_TARGET) == 0 {
            0
        } else {
            self.src_gen + ((self.flags & SIFT_DERIVED_RESUME_TARGET_MASK) as u64)
        }
    }

    #[inline]
    pub const fn with_target(src_gen: u64, granule: u32, target_gen: u64) -> Self {
        let mut flags = 0u32;
        if src_gen != 0
            && target_gen >= src_gen
            && target_gen - src_gen <= SIFT_DERIVED_RESUME_TARGET_MASK as u64
        {
            flags = SIFT_DERIVED_RESUME_HAS_TARGET | ((target_gen - src_gen) as u32);
        }
        Self {
            src_gen,
            granule,
            flags,
        }
    }
}

/// Strongly-typed multi-partition epoch sort key enforcing `(part_id, src_gen)` order.
///
/// Field declaration order (`part_id` before `src_gen`) guarantees derived `Ord`
/// matches `sift_derived_epoch_cmp` in `src/col/f2/derived/ledger.c`, preventing
/// `rc18-1` single-`src_gen` ordering bugs across partitions by construction.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct EpochKey {
    pub part_id: u32,
    pub src_gen: u64,
}

impl EpochKey {
    #[inline]
    pub const fn new(part_id: u32, src_gen: u64) -> Self {
        Self { part_id, src_gen }
    }
}

/// 32-byte validated source epoch record mirroring `SiftDerivedEpoch`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftDerivedEpoch {
    pub src_gen: u64,
    pub dv_gen: u64,
    pub ndead: u64,
    pub part_id: u32,
    pub settled: u32,
}

crate::impl_wire_codec!(
    SiftDerivedEpoch,
    size = 32,
    fields = [
        src_gen: u64 => 0,
        dv_gen: u64 => 8,
        ndead: u64 => 16,
        part_id: u32 => 24,
        settled: u32 => 28,
    ]
);

impl SiftDerivedEpoch {
    #[inline]
    pub const fn key(&self) -> EpochKey {
        EpochKey {
            part_id: self.part_id,
            src_gen: self.src_gen,
        }
    }

    /// Compares two epochs strictly by `EpochKey` (`sift_derived_epoch_cmp`).
    #[inline]
    pub fn cmp_key(&self, other: &Self) -> Ordering {
        self.key().cmp(&other.key())
    }
}

/// Typestate proof that a slice of `SiftDerivedEpoch` is strictly ascending by
/// `EpochKey { part_id, src_gen }` with zero duplicates.
///
/// Prevents `rc18-1` unordered-separator / multi-partition `EpochTree` bugs at
/// the type level: tree builders, digest computation, and binary searches accept
/// `SortedEpochs<'_>`, which can only be obtained via `validate()` or `sort_in_place()`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SortedEpochs<'a> {
    epochs: &'a [SiftDerivedEpoch],
}

impl<'a> SortedEpochs<'a> {
    /// Validates that `epochs` is strictly ascending by `EpochKey { part_id, src_gen }`.
    pub fn validate(epochs: &'a [SiftDerivedEpoch]) -> Result<Self, SiftError> {
        for pair in epochs.windows(2) {
            if pair[0].key() >= pair[1].key() {
                return Err(SiftError::CorruptIndex {
                    msg: "unordered or duplicate EpochTree entries".to_owned(),
                    detail: format!("prev={:?} next={:?}", pair[0].key(), pair[1].key()),
                });
            }
        }
        Ok(Self { epochs })
    }

    /// Sorts `epochs` in place by `EpochKey { part_id, src_gen }` and verifies strict uniqueness.
    pub fn sort_in_place(epochs: &'a mut [SiftDerivedEpoch]) -> Result<Self, SiftError> {
        epochs.sort_unstable_by_key(SiftDerivedEpoch::key);
        Self::validate(epochs)
    }

    #[inline]
    pub const fn as_slice(&self) -> &'a [SiftDerivedEpoch] {
        self.epochs
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.epochs.len()
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.epochs.is_empty()
    }

    #[inline]
    pub fn get(&self, idx: usize) -> Option<&'a SiftDerivedEpoch> {
        self.epochs.get(idx)
    }

    /// Binary search by exact `EpochKey`.
    pub fn find(&self, key: EpochKey) -> Option<&'a SiftDerivedEpoch> {
        self.epochs
            .binary_search_by_key(&key, SiftDerivedEpoch::key)
            .ok()
            .map(|idx| &self.epochs[idx])
    }

    /// Rolling 64-bit digest matching `sift_derived_epoch_digest()` in `src/col/f2/derived/ledger_epochs.c`.
    pub fn digest(&self) -> u64 {
        if self.epochs.is_empty() {
            return 0;
        }
        let mut hasher = Crc32cHasher::new();
        let mut buf = [0u8; SiftDerivedEpoch::WIRE_SIZE];
        for e in self.epochs {
            le::put_u64_at(&mut buf, 0, e.src_gen);
            le::put_u64_at(&mut buf, 8, e.dv_gen);
            le::put_u64_at(&mut buf, 16, e.ndead);
            le::put_u32_at(&mut buf, 24, e.part_id);
            le::put_u32_at(&mut buf, 28, e.settled);
            hasher.update(&buf);
        }
        let lo = hasher.finalize();
        let count = self.epochs.len() as u64;
        let mut h = (count << 32) ^ u64::from(lo) ^ 0x9E37_79B9_7F4A_7C15;
        for e in self.epochs {
            let x = e.src_gen
                ^ e.dv_gen.wrapping_mul(0xBF58_476D_1CE4_E5B9)
                ^ e.ndead.wrapping_mul(0x94D0_49BB_1331_11EB)
                ^ ((u64::from(e.part_id) << 32) | u64::from(e.settled));
            let mix = x
                .wrapping_add(0x9E37_79B9_7F4A_7C15)
                .wrapping_add(h << 6)
                .wrapping_add(h >> 2);
            h ^= mix;
        }
        if h != 0 { h } else { 1 }
    }
}

pub mod derived_root;
pub use derived_root::*;

// ---------------------------------------------------------------------------
// Epoch Chain & CoW EpochTree Page Headers (`PGE1` / `PGE2` / `PGE3`)
// ---------------------------------------------------------------------------

/// 16-byte chained epoch page header (`EpochPage` prefix in `ledger_epochs.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct EpochPageHdr {
    pub magic: u32,
    pub n: u32,
    pub crc32c: u32,
    pub next: u32,
}

crate::impl_wire_codec!(
    EpochPageHdr,
    size = 16,
    fields = [magic: u32 => 0, n: u32 => 4, crc32c: u32 => 8, next: u32 => 12]
);

/// 16-byte Format 2.5 `EpochTree` page header (`EpochTreePage` prefix, `"PGE3"`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct EpochTreePageHdr {
    pub magic: u32,
    pub level: u16,
    pub n: u16,
    pub crc32c: u32,
    pub flags: u16,
    pub reserved: u16,
}

crate::impl_wire_codec!(
    EpochTreePageHdr,
    size = 16,
    fields = [
        magic: u32 => 0,
        level: u16 => 4,
        n: u16 => 6,
        crc32c: u32 => 8,
        flags: u16 => 12,
        reserved: u16 => 14,
    ],
    validate = |v| {
        if v.magic != EPOCH_TREE_MAGIC
            || (v.flags & !EPOCH_TREE_FLAG_LZ4) != 0
            || v.reserved != 0
        {
            return Err(SiftError::CorruptIndex {
                msg: "invalid Format 2.5 EpochTreePageHdr".to_owned(),
                detail: format!(
                    "magic=0x{:08x} flags=0x{:x} reserved={}",
                    v.magic, v.flags, v.reserved
                ),
            });
        }
    }
);

/// 16-byte `EpochTree` interior branch entry (`EpochBranchEntry`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct EpochBranchEntry {
    pub max_src_gen: u64,
    pub child_blk: u32,
    pub subtree_count: u32,
}

crate::impl_wire_codec!(
    EpochBranchEntry,
    size = 16,
    fields = [max_src_gen: u64 => 0, child_blk: u32 => 8, subtree_count: u32 => 12]
);
