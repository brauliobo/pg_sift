use super::*;
/// C-ABI mirror of `ScopeRootV3`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct ScopeRootV3C {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub owner_gen: u64,
    pub epoch: u64,
    pub live_granules: u64,
    pub directory_off: u64,
    pub npartitions: u64,
    pub nstreams: u64,
    pub crc32c: u32,
    pub reserved: u32,
}
/// C-ABI mirror of `SiftScopeL1Node` (104 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeL1NodeC {
    pub node_id: u32,
    pub key_ordinal: u32,
    pub nrefs: u16,
    pub nmonths: u16,
    pub flags: u32,
    pub member_lo: i64,
    pub member_hi: i64,
    pub time_min: i64,
    pub time_max: i64,
    pub row_count: u64,
    pub ref_off: u32,
    pub ref_len: u32,
    pub bloom_off: u32,
    pub bloom_len: u32,
    pub all_cube_off: u32,
    pub all_cube_len: u32,
    pub month_dir_off: u32,
    pub member_count: u32,
    pub day_off: u32,
    pub day_len: u32,
    pub excl_off: u32,
    pub excl_len: u32,
}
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
/// C-ABI mirror of `SiftScopeMeta` (22712 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct SiftScopeMetaC {
    pub hdr: SiftScopeMetaHeaderC,
    pub map_meas: [u64; 1665],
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
    pub opt_cache: [SiftOptStreamCacheC; 2],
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
    pub topk_raw: *mut c_char,
    pub topk_stored: u64,
    pub topk_cx: *mut HostMemCtx,
    pub topk_packed: bool,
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
}
sift_pg_base::from_zeros!(SiftScopeMetaC);
/// C-ABI mirror of `SiftScopeReadMask`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeReadMaskC {
    pub n: u32,
    pub want: *mut u64,
    pub kept: u64,
}
/// C-ABI mirror of `SiftScopeSection`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeSectionC {
    pub p: *const c_char,
    pub len: u64,
    pub off: u64,
    pub read: *const c_void,
    pub arg: *mut c_void,
}
/// C-ABI mirror of `SiftScopeWrite` (88 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeWriteC {
    pub append: *const c_void,
    pub arg: *mut c_void,
    pub len: u64,
    pub read: *const c_void,
    pub write_at: *const c_void,
    pub mark: *const c_void,
    pub mark_reused: *const c_void,
    pub reference_reused: bool,
    pub pad0: [u8; 7],
    pub borrow: *const c_void,
    pub borrow_source: *const c_void,
    pub stop: *const c_void,
}
sift_pg_base::from_zeros!(SiftScopeWriteC);
/// C-ABI mirror of `SiftScopeDimDesc`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeDimDescC {
    pub leaf: i16,
    pub kind: u8,
    pub nflag_codes: u8,
    pub wide_dict: u32,
    pub flag_codes: [u32; 3],
    pub pad2: u32,
}
/// C-ABI mirror of `SiftScopeL0SliceEntry`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeL0SliceEntryC {
    pub global_granule_idx: u32,
    pub row_count: u32,
    pub cube_off: u32,
    pub cube_len: u32,
    pub time_min: i64,
    pub time_max: i64,
}
/// C-ABI mirror of `SiftScopeMetaHeader` (160 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeMetaHeaderC {
    pub magic: u32,
    pub version: u16,
    pub scope_ord: u8,
    pub njournals: u8,
    pub flags: u32,
    pub member_leaf: i16,
    pub time_leaf: i16,
    pub nkeys: u32,
    pub nl1_nodes: u32,
    pub nl0_slices: u32,
    pub nparts: u32,
    pub total_granules: u64,
    pub max_part_gen: u64,
    pub schema_hash: u64,
    pub meta_epoch: u64,
    pub stamps: [[u8; 24]; 3],
    pub reserved: [u64; 2],
    pub dset_filter_meas_p1: u16,
    pub topk: u16,
    pub reserved_tail: u32,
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
/// C-ABI mirror of `SiftScopeOptStreamFooter`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeOptStreamFooterC {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub nframes: u32,
    pub nrestarts: u32,
    pub restarts_off: u64,
    pub lengths_off: u64,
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
