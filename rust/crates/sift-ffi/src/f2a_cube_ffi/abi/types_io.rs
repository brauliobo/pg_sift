use super::*;

/// C-ABI mirror of `SiftScopeMeta` (22672 bytes).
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
    pub delta_overlay: *mut SiftScopeMetaC,
    pub delta_buf: *mut c_char,
    pub delta_base_gen: u64,
    pub delta_base_blk: u32,
    pub delta_base_nbytes: u32,
    pub delta_journal_bytes: u64,
    pub dim_desc: [SiftScopeDimDescC; SIFT_SCOPE_DIMS_CAP],
    pub rollup_def: [SiftScopeRollupDefC; SIFT_SCOPE_ROLLUPS_CAP],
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

impl core::fmt::Debug for SiftScopeMetaC {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftScopeMetaC")
            .field("hdr", &self.hdr)
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

/// C-ABI mirror of `SiftScopeSpan`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeSpanC {
    pub all: bool,
    pub hi_open: bool,
    pub lo: i64,
    pub hi: i64,
}

/// C-ABI mirror of `SiftScopeReadMask`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeReadMaskC {
    pub n: u32,
    pub want: *mut u64,
    pub kept: u64,
}

/// C-ABI mirror of `SiftScopeTopKBlock`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeTopKBlockC {
    pub raw_off: u32,
    pub stored_off: u32,
}

/// C-ABI mirror of `SiftScopeTopKBlock64`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeTopKBlock64C {
    pub raw_off: u64,
    pub stored_off: u64,
}

/// C-ABI mirror of `SiftKeyExcl` (888 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftKeyExclC {
    pub all: SiftScopeCubeAccC,
    pub years: SiftScopeYearTableC,
    pub months: SiftScopeMonthTableC,
    pub days: SiftScopeDayTableC,
    pub ring_excl_mask: [u64; SIFT_SCOPE_TOPK_RINGS_CAP as usize],
}

/// C-ABI mirror of `SiftKeyRec` (240 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftKeyRecC {
    pub root: SiftScopeL2RootC,
    pub nodes: *mut SiftKeyNodeRecC,
    pub nnodes: u32,
    pub pad0: u32,
    pub topk: *mut c_char,
    pub topk_wide: bool,
    pub pad1: [u8; 7],
    pub monthmap: *const c_char,
    pub from: *const c_void,
    pub from_ord: u32,
    pub pad2: u32,
    pub l2section: SiftScopeSectionC,
    pub l2block: *const c_char,
    pub l2block_len: u32,
    pub l2block_off: u32,
    pub l2_years: *mut SiftScopeYearTableC,
    pub l2_days: *mut SiftScopeDayTableC,
    pub excl: *mut SiftKeyExclC,
}

/// C-ABI mirror of PostgreSQL `StringInfoData`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct StringInfoDataC {
    pub data: *mut c_char,
    pub len: i32,
    pub maxlen: i32,
    pub cursor: i32,
}

impl Default for StringInfoDataC {
    fn default() -> Self {
        Self {
            data: core::ptr::null_mut(),
            len: 0,
            maxlen: 0,
            cursor: 0,
        }
    }
}

/// C-ABI mirror of `SiftScopeSection`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeSectionC {
    pub p: *const c_char,
    pub len: u64,
    pub off: u64,
    pub read: *const c_void,
    pub arg: *mut c_void,
}

/// C-ABI mirror of `SiftScopeCubeHeader`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeCubeHeaderC {
    pub flags: u16,
    pub nleaf_aggs: u16,
    pub ndims: u16,
    pub nrollups: u16,
    pub raw_len: u32,
    pub comp_len: u32,
    pub row_count: u64,
}

/// C-ABI mirror of `SiftScopeDayBlockEntry`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeDayBlockEntryC {
    pub key_ord: u32,
    pub month_id: i32,
    pub day_mask: u32,
    pub len: u32,
    pub off: u64,
    pub raw_len: u32,
    pub flags: u8,
    pub pad: [u8; 3],
}

/// C-ABI mirror of `SiftScopeYearEntry`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeYearEntryC {
    pub year: i32,
    pub cube: SiftScopeCubeAccC,
}

/// C-ABI mirror of `SiftScopeYearTable`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeYearTableC {
    pub n: u32,
    pub cap: u32,
    pub e: *mut SiftScopeYearEntryC,
}

/// C-ABI mirror of `EmKey`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct EmKeyC {
    pub entity_id: i64,
    pub part_id: u64,
    pub month_id: i32,
    pub is_excl: u8,
    pub pad: [u8; 3],
}

/// C-ABI mirror of `EmSlotHdr`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct EmSlotHdrC {
    pub k: EmKeyC,
    pub row_count: u64,
    pub time_min: i64,
    pub time_max: i64,
    pub time_nn: u32,
    pub time_min_cnt: u32,
    pub time_max_cnt: u32,
    pub pad_t: u32,
    pub skip_mask: SiftMeasMaskC,
    pub bin_mask: SiftMeasMaskC,
    pub day_mask: u32,
    pub bitfield: u32,
    pub pad_dm: u32,
    pub pad_end: u32,
}

impl EmSlotHdrC {
    #[inline]
    pub fn day_unknown(&self) -> bool {
        (self.bitfield & (1u32 << 31)) != 0
    }

    #[inline]
    pub fn set_day_unknown(&mut self, v: bool) {
        if v {
            self.bitfield |= 1u32 << 31;
        } else {
            self.bitfield &= !(1u32 << 31);
        }
    }
}

/// C-ABI mirror of `SiftEmDayMasks`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftEmDayMasksC {
    pub valid: bool,
    pub day_mask: u32,
    pub skip_mask: SiftMeasMaskC,
    pub meas_day_mask: [u32; SIFT_SCOPE_MEAS_CAP as usize],
}

/// C-ABI mirror of `SiftEmDayMaskHdr`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftEmDayMaskHdrC {
    pub day_mask: u32,
    pub full_meas_mask: u32,
    pub part_meas_mask: u32,
    pub skip_mask: u32,
}

/// C-ABI mirror of `SiftScopeEntityMonthHeader`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeEntityMonthHeaderC {
    pub magic: u32,
    pub nentries: u32,
    pub nfences: u32,
    pub npart_ids: u32,
    pub fences_off: u64,
    pub entries_off: u64,
    pub cubes_off: u64,
}

/// C-ABI mirror of `SiftScopeEntityMonthEntry`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeEntityMonthEntryC {
    pub entity_id: i64,
    pub month_id: i32,
    pub cube_len: u32,
    pub cube_off: u64,
    pub is_excl: u8,
    pub day_mask_len: u8,
    pub pad: [u8; 2],
    pub part_slot: u32,
}

/// C-ABI mirror of `SiftPairCkptV2Hdr`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPairCkptV2HdrC {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub nmembers: u64,
    pub npairs: u64,
    pub nblocks: u64,
    pub blocks_off: u64,
    pub data_off: u64,
}

/// C-ABI mirror of `SiftPairBlockV2`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPairBlockV2C {
    pub first_member: i64,
    pub data_off: u64,
    pub data_len: u32,
    pub nmembers: u16,
    pub flags: u16,
}

/// C-ABI mirror of `SiftPairRun`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPairRunC {
    pub member: i64,
    pub key: i64,
    pub mult: u64,
}

/// C-ABI mirror of `SiftPairIter`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPairIterC {
    pub next: *const c_void,
    pub close: *const c_void,
    pub arg: *mut c_void,
}

/// C-ABI mirror of `SiftPck2Stage`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPck2StageC {
    pub members: [i64; SIFT_PAIR_CKPT_V2_BLOCK as usize],
    pub run_off: [u32; (SIFT_PAIR_CKPT_V2_BLOCK as usize) + 1],
    pub nmembers: u16,
    pub all_single: bool,
    pub has_mult: bool,
    pub keys: *mut i64,
    pub mults: *mut u64,
    pub nruns: u32,
    pub rcap: u32,
}

impl SiftPck2StageC {
    pub const fn default_empty() -> Self {
        Self {
            members: [0; SIFT_PAIR_CKPT_V2_BLOCK as usize],
            run_off: [0; (SIFT_PAIR_CKPT_V2_BLOCK as usize) + 1],
            nmembers: 0,
            all_single: true,
            has_mult: false,
            keys: core::ptr::null_mut(),
            mults: core::ptr::null_mut(),
            nruns: 0,
            rcap: 0,
        }
    }
}

/// C-ABI mirror of `EmOut`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct EmOutC {
    pub out: *mut c_void,
    pub base: u64,
    pub entries_pool: [u64; 184],
    pub n: u32,
    pub pad0: u32,
    pub fences_pool: [u64; 184],
    pub nfences: u32,
    pub pools_open: bool,
    pub pad1: [u8; 3],
    pub scratch: StringInfoDataC,
    pub part_ids: *mut u64,
    pub npart_ids: u32,
    pub cap_part_ids: u32,
}

/// C-ABI mirror of `EmSpillRun`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct EmSpillRunC {
    pub f: *mut c_void,
    pub n: u64,
}

/// C-ABI mirror of `EmPartFile`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct EmPartFileC {
    pub f: *mut c_void,
    pub n: u64,
    pub frame: StringInfoDataC,
    pub used: u32,
    pub pad: u32,
}

/// C-ABI mirror of `EmFrameIn`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct EmFrameInC {
    pub buf: *mut c_char,
    pub pos: u32,
    pub len: u32,
    pub cap: u32,
}

/// C-ABI mirror of `EmLeaf` (48 bytes; `sum_f` overlays `sum.lo`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct EmLeafC {
    pub nnull: u64,
    pub min: i64,
    pub max: i64,
    pub min_cnt: u32,
    pub max_cnt: u32,
    pub sum: SiftCI128A8,
}

/// C-ABI mirror of `SiftScopePoolRef` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopePoolRefC {
    pub off: u64,
    pub len: u64,
    pub owned_off: u64,
    pub source: SiftScopeSectionC,
}

/// C-ABI mirror of `SiftScopeSpill` (1376 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeSpillC {
    pub file: *mut c_void,
    pub mcxt: *mut HostMemCtx,
    pub name: *const c_char,
    pub blk: u32,
    pub nslots: u32,
    pub raw_len: u64,
    pub disk_len: u64,
    pub prefix: *mut c_char,
    pub prefix_cap: u64,
    pub owns_prefix: bool,
    pub rest: [u8; 1311],
}

/// C-ABI mirror of `SiftScopePool` (1472 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopePoolC {
    pub mcxt: *mut HostMemCtx,
    pub bytes: StringInfoDataC,
    pub len: u64,
    pub limit: u64,
    pub owned_len: u64,
    pub shared: *mut SiftScopePoolBudgetC,
    pub shared_held: u64,
    pub borrow_source: *const c_void,
    pub refs: *mut SiftScopePoolRefC,
    pub nrefs: u32,
    pub cap_refs: u32,
    pub spill: SiftScopeSpillC,
}

/// Comparator callback signature for `SiftScopeSort` (`int (*)(const void *, const void *)`).
pub type SiftSortCmpFn = unsafe extern "C" fn(*const c_void, *const c_void) -> i32;

/// C-ABI mirror of `SiftScopeSort` (3008 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeSortC {
    pub pool: [SiftScopePoolC; 2],
    pub cx: *mut HostMemCtx,
    pub budget: *mut SiftScopePoolBudgetC,
    pub cmp: Option<SiftSortCmpFn>,
    pub items: *mut c_char,
    pub size: u32,
    pub cap: u32,
    pub max_cap: u32,
    pub n: u32,
    pub runs: u32,
    pub active: u32,
    pub unique: bool,
}

/// C-ABI mirror of `SiftScopeWrite` (88 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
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

/// C-ABI mirror of `SiftParShardFooter` (296 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftParShardFooterC {
    pub magic: u32,
    pub flags: u32,
    pub nkeys: u32,
    pub nnodes: u32,
    pub nyears: u32,
    pub ndays: u32,
    pub nexcl_keys: u32,
    pub nexcl_years: u32,
    pub nexcl_months: u32,
    pub nexcl_dbs: u32,
    pub l1_off: u64,
    pub l1_len: u64,
    pub l1_desc_off: u64,
    pub l1_desc_len: u64,
    pub l1_hi_off: u64,
    pub l1_hi_len: u64,
    pub topk_off: u64,
    pub topk_len: u64,
    pub mm_off: u64,
    pub mm_len: u64,
    pub l2_off: u64,
    pub l2_len: u64,
    pub root_off: u64,
    pub root_len: u64,
    pub year_off: u64,
    pub year_len: u64,
    pub year_desc_off: u64,
    pub year_desc_len: u64,
    pub day_off: u64,
    pub day_len: u64,
    pub day_desc_off: u64,
    pub day_desc_len: u64,
    pub excl_off: u64,
    pub excl_len: u64,
    pub excl_key_off: u64,
    pub excl_key_len: u64,
    pub excl_year_off: u64,
    pub excl_year_len: u64,
    pub excl_month_off: u64,
    pub excl_month_len: u64,
    pub excl_db_off: u64,
    pub excl_db_len: u64,
}

/// C-ABI mirror of `SiftEmit` (792 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftEmitC {
    pub hdr: SiftScopeMetaHeaderC,
    pub map_meas: *const c_void,
    pub base_bins: *const c_void,
    pub list_meas: *const c_void,
    pub absorbed: *const SiftScopeAbsorbedC,
    pub dim_desc: *const SiftScopeDimDescC,
    pub ndims_meta: u16,
    pub pad0: [u8; 6],
    pub rollup_def: *const SiftScopeRollupDefC,
    pub nrollups_meta: u8,
    pub pad1: [u8; 7],
    pub parts: *const SiftScopePartMapEntryC,
    pub l0: SiftScopeSectionC,
    pub l0_entries: *const SiftScopeL0SliceEntryC,
    pub l0_entries_sec: SiftScopeSectionC,
    pub l0_entries_untimed: bool,
    pub legacy_f2: bool,
    pub opt_stream_v2: bool,
    pub no_opt_streams: bool,
    pub l0_nentries: u32,
    pub dict: SiftScopeSectionC,
    pub dict_src: *const SiftScopeDictC,
    pub route: *const c_char,
    pub route_len: u64,
    pub route_parts: SiftScopeSectionC,
    pub route_merge: bool,
    pub pad2: [u8; 7],
    pub route_a: SiftScopeSectionC,
    pub route_b: SiftScopeSectionC,
    pub route_union: *const SiftScopeSectionC,
    pub route_nunion: u32,
    pub pad3: u32,
    pub route_max_gen: u64,
    pub retired_gens: *const u64,
    pub nretired_gens: u32,
    pub pad4: u32,
    pub pairs: *const SiftScopePairMapC,
    pub pair_ckpt_v2: SiftScopeSectionC,
    pub member_postings: SiftScopeSectionC,
    pub entity_month: SiftScopeSectionC,
    pub part_owners: *const u64,
    pub part_phys_first: *const u32,
    pub part_contrib: SiftScopeSectionC,
    pub list_cube: SiftScopeSectionC,
    pub source: *const c_void,
}
