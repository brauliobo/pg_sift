//! Block 0 metapage wire codecs (`SiftColMetaPageData`, `SiftOwnerRoot`, `SiftMetaInlineHeader`).

use sift_f2_wire::caps::SiftMetaCommon;
use sift_host::BlockNo;

use crate::le;
use crate::wire::SIFT_COL_MAINT_ERR_LEN;
use crate::wire::SIFT_COL_META_SIZE;
use crate::wire::SIFT_FIRST_SLAB_BLKNO;
use crate::wire::SIFT_FIRST_SLAB_BLOCKS;
use crate::wire::SIFT_MANIFEST_TIME_COLS;
use crate::wire::SIFT_META_INLINE_HDR_SIZE;
use crate::wire::SIFT_META_INLINE_MAGIC;
use crate::wire::SIFT_META_INLINE_PARTDIR;
use crate::wire::SIFT_META_INLINE_VERSION;
use crate::wire::SIFT_OWNER_HEIGHT;
use crate::wire::SIFT_OWNER_LAYOUT;
use crate::wire::SIFT_OWNER_ROOT_SIZE;

// ---------------------------------------------------------------------------
// Block 0: SiftColMetaPageData (432 B), SiftOwnerRoot (16 B), SiftMetaInlineHeader (32 B)
// ---------------------------------------------------------------------------

/// 432-byte Block 0 columnar/table metapage mirroring `SiftColMetaPageData` in `src/col/f2/meta.h`.
#[repr(C)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SiftColMetaPageData {
    pub common: SiftMetaCommon,
    pub schema_hash: u32,
    pub state_flags: u32,
    pub next_gen: u64,
    pub next_part_id: u64,
    pub manifest_version: u64,
    pub partdir_root_blk: u32,
    pub partdir_level: u32,
    pub fsm_meta_blk: u32,
    pub high_water: u32,
    pub meta_slab_end: u32,
    pub npartitions: u32,
    pub total_rows: u64,
    pub total_dead: u64,
    pub total_bytes: u64,
    pub next_vblock: u64,
    pub oldest_active_xid: u64,
    pub scope_dir_blk: u32,
    pub nscopes: u32,
    pub scope_dir_gen: u64,
    pub derived_link_blk: u32,
    pub nderived_links: u32,
    pub derived_link_gen: u64,
    pub tier_dir_blk: u32,
    pub ntier_parts: u32,
    pub tier_dir_gen: u64,
    pub jrnl_blk: u32,
    pub track_witness: u32,
    pub maint_requested_at: i64,
    pub maint_ok_at: i64,
    pub maint_failed_at: i64,
    pub last_shrink_at: i64,
    pub maint_errcode: u32,
    pub maint_ok_ms: u32,
    pub failures_consec: u32,
    pub failures_total: u32,
    pub maint_ok_job: u16,
    pub shrink_blocked: u16,
    pub inline_off: u16,
    pub inline_len: u16,
    pub vm_all_visible_vblocks: u32,
    pub vm_all_frozen_vblocks: u32,
    pub vm_total_vblocks: u64,
    pub key_order_change_gen: u64,
    pub active_key_order_hash: u32,
    pub track_xid: u32,
    pub maint_errmsg: [u8; SIFT_COL_MAINT_ERR_LEN],
    pub total_l0: u64,
}

impl Default for SiftColMetaPageData {
    fn default() -> Self {
        Self {
            common: SiftMetaCommon::default(),
            schema_hash: 0,
            state_flags: 0,
            next_gen: 1,
            next_part_id: 2,
            manifest_version: 1,
            partdir_root_blk: SIFT_FIRST_SLAB_BLKNO,
            partdir_level: 0,
            fsm_meta_blk: 1,
            high_water: SIFT_FIRST_SLAB_BLKNO + SIFT_FIRST_SLAB_BLOCKS,
            meta_slab_end: SIFT_FIRST_SLAB_BLKNO + SIFT_FIRST_SLAB_BLOCKS,
            npartitions: 1,
            total_rows: 0,
            total_dead: 0,
            total_bytes: 0,
            next_vblock: 0,
            oldest_active_xid: 0,
            scope_dir_blk: BlockNo::INVALID.as_u32(),
            nscopes: 0,
            scope_dir_gen: 0,
            derived_link_blk: BlockNo::INVALID.as_u32(),
            nderived_links: 0,
            derived_link_gen: 0,
            tier_dir_blk: BlockNo::INVALID.as_u32(),
            ntier_parts: 0,
            tier_dir_gen: 0,
            jrnl_blk: BlockNo::INVALID.as_u32(),
            track_witness: 0,
            maint_requested_at: 0,
            maint_ok_at: 0,
            maint_failed_at: 0,
            last_shrink_at: 0,
            maint_errcode: 0,
            maint_ok_ms: 0,
            failures_consec: 0,
            failures_total: 0,
            maint_ok_job: 0,
            shrink_blocked: 0,
            inline_off: 0,
            inline_len: 0,
            vm_all_visible_vblocks: 0,
            vm_all_frozen_vblocks: 0,
            vm_total_vblocks: 0,
            key_order_change_gen: 0,
            active_key_order_hash: 0,
            track_xid: 0,
            maint_errmsg: [0u8; SIFT_COL_MAINT_ERR_LEN],
            total_l0: 0,
        }
    }
}

impl SiftColMetaPageData {
    pub const WIRE_SIZE: usize = SIFT_COL_META_SIZE;

    /// Byte size of the fixed metapage struct plus optional 16 B `SiftOwnerRoot`.
    #[inline]
    pub(crate) const fn fixed_size(&self) -> usize {
        Self::WIRE_SIZE
            + if (self.common.compat_flags & sift_f2_wire::caps::SIFT_COMPAT_PACK_OWNERS) != 0 {
                SIFT_OWNER_ROOT_SIZE
            } else {
                0
            }
    }

    /// Byte size through the end of the optional inline summary (before any tail synopsis).
    #[inline]
    pub const fn base_size(&self) -> usize {
        self.fixed_size() + (self.inline_len as usize)
    }
}

le::impl_wire_codec!(SiftColMetaPageData, SiftColMetaPageData::WIRE_SIZE, {
    common,
    schema_hash,
    state_flags,
    next_gen,
    next_part_id,
    manifest_version,
    partdir_root_blk,
    partdir_level,
    fsm_meta_blk,
    high_water,
    meta_slab_end,
    npartitions,
    total_rows,
    total_dead,
    total_bytes,
    next_vblock,
    oldest_active_xid,
    scope_dir_blk,
    nscopes,
    scope_dir_gen,
    derived_link_blk,
    nderived_links,
    derived_link_gen,
    tier_dir_blk,
    ntier_parts,
    tier_dir_gen,
    jrnl_blk,
    track_witness,
    maint_requested_at,
    maint_ok_at,
    maint_failed_at,
    last_shrink_at,
    maint_errcode,
    maint_ok_ms,
    failures_consec,
    failures_total,
    maint_ok_job,
    shrink_blocked,
    inline_off,
    inline_len,
    vm_all_visible_vblocks,
    vm_all_frozen_vblocks,
    vm_total_vblocks,
    key_order_change_gen,
    active_key_order_hash,
    track_xid,
    maint_errmsg,
    total_l0,
});

/// 16-byte packed ownership root immediately following `SiftColMetaPageData` when bit 23 is set.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SiftOwnerRoot {
    pub blk: u32,
    pub layout: u16,
    pub height: u8,
    pub reserved: u8,
    pub generation: u64,
}

impl Default for SiftOwnerRoot {
    fn default() -> Self {
        Self::empty()
    }
}

impl SiftOwnerRoot {
    pub const WIRE_SIZE: usize = SIFT_OWNER_ROOT_SIZE;

    #[inline]
    pub const fn empty() -> Self {
        Self {
            blk: BlockNo::INVALID.as_u32(),
            layout: SIFT_OWNER_LAYOUT,
            height: SIFT_OWNER_HEIGHT,
            reserved: 0,
            generation: 0,
        }
    }
}

le::impl_wire_codec!(SiftOwnerRoot, SiftOwnerRoot::WIRE_SIZE, {
    blk,
    layout,
    height,
    reserved,
    generation,
});

/// 32-byte inline partition summary header (`MINL`) on Block 0.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SiftMetaInlineHeader {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub time_leaf: [i16; SIFT_MANIFEST_TIME_COLS],
    pub n_inline_scopes: u16,
    pub n_inline_cols: u16,
    pub n_inline_parts: u16,
    pub pad: u16,
    pub scopes_off: u32,
    pub colstats_off: u32,
    pub parts_off: u32,
}

impl SiftMetaInlineHeader {
    pub const WIRE_SIZE: usize = SIFT_META_INLINE_HDR_SIZE;

    pub(crate) fn for_parts(n_parts: u16) -> Self {
        Self {
            magic: SIFT_META_INLINE_MAGIC,
            version: SIFT_META_INLINE_VERSION,
            flags: SIFT_META_INLINE_PARTDIR,
            time_leaf: [-1, -1],
            n_inline_scopes: 0,
            n_inline_cols: 0,
            n_inline_parts: n_parts,
            pad: 0,
            scopes_off: 0,
            colstats_off: 0,
            parts_off: Self::WIRE_SIZE as u32,
        }
    }
}

le::impl_wire_codec!(SiftMetaInlineHeader, SiftMetaInlineHeader::WIRE_SIZE, {
    magic,
    version,
    flags,
    time_leaf,
    n_inline_scopes,
    n_inline_cols,
    n_inline_parts,
    pad,
    scopes_off,
    colstats_off,
    parts_off,
});
