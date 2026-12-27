//! Exact Format 2.0–2.5 FSM on-disk wire constants, `#[repr(C)]` structs,
//! little-endian codecs, and compile-time ABI assertions matching
//! `src/core/f2/fsm/{fsm.h,int.h}`.

use core::mem::{offset_of, size_of};

use sift_abi::SIFT_RS_BLCKSZ;
use sift_f2_wire::page::{BLCKSZ, SIFT_F2_LOCK_FLOOR, SIFT_PAGE_PAYLOAD};
use sift_host::{BlockNo, SiftError};

/// `"FSM2"` magic on Block 1 root and `SIFT_PT_FSM_PAGE` list/queue pages.
pub const SIFT_FSM_MAGIC: u32 = 0x4653_4D32;
/// `"FSLB"` magic on `SIFT_PT_FSM_SLABS` slab chain pages.
pub(crate) const SIFT_FSM_CHAIN_MAGIC: u32 = 0x4653_4C42;
/// Current Format 2 FSM root version.
pub const SIFT_FSM_VERSION: u16 = 3;

/// Number of power-of-two data extent size classes (`1..=1024` blocks, `2^0..2^10`).
pub const SIFT_FSM_NCLASSES: usize = 11;
/// Size class identifier for MVCC quarantine queue pages.
pub const SIFT_FSM_CLASS_QUEUE: u16 = SIFT_FSM_NCLASSES as u16;
/// Size class identifier for the structural reclaim queue (Format 2.1+, bit-51 head offset in 2.4+).
pub const SIFT_FSM_CLASS_STRUCT_Q: u16 = SIFT_FSM_CLASS_QUEUE + 1;

/// Width of a metadata lease pool window (`pool_mask` has 32 bits).
pub const SIFT_FSM_POOL_SPAN: u32 = 32;
/// Maximum single extent size in blocks (`1 << 10 == 1024`).
pub const SIFT_FSM_MAX_EXTENT: u32 = class_blocks(SIFT_FSM_NCLASSES - 1);
/// Maximum blocks in one metadata slab (4 × 64-bit bitmap words).
pub const SIFT_FSM_META_SLAB: u32 = 256;
/// Blocks in the first and second metadata slabs before doubling up to 256.
pub const SIFT_FSM_SLAB_FIRST: u32 = 8;
/// Doubling steps from `SIFT_FSM_SLAB_FIRST` to `SIFT_FSM_META_SLAB`.
pub(crate) const SIFT_FSM_SLAB_GROWTH: u32 = 5;

/// Free metadata pages kept below rehomed slabs for one commit's CoW path.
pub(crate) const SIFT_FSM_REHOME_SLACK: u32 = 4;

/// Reserve of free metadata blocks kept for larger relations (`nslabs > 3`).
pub(crate) const SIFT_FSM_META_RESERVE: u32 = 16;
/// Reserve for small relations (`nslabs <= 3`), also used as hysteresis grow floor.
pub(crate) const SIFT_FSM_SMALL_META_RESERVE: u32 = 8;
/// Hysteresis grow threshold: larger relations trim to 16 and grow below 8.
pub(crate) const SIFT_FSM_META_GROW_RESERVE: u32 = SIFT_FSM_SMALL_META_RESERVE;
/// Slab count threshold separating small reserve (8) from normal reserve (16).
pub(crate) const SIFT_FSM_SMALL_SLAB_LIMIT: u32 = 3;
/// Slabs retained on a quiet relation (first slab + one warm slab).
pub const SIFT_FSM_KEEP_SLABS: u32 = 2;

/// Small-extent classes (`1` and `2` blocks) avoided until last during stream alloc.
pub(crate) const SIFT_FSM_SMALL_CLASS: usize = 2;
/// Max extents of one normal class consumed per stream allocation step.
pub(crate) const SIFT_FSM_REUSE_PIECES: u32 = 64;
/// Max extents of a small class (`< SIFT_FSM_SMALL_CLASS`) per stream allocation step.
pub(crate) const SIFT_FSM_SMALL_PIECES: u32 = 4;

/// Standby-safe quarantine pressure divisor (release at raw horizon above 1/10 of relation).
pub(crate) const SIFT_FSM_LAG_PRESSURE_DIV: u64 = 10;
/// Floor on standby-safe quarantine lag pressure in blocks.
pub(crate) const SIFT_FSM_LAG_MIN_BLOCKS: u64 = 64;
/// Max pages reclaimed per online structural queue batch.
pub const SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES: u32 = 64;
/// Max empty slabs recycled per online structural reclaim pass.
pub(crate) const SIFT_FSM_STRUCT_RECYCLE_MAX_SLABS: u32 = 4;

/// Backpressure percentage of live blocks held in MVCC quarantine.
pub(crate) const SIFT_FSM_PIN_BACKPRESSURE_PCT: u64 = 30;
/// Minimum quarantined blocks before backpressure triggers.
pub(crate) const SIFT_FSM_PIN_MIN_BLOCKS: u64 = 32;

/// Tail shrink thresholds and lock-retry limits (`src/core/f2/fsm/fsm.h`).
pub const SIFT_TAIL_SHRINK_FREE_PCT: u64 = 3;
pub const SIFT_TAIL_SHRINK_MIN_BLOCKS: u64 = 4;

/// Number of sliding coalescing window classes tracked in `SiftFsmRootV2`.
pub const SIFT_FSM_WINDOW_CLASSES: usize = 3;

/// `SiftFsmPageData.flags` bit: page belongs to a deferred queue (`QUEUE` or `STRUCT_Q`).
pub const SIFT_FSM_PAGE_DEFERRED: u16 = 1 << 0;
/// `SiftFsmPageData.flags` bit: page is a detached structural batch page.
pub const SIFT_FSM_PAGE_STRUCT_BATCH: u16 = 1 << 1;
/// `SiftFsmPageData.flags` bit: quarantine page carries trailing `SiftQueueDirectory`.
pub const SIFT_FSM_PAGE_DIRECTORY: u16 = 1 << 2;

/// Exact wire sizes & payload offsets matching `StaticAssertDecl` in `fsm.h` / `int.h`.
pub(crate) const SIFT_FSM_META_SIZE: usize = 136;
pub(crate) const SIFT_FSM_SLAB_SIZE: usize = 40;
pub(crate) const SIFT_FSM_SLAB_TABLE_HDR_SIZE: usize = 8;
pub const SIFT_FSM_SLABS_OFF: usize = SIFT_FSM_META_SIZE;
pub(crate) const SIFT_FSM_SLAB_ARRAY_OFF: usize = SIFT_FSM_SLABS_OFF + SIFT_FSM_SLAB_TABLE_HDR_SIZE;
pub(crate) const SIFT_FSM_ROOT_V2_SIZE: usize = 24;
pub(crate) const SIFT_FSM_STRUCT_QUEUE_SIZE: usize = 32;
pub(crate) const SIFT_FSM_STRUCT_FENCE_BYTES: usize = 16;

pub const SIFT_FSM_STAMP_OFF: usize = SIFT_PAGE_PAYLOAD - 8;
pub const SIFT_FSM_ROOT_V2_OFF: usize = SIFT_FSM_STAMP_OFF - SIFT_FSM_ROOT_V2_SIZE;
pub const SIFT_FSM_STRUCT_OFF: usize = SIFT_FSM_ROOT_V2_OFF - SIFT_FSM_STRUCT_QUEUE_SIZE;
pub const SIFT_FSM_STRUCT_FENCE_OFF: usize = SIFT_FSM_STRUCT_OFF - SIFT_FSM_STRUCT_FENCE_BYTES;
pub const SIFT_FSM_ROOT_SLABS_V3: usize =
    (SIFT_FSM_STRUCT_OFF - SIFT_FSM_SLAB_ARRAY_OFF) / SIFT_FSM_SLAB_SIZE;
pub const SIFT_FSM_ROOT_SLABS: usize =
    (SIFT_FSM_STRUCT_FENCE_OFF - SIFT_FSM_SLAB_ARRAY_OFF) / SIFT_FSM_SLAB_SIZE;

pub(crate) const SIFT_FSM_CHAIN_HDR_SIZE: usize = 16;
pub(crate) const SIFT_FSM_CHAIN_SLAB_ARRAY_OFF: usize =
    SIFT_FSM_CHAIN_HDR_SIZE + SIFT_FSM_SLAB_TABLE_HDR_SIZE;
pub const SIFT_FSM_CHAIN_SLABS: usize =
    (SIFT_PAGE_PAYLOAD - SIFT_FSM_CHAIN_SLAB_ARRAY_OFF) / SIFT_FSM_SLAB_SIZE;

pub(crate) const SIFT_FSM_EXTENT_SIZE: usize = 16;
pub(crate) const SIFT_FSM_PAGE_HDR_SIZE: usize = 24;
pub const SIFT_FSM_PAGE_CAP: usize =
    (SIFT_PAGE_PAYLOAD - SIFT_FSM_PAGE_HDR_SIZE) / SIFT_FSM_EXTENT_SIZE;
pub const SIFT_FSM_QUEUE_CAP: usize = SIFT_FSM_PAGE_CAP - 3;
pub(crate) const SIFT_QUEUE_DIRECTORY_SIZE: usize = 40;

/// Exact byte offsets in `SiftColMetaPageData` (Block 0, 432 bytes) read/written by FSM.
pub(crate) const SIFT_COL_META_WIRE_SIZE: usize = 432;
pub(crate) const SIFT_COL_META_PARTDIR_ROOT_OFF: usize = 64;
pub(crate) const SIFT_COL_META_FSM_BLK_OFF: usize = 72;
pub(crate) const SIFT_COL_META_HIGH_WATER_OFF: usize = 76;
pub(crate) const SIFT_COL_META_SLAB_END_OFF: usize = 80;
pub(crate) const SIFT_COL_META_LAST_SHRINK_AT_OFF: usize = 208;
pub(crate) const SIFT_COL_META_SHRINK_BLOCKED_OFF: usize = 234;

/// Sentinel invalid PostgreSQL `FullTransactionId` (0).
pub const INVALID_FULL_XID: u64 = 0;

/// Returns the block count (`1 << cls`) for size class `cls`.
#[inline]
pub const fn class_blocks(cls: usize) -> u32 {
    1u32 << cls
}

/// Largest size class `c` whose block count `<= nblocks` (`nblocks >= 1`).
#[inline]
pub const fn class_floor(nblocks: u64) -> usize {
    let mut c = SIFT_FSM_NCLASSES - 1;
    while (class_blocks(c) as u64) > nblocks {
        c -= 1;
    }
    c
}

/// Smallest size class `c` whose block count `>= nblocks`, or `Err(Limit)`.
pub(crate) fn class_ceil(nblocks: u32) -> Result<usize, SiftError> {
    if nblocks == 0 {
        return Err(SiftError::InvalidParam {
            msg: "extent allocation size must be non-zero".to_owned(),
        });
    }
    for c in 0..SIFT_FSM_NCLASSES {
        if nblocks <= class_blocks(c) {
            return Ok(c);
        }
    }
    Err(SiftError::limit(
        format!(
            "sift: an extent of {nblocks} blocks is more than the {SIFT_FSM_MAX_EXTENT} of the largest size class"
        ),
        "Ask for several extents (alloc_stream).",
    ))
}

/// Checks `start + n < SIFT_F2_LOCK_FLOOR` (`sift_fsm_high_water_check`).
pub fn high_water_check(start: BlockNo, n: u32) -> Result<(), SiftError> {
    let end = u64::from(start.as_u32()) + u64::from(n);
    if end >= u64::from(SIFT_F2_LOCK_FLOOR) {
        return Err(SiftError::limit(
            format!("sift index cannot grow past {SIFT_F2_LOCK_FLOOR} blocks"),
            "Split the table, or partition it, so that each index is smaller.",
        ));
    }
    Ok(())
}

/// Shrink blocker enum mirroring `enum SiftShrinkBlock` in `src/core/ffi.h`.
#[repr(u16)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum SiftShrinkBlock {
    #[default]
    Open = 0,
    Standby = 1,
    Lock = 2,
    Snapshot = 3,
    TailPinned = 4,
    MetaSlabPinned = 5,
    BelowThreshold = 6,
}

impl SiftShrinkBlock {
    pub const fn from_u16(raw: u16) -> Option<Self> {
        match raw {
            0 => Some(Self::Open),
            1 => Some(Self::Standby),
            2 => Some(Self::Lock),
            3 => Some(Self::Snapshot),
            4 => Some(Self::TailPinned),
            5 => Some(Self::MetaSlabPinned),
            6 => Some(Self::BelowThreshold),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "none",
            Self::Standby => "standby",
            Self::Lock => "lock",
            Self::Snapshot => "snapshot",
            Self::TailPinned => "tail_pinned",
            Self::MetaSlabPinned => "meta_slab_pinned",
            Self::BelowThreshold => "below_threshold",
        }
    }
}

/// 136-byte FSM root header mirroring `SiftFsmMetaPageData` in `src/core/f2/fsm/fsm.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SiftFsmMetaPageData {
    pub magic: u32,
    pub version: u16,
    pub window_first: u8,
    pub window_target: u8,
    pub crc32c: u32,
    pub pool_lo: u32,
    pub class_head: [u32; SIFT_FSM_NCLASSES],
    pub class_free_extents: [u32; SIFT_FSM_NCLASSES],
    pub swept_start: u32,
    pub meta_free_count: u32,
    pub quarantine_head: u32,
    pub quarantine_tail: u32,
    pub quarantine_extents: u32,
    pub pool_mask: u32,
    pub quarantine_blocks: u64,
}

impl Default for SiftFsmMetaPageData {
    fn default() -> Self {
        Self {
            magic: SIFT_FSM_MAGIC,
            version: SIFT_FSM_VERSION,
            window_first: 0,
            window_target: 0,
            crc32c: 0,
            pool_lo: 0,
            class_head: [BlockNo::INVALID.as_u32(); SIFT_FSM_NCLASSES],
            class_free_extents: [0; SIFT_FSM_NCLASSES],
            swept_start: 0,
            meta_free_count: 0,
            quarantine_head: BlockNo::INVALID.as_u32(),
            quarantine_tail: BlockNo::INVALID.as_u32(),
            quarantine_extents: 0,
            pool_mask: 0,
            quarantine_blocks: 0,
        }
    }
}

impl SiftFsmMetaPageData {
    pub fn decode(buf: &[u8]) -> Result<Self, SiftError> {
        if buf.len() < SIFT_FSM_META_SIZE {
            return Err(SiftError::CorruptIndex {
                msg: "FSM root header truncated".to_owned(),
                detail: format!("need {SIFT_FSM_META_SIZE} bytes, got {}", buf.len()),
            });
        }
        let mut class_head = [0u32; SIFT_FSM_NCLASSES];
        let mut class_free_extents = [0u32; SIFT_FSM_NCLASSES];
        for (i, slot) in class_head.iter_mut().enumerate() {
            *slot = le_u32(buf, 16 + i * 4);
        }
        for (i, slot) in class_free_extents.iter_mut().enumerate() {
            *slot = le_u32(buf, 60 + i * 4);
        }
        Ok(Self {
            magic: le_u32(buf, 0),
            version: le_u16(buf, 4),
            window_first: buf[6],
            window_target: buf[7],
            crc32c: le_u32(buf, 8),
            pool_lo: le_u32(buf, 12),
            class_head,
            class_free_extents,
            swept_start: le_u32(buf, 104),
            meta_free_count: le_u32(buf, 108),
            quarantine_head: le_u32(buf, 112),
            quarantine_tail: le_u32(buf, 116),
            quarantine_extents: le_u32(buf, 120),
            pool_mask: le_u32(buf, 124),
            quarantine_blocks: le_u64(buf, 128),
        })
    }

    pub fn encode(&self, dst: &mut [u8]) -> Result<(), SiftError> {
        if dst.len() < SIFT_FSM_META_SIZE {
            return Err(SiftError::InvalidParam {
                msg: "FSM root header destination too short".to_owned(),
            });
        }
        put_le_u32(dst, 0, self.magic);
        put_le_u16(dst, 4, self.version);
        dst[6] = self.window_first;
        dst[7] = self.window_target;
        put_le_u32(dst, 8, self.crc32c);
        put_le_u32(dst, 12, self.pool_lo);
        for (i, &h) in self.class_head.iter().enumerate() {
            put_le_u32(dst, 16 + i * 4, h);
        }
        for (i, &c) in self.class_free_extents.iter().enumerate() {
            put_le_u32(dst, 60 + i * 4, c);
        }
        put_le_u32(dst, 104, self.swept_start);
        put_le_u32(dst, 108, self.meta_free_count);
        put_le_u32(dst, 112, self.quarantine_head);
        put_le_u32(dst, 116, self.quarantine_tail);
        put_le_u32(dst, 120, self.quarantine_extents);
        put_le_u32(dst, 124, self.pool_mask);
        put_le_u64(dst, 128, self.quarantine_blocks);
        Ok(())
    }

    /// Total free blocks across all 11 size classes (`sift_fsm_root_reusable`).
    #[inline]
    pub fn reusable_blocks(&self) -> u64 {
        let mut total = 0u64;
        for (k, &cnt) in self.class_free_extents.iter().enumerate() {
            total += u64::from(cnt) * u64::from(class_blocks(k));
        }
        total
    }
}

/// 40-byte metadata slab descriptor mirroring `SiftFsmSlab` in `src/core/f2/fsm/fsm.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftFsmSlab {
    pub start: u32,
    pub nblocks: u32,
    pub free: [u64; (SIFT_FSM_META_SLAB as usize) / 64],
}

impl SiftFsmSlab {
    pub fn decode(buf: &[u8]) -> Result<Self, SiftError> {
        if buf.len() < SIFT_FSM_SLAB_SIZE {
            return Err(SiftError::CorruptIndex {
                msg: "SiftFsmSlab truncated".to_owned(),
                detail: format!("need {SIFT_FSM_SLAB_SIZE} bytes, got {}", buf.len()),
            });
        }
        Ok(Self {
            start: le_u32(buf, 0),
            nblocks: le_u32(buf, 4),
            free: [
                le_u64(buf, 8),
                le_u64(buf, 16),
                le_u64(buf, 24),
                le_u64(buf, 32),
            ],
        })
    }

    pub fn encode(&self, dst: &mut [u8]) -> Result<(), SiftError> {
        if dst.len() < SIFT_FSM_SLAB_SIZE {
            return Err(SiftError::InvalidParam {
                msg: "SiftFsmSlab destination too short".to_owned(),
            });
        }
        put_le_u32(dst, 0, self.start);
        put_le_u32(dst, 4, self.nblocks);
        for (i, &w) in self.free.iter().enumerate() {
            put_le_u64(dst, 8 + i * 8, w);
        }
        Ok(())
    }
}

/// 24-byte root v2 summary trailer at payload offset 8120 (`SiftFsmRootV2`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SiftFsmRootV2 {
    pub quarantine_min_safexid: u64,
    pub quarantine_min_count: u32,
    pub window_prev: [u32; SIFT_FSM_WINDOW_CLASSES],
}

impl Default for SiftFsmRootV2 {
    fn default() -> Self {
        Self {
            quarantine_min_safexid: INVALID_FULL_XID,
            quarantine_min_count: 0,
            window_prev: [BlockNo::INVALID.as_u32(); SIFT_FSM_WINDOW_CLASSES],
        }
    }
}

impl SiftFsmRootV2 {
    pub fn decode(buf: &[u8]) -> Result<Self, SiftError> {
        if buf.len() < SIFT_FSM_ROOT_V2_SIZE {
            return Err(SiftError::CorruptIndex {
                msg: "SiftFsmRootV2 trailer truncated".to_owned(),
                detail: String::new(),
            });
        }
        Ok(Self {
            quarantine_min_safexid: le_u64(buf, 0),
            quarantine_min_count: le_u32(buf, 8),
            window_prev: [le_u32(buf, 12), le_u32(buf, 16), le_u32(buf, 20)],
        })
    }

    pub fn encode(&self, dst: &mut [u8]) -> Result<(), SiftError> {
        if dst.len() < SIFT_FSM_ROOT_V2_SIZE {
            return Err(SiftError::InvalidParam {
                msg: "SiftFsmRootV2 destination too short".to_owned(),
            });
        }
        put_le_u64(dst, 0, self.quarantine_min_safexid);
        put_le_u32(dst, 8, self.quarantine_min_count);
        put_le_u32(dst, 12, self.window_prev[0]);
        put_le_u32(dst, 16, self.window_prev[1]);
        put_le_u32(dst, 20, self.window_prev[2]);
        Ok(())
    }
}

/// 32-byte structural reclaim queue trailer at payload offset 8088 (`SiftFsmStructQueue`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SiftFsmStructQueue {
    pub struct_epoch: u64,
    pub head: u32,
    pub tail: u32,
    pub extents: u32,
    pub reserved: u32,
    pub blocks: u64,
}

impl Default for SiftFsmStructQueue {
    fn default() -> Self {
        Self {
            struct_epoch: 0,
            head: BlockNo::INVALID.as_u32(),
            tail: BlockNo::INVALID.as_u32(),
            extents: 0,
            reserved: 0,
            blocks: 0,
        }
    }
}

macro_rules! fsm_wire_codec {
    (
        $ty:ty,
        size = $size:expr,
        trunc = $trunc:expr,
        short = $short:expr,
        fields = [ $( $field:ident : $get:ident / $put:ident => $off:expr ),* $(,)? ]
    ) => {
        impl $ty {
            pub fn decode(buf: &[u8]) -> Result<Self, SiftError> {
                if buf.len() < $size {
                    return Err(SiftError::CorruptIndex {
                        msg: $trunc.to_owned(),
                        detail: String::new(),
                    });
                }
                Ok(Self {
                    $( $field: $get(buf, $off), )*
                })
            }

            pub fn encode(&self, dst: &mut [u8]) -> Result<(), SiftError> {
                if dst.len() < $size {
                    return Err(SiftError::InvalidParam {
                        msg: $short.to_owned(),
                    });
                }
                $( $put(dst, $off, self.$field); )*
                Ok(())
            }
        }
    };
}

fsm_wire_codec!(
    SiftFsmStructQueue,
    size = SIFT_FSM_STRUCT_QUEUE_SIZE,
    trunc = "SiftFsmStructQueue trailer truncated",
    short = "SiftFsmStructQueue destination too short",
    fields = [
        struct_epoch: le_u64 / put_le_u64 => 0,
        head: le_u32 / put_le_u32 => 8,
        tail: le_u32 / put_le_u32 => 12,
        extents: le_u32 / put_le_u32 => 16,
        reserved: le_u32 / put_le_u32 => 20,
        blocks: le_u64 / put_le_u64 => 24,
    ]
);

/// 16-byte structural replay fence trailer at payload offset 8072 (`SiftFsmStructFence`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftFsmStructFence {
    pub epoch: u64,
    pub lsn: u64,
}

fsm_wire_codec!(
    SiftFsmStructFence,
    size = SIFT_FSM_STRUCT_FENCE_BYTES,
    trunc = "SiftFsmStructFence trailer truncated",
    short = "SiftFsmStructFence destination too short",
    fields = [
        epoch: le_u64 / put_le_u64 => 0,
        lsn: le_u64 / put_le_u64 => 8,
    ]
);

/// 16-byte extent entry on `SIFT_PT_FSM_PAGE` pages (`SiftFsmExtent`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftFsmExtent {
    pub start: u32,
    pub nblocks: u32,
    /// Union of `safexid` (MVCC quarantine) and `retire_epoch` (structural queue).
    pub fence: u64,
}

impl SiftFsmExtent {
    #[inline]
    pub const fn new(start: u32, nblocks: u32, fence: u64) -> Self {
        Self {
            start,
            nblocks,
            fence,
        }
    }
}

fsm_wire_codec!(
    SiftFsmExtent,
    size = SIFT_FSM_EXTENT_SIZE,
    trunc = "SiftFsmExtent truncated",
    short = "SiftFsmExtent destination too short",
    fields = [
        start: le_u32 / put_le_u32 => 0,
        nblocks: le_u32 / put_le_u32 => 4,
        fence: le_u64 / put_le_u64 => 8,
    ]
);

/// 40-byte skew-binary queue directory trailer (`SiftQueueDirectory` in `int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SiftQueueDirectory {
    pub min_safexid: u64,
    pub children_min: u64,
    pub children_count: u32,
    pub rank: u32,
    pub right: u32,
    pub after: u32,
    pub repair_tree: u32,
    pub repair_path: u32,
}

impl Default for SiftQueueDirectory {
    fn default() -> Self {
        Self {
            min_safexid: INVALID_FULL_XID,
            children_min: INVALID_FULL_XID,
            children_count: 0,
            rank: 0,
            right: BlockNo::INVALID.as_u32(),
            after: BlockNo::INVALID.as_u32(),
            repair_tree: 0,
            repair_path: 0,
        }
    }
}

fsm_wire_codec!(
    SiftQueueDirectory,
    size = SIFT_QUEUE_DIRECTORY_SIZE,
    trunc = "SiftQueueDirectory truncated",
    short = "SiftQueueDirectory destination too short",
    fields = [
        min_safexid: le_u64 / put_le_u64 => 0,
        children_min: le_u64 / put_le_u64 => 8,
        children_count: le_u32 / put_le_u32 => 16,
        rank: le_u32 / put_le_u32 => 20,
        right: le_u32 / put_le_u32 => 24,
        after: le_u32 / put_le_u32 => 28,
        repair_tree: le_u32 / put_le_u32 => 32,
        repair_path: le_u32 / put_le_u32 => 36,
    ]
);

/// 24-byte `SiftFsmPageData` header (excluding flexible `ext[]` array).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct SiftFsmPageHeader {
    pub magic: u32,
    pub flags: u16,
    pub size_class: u16,
    pub crc32c: u32,
    pub nentries: u32,
    pub next_blk: u32,
    /// For `SIFT_FSM_CLASS_STRUCT_Q`: logical head offset (bit 51 `SIFT_F24_FSM_STRUCT_HEAD`).
    /// For `SIFT_FSM_CLASS_QUEUE`: `(min_count << 16) | min_slot`.
    pub pad: u32,
}

fsm_wire_codec!(
    SiftFsmPageHeader,
    size = SIFT_FSM_PAGE_HDR_SIZE,
    trunc = "SiftFsmPageData header truncated",
    short = "SiftFsmPageData header destination too short",
    fields = [
        magic: le_u32 / put_le_u32 => 0,
        flags: le_u16 / put_le_u16 => 4,
        size_class: le_u16 / put_le_u16 => 6,
        crc32c: le_u32 / put_le_u32 => 8,
        nentries: le_u32 / put_le_u32 => 12,
        next_blk: le_u32 / put_le_u32 => 16,
        pad: le_u32 / put_le_u32 => 20,
    ]
);

impl SiftFsmPageHeader {
    #[inline]
    pub(crate) const fn struct_head(&self) -> u32 {
        if self.size_class == SIFT_FSM_CLASS_STRUCT_Q {
            self.pad
        } else {
            0
        }
    }

    #[inline]
    pub(crate) const fn list_bytes(&self) -> usize {
        let dir_bytes = if (self.flags & SIFT_FSM_PAGE_DIRECTORY) != 0 {
            SIFT_QUEUE_DIRECTORY_SIZE
        } else {
            0
        };
        SIFT_FSM_PAGE_HDR_SIZE
            + ((self.struct_head() as usize) + (self.nentries as usize)) * SIFT_FSM_EXTENT_SIZE
            + dir_bytes
    }
}

/// 16-byte `SiftFsmChainPageData` header (before `SiftFsmSlabTable`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct SiftFsmChainHeader {
    pub magic: u32,
    pub flags: u16,
    pub pad: u16,
    pub crc32c: u32,
    pub pad2: u32,
}

fsm_wire_codec!(
    SiftFsmChainHeader,
    size = SIFT_FSM_CHAIN_HDR_SIZE,
    trunc = "SiftFsmChainPageData header truncated",
    short = "SiftFsmChainPageData header destination too short",
    fields = [
        magic: le_u32 / put_le_u32 => 0,
        flags: le_u16 / put_le_u16 => 4,
        pad: le_u16 / put_le_u16 => 6,
        crc32c: le_u32 / put_le_u32 => 8,
        pad2: le_u32 / put_le_u32 => 12,
    ]
);

pub(crate) fn validate_slab_bounds(slab: &SiftFsmSlab) -> Result<(), SiftError> {
    let end = u64::from(slab.start) + u64::from(slab.nblocks);
    if slab.nblocks == 0 || slab.nblocks > SIFT_FSM_META_SLAB || end > u64::from(u32::MAX) {
        return Err(SiftError::CorruptIndex {
            msg: "Metadata slab descriptor has invalid bounds.".to_owned(),
            detail: format!("start={} nblocks={}", slab.start, slab.nblocks),
        });
    }
    Ok(())
}

pub(crate) use sift_abi::bytes::{u16_at as le_u16, u32_at as le_u32, u64_at as le_u64};

#[inline]
pub(crate) fn le_i64(buf: &[u8], off: usize) -> i64 {
    i64::from_le_bytes([
        buf[off],
        buf[off + 1],
        buf[off + 2],
        buf[off + 3],
        buf[off + 4],
        buf[off + 5],
        buf[off + 6],
        buf[off + 7],
    ])
}

#[inline]
pub(crate) fn put_le_u16(buf: &mut [u8], off: usize, v: u16) {
    buf[off..off + 2].copy_from_slice(&v.to_le_bytes());
}

#[inline]
pub(crate) fn put_le_u32(buf: &mut [u8], off: usize, v: u32) {
    buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

#[inline]
pub(crate) fn put_le_u64(buf: &mut [u8], off: usize, v: u64) {
    buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

#[inline]
pub(crate) fn put_le_i64(buf: &mut [u8], off: usize, v: i64) {
    buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

// Compile-time C ABI parity assertions matching every `StaticAssertDecl` in `fsm.h` & `int.h`.
const _: () = assert!(SIFT_RS_BLCKSZ == BLCKSZ);
const _: () = assert!((SIFT_FSM_SLAB_FIRST << SIFT_FSM_SLAB_GROWTH) == SIFT_FSM_META_SLAB);
const _: () = assert!(size_of::<SiftFsmMetaPageData>() == SIFT_FSM_META_SIZE);
const _: () = assert!(size_of::<SiftFsmSlab>() == SIFT_FSM_SLAB_SIZE);
const _: () = assert!(size_of::<SiftFsmRootV2>() == SIFT_FSM_ROOT_V2_SIZE);
const _: () = assert!(size_of::<SiftFsmStructQueue>() == SIFT_FSM_STRUCT_QUEUE_SIZE);
const _: () = assert!(size_of::<SiftFsmStructFence>() == SIFT_FSM_STRUCT_FENCE_BYTES);
const _: () = assert!(size_of::<SiftFsmExtent>() == SIFT_FSM_EXTENT_SIZE);
const _: () = assert!(size_of::<SiftFsmPageHeader>() == SIFT_FSM_PAGE_HDR_SIZE);
const _: () = assert!(size_of::<SiftFsmChainHeader>() == SIFT_FSM_CHAIN_HDR_SIZE);
const _: () = assert!(size_of::<SiftQueueDirectory>() == SIFT_QUEUE_DIRECTORY_SIZE);
const _: () = assert!(SIFT_QUEUE_DIRECTORY_SIZE <= 3 * SIFT_FSM_EXTENT_SIZE);
const _: () = assert!(SIFT_FSM_STRUCT_FENCE_OFF == 8072);
const _: () = assert!(SIFT_FSM_STRUCT_OFF == 8088);
const _: () = assert!(SIFT_FSM_ROOT_V2_OFF == 8120);
const _: () = assert!(SIFT_FSM_STAMP_OFF == 8144);
const _: () = assert!(SIFT_FSM_ROOT_SLABS == 198);
const _: () = assert!(SIFT_FSM_CHAIN_SLABS == 203);
const _: () = assert!(SIFT_FSM_PAGE_CAP == 508);
const _: () = assert!(SIFT_FSM_QUEUE_CAP == 505);
const _: () = assert!(offset_of!(SiftFsmMetaPageData, crc32c) == 8);
const _: () = assert!(offset_of!(SiftFsmMetaPageData, class_head) == 16);
const _: () = assert!(offset_of!(SiftFsmMetaPageData, class_free_extents) == 60);
const _: () = assert!(offset_of!(SiftFsmMetaPageData, meta_free_count) == 108);
const _: () = assert!(offset_of!(SiftFsmMetaPageData, quarantine_blocks) == 128);
