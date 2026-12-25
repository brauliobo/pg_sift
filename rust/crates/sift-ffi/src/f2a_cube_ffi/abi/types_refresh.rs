use super::*;

/// C-ABI mirror of `SiftScopeMergeSrc` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeMergeSrcC {
    pub meta: *const SiftScopeMetaC,
    pub gidx_shift: u32,
    pub pad0: u32,
    pub part_gidx_map: *const c_void,
    pub npart_gidx_map: u32,
    pub pad1: u32,
}

/// C-ABI mirror of `SiftScopeMergeJob` (88 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeMergeJobC {
    pub spec: *const c_void,
    pub pm: *const SiftScopePairMapC,
    pub parts: *const SiftScopePartMapEntryC,
    pub part_ids: *const u64,
    pub nparts: u32,
    pub pad0: u32,
    pub src: *const SiftScopeMergeSrcC,
    pub nsrc: u32,
    pub pad1: u32,
    pub peak_bytes: *mut u64,
    pub range_done: *const c_void,
    pub await_ranges: *const c_void,
    pub range_arg: *mut c_void,
}

/// C-ABI mirror of `SiftScopeParMergeItem` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeParMergeItemC {
    pub key_lo: u32,
    pub key_hi: u32,
    pub weight: u64,
}

/// C-ABI mirror of `SiftHandoffLen` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftHandoffLenC {
    pub shm_len: u64,
    pub raw_len: u64,
    pub disk_len: u64,
}

/// C-ABI mirror of `SiftScopeParMergePlan` (15568 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeParMergePlanC {
    pub nitems: u32,
    pub active_items: u32,
    pub nsrc: u32,
    pub nkeys: u32,
    pub nrings: u32,
    pub wide: bool,
    pub report_ranges: bool,
    pub pad0: [u8; 2],
    pub depth: [u32; SIFT_SCOPE_TOPK_RINGS_CAP as usize],
    pub slice_base: [u32; SIFT_SCOPE_PAR_MERGE_MAX_SRC],
    pub items: [SiftScopeParMergeItemC; SIFT_SCOPE_PAR_MERGE_MAX_ITEMS],
    pub order: [u32; SIFT_SCOPE_PAR_MERGE_MAX_ITEMS],
    pub next_order: u32,
    pub pad1: u32,
    pub shard_len: [SiftHandoffLenC; SIFT_SCOPE_PAR_MERGE_MAX_ITEMS + SIFT_SCOPE_PAR_MERGE_MAX_SRC],
    pub shard_slot: [u16; SIFT_SCOPE_PAR_MERGE_MAX_ITEMS + SIFT_SCOPE_PAR_MERGE_MAX_SRC],
    pub pool_lock: u8,
    pub pad2: [u8; 3],
    pub pool_nslots: u32,
    pub pool_next: u32,
    pub pool_free_n: u32,
    pub pool_slot_cap: u64,
    pub pool_free: [u32; SIFT_SCOPE_PAR_MERGE_MAX_ITEMS + SIFT_SCOPE_PAR_MERGE_MAX_SRC],
    pub em_ranges: u32,
    pub pad3: u32,
    pub em_cuts: [i64; SIFT_SCOPE_PAR_MERGE_MAX_SRC],
}

/// C-ABI mirror of `SiftScopeNewPart` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeNewPartC {
    pub part_gen: u64,
    pub ngranules: u32,
    pub pad0: u32,
    pub part_id: u64,
    pub phys_first: u32,
    pub pad1: u32,
}

/// C-ABI mirror of `SiftScopePartSwap` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopePartSwapC {
    pub old_gens: *const u64,
    pub nold: u32,
    pub pad0: u32,
    pub added: *const SiftScopeNewPartC,
    pub nadded: u32,
    pub pad1: u32,
}

/// C-ABI mirror of `SiftScopeGranMask` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeGranMaskC {
    pub off: *const u32,
    pub gidx: *const u32,
    pub all_lo: u32,
    pub all_hi: u32,
}

/// Snapshot of Rust-owned `RustRefreshJob` fields.
#[derive(Copy, Clone, Debug)]
pub struct SiftRefreshJobSnapC {
    pub old: *const SiftScopeMetaC,
    pub spec_ptr: *const c_void,
    pub sub: *mut SiftScopePairMapC,
    pub pairs: *const SiftScopePairMapC,
    pub plans: *mut SiftKeyPlanC,
    pub nplans: u32,
    pub nparts: u32,
    pub parts: *mut SiftScopePartMapEntryC,
    pub part_ids: *mut u64,
    pub part_phys_first: *mut u32,
    pub base_order: *mut u32,
    pub total_granules: u32,
    pub all_lo: u32,
    pub max_part_gen: u64,
    pub all_hi: u32,
    pub npass: u32,
    pub pass: *const u32,
    pub retired_gens: *const u64,
    pub nretired_gens: u32,
    pub nchanged: u32,
    pub changed: *mut i64,
    pub dirty_part_ids: *mut u64,
    pub ndirty_part_ids: u32,
    pub new_l0_slices: u32,
    pub sub_granules: u64,
}

/// Snapshot of `SiftScopeBuildSpec` fields used during refresh.
#[derive(Copy, Clone, Debug)]
pub struct SiftRefreshSpecInfoC {
    pub shape: SiftScopeShapeC,
    pub bin_cut_ptr: *const [f64; 2],
    pub flags: u32,
    pub time_leaf: i16,
    pub null_filter_leaf: i16,
    pub ntopk_rings: u32,
    pub row_filter: bool,
    pub legacy_f2: bool,
    pub opt_stream_v2: bool,
    pub delta_journal_ok: bool,
    pub remapped_compaction: bool,
    pub has_defer_rebuild: bool,
    pub has_dirty_keys_out: bool,
    pub pad0: u8,
    pub schema_hash: u64,
    pub meta_epoch: u64,
    pub mem_budget: u64,
    pub em_budget: usize,
    pub stamps: [u64; 9],
    pub absorbed: *const SiftScopeAbsorbedC,
    pub held: *const c_void,
    pub delta_out: *mut StringInfoDataC,
    pub output: *mut SiftScopeWriteC,
    pub scratch: *mut SiftScopeWriteC,
}

/// C-ABI mirror of `SiftEntityMonthAcc`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftEntityMonthAccC {
    pub mcxt: *mut HostMemCtx,
    pub shape: SiftScopeShapeC,
    pub has_cut: bool,
    pub bin_cut: [[f64; 2]; SIFT_SCOPE_MEAS_CAP as usize],
    pub budget: usize,
    pub fan_in: u32,
    pub frame_blk: u32,
    pub slot_size: usize,
    pub bin_slot: [i8; SIFT_SCOPE_MEAS_CAP as usize],
    pub nbins: u8,
    pub max_entries: u32,
    pub sparse: bool,
    pub abort_flag: *mut u32,
    pub shard_id: u32,
    pub shard_n: u32,
    pub calls: u32,
    pub hll_adds: u32,
    pub hll: [u8; EM_HLL_M],
    pub global_hll: [u8; EM_HLL_M],
    pub shared_hll: *mut u8,
    pub slots: *mut c_char,
    pub slot_dims: *mut SiftScopeDimC,
    pub ndim_all: u32,
    pub dim_bytes: usize,
    pub n: u32,
    pub cap: u32,
    pub ht: *mut u32,
    pub ht_cap: u32,
    pub runs: [EmSpillRunC; EM_MAX_RUNS],
    pub nruns: u32,
    pub spills: u64,
    pub nparts: u32,
    pub part_bits: u32,
    pub part_used: u32,
    pub parted: bool,
    pub parts: [EmPartFileC; EM_PARTS_MAX],
    pub pend: *mut EmPartFileC,
    pub npend: u32,
    pub pend_cap: u32,
    pub cur_part_id: u64,
    pub nparts_seen: u32,
    pub drop_part_id: bool,
    pub last_key: EmKeyC,
    pub last_idx: u32,
    pub last_valid: bool,
}

/// C-ABI mirror of `SiftScopeOptStreamStats`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeOptStreamStatsC {
    pub dset_stream_reads: i64,
    pub dset_stream_bytes: i64,
    pub lazy_group_reads: i64,
    pub lazy_group_bytes: i64,
    pub dset_packed_bytes: i64,
    pub lazy_group_packed_bytes: i64,
    pub fanout_folds: i64,
    pub membership_spills: i64,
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

/// C-ABI mirror of `SiftOptStreamWriter` (embeds three opaque 1472-byte `SiftScopePool`s).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftOptStreamWriterC {
    pub magic: u32,
    pub nframes: u32,
    pub nrestarts: u32,
    pub active: bool,
    pub mcxt: *mut HostMemCtx,
    pub limit: u64,
    pub budget: *mut c_void,
    pub payload: [u64; 184],
    pub restarts: [u64; 184],
    pub lengths: [u64; 184],
    pub base_sec: SiftScopeSectionC,
    pub base_dir_sec: SiftScopeSectionC,
    pub base_nframes: u32,
    pub base_nrestarts: u32,
    pub base_pay_len: u64,
    pub base_restarts_off: u64,
    pub base_lengths_off: u64,
}

/// C-ABI mirror of `SiftOptWriters`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftOptWritersC {
    pub dset: SiftOptStreamWriterC,
    pub group: SiftOptStreamWriterC,
    pub base_src: *const c_void,
    pub v2: bool,
}

/// C-ABI mirror of `SiftScopeMonthCell`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeMonthCellC {
    pub month_id: i32,
    pub cube_off: u32,
    pub cube_len: u32,
}

/// C-ABI mirror of `SiftScopeExclFooter`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeExclFooterC {
    pub nkeys: u32,
    pub nyears: u32,
    pub nmonths: u32,
    pub ndayblocks: u32,
    pub keys_off: u64,
    pub years_off: u64,
    pub months_off: u64,
    pub dayblocks_off: u64,
}

/// C-ABI mirror of `SiftScopeExclKey`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeExclKeyC {
    pub key_ord: u32,
    pub all_len: u32,
    pub all_off: u64,
    pub nyears: u16,
    pub nmonths: u16,
    pub year_dir_off: u32,
    pub month_dir_off: u32,
    pub pad: u32,
    pub ring_excl_mask: [u64; SIFT_SCOPE_TOPK_RINGS_CAP as usize],
}

/// C-ABI mirror of `SiftScopeYearCell`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeYearCellC {
    pub key_ord: u32,
    pub year: i32,
    pub cube_off: u64,
    pub cube_len: u32,
    pub pad: u32,
}

/// C-ABI mirror of `SiftScopeExclMonthCell`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeExclMonthCellC {
    pub month_id: i32,
    pub cube_len: u32,
    pub cube_off: u64,
}

/// C-ABI mirror of `SiftScopeSubLoss`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeSubLossC {
    pub leaves: SiftMeasMaskC,
    pub groups: SiftMeasMaskC,
    pub dsets: u32,
    pub float_leaves: SiftMeasMaskC,
    pub float_groups: SiftMeasMaskC,
    pub time_lost: bool,
}

/// C-ABI mirror of `SiftScopeDictMap`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeDictMapC {
    pub map: [*const u32; SIFT_SCOPE_DIMS_CAP],
    pub nmap: [u32; SIFT_SCOPE_DIMS_CAP],
}

/// C-ABI mirror of `SiftScopeMonthEntry`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeMonthEntryC {
    pub month_id: i32,
    pub cube: SiftScopeCubeAccC,
}

/// C-ABI mirror of `SiftScopeMonthTable`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeMonthTableC {
    pub n: u32,
    pub cap: u32,
    pub last: u32,
    pub unsorted: bool,
    pub ht: *mut u32,
    pub ht_cap: u32,
    pub bytes: usize,
    pub e: *mut SiftScopeMonthEntryC,
}

/// C-ABI mirror of `SiftMaxHeap`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftMaxHeapC {
    pub n: u32,
    pub cap: u32,
    pub ord: *mut u32,
    pub pos: *mut u32,
    pub size: *const usize,
    pub cmps: u64,
}

/// C-ABI mirror of `SiftScopeNewest`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftScopeNewestC {
    pub time: i64,
    pub gidx: u32,
    pub row_ord: u32,
}

/// C-ABI mirror of `SiftTopKOrder`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftTopKOrderC {
    pub base: *mut u32,
    pub rank: *mut u32,
    pub nparts: u32,
    pub cap: u32,
}

/// C-ABI mirror of `SiftTopKHeap`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftTopKHeapC {
    pub n: u32,
    pub cap: u32,
    pub depth: u32,
    pub dropped: bool,
    pub invalid: bool,
    pub excl_bits: u64,
    pub e: *mut SiftScopeNewestC,
    pub order: *const SiftTopKOrderC,
}

/// C-ABI mirror of packed `SiftScopeTopKEntry` (12 bytes).
#[repr(C, packed)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeTopKEntryC {
    pub time: i64,
    pub loc: u32,
}

/// C-ABI mirror of `SiftScopeTopKEntryWide` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeTopKEntryWideC {
    pub time: i64,
    pub gidx: u32,
    pub row_ord: u16,
    pub pad: u16,
}

/// C-ABI mirror of `SiftScopeDict`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeDictC {
    pub n: u32,
    pub cap: u32,
    pub str_arr: *mut *mut c_char,
    pub len: *mut u32,
    pub slot: *mut u32,
    pub nslot: u32,
    pub mcxt: *mut HostMemCtx,
}

/// C-ABI mirror of `SiftScopeAbsorbedHdr`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeAbsorbedHdrC {
    pub magic: u32,
    pub nentries: u32,
    pub nrows: u64,
}

/// C-ABI mirror of `SiftScopeAbsorbedEnt`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeAbsorbedEntC {
    pub part_gen: u64,
    pub granule: u32,
    pub n: u32,
    pub off: u64,
}

/// C-ABI mirror of `SiftScopeAbsorbedDeltasHdr`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeAbsorbedDeltasHdrC {
    pub magic: u32,
    pub nparts: u32,
    pub seen: u64,
    pub ncells: u64,
}

/// C-ABI mirror of `SiftScopeAbsorbedDelta`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeAbsorbedDeltaC {
    pub part_gen: u64,
    pub digest: u64,
    pub off: u64,
    pub n: u64,
}

/// C-ABI mirror of `SiftScopeAbsorbedCell`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeAbsorbedCellC {
    pub granule: u32,
    pub row: u16,
    pub attnum: i16,
    pub flags: u8,
    pub pad: [u8; 7],
    pub val: i64,
}

/// C-ABI mirror of `SiftScopeAbsorbed`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeAbsorbedC {
    pub nentries: u32,
    pub ndeltas: u32,
    pub nrows: u64,
    pub ent: *mut SiftScopeAbsorbedEntC,
    pub rows: *mut u16,
    pub deltas: *mut SiftScopeAbsorbedDeltaC,
    pub ncells: u64,
    pub cells: *mut SiftScopeAbsorbedCellC,
    pub seen: u64,
}

/// C-ABI mirror of `SiftScopeMemberKey`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftScopeMemberKeyC {
    pub member: i64,
    pub key: i64,
}

/// C-ABI mirror of `SiftScopeMemberSpan`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftScopeMemberSpanC {
    pub id: i64,
    pub first: u64,
    pub end: u64,
}

/// C-ABI mirror of `SiftScopeOwners`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeOwnersC {
    pub pm: *const SiftScopePairMapC,
    pub pos: u64,
    pub end: u64,
}

/// C-ABI mirror of `SiftScopeDirty`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeDirtyC {
    pub key: i64,
    pub members: *const i64,
    pub nmembers: u32,
    pub held: *const i64,
    pub nheld: u32,
    pub rows_only: bool,
}

/// C-ABI mirror of `SiftScopePairMap`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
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

/// Group merge callback signature matching `SiftGroupFn`.
pub type SiftGroupFnC = unsafe extern "C" fn(
    a: *const SiftScopeCubeAccC,
    dst: *mut c_char,
    src: *const c_char,
    nk: u32,
);

/// Group subtract callback signature matching `SiftGroupSubFn`.
pub type SiftGroupSubFnC = unsafe extern "C" fn(
    a: *const SiftScopeCubeAccC,
    dst: *mut c_char,
    src: *const c_char,
    nk: u32,
    ext_loss: *mut SiftMeasMaskC,
    flt_loss: *mut SiftMeasMaskC,
);

/// Keep predicate callback signature for `sift_scope_absorbed_keep`.
pub type SiftKeepPartFnC = unsafe extern "C" fn(arg: *mut c_void, part_gen: u64) -> bool;
