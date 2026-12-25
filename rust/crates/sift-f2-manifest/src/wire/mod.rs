//! Format 2.0–2.5 on-disk wire structures, constants, little-endian codecs,
//! and compile-time size/offset parity assertions matching C `StaticAssertDecl`
//! in `src/col/f2/meta.h`, `src/core/f2/manifest/*.h`, `src/core/f2/tier.h`,
//! and `src/core/f2/col_delta_anchor.h`.

use core::mem::{offset_of, size_of};
pub use sift_abi::format::{
    SIFT_PART_FLAG_ALL_VISIBLE, SIFT_PART_FLAG_BUILT, SIFT_PART_FLAG_DV_SETTLED,
    SIFT_PART_FLAG_HAS_TIME0, SIFT_PART_FLAG_HAS_TIME1, SIFT_PART_FLAG_L0_MICRO,
    SIFT_PART_FLAG_PACKED_SLOT, SIFT_PART_FLAG_SCOPE, SIFT_PART_FLAG_TIME_COLD,
    SIFT_PART_FLAG_TIME_HOT, SIFT_PART_FLAG_UNFROZEN, SIFT_PART_FLAG_UNKEYED,
};

use sift_f2_wire::page::{SIFT_PAGE_CRC_OFF, SIFT_PAGE_PAYLOAD};

// ---------------------------------------------------------------------------
// Core manifest constants
// ---------------------------------------------------------------------------

pub const SIFT_COL_MAINT_ERR_LEN: usize = 152;
pub const SIFT_COL_META_SIZE: usize = 432;
pub const SIFT_OWNER_ROOT_SIZE: usize = 16;
pub const SIFT_OWNER_HEIGHT: u8 = 4;
pub const SIFT_OWNER_LAYOUT: u16 = 1;

pub const SIFT_FIRST_SLAB_BLKNO: u32 = 2;
pub const SIFT_FIRST_SLAB_BLOCKS: u32 = 8;

/// Block 0 inline partition summary (`MINL`).
pub const SIFT_META_INLINE_MAGIC: u32 = 0x4D49_4E4C;
pub const SIFT_META_INLINE_VERSION: u16 = 1;
pub const SIFT_META_INLINE_MAX_PARTS: usize = 16;
pub const SIFT_META_INLINE_PARTDIR: u16 = 1 << 0;
pub const SIFT_META_INLINE_HDR_SIZE: usize = 32;

/// `PartDir` (`PDIR`) and `PartList` (`PLST`).
pub const SIFT_PARTDIR_MAGIC: u32 = 0x5044_4952;
pub const SIFT_PARTLIST_MAGIC: u32 = 0x504C_5354;
pub const SIFT_PARTDIR_MAX_LEVEL: u32 = 3;
pub const SIFT_MANIFEST_TIME_COLS: usize = 2;
pub const SIFT_PARTITION_MERGE_BYTES: u64 = 48 << 20;

pub const SIFT_PARTENTRY_SIZE: usize = 192;
pub const SIFT_PARTDIR_KEY_SIZE: usize = 64;
pub const SIFT_PARTDIR_HDR_SIZE: usize = 24;
pub const SIFT_PARTDIR_LEAF_CAP: usize =
    (SIFT_PAGE_PAYLOAD - SIFT_PARTDIR_HDR_SIZE) / SIFT_PARTENTRY_SIZE;
pub const SIFT_PARTDIR_INT_CAP: usize =
    (SIFT_PAGE_PAYLOAD - SIFT_PARTDIR_HDR_SIZE) / SIFT_PARTDIR_KEY_SIZE;

pub const SIFT_PARTDESC_SIZE: usize = 312;
pub const SIFT_PARTLIST_HDR_SIZE: usize = 32;
pub const SIFT_COL_DELTA_ANCHOR_SIZE: usize = 32;
pub const SIFT_PARTLIST_DELTA_HDR_SIZE: usize = 32;
pub const SIFT_PARTLIST_DELTA_MAX_DEPTH: usize = 64;
pub const SIFT_PARTLIST_CAP: usize =
    (SIFT_PAGE_PAYLOAD - SIFT_PARTLIST_HDR_SIZE - SIFT_COL_DELTA_ANCHOR_SIZE) / SIFT_PARTDESC_SIZE;

/// Partition entry flags (`SIFT_PARTENTRY_*`).
pub const SIFT_PARTENTRY_SPLITTING: u32 = 1 << 1;
pub const SIFT_PARTENTRY_HAS_TIME0: u32 = 1 << 2;
pub const SIFT_PARTENTRY_HAS_TIME1: u32 = 1 << 3;
pub const SIFT_PARTENTRY_HOT_ACTIVE: u32 = 1 << 4;
pub const SIFT_PARTENTRY_HAS_COL_DELTA: u32 = 1 << 5;
pub const SIFT_PARTENTRY_PACK_SHIFT: u32 = 6;
pub const SIFT_PARTENTRY_PACK_MASK: u32 = 3 << SIFT_PARTENTRY_PACK_SHIFT;
pub const SIFT_PARTENTRY_TAIL_BACKED: u32 = 1 << 8;
pub const SIFT_PARTENTRY_L1_SUMMARY: u32 = 1 << 9;
pub const SIFT_PARTENTRY_HAS_HOT_PART: u32 = 1 << 10;
pub const SIFT_PARTENTRY_SMALL_L1_SHIFT: u32 = 11;
pub const SIFT_PARTENTRY_SMALL_L1_MAX: u32 = 3;
pub const SIFT_PARTENTRY_SMALL_L1_MASK: u32 =
    SIFT_PARTENTRY_SMALL_L1_MAX << SIFT_PARTENTRY_SMALL_L1_SHIFT;
pub const SIFT_PARTENTRY_L1_HIGH_MASK: u32 = 0xFFFF_0000;
pub const SIFT_PARTENTRY_L1_MASK: u32 = SIFT_PARTENTRY_L1_SUMMARY
    | SIFT_PARTENTRY_HAS_HOT_PART
    | SIFT_PARTENTRY_SMALL_L1_MASK
    | SIFT_PARTENTRY_L1_HIGH_MASK;

/// Packed inline part constants (`src/col/f2/part/format.h`).
pub const SIFT_PACKED_MAX_SLOTS: usize = 16;
pub const SIFT_PACKED_MIN_BATCH: u32 = 2;
pub const SIFT_PACK_COUNT_BASE: u32 = u32::MAX - SIFT_PACKED_MIN_BATCH;

/// Part descriptor flags (`SIFT_PART_FLAG_*`, `SIFT_PART_EXT_*`, `SIFT_PART_DESC_*`).
pub const SIFT_PART_PACK_SLOT_SHIFT: u16 = 12;
pub const SIFT_PART_PACK_SLOT_MASK: u16 = 0xF << SIFT_PART_PACK_SLOT_SHIFT;

pub use sift_abi::format::{
    SIFT_PART_EXT_COL_STATS, SIFT_PART_EXT_EXPIRED, SIFT_PART_EXT_KEY_MARKS, SIFT_PART_EXT_PREAGG,
    SIFT_PART_EXT_REMOTE, SIFT_PART_EXT_ROW_PACK, SIFT_PART_EXT_SLAB, SIFT_PART_EXT_TID_HASH,
};

pub const SIFT_PART_DESC_KNOWN_SECTIONS: u32 = 1 << 0;
pub const SIFT_PART_DESC_VARIANT_EXC: u32 = 1 << 1;
pub const SIFT_PART_DESC_EXACT_MASK: u32 = 1 << 2;
pub const SIFT_PART_DESC_MEMBER_BLOOM: u32 = 1 << 3;
pub const SIFT_PART_DESC_DV_META: u32 = 1 << 4;
pub const SIFT_PART_DESC_DV_TAIL_KNOWN: u32 = 1 << 5;
pub const SIFT_PART_DESC_HAS_DELTA_TAIL: u32 = 1 << 6;
pub const SIFT_PART_DESC_F21_FORMAT21: u32 = 1 << 8;
pub const SIFT_PART_DESC_F21_WIDE: u32 = 1 << 9;
pub const SIFT_PART_DESC_F21_DYN_JSONB: u32 = 1 << 10;
pub const SIFT_PART_DESC_F21_COPART_HYBRID: u32 = 1 << 11;
pub const SIFT_PART_DESC_FORMAT23: u32 = 1 << 12;
pub const SIFT_PART_DESC_AGG_TOTALS: u32 = 1 << 13;
pub const SIFT_PART_DESC_UNIQUE_FILTER: u32 = 1 << 14;
pub const SIFT_PART_DESC_FORMAT24: u32 = 1 << 15;

/// `PartList` page header flags (`SIFT_PARTLIST_FLAG_*`).
pub const SIFT_PARTLIST_FLAG_COL_DELTA: u16 = 1 << 0;
pub const SIFT_PARTLIST_FLAG_GRANULES: u16 = 1 << 1;
pub const SIFT_PARTLIST_FLAG_DELTA: u16 = 1 << 2;

/// `SiftColDeltaAnchor` (`CDLA`).
pub const SIFT_COL_DELTA_ANCHOR_MAGIC: u32 = 0x4344_4C41;
pub const SIFT_COL_DELTA_ANCHOR_VER: u16 = 1;
pub const SIFT_CDLA_DIRTY_TIME0: u16 = 1 << 0;
pub const SIFT_CDLA_DIRTY_TIME1: u16 = 1 << 1;
pub const SIFT_CDLA_TID_ONLY: u16 = 1 << 2;
pub const SIFT_CDLA_DIRTY_SCOPE: u16 = 1 << 3;
pub const SIFT_CDLA_INDEXED_DIR: u16 = 1 << 4;
pub const SIFT_CDLA_KNOWN: u16 = SIFT_CDLA_DIRTY_TIME0
    | SIFT_CDLA_DIRTY_TIME1
    | SIFT_CDLA_TID_ONLY
    | SIFT_CDLA_DIRTY_SCOPE
    | SIFT_CDLA_INDEXED_DIR;

/// `PartTail` (`PTAL`) ver 1/2.
pub const SIFT_PART_TAIL_MAGIC: u32 = 0x5054_414C;
pub const SIFT_PART_TAIL_VER_LEGACY: u16 = 1;
pub const SIFT_PART_TAIL_VER: u16 = 2;
pub const SIFT_PART_TAIL_LEGACY_SIZE: usize = 88;
pub const SIFT_PART_TAIL_SIZE: usize = 208;
pub const SIFT_L0_BOUNDS_SIZE: usize = 120;

pub const SIFT_L0B_NONEMPTY: u32 = 1 << 0;
pub const SIFT_L0B_HAS_KEYS: u32 = 1 << 1;
pub const SIFT_L0B_HAS_TIME0: u32 = 1 << 2;
pub const SIFT_L0B_HAS_TIME1: u32 = 1 << 3;
pub const SIFT_L0B_FLAGS_KNOWN: u32 =
    SIFT_L0B_NONEMPTY | SIFT_L0B_HAS_KEYS | SIFT_L0B_HAS_TIME0 | SIFT_L0B_HAS_TIME1;

/// `ScopeDir` (`SCPD`).
pub const SIFT_SCOPEDIR_MAGIC: u32 = 0x5343_5044;
pub const SIFT_SCOPEREF_ACTIVE: u8 = 1;
pub const SIFT_SCOPEREF_PREBUILT: u8 = 2;
pub const SIFT_SCOPEREF_LINEAGE: u8 = 4;
pub const SIFT_SCOPEREF_LIVE: u8 = SIFT_SCOPEREF_ACTIVE | SIFT_SCOPEREF_LINEAGE;
pub const SIFT_SCOPEREF_HELD: u8 =
    SIFT_SCOPEREF_ACTIVE | SIFT_SCOPEREF_PREBUILT | SIFT_SCOPEREF_LINEAGE;
pub const SIFT_SCOPE_ORD_MAX: u16 = 65534;
pub const SIFT_SCOPE_LINEAGE_ORD: u16 = SIFT_SCOPE_ORD_MAX;
pub const SIFT_SCOPEDIR_HDR_SIZE: usize = 32;
pub const SIFT_SCOPEREF_SIZE: usize = 16;
pub const SIFT_SCOPEDIR_CAP: usize =
    (SIFT_PAGE_PAYLOAD - SIFT_SCOPEDIR_HDR_SIZE) / SIFT_SCOPEREF_SIZE;

/// `TierDir` (`TRDR` / `TRDI`).
pub const SIFT_TIERDIR_MAGIC: u32 = 0x5452_4452;
pub const SIFT_TIERDIR_INT_MAGIC: u32 = 0x5452_4449;
pub const SIFT_TIERDIR_VERSION: u16 = 1;
pub const SIFT_TIERDIR_TREE_HEIGHT: u16 = 4;
pub const SIFT_TIER_REMOTE_ONLY: u32 = 1 << 0;
pub const SIFT_TIER_LOCAL_CACHE: u32 = 1 << 1;
pub const SIFT_TIER_DELETE_PENDING: u32 = 1 << 2;
pub const SIFT_TIER_OBJ_V2: u32 = 1 << 3;
pub const SIFT_TIER_FLAGS_KNOWN: u32 =
    SIFT_TIER_REMOTE_ONLY | SIFT_TIER_LOCAL_CACHE | SIFT_TIER_DELETE_PENDING | SIFT_TIER_OBJ_V2;
pub const SIFT_TIER_DELETE_GRACE_US: i64 = 3600 * 1_000_000;
pub const SIFT_TIER_MAX_REFS: u32 = 16_777_216;
pub const SIFT_TIERDIR_HDR_SIZE: usize = 32;
pub const SIFT_TIERREF_SIZE: usize = 96;
pub const SIFT_TIERREF_V2_SIZE: usize = 24;
pub const SIFT_TIERDIR_CAP: usize = (SIFT_PAGE_PAYLOAD - SIFT_TIERDIR_HDR_SIZE) / SIFT_TIERREF_SIZE;
pub const SIFT_TIERDIR_KEY_SIZE: usize = 24;
pub const SIFT_TIERDIR_INT_CAP: usize =
    (SIFT_PAGE_PAYLOAD - SIFT_TIERDIR_HDR_SIZE) / SIFT_TIERDIR_KEY_SIZE;

/// Small-L1 threshold matching `sift_part_small` (parts <= 2 MiB).
pub const SIFT_PART_SMALL_BYTES: u64 = 2 << 20;

/// Helper: extracts packed slot index (0..15) from `SiftPartDesc.flags`.
#[inline]
pub const fn part_pack_slot(flags: u16) -> u16 {
    (flags & SIFT_PART_PACK_SLOT_MASK) >> SIFT_PART_PACK_SLOT_SHIFT
}

/// Helper: encodes `SIFT_PART_FLAG_PACKED_SLOT` + slot index into `flags`.
#[inline]
pub const fn part_pack_flags(slot: u16) -> u16 {
    (SIFT_PART_FLAG_PACKED_SLOT as u16) | ((slot & 0xF) << SIFT_PART_PACK_SLOT_SHIFT)
}

/// Helper: returns `true` when `d` carries valid non-empty time bounds for `slot` (0 or 1).
#[inline]
pub const fn part_has_time(d: &SiftPartDesc, slot: usize) -> bool {
    let flag = if slot == 0 {
        SIFT_PART_FLAG_HAS_TIME0 as u16
    } else {
        SIFT_PART_FLAG_HAS_TIME1 as u16
    };
    (d.flags & flag) != 0 && d.time_min[slot] <= d.time_max[slot]
}

mod aux_wire;
mod meta_wire;
mod part_wire;

pub use aux_wire::{
    SiftL0Bounds, SiftManifestScopeRef, SiftPartTailPageData, SiftScopeDirPageData,
    SiftTierDirIntPageData, SiftTierDirKey, SiftTierDirPageData, SiftTierPartRef, SiftTierRefV2,
};
pub use meta_wire::{SiftColMetaPageData, SiftMetaInlineHeader, SiftOwnerRoot};
pub use part_wire::{
    SiftColDeltaAnchor, SiftPartDesc, SiftPartDirKey, SiftPartDirPageData, SiftPartListDeltaHdr,
    SiftPartListPageData, SiftPartitionEntry,
};

// ---------------------------------------------------------------------------
// Compile-time ABI parity assertions matching every C `StaticAssertDecl`
// ---------------------------------------------------------------------------

const _: () = assert!(size_of::<SiftColMetaPageData>() == SIFT_COL_META_SIZE);
const _: () = assert!(offset_of!(SiftColMetaPageData, state_flags) == 36);
const _: () = assert!(offset_of!(SiftColMetaPageData, partdir_root_blk) == 64);
const _: () = assert!(offset_of!(SiftColMetaPageData, fsm_meta_blk) == 72);
const _: () = assert!(offset_of!(SiftColMetaPageData, high_water) == 76);
const _: () = assert!(offset_of!(SiftColMetaPageData, meta_slab_end) == 80);
const _: () = assert!(offset_of!(SiftColMetaPageData, last_shrink_at) == 208);
const _: () = assert!(offset_of!(SiftColMetaPageData, shrink_blocked) == 234);
const _: () = assert!(offset_of!(SiftColMetaPageData, total_l0) == 424);

const _: () = assert!(size_of::<SiftOwnerRoot>() == SIFT_OWNER_ROOT_SIZE);
const _: () = assert!(offset_of!(SiftOwnerRoot, generation) == 8);

const _: () = assert!(size_of::<SiftMetaInlineHeader>() == SIFT_META_INLINE_HDR_SIZE);
const _: () = assert!(
    SIFT_COL_META_SIZE
        + SIFT_OWNER_ROOT_SIZE
        + SIFT_META_INLINE_HDR_SIZE
        + SIFT_META_INLINE_MAX_PARTS * SIFT_PARTENTRY_SIZE
        <= SIFT_PAGE_PAYLOAD
);

const _: () = assert!(size_of::<SiftPartitionEntry>() == SIFT_PARTENTRY_SIZE);
const _: () = assert!(offset_of!(SiftPartitionEntry, manifest_blk) == 88);
const _: () = assert!(offset_of!(SiftPartitionEntry, l0_slab_blk) == 104);
const _: () = assert!(offset_of!(SiftPartitionEntry, pend_del_blk) == 108);
const _: () = assert!(offset_of!(SiftPartitionEntry, flags) == 112);
const _: () = assert!(offset_of!(SiftPartitionEntry, l1_count_low) == 116);
const _: () = assert!(offset_of!(SiftPartitionEntry, l0_count) == 118);

const _: () = assert!(size_of::<SiftPartDirKey>() == SIFT_PARTDIR_KEY_SIZE);
const _: () = assert!(size_of::<SiftPartDirPageData>() == SIFT_PARTDIR_HDR_SIZE);
const _: () = assert!(offset_of!(SiftPartDirPageData, crc32c) == SIFT_PAGE_CRC_OFF);
const _: () = assert!(SIFT_PARTDIR_LEAF_CAP == 42);
const _: () = assert!(SIFT_PARTDIR_INT_CAP == 127);

const _: () = assert!(size_of::<SiftPartDesc>() == SIFT_PARTDESC_SIZE);
const _: () = assert!(offset_of!(SiftPartDesc, part_gen) == 0);
const _: () = assert!(offset_of!(SiftPartDesc, section_flags) == 228);
const _: () = assert!(offset_of!(SiftPartDesc, variant_exact_mask) == 256);
const _: () = assert!(size_of::<SiftPartListPageData>() == SIFT_PARTLIST_HDR_SIZE);
const _: () = assert!(offset_of!(SiftPartListPageData, crc32c) == SIFT_PAGE_CRC_OFF);
const _: () = assert!(size_of::<SiftPartListDeltaHdr>() == SIFT_PARTLIST_DELTA_HDR_SIZE);
const _: () = assert!(SIFT_PARTLIST_CAP == 25);

const _: () = assert!(size_of::<SiftColDeltaAnchor>() == SIFT_COL_DELTA_ANCHOR_SIZE);
const _: () = assert!(offset_of!(SiftColDeltaAnchor, min_xid) == 16);

const _: () = assert!(size_of::<SiftL0Bounds>() == SIFT_L0_BOUNDS_SIZE);
const _: () = assert!(size_of::<SiftPartTailPageData>() == SIFT_PART_TAIL_SIZE);
const _: () = assert!(offset_of!(SiftPartTailPageData, crc32c) == SIFT_PAGE_CRC_OFF);
const _: () = assert!(offset_of!(SiftPartTailPageData, col_delta) == 56);
const _: () = assert!(offset_of!(SiftPartTailPageData, l0_bounds) == SIFT_PART_TAIL_LEGACY_SIZE);

const _: () = assert!(size_of::<SiftManifestScopeRef>() == SIFT_SCOPEREF_SIZE);
const _: () = assert!(size_of::<SiftScopeDirPageData>() == SIFT_SCOPEDIR_HDR_SIZE);
const _: () = assert!(offset_of!(SiftScopeDirPageData, crc32c) == SIFT_PAGE_CRC_OFF);

const _: () = assert!(size_of::<SiftTierRefV2>() == SIFT_TIERREF_V2_SIZE);
const _: () = assert!(size_of::<SiftTierPartRef>() == SIFT_TIERREF_SIZE);
const _: () = assert!(size_of::<SiftTierDirPageData>() == SIFT_TIERDIR_HDR_SIZE);
const _: () = assert!(offset_of!(SiftTierDirPageData, crc32c) == SIFT_PAGE_CRC_OFF);
const _: () = assert!(SIFT_TIERDIR_CAP == 84);
const _: () = assert!(size_of::<SiftTierDirKey>() == SIFT_TIERDIR_KEY_SIZE);
const _: () = assert!(size_of::<SiftTierDirIntPageData>() == SIFT_TIERDIR_HDR_SIZE);
const _: () = assert!(offset_of!(SiftTierDirIntPageData, crc32c) == SIFT_PAGE_CRC_OFF);
const _: () = assert!(SIFT_TIERDIR_INT_CAP >= 336);
