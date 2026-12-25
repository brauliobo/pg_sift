//! `PartDir` and `PartList` wire codecs.

use sift_host::BlockNo;

use super::{
    SIFT_CDLA_KNOWN, SIFT_COL_DELTA_ANCHOR_MAGIC, SIFT_COL_DELTA_ANCHOR_SIZE,
    SIFT_COL_DELTA_ANCHOR_VER, SIFT_MANIFEST_TIME_COLS, SIFT_PACK_COUNT_BASE,
    SIFT_PACKED_MIN_BATCH, SIFT_PARTDESC_SIZE, SIFT_PARTDIR_HDR_SIZE, SIFT_PARTDIR_KEY_SIZE,
    SIFT_PARTENTRY_HAS_HOT_PART, SIFT_PARTENTRY_HAS_TIME0, SIFT_PARTENTRY_HAS_TIME1,
    SIFT_PARTENTRY_HOT_ACTIVE, SIFT_PARTENTRY_L1_HIGH_MASK, SIFT_PARTENTRY_L1_MASK,
    SIFT_PARTENTRY_L1_SUMMARY, SIFT_PARTENTRY_PACK_MASK, SIFT_PARTENTRY_PACK_SHIFT,
    SIFT_PARTENTRY_SIZE, SIFT_PARTENTRY_SMALL_L1_MASK, SIFT_PARTENTRY_SMALL_L1_MAX,
    SIFT_PARTENTRY_SMALL_L1_SHIFT, SIFT_PARTENTRY_TAIL_BACKED, SIFT_PARTLIST_DELTA_HDR_SIZE,
    SIFT_PARTLIST_HDR_SIZE,
};
use crate::bounds::{BoundBytes, ZERO_BOUND};
use crate::le;

// ---------------------------------------------------------------------------
// PartDir & PartList structures
// ---------------------------------------------------------------------------

/// 192-byte partition entry in `PDIR` leaves and Block 0 `MINL`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SiftPartitionEntry {
    pub part_id: u64,
    pub key_lo: BoundBytes,
    pub key_hi: BoundBytes,
    pub manifest_blk: u32,
    pub nparts: u32,
    pub manifest_gen: u64,
    pub l0_slab_blk: u32,
    pub pend_del_blk: u32,
    pub flags: u32,
    pub l1_count_low: u16,
    pub l0_count: u16,
    pub total_rows: u64,
    pub total_dead: u64,
    pub total_bytes: u64,
    pub min_xid: u64,
    pub max_xid: u64,
    pub time_min: [i64; SIFT_MANIFEST_TIME_COLS],
    pub time_max: [i64; SIFT_MANIFEST_TIME_COLS],
}

impl Default for SiftPartitionEntry {
    fn default() -> Self {
        Self::empty(1, ZERO_BOUND, ZERO_BOUND, false)
    }
}

impl SiftPartitionEntry {
    pub const WIRE_SIZE: usize = SIFT_PARTENTRY_SIZE;

    pub fn empty(part_id: u64, key_lo: BoundBytes, key_hi: BoundBytes, tail_backed: bool) -> Self {
        let invalid = BlockNo::INVALID.as_u32();
        let mut e = Self {
            part_id,
            key_lo,
            key_hi,
            manifest_blk: invalid,
            l0_slab_blk: invalid,
            pend_del_blk: invalid,
            time_min: [i64::MAX; SIFT_MANIFEST_TIME_COLS],
            time_max: [i64::MIN; SIFT_MANIFEST_TIME_COLS],
            nparts: 0,
            manifest_gen: 0,
            flags: 0,
            l1_count_low: 0,
            l0_count: 0,
            total_rows: 0,
            total_dead: 0,
            total_bytes: 0,
            min_xid: 0,
            max_xid: 0,
        };
        if tail_backed {
            e.encode_tail(BlockNo::INVALID);
        }
        e.reset_no_parts();
        e
    }

    pub fn reset_no_parts(&mut self) {
        self.flags = (self.flags & !SIFT_PARTENTRY_HOT_ACTIVE)
            | SIFT_PARTENTRY_HAS_TIME0
            | SIFT_PARTENTRY_HAS_TIME1;
        self.nparts = 0;
        self.l0_count = 0;
        self.total_rows = 0;
        self.total_dead = 0;
        self.total_bytes = 0;
        self.min_xid = 0;
        self.max_xid = 0;
        self.set_l1_summary(0, 0, false);
        self.set_pack_count(0);
        self.time_min = [i64::MAX; SIFT_MANIFEST_TIME_COLS];
        self.time_max = [i64::MIN; SIFT_MANIFEST_TIME_COLS];
    }

    #[inline]
    pub const fn is_tail_backed(&self) -> bool {
        (self.flags & SIFT_PARTENTRY_TAIL_BACKED) != 0
    }

    #[inline]
    pub const fn disk_tail_blk(&self) -> BlockNo {
        if self.is_tail_backed() {
            BlockNo::new(self.pend_del_blk)
        } else {
            BlockNo::INVALID
        }
    }

    #[inline]
    pub fn encode_tail(&mut self, tail_blk: BlockNo) {
        self.flags |= SIFT_PARTENTRY_TAIL_BACKED;
        self.l0_slab_blk = BlockNo::INVALID.as_u32();
        self.pend_del_blk = tail_blk.as_u32();
    }

    #[inline]
    pub const fn has_l1_count(&self) -> bool {
        (self.flags & SIFT_PARTENTRY_L1_SUMMARY) != 0
    }

    #[inline]
    pub const fn l1_count(&self) -> u32 {
        (self.flags & SIFT_PARTENTRY_L1_HIGH_MASK) | (self.l1_count_low as u32)
    }

    #[inline]
    pub const fn small_l1_count(&self) -> u32 {
        (self.flags & SIFT_PARTENTRY_SMALL_L1_MASK) >> SIFT_PARTENTRY_SMALL_L1_SHIFT
    }

    #[inline]
    pub const fn has_hot_part(&self) -> bool {
        if self.has_l1_count() {
            (self.flags & SIFT_PARTENTRY_HAS_HOT_PART) != 0
        } else {
            self.l1_count_low != 0
        }
    }

    #[inline]
    pub fn set_l1_summary(&mut self, count: u32, small: u32, hot: bool) {
        self.l1_count_low = count as u16;
        let clamped_small = small.min(SIFT_PARTENTRY_SMALL_L1_MAX);
        self.flags = (self.flags & !SIFT_PARTENTRY_L1_MASK)
            | SIFT_PARTENTRY_L1_SUMMARY
            | (count & SIFT_PARTENTRY_L1_HIGH_MASK)
            | (clamped_small << SIFT_PARTENTRY_SMALL_L1_SHIFT)
            | if hot { SIFT_PARTENTRY_HAS_HOT_PART } else { 0 };
    }

    #[inline]
    pub const fn pack_count(&self) -> u32 {
        let raw = (self.flags & SIFT_PARTENTRY_PACK_MASK) >> SIFT_PARTENTRY_PACK_SHIFT;
        if raw != 0 {
            raw - 1
        } else {
            let non_l0 = self.nparts.saturating_sub(self.l0_count as u32);
            if non_l0 < SIFT_PACKED_MIN_BATCH {
                non_l0
            } else {
                SIFT_PACKED_MIN_BATCH
            }
        }
    }

    #[inline]
    pub fn set_pack_count(&mut self, count: u32) {
        let clamped = count.min(SIFT_PACKED_MIN_BATCH);
        self.flags =
            (self.flags & !SIFT_PARTENTRY_PACK_MASK) | ((clamped + 1) << SIFT_PARTENTRY_PACK_SHIFT);
    }

    #[inline]
    pub const fn bounds_time0(&self) -> bool {
        let no_mutable = if self.is_tail_backed() {
            !self.disk_tail_blk().is_valid()
        } else {
            self.l0_slab_blk == BlockNo::INVALID.as_u32()
        };
        no_mutable && (self.flags & SIFT_PARTENTRY_HAS_TIME0) != 0
    }

    #[inline]
    pub fn refresh_hot_active(&mut self) {
        let active = if self.is_tail_backed() {
            self.has_hot_part() || self.disk_tail_blk().is_valid()
        } else {
            self.has_hot_part() || self.l0_slab_blk != BlockNo::INVALID.as_u32()
        };
        if active {
            self.flags |= SIFT_PARTENTRY_HOT_ACTIVE;
        } else {
            self.flags &= !SIFT_PARTENTRY_HOT_ACTIVE;
        }
    }

    #[inline]
    pub const fn structurally_unchanged(&self, other: &Self) -> bool {
        self.part_id == other.part_id
            && self.manifest_gen == other.manifest_gen
            && self.manifest_blk == other.manifest_blk
            && self.l0_slab_blk == other.l0_slab_blk
            && self.pend_del_blk == other.pend_del_blk
            && self.flags == other.flags
    }
}

le::impl_wire_codec!(SiftPartitionEntry, SiftPartitionEntry::WIRE_SIZE, {
    part_id,
    key_lo,
    key_hi,
    manifest_blk,
    nparts,
    manifest_gen,
    l0_slab_blk,
    pend_del_blk,
    flags,
    l1_count_low,
    l0_count,
    total_rows,
    total_dead,
    total_bytes,
    min_xid,
    max_xid,
    time_min,
    time_max,
});

/// 64-byte interior `PDIR` child key.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SiftPartDirKey {
    pub child_blk: u32,
    pub pack_count: u32,
    pub key_lo: BoundBytes,
    pub time0_min: i64,
    pub time0_max: i64,
}

impl Default for SiftPartDirKey {
    fn default() -> Self {
        Self {
            child_blk: BlockNo::INVALID.as_u32(),
            pack_count: SIFT_PACK_COUNT_BASE,
            key_lo: ZERO_BOUND,
            time0_min: i64::MAX,
            time0_max: i64::MIN,
        }
    }
}

impl SiftPartDirKey {
    pub const WIRE_SIZE: usize = SIFT_PARTDIR_KEY_SIZE;

    #[inline]
    pub const fn decoded_pack_count(&self) -> u32 {
        if self.pack_count >= SIFT_PACK_COUNT_BASE {
            self.pack_count - SIFT_PACK_COUNT_BASE
        } else {
            SIFT_PACKED_MIN_BATCH
        }
    }
}

le::impl_wire_codec!(SiftPartDirKey, SiftPartDirKey::WIRE_SIZE, {
    child_blk,
    pack_count,
    key_lo,
    time0_min,
    time0_max,
});

/// 24-byte `PDIR` page header.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftPartDirPageData {
    pub magic: u32,
    pub level: u16,
    pub nentries: u16,
    pub crc32c: u32,
    pub pack_count: u32,
    pub manifest_version: u64,
}

impl SiftPartDirPageData {
    pub const WIRE_SIZE: usize = SIFT_PARTDIR_HDR_SIZE;
}

le::impl_wire_codec!(SiftPartDirPageData, SiftPartDirPageData::WIRE_SIZE, {
    magic,
    level,
    nentries,
    crc32c,
    pack_count,
    manifest_version,
});

/// 312-byte part descriptor in `PLST` pages (`SiftPartDesc`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SiftPartDesc {
    pub part_gen: u64,
    pub level: u8,
    pub ext_flags: u8,
    pub flags: u16,
    pub header_blk: u32,
    pub dv_blk: u32,
    pub dv_nblocks: u32,
    pub dv_gen: u64,
    pub min_xid: u64,
    pub max_xid: u64,
    pub dv_max_xid: u64,
    pub nrows: u64,
    pub ndead: u64,
    pub nbytes: u64,
    pub key_lo: BoundBytes,
    pub key_hi: BoundBytes,
    pub time_min: [i64; SIFT_MANIFEST_TIME_COLS],
    pub time_max: [i64; SIFT_MANIFEST_TIME_COLS],
    pub tid_min: u64,
    pub tid_max: u64,
    pub col_delta_blk: u32,
    pub col_delta_nblocks: u32,
    pub col_delta_gen: u64,
    pub ngranules: u32,
    pub section_flags: u32,
    pub dv_nrows: u64,
    pub dv_time_min: i64,
    pub dv_time_max: i64,
    pub variant_exact_mask: u64,
    pub member_min: i64,
    pub member_max: i64,
    pub member_bloom: [u64; 4],
}

impl Default for SiftPartDesc {
    fn default() -> Self {
        Self {
            part_gen: 0,
            level: 0,
            ext_flags: 0,
            flags: 0,
            header_blk: BlockNo::INVALID.as_u32(),
            dv_blk: BlockNo::INVALID.as_u32(),
            dv_nblocks: 0,
            dv_gen: 0,
            min_xid: 0,
            max_xid: 0,
            dv_max_xid: 0,
            nrows: 0,
            ndead: 0,
            nbytes: 0,
            key_lo: ZERO_BOUND,
            key_hi: ZERO_BOUND,
            time_min: [i64::MAX; SIFT_MANIFEST_TIME_COLS],
            time_max: [i64::MIN; SIFT_MANIFEST_TIME_COLS],
            tid_min: 0,
            tid_max: 0,
            col_delta_blk: BlockNo::INVALID.as_u32(),
            col_delta_nblocks: 0,
            col_delta_gen: 0,
            ngranules: 0,
            section_flags: 0,
            dv_nrows: 0,
            dv_time_min: i64::MAX,
            dv_time_max: i64::MIN,
            variant_exact_mask: 0,
            member_min: i64::MAX,
            member_max: i64::MIN,
            member_bloom: [0u64; 4],
        }
    }
}

impl SiftPartDesc {
    pub const WIRE_SIZE: usize = SIFT_PARTDESC_SIZE;

    #[inline]
    pub const fn tid_excludes(&self, lo: u64, hi: u64) -> bool {
        self.tid_max != 0 && (self.tid_max < lo || self.tid_min > hi)
    }
}

le::impl_wire_codec!(SiftPartDesc, SiftPartDesc::WIRE_SIZE, {
    part_gen,
    level,
    ext_flags,
    flags,
    header_blk,
    dv_blk,
    dv_nblocks,
    dv_gen,
    min_xid,
    max_xid,
    dv_max_xid,
    nrows,
    ndead,
    nbytes,
    key_lo,
    key_hi,
    time_min,
    time_max,
    tid_min,
    tid_max,
    col_delta_blk,
    col_delta_nblocks,
    col_delta_gen,
    ngranules,
    section_flags,
    dv_nrows,
    dv_time_min,
    dv_time_max,
    variant_exact_mask,
    member_min,
    member_max,
    member_bloom,
});

/// 32-byte `PLST` page header.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftPartListPageData {
    pub magic: u32,
    pub nparts: u16,
    pub flags: u16,
    pub crc32c: u32,
    pub next_blk: u32,
    pub part_id: u64,
    pub manifest_gen: u64,
}

impl SiftPartListPageData {
    pub const WIRE_SIZE: usize = SIFT_PARTLIST_HDR_SIZE;
}

le::impl_wire_codec!(SiftPartListPageData, SiftPartListPageData::WIRE_SIZE, {
    magic,
    nparts,
    flags,
    crc32c,
    next_blk,
    part_id,
    manifest_gen,
});

/// 32-byte Format 2.1 append-only `PartList` delta header (`SiftPartListDeltaHdr`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftPartListDeltaHdr {
    pub prev_gen: u64,
    pub delta_depth: u16,
    pub ndrop: u16,
    pub nadd: u16,
    pub nupdate: u16,
    pub pad: [u32; 4],
}

impl SiftPartListDeltaHdr {
    pub const WIRE_SIZE: usize = SIFT_PARTLIST_DELTA_HDR_SIZE;
}

le::impl_wire_codec!(SiftPartListDeltaHdr, SiftPartListDeltaHdr::WIRE_SIZE, {
    prev_gen,
    delta_depth,
    ndrop,
    nadd,
    nupdate,
    pad,
});

/// 32-byte partition column-delta chain anchor (`CDLA`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SiftColDeltaAnchor {
    pub magic: u32,
    pub version: u16,
    pub npages: u16,
    pub delta_head_blkno: u32,
    pub flags: u16,
    pub pad: u16,
    pub min_xid: u64,
    pub max_xid: u64,
}

impl Default for SiftColDeltaAnchor {
    fn default() -> Self {
        Self::none()
    }
}

impl SiftColDeltaAnchor {
    pub const WIRE_SIZE: usize = SIFT_COL_DELTA_ANCHOR_SIZE;

    #[inline]
    pub const fn none() -> Self {
        Self {
            magic: SIFT_COL_DELTA_ANCHOR_MAGIC,
            version: SIFT_COL_DELTA_ANCHOR_VER,
            npages: 0,
            delta_head_blkno: BlockNo::INVALID.as_u32(),
            flags: 0,
            pad: 0,
            min_xid: 0,
            max_xid: 0,
        }
    }

    #[inline]
    pub const fn has_chain(&self) -> bool {
        self.delta_head_blkno != BlockNo::INVALID.as_u32()
    }

    #[inline]
    pub const fn is_sane(&self) -> bool {
        self.magic == SIFT_COL_DELTA_ANCHOR_MAGIC
            && self.version == SIFT_COL_DELTA_ANCHOR_VER
            && self.pad == 0
            && (self.flags & !SIFT_CDLA_KNOWN) == 0
            && if self.has_chain() {
                self.npages >= 1
            } else {
                self.npages == 0
            }
    }
}

le::impl_wire_codec!(SiftColDeltaAnchor, SiftColDeltaAnchor::WIRE_SIZE, {
    magic,
    version,
    npages,
    delta_head_blkno,
    flags,
    pad,
    min_xid,
    max_xid,
});
