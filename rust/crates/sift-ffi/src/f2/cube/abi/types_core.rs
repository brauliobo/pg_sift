use super::*;

/// C-ABI mirror of `SiftScopeTail` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeTailC {
    pub time: i64,
    pub row_ord: u32,
    pub pad0: u32,
}

/// C-ABI mirror of `SiftMemberFold` (1704 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftMemberFoldC {
    pub member: i64,
    pub all: SiftScopeCubeAccC,
    pub months: SiftScopeMonthTableC,
    pub days: SiftScopeDayTableC,
    pub excl_all: SiftScopeCubeAccC,
    pub excl_months: SiftScopeMonthTableC,
    pub excl_days: SiftScopeDayTableC,
    pub ninc: u32,
    pub nexcl: u32,
    pub has_inc: bool,
    pub has_excl: bool,
    pub pad0: [u8; 6],
}

/// C-ABI mirror of `SiftScopeBaseBins` (2064 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeBaseBinsC {
    pub bin_meas: SiftMeasMaskC,
    pub bin_cut: [[f64; 2]; SIFT_SCOPE_MEAS_CAP as usize],
}

/// Pointer view into Rust-owned `RustScopeBuild`.
#[derive(Copy, Clone, Debug)]
pub struct SiftBuildViewC {
    pub mcxt: *mut HostMemCtx,
    pub out_cx: *mut HostMemCtx,
    pub run_cx: *mut HostMemCtx,
    pub acc_cx: *mut HostMemCtx,
    pub gran_cx: *mut HostMemCtx,
    pub excl_cx_ptr: *mut *mut HostMemCtx,
    pub fold_cx_ptr: *mut *mut HostMemCtx,
    pub caller_ptr: *mut *mut HostMemCtx,
    pub pm: *mut SiftScopePairMapC,
    pub mask_ptr: *mut *const SiftScopeGranMaskC,
    pub ring_order_ptr: *mut *const c_void,
    pub keys_ptr: *mut *mut *mut KeyAccC,
    pub nactive: *mut u32,
    pub capkeys: *mut u32,
    pub open_size_ptr: *mut *mut usize,
    pub l2m_size_ptr: *mut *mut usize,
    pub live: *mut usize,
    pub open_live: *mut usize,
    pub l2m_live: *mut usize,
    pub budget: *mut usize,
    pub room: *mut usize,
    pub env_cap: *mut usize,
    pub acc_limit: *mut usize,
    pub gran_peak: *mut usize,
    pub acc_room: *mut usize,
    pub run_granules: *mut u32,
    pub in_granule: *mut bool,
    pub evictions: *mut u64,
    pub raw0: *mut SiftScopePoolC,
    pub raw1: *mut SiftScopePoolC,
    pub raw_at: *mut u32,
    pub run_end_ptr: *mut *mut u64,
    pub nruns: *mut u32,
    pub capruns: *mut u32,
    pub open: *mut SiftMaxHeapC,
    pub open_small: *mut SiftMaxHeapC,
    pub l2m_heap: *mut SiftMaxHeapC,
    pub spills: *mut SiftScopePoolC,
    pub spills_open: *mut bool,
    pub l0pool: *mut SiftScopePoolC,
    pub entries_pool: *mut SiftScopePoolC,
    pub l1pool: *mut SiftScopePoolC,
    pub local_pool_budget: *mut SiftScopePoolBudgetC,
    pub pool_budget_ptr: *mut *mut SiftScopePoolBudgetC,
    pub nodes_ptr: *mut *mut NodeRecC,
    pub nnodes: *mut u32,
    pub capnodes: *mut u32,
    pub parts_ptr: *mut *mut SiftScopePartMapEntryC,
    pub list_cube: *mut SiftScopeSectionC,
    pub part_ids_ptr: *mut *mut u64,
    pub part_phys_first_ptr: *mut *mut u32,
    pub first_part_id: *mut u64,
    pub has_part_ids: *mut bool,
    pub multi_part_ids: *mut bool,
    pub cur_part_id: *mut u64,
    pub cur_part_gen: *mut u64,
    pub pcw: *mut SiftPartContribWriterC,
    pub nparts: *mut u32,
    pub cap_parts: *mut u32,
    pub total_granules: *mut u32,
    pub dict: *mut SiftScopeDictC,
    pub stats_core: *mut u64,
    pub nrings: *mut u32,
    pub depth: *mut u32,
    pub homes: *mut SiftHomeSetC,
    pub mpost: *mut SiftMpostAccC,
    pub em_ptr: *mut *mut SiftEntityMonthAccC,
    pub closed: *mut bool,
    pub end_nodes: *mut SiftScopePoolC,
    pub end_ordered: *mut SiftScopeSortC,
    pub end_remap: *mut SiftScopeSortC,
    pub end_time_order: *mut SiftScopeSortC,
    pub end_time_block: *mut SiftScopePoolC,
    pub spec_flags: *mut u32,
    pub spec_ptr: *const c_void,
}

/// Snapshot of `SiftScopeBuildSpec` fields.
#[derive(Copy, Clone, Debug)]
pub struct SiftBuildSpecSnapC {
    pub shape: SiftScopeShapeC,
    pub bin_cut_ptr: *const [f64; 2],
    pub map_meas: *const c_void,
    pub list_meas: *const c_void,
    pub list_meas_n: u32,
    pub list_meas_avg0: u32,
    pub dset_filter_meas: i16,
    pub scope_ord: u8,
    pub topk: u8,
    pub flags: u32,
    pub member_leaf: i16,
    pub time_leaf: i16,
    pub null_filter_leaf: i16,
    pub extra_leaf: [i16; (SIFT_SCOPE_TOPK_RINGS_CAP - 1) as usize],
    pub ntopk_rings: u8,
    pub store_l0: bool,
    pub row_filter: bool,
    pub legacy_f2: bool,
    pub opt_stream_v2: bool,
    pub no_opt_streams: bool,
    pub partial: bool,
    pub multi_part_ids: bool,
    pub l1_full_shape: bool,
    pub has_envelope: bool,
    #[allow(dead_code)]
    pub pad0: [u8; 2],
    pub schema_hash: u64,
    pub meta_epoch: u64,
    pub mem_budget: u64,
    pub pool_limit: u64,
    pub nrows: u64,
    pub slice_base: u32,
    pub key_shard_id: u32,
    pub key_shard_n: u32,
    pub append_dict_n: u32,
    pub pool_budget: *mut SiftScopePoolBudgetC,
    pub stamps: [u64; 9],
    pub dim_desc: *const SiftScopeDimDescC,
    pub rollup_def: *const SiftScopeRollupDefC,
    pub append_dict: *const *const c_char,
    pub append_dict_len: *const u32,
    pub output: *mut SiftScopeWriteC,
    pub em_hll: *mut u8,
    pub em_dropped: *mut u32,
    pub end_peak_bytes: *mut u64,
    pub absorbed: *const SiftScopeAbsorbedC,
    pub source: *const c_void,
    pub source_granules: u32,
    pub source_has_write_owners: bool,
    pub source_multi_part_ids: bool,
    #[allow(dead_code)]
    pub pad1: [u8; 2],
}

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

/// C-ABI mirror of `ScopePartitionV3`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct ScopePartitionV3C {
    pub partition_id: u64,
    pub generation_runs_off: u64,
    pub generation_runs_count: u64,
    pub key_directory_off: u64,
    pub key_count: u64,
}

/// C-ABI mirror of `ScopeGenerationRunV3`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct ScopeGenerationRunV3C {
    pub local_base: u64,
    pub part_gen: u64,
    pub physical_first: u32,
    pub granule_count: u32,
}

/// C-ABI mirror of `ScopeStreamV3`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct ScopeStreamV3C {
    pub logical_off: u64,
    pub stored_off: u64,
    pub raw_len: u32,
    pub stored_len: u32,
    pub crc32c: u32,
    pub kind: u16,
    pub flags: u16,
}

/// C-ABI mirror of `ScopeKeyPartRouteHdr`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct ScopeKeyPartRouteHdrC {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub nentries: u32,
    pub nkeys_routed: u32,
    pub entries_off: u64,
    pub payload_bytes: u64,
}

/// C-ABI mirror of `ScopeKeyPartEntry`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct ScopeKeyPartEntryC {
    pub key_ord: u32,
    pub cube_len: u32,
    pub partition_id: u64,
    pub cube_off: u64,
}

/// C-ABI mirror of `SiftScopePartContribHdr`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopePartContribHdrC {
    pub magic: u32,
    pub nentries: u32,
    pub dir_off: u64,
}

/// C-ABI mirror of `SiftScopePartContribEntry`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopePartContribEntryC {
    pub key_ord: u32,
    pub cube_len: u32,
    pub part_id: u64,
    pub cube_off: u64,
}

/// C-ABI mirror of `SiftScopePartContribBlobHdr`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopePartContribBlobHdrC {
    pub all_len: u32,
    pub nmonths: u32,
    pub months_len: u32,
    pub days_len: u32,
    pub excl_len: u32,
    pub flags: u32,
}

/// C-ABI mirror of `SiftScopePartContribBounds`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopePartContribBoundsC {
    pub min_month: i32,
    pub max_month: i32,
    pub min_day: i32,
    pub max_day: i32,
    pub sub_blocks: u32,
    pub sub_span_bytes: u32,
}

/// C-ABI mirror of `SiftScopePartMapEntry`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopePartMapEntryC {
    pub part_gen: u64,
    pub base_granule_idx: u32,
    pub ngranules: u32,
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

/// C-ABI mirror of `SiftScopeGranRef`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeGranRefC {
    pub global_granule_idx: u32,
    pub slice_id: u32,
}

/// C-ABI mirror of `SiftScopeMonthBucket`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeMonthBucketC {
    pub month_id: i32,
    pub flags: u16,
    pub count: u16,
    pub data_off: u32,
}

/// C-ABI mirror of `SiftScopeZone`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeZoneC {
    pub min: i64,
    pub max: i64,
    pub nnull: u32,
    pub has_min_max: bool,
    pub pad1: [u8; 3],
}

/// C-ABI mirror of `SiftScopeGranHead` (208 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeGranHeadC {
    pub nrows: u32,
    pub pad0: u32,
    pub member: SiftScopeZoneC,
    pub member_distinct: u32,
    #[allow(dead_code)]
    pub pad1: u32,
    pub time: SiftScopeZoneC,
    pub has_key_zone: bool,
    pub pad2: [u8; 7],
    pub key: SiftScopeZoneC,
    pub extra_topk: [SiftScopeZoneC; 3],
    pub has_filter_zone: bool,
    pub pad3: [u8; 7],
    pub filter: SiftScopeZoneC,
    pub nabsorbed: u32,
    pub pad4: u32,
}

/// C-ABI mirror of full `SiftScopeRows` (`src/col/f2/cube/meta.h`, 2392 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeRowsFullC {
    pub n: u32,
    pub member: *const i64,
    pub member_null: *const u8,
    pub time: *const i64,
    pub time_null: *const u8,
    pub dim: [*const i64; SIFT_SCOPE_DIMS_CAP],
    pub meas: [*const i64; SIFT_SCOPE_MEAS_CAP as usize],
    pub meas_null: [*const u8; SIFT_SCOPE_MEAS_CAP as usize],
    pub dset: [*const i64; SIFT_SCOPE_DSETS_CAP],
    pub dset_null: [*const u8; SIFT_SCOPE_DSETS_CAP],
    pub want_extra: u8,
    pub extra: [*const i64; 3],
    pub extra_null: [*const u8; 3],
    pub want_filter: bool,
    pub excluded: *const u8,
    pub has_need: bool,
    pub need: SiftScopeNeedMaskC,
    pub span: *const c_void,
    pub dset_filter_meas_p1: u8,
    pub dset_ovf_mask: u8,
    pub first_owned_row: u32,
    pub has_first_owners: bool,
    pub first_owners_pm: *const c_void,
    pub first_owners_pos: u64,
    pub first_owners_end: u64,
}

impl SiftScopeRowsFullC {
    /// Views the `SiftScopeRowsC` prefix (fields through `dset_ovf_mask`).
    #[inline]
    pub fn as_rows(&self) -> &SiftScopeRowsC {
        // SAFETY: `SiftScopeRowsFullC` has identical `#[repr(C)]` prefix layout to `SiftScopeRowsC`
        // (verified by `offset_of!` assertions in `abi/layout.rs`) and larger size (2392 >= 2360).
        unsafe { &*core::ptr::from_ref(self).cast::<SiftScopeRowsC>() }
    }
}

/// C-ABI mirror of `SiftEntHome`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftEntHomeC {
    pub entity_id: i64,
    pub home: i64,
}

/// C-ABI mirror of `SiftEntRoutePartRec`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftEntRoutePartRecC {
    pub entity_id: i64,
    pub home: i64,
    pub part_gen: u64,
}

/// C-ABI mirror of `SiftEntRouteHeader`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftEntRouteHeaderC {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub nentities: u32,
    pub noverflow: u32,
    pub nhome_keys: u32,
    pub nfences: u32,
    pub max_part_gen: u64,
}

/// C-ABI mirror of `SiftEntRoutePartsHdr`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftEntRoutePartsHdrC {
    pub magic: u32,
    pub nparts: u32,
    pub nentries: u32,
    pub pad: u32,
}

/// C-ABI mirror of `SiftEntRoutePartTriple`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftEntRoutePartTripleC {
    pub entity_idx: u32,
    pub home_idx: u32,
    pub part_idx: u32,
}

/// C-ABI mirror of `SiftHomeSet` (3024 bytes; embeds 3008-byte `SiftScopeSort`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftHomeSetC {
    pub runs: *mut SiftEntHomeC,
    pub nruns: u32,
    pub pad: u32,
    pub parts: [u64; 376],
}

/// C-ABI mirror of `SiftRouteView`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftRouteViewC {
    pub h: SiftEntRouteHeaderC,
    pub s: *const SiftScopeSectionC,
    pub keys: u64,
    pub fences: u64,
    pub ids: u64,
    pub refs: u64,
    pub over: u64,
}

impl Default for SiftRouteViewC {
    fn default() -> Self {
        Self {
            h: SiftEntRouteHeaderC::default(),
            s: core::ptr::null(),
            keys: 0,
            fences: 0,
            ids: 0,
            refs: 0,
            over: 0,
        }
    }
}

/// C-ABI mirror of `SiftScopeEdit`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeEditC {
    pub changed: *mut i64,
    pub nchanged: u32,
    pub pad0: u32,
    pub own: *mut i64,
    pub nown: u32,
    #[allow(dead_code)]
    pub pad1: u32,
    pub added: *mut i64,
    pub nadded: u32,
    pub pad2: u32,
    pub removed: *mut i64,
    pub nremoved: u32,
    pub exact: bool,
    pub pad3: [u8; 3],
}

/// C-ABI mirror of `SiftScopeQueryNeeds`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeQueryNeedsC {
    pub minmax: bool,
    pub pad0: [u8; 3],
    pub month: i32,
    pub distinct: bool,
    pub dim_bins: bool,
    pub has_need: bool,
    pub pad1: [u8; 5],
    pub need: SiftScopeNeedMaskC,
    pub unfiltered_excl: bool,
    pub pad2: [u8; 7],
}

/// C-ABI mirror of `SiftScopeDeltaStats`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeDeltaStatsC {
    pub dead_total: u64,
    pub granule_scans: u32,
    pub node_descents: u32,
    pub subtracted: u32,
    pub surgical: u32,
    pub aborted: bool,
    pub clean: bool,
    pub pad: [u8; 6],
}

/// C-ABI mirror of `SiftTimeStride`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftTimeStrideC {
    pub time_min: i64,
    pub time_max: i64,
}

/// C-ABI mirror of `SiftMonthMapEntry`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftMonthMapEntryC {
    pub month_id: i32,
    pub n: u32,
    pub cap: u32,
    pub pad: u32,
    pub ord: *mut u32,
}

/// C-ABI mirror of `SiftMonthMapAcc`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftMonthMapAccC {
    pub n: u32,
    pub cap: u32,
    pub last: u32,
    pub unsorted: bool,
    pub pad: [u8; 3],
    pub ht: *mut u32,
    pub ht_cap: u32,
    pub pad2: u32,
    pub e: *mut SiftMonthMapEntryC,
}

/// C-ABI mirror of `SiftArrivalRange`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftArrivalRangeC {
    pub first: u32,
    pub final_ord: u32,
}

/// C-ABI mirror of `SiftScopeRingCand`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeRingCandC {
    pub leaf: i16,
    pub kind: u8,
    pub pad: [u8; 5],
    pub nrows: u64,
    pub nnull: u64,
}

/// C-ABI mirror of `SiftScopeMonthMapHeader`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeMonthMapHeaderC {
    pub ngranules: u32,
    pub nmonths: u16,
    pub pad: u16,
}

/// C-ABI mirror of `SiftScopeTopKDesc`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeTopKDescC {
    pub ntopk_rings: u8,
    pub nulls_last_mask: u8,
    pub extra_leaf: [i16; 3],
}

/// C-ABI mirror of `SiftScopeL2ExtraTopK`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeL2ExtraTopKC {
    pub extra_count: [u16; 3],
    pub extra_flags: u16,
}
