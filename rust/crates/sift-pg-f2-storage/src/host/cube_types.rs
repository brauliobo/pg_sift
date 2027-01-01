use super::section::SiftScopeSectionC;
use super::*;
use core::cell::Cell;
use sift_f2_cube::abi_consts::{SIFT_SCOPE_META_VER_V3, SIFT_SMETA_PART_ALIGNED};
use sift_f2_cube::abi_types_io::SiftScopeEntityMonthHeaderC;
pub use sift_f2_cube::host_abi_types::{
    ScopeRootV3C, SiftScopeDimDescC, SiftScopeL0SliceEntryC, SiftScopeL1NodeC, SiftScopeMetaHeaderC,
    SiftScopeOptStreamFooterC,
};
use sift_f2_wire::abi_consts::preagg_scope::SIFT_SMETA_NATIVE_V3;
/// C-ABI mirror of `SiftScopeL2Root` (104 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeL2RootC {
    pub scope_key: i64,
    pub row_count: u64,
    pub member_count: u32,
    pub l1_first: u32,
    pub l1_count: u32,
    pub flags: u32,
    pub time_min: i64,
    pub time_max: i64,
    pub all_cube_off: u32,
    pub all_cube_len: u32,
    pub month_dir_off: u32,
    pub nmonths: u16,
    pub topk_count: u16,
    pub topk_off: u32,
    pub monthmap_off: u32,
    pub monthmap_len: u32,
    pub reserved0: u32,
    pub key_epoch: u64,
    pub reserved1: [u64; 2],
}
sift_pg_base::from_zeros!(SiftScopeL2RootC);
/// C-ABI mirror of `SiftScopePartMapEntry`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopePartMapEntryC {
    pub part_gen: u64,
    pub base_granule_idx: u32,
    pub ngranules: u32,
}
sift_pg_base::from_zeros!(SiftScopePartMapEntryC);
/// The footer of a table of the object, once it was read.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SectionFooter {
    pub count: u32,
    pub is_read: u32,
    pub off: u64,
}
sift_pg_base::from_zeros!(SectionFooter);

/// The header of the entity-month section, once `hdr.magic` is set, and where the last lookup ended, once `placed` is.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct EntityMonthPos {
    pub hdr: SiftScopeEntityMonthHeaderC,
    pub last_eid: i64,
    pub last_at: u32,
    pub placed: u32,
}

/// C-ABI mirror of `SiftScopeMeta` (22840 bytes).
#[repr(C)]
pub struct SiftScopeMetaC {
    pub hdr: SiftScopeMetaHeaderC,
    pub map_meas: crate::f2::storage::cube::core::SiftScopeMapMeasuresC,
    pub has_base_bins: bool,
    pub pad_bb: [u8; 7],
    pub base_bins: [u64; 258],
    pub list_meas: [u64; 425],
    pub len: u64,
    pub owner: *mut HostMemCtx,
    pub partmap: SiftScopeSectionC,
    pub slices_off: u64,
    pub nodes_off: u64,
    pub roots_off: u64,
    pub l0_off64: bool,
    pub l1_off64: bool,
    pub pad_off64: [u8; 6],
    pub parts: *const SiftScopePartMapEntryC,
    pub l0: SiftScopeSectionC,
    pub l1: SiftScopeSectionC,
    pub topk: SiftScopeSectionC,
    pub monthmap: SiftScopeSectionC,
    pub l2: SiftScopeSectionC,
    pub keydir: SiftScopeSectionC,
    pub dict: SiftScopeSectionC,
    pub ent_route: SiftScopeSectionC,
    pub member_keys: SiftScopeSectionC,
    pub dayblocks: SiftScopeSectionC,
    pub l2_year: SiftScopeSectionC,
    pub excl: SiftScopeSectionC,
    pub entity_month: SiftScopeSectionC,
    pub dims_meta: SiftScopeSectionC,
    pub part_owner: SiftScopeSectionC,
    pub part_contrib: SiftScopeSectionC,
    pub pair_ckpt_v2: SiftScopeSectionC,
    pub member_postings: SiftScopeSectionC,
    pub part_dir: SiftScopeSectionC,
    pub part_cubes: SiftScopeSectionC,
    pub key_part_route: SiftScopeSectionC,
    pub root_v3: ScopeRootV3C,
    pub dset_streams: SiftScopeSectionC,
    pub lazy_groups: SiftScopeSectionC,
    pub opt_cache: [Cell<SiftOptStreamCacheC>; 2],
    pub opt_dir: SiftScopeSectionC,
    pub absorbed: SiftScopeSectionC,
    pub list_cube: SiftScopeSectionC,
    pub l1_dayindex: SiftScopeSectionC,
    pub delta_overlay: *mut SiftScopeMetaC,
    pub delta_buf: *mut c_char,
    pub delta_base_gen: u64,
    pub delta_base_blk: u32,
    pub delta_base_nbytes: u32,
    pub delta_journal_bytes: u64,
    pub dim_desc: [SiftScopeDimDescC; SIFT_SCOPE_DIMS_CAP],
    pub rollup_def: [crate::f2::storage::cube::core::SiftScopeRollupDefC; SIFT_SCOPE_ROLLUPS_CAP],
    pub ndims_meta: u16,
    pub nrollups_meta: u8,
    pub pad_dm: u8,
    pub ntopk_rings: u32,
    pub topk_raw: Cell<*mut c_char>,
    pub topk_stored: Cell<u64>,
    pub topk_cx: Cell<*mut HostMemCtx>,
    pub topk_packed: Cell<bool>,
    pub pad_tp: [u8; 7],
    pub roots: *const SiftScopeL2RootC,
    pub nodes: *const SiftScopeL1NodeC,
    pub slices: *const SiftScopeL0SliceEntryC,
    pub chunk_reader: *mut c_void,
    pub chunk_close: *const c_void,
    pub chunk_rebind: *const c_void,
    pub chunk_trim: *const c_void,
    pub hot_pin: *mut c_void,
    pub hot_unpin: *const c_void,
    pub member_list_cube: SiftScopeSectionC,
    pub dayblocks_footer: Cell<SectionFooter>,
    pub l2_year_footer: Cell<SectionFooter>,
    pub entity_month_pos: Cell<EntityMonthPos>,
}
sift_pg_base::from_zeros!(SiftScopeMetaC);

impl SiftScopeMetaC {
    /// A second record over the same sections, whose fields can change without changing this one.
    ///
    /// # Safety
    /// Only one of the records may be closed, and none may be read after that.
    pub const unsafe fn alias(&self) -> Self {
        // SAFETY: the record owns nothing that drops.
        unsafe { core::ptr::read(self) }
    }

    #[inline]
    pub const fn is_native_v3(&self) -> bool {
        self.hdr.version == SIFT_SCOPE_META_VER_V3
            && self.hdr.flags & SIFT_SMETA_NATIVE_V3 != 0
            && self.part_dir.len() >= size_of::<ScopeRootV3C>() as u64
    }

    #[inline]
    pub const fn is_part_aligned(&self) -> bool {
        self.is_native_v3()
            || self.hdr.flags & SIFT_SMETA_PART_ALIGNED != 0 && self.part_owner.len() == self.hdr.nparts as u64 * 8
    }
}
/// C-ABI mirror of `SiftScopeReadMask`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeReadMaskC {
    pub n: u32,
    pub want: *mut u64,
    pub kept: u64,
}
/// C-ABI mirror of `SiftOptStreamCache`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftOptStreamCacheC {
    pub ft_valid: bool,
    pub block_valid: bool,
    pub block: u32,
    pub block_off: u64,
    pub ft: SiftScopeOptStreamFooterC,
    pub lens: [u32; SIFT_OPT_STREAM_RESTART as usize],
}
/// C-ABI mirror of `SiftScopePairMap`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopePairMapC {
    pub nmembers: u32,
    pub npairs: u64,
    pub nkeys: u32,
    pub member_ids: *mut i64,
    pub offsets: *mut u64,
    pub key_ordinals: *mut u32,
    pub scope_keys: *mut i64,
    pub probe: *mut c_void,
    pub from_btree: bool,
    pub base: *const SiftScopePairMapC,
    pub tomb_members: *mut i64,
    pub ntomb: u32,
    pub base_nkeys: u32,
    pub extra_keys: *mut i64,
    pub nextra_keys: u32,
}
