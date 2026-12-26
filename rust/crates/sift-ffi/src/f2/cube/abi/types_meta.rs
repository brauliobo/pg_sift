use super::*;

/// C-ABI mirror of `SiftScopeMetaHeader` (160 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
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

/// C-ABI mirror of `SiftScopeTrailer`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeTrailerC {
    pub magic: u32,
    pub nsec: u32,
    pub dir_off: u64,
}

/// C-ABI mirror of `SiftScopeSecEntry`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeSecEntryC {
    pub tag: u16,
    pub flags: u16,
    pub pad: u32,
    pub off: u64,
    pub len: u64,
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

/// C-ABI mirror of `SiftScopeDimsMetaHdr`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeDimsMetaHdrC {
    pub ndims: u16,
    pub nrollups: u16,
    pub pad: u32,
}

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

/// C-ABI mirror of `SiftPatchedPartContrib`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPatchedPartContribC {
    pub part_id: u64,
    pub bytes: *mut c_char,
    pub len: u32,
    pub pad: u32,
}

/// C-ABI mirror of `SiftKeyNodeRec` (152 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftKeyNodeRecC {
    pub node: SiftScopeL1NodeC,
    pub block: *const c_char,
    pub block_len: u32,
    pub pad0: u32,
    pub block_off: u64,
    pub from: *const c_void,
    pub from_ord: u32,
    pub pad1: u32,
    pub sec: *const SiftScopeSectionC,
}

/// C-ABI mirror of `SiftKeyPlan` (280 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCubeKeyPlanC {
    pub key: i64,
    pub old: *const SiftScopeL2RootC,
    pub old_root: SiftScopeL2RootC,
    pub old_ord: u32,
    pub from_overlay: bool,
    pub pad0: [u8; 3],
    pub dirty_node: *mut bool,
    pub dirty_refs: *mut u64,
    pub patched_nodes: *mut SiftKeyNodeRecC,
    pub drop: *mut u32,
    pub dead_slices: *mut u32,
    pub mask: *mut u32,
    pub ndrop: u32,
    pub ndead: u32,
    pub nmask: u32,
    pub kept_len: u32,
    pub taken: *mut u64,
    pub slices: *mut c_void,
    pub ntaken: u32,
    pub nslices: u32,
    pub kept_cube: *mut SiftScopeCubeAccC,
    pub kept_months: *mut SiftScopeMonthTableC,
    pub kept_days: *mut SiftScopeDayTableC,
    pub kept_excl: *mut SiftKeyExclC,
    pub kept_off: u64,
    pub rebuilt_parts: *mut u64,
    pub nrebuilt_parts: u32,
    pub npatched_pcontrib: u32,
    pub patched_pcontrib: *mut SiftPatchedPartContribC,
}

/// C-ABI mirror of `SiftScopeGranRange`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeGranRangeC {
    pub lo: u32,
    pub hi: u32,
}

/// C-ABI mirror of `SiftScopeRowHit`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeRowHitC {
    pub member: i64,
    pub granule: u32,
    pub pad: u32,
}

/// C-ABI mirror of `SiftScopeRowHits`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeRowHitsC {
    pub v: *mut SiftScopeRowHitC,
    pub n: u32,
    pub cap: u32,
}

/// C-ABI mirror of `SiftScopeGranCube`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeGranCubeC {
    pub all: *const SiftScopeCubeAccC,
    pub months: *const SiftScopeMonthTableC,
    pub days: *const SiftScopeDayTableC,
    pub map: *const SiftScopeDictMapC,
}

impl Default for SiftScopeGranCubeC {
    fn default() -> Self {
        Self {
            all: core::ptr::null(),
            months: core::ptr::null(),
            days: core::ptr::null(),
            map: core::ptr::null(),
        }
    }
}

/// Callback signature matching `SiftDsetGone.fn`.
pub type SiftDsetGoneFnC =
    unsafe extern "C" fn(arg: *const c_void, d: u32, id: i64, month: i32, part_id: u64) -> bool;

/// C-ABI mirror of `SiftDsetGone`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDsetGoneC {
    pub fn_ptr: SiftDsetGoneFnC,
    pub arg: *const c_void,
}

/// C-ABI mirror of `SiftSliceSwap`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSliceSwapC {
    pub slice_id: u32,
    pub pad: u32,
    pub entry: SiftScopeL0SliceEntryC,
    pub bytes: *mut c_char,
}

/// C-ABI mirror of `SiftKeySubState` (1000 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftKeySubStateC {
    pub all: SiftScopeCubeAccC,
    pub months: SiftScopeMonthTableC,
    pub days: SiftScopeDayTableC,
    pub excl: *mut SiftKeyExclC,
    pub has_time: bool,
    pub dual_excl: bool,
    pub null_filt: bool,
    pub pad: [u8; 5],
    pub shape: SiftScopeShapeC,
    pub l1_sh: SiftScopeShapeC,
}

/// C-ABI mirror of `SiftMemberRun`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftMemberRunC {
    pub start: u16,
    pub len: u16,
    pub excl: u16,
    pub uid: u16,
}

/// C-ABI mirror of `SiftMembership`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftMembershipC {
    pub hi: u16,
    pub lo: u16,
    pub run: u16,
}

/// C-ABI mirror of `SiftMemberships` (120 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftMembershipsC {
    pub cx: *mut HostMemCtx,
    pub file: *mut sift_abi::HostBufFile,
    pub items: *mut SiftMembershipC,
    pub runs: *mut SiftMemberRunC,
    pub mtab: *mut c_void,
    pub nuniq: u32,
    pub nruns: u32,
    pub capruns: u32,
    pub n: u32,
    pub cap: u32,
    pub pad0: u32,
    pub total: u64,
    pub row_total: u64,
    pub pos: u64,
    pub head: u64,
    pub peak: usize,
    pub sorted: bool,
    pub no_uid: bool,
    pub pad1: [u8; 6],
    pub last_key: u64,
}

/// C-ABI mirror of `KeyExclAcc` (840 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct KeyExclAccC {
    pub all: SiftScopeCubeAccC,
    pub months: SiftScopeMonthTableC,
    pub days: SiftScopeDayTableC,
}

/// C-ABI mirror of `KeyAcc` (2448 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct KeyAccC {
    pub ord: u32,
    pub idx: u32,
    pub scope_key: i64,
    pub narrivals: u32,
    pub refs: [SiftScopeGranRefC; SIFT_SCOPE_L1_CAP],
    pub nrefs: u16,
    pub impure: bool,
    pub has_null_time: bool,
    pub members_unknown: bool,
    pub pad0: [u8; 7],
    pub mlo: i64,
    pub mhi: i64,
    pub mcount: u32,
    pub pad1: u32,
    pub last_member: i64,
    pub members: *mut i64,
    pub nmembers: u32,
    pub capmembers: u32,
    pub first_arrival: u32,
    pub pad2: u32,
    pub l1_all: SiftScopeCubeAccC,
    pub l1_months: SiftScopeMonthTableC,
    pub l1_days: SiftScopeDayTableC,
    pub l1_rows: StringInfoDataC,
    pub l2_all: SiftScopeCubeAccC,
    pub l2_months: SiftScopeMonthTableC,
    pub l2_days: SiftScopeDayTableC,
    pub l1_excl: *mut KeyExclAccC,
    pub excl: *mut KeyExclAccC,
    pub member_total: u64,
    pub ring: *mut SiftTopKHeapC,
    pub mmap: SiftMonthMapAccC,
    pub est_base: usize,
    pub est_open: usize,
    pub est_l2m: usize,
    pub spill_file: i32,
    pub spill_pad: i32,
    pub spill_off: i64,
    pub l2_from_l1: bool,
    pub pad3: [u8; 3],
    pub spill_arrival: u32,
    pub open_part_id: u64,
    pub open_part_gen: u64,
    pub pcontrib_flushed: bool,
    pub pad4: [u8; 7],
}

impl core::fmt::Debug for KeyAccC {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("KeyAccC")
            .field("ord", &self.ord)
            .field("nrefs", &self.nrefs)
            .finish_non_exhaustive()
    }
}

/// C-ABI mirror of `NodeRec` (144 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct NodeRecC {
    pub d: SiftScopeL1NodeC,
    pub pm_ord: u32,
    pub block_len: u32,
    pub block_off: u64,
    pub first_arrival: u32,
    pub pad: u32,
    pub part_id: u64,
    pub part_gen: u64,
}

/// C-ABI mirror of `SiftScopePreaggCell` (16480 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct SiftScopePreaggCellC {
    pub member: i64,
    pub time: i64,
    pub has_time: bool,
    pub pad: [u8; 7],
    pub row_count: u64,
    pub dim: [i64; SIFT_SCOPE_DIMS_CAP],
    pub leaf: [SiftScopeLeafAggC; SIFT_SCOPE_MEAS_CAP as usize],
}

impl core::fmt::Debug for SiftScopePreaggCellC {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftScopePreaggCellC")
            .field("member", &self.member)
            .field("row_count", &self.row_count)
            .finish_non_exhaustive()
    }
}

/// C-ABI mirror of `SiftEmitStreamStitch` (184 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftEmitStreamStitchC {
    pub out: *mut c_void,
    pub l1_start: u64,
    pub wide: bool,
    pub pad0: [u8; 3],
    pub nrings: u32,
    pub has_time: bool,
    pub has_excl: bool,
    pub pad1: [u8; 6],
    pub mm_wr: *mut c_void,
    pub l2_wr: *mut c_void,
    pub year_wr: *mut c_void,
    pub year_desc_pool: *mut c_void,
    pub nyears: *mut u32,
    pub day_wr: *mut c_void,
    pub day_desc_pool: *mut c_void,
    pub ndays: *mut u32,
    pub excl_wr: *mut c_void,
    pub excl_key_pool: *mut c_void,
    pub excl_year_pool: *mut c_void,
    pub excl_month_pool: *mut c_void,
    pub excl_db_pool: *mut c_void,
    pub nexcl_keys: *mut u32,
    pub nexcl_years: *mut u32,
    pub nexcl_months: *mut u32,
    pub nexcl_dbs: *mut u32,
    pub nkeys: *mut u32,
    pub nnodes: *mut u32,
}

/// C-ABI mirror of `SiftScopePoolBudget` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopePoolBudgetC {
    pub used: u64,
    pub peak: u64,
    pub limit: u64,
    pub live_cx: *mut c_void,
}

/// C-ABI mirror of `SiftPartContribWriter` (72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPartContribWriterC {
    pub cx: *mut HostMemCtx,
    pub own_cx: *mut HostMemCtx,
    pub local_budget: SiftScopePoolBudgetC,
    pub p: *mut c_void,
    pub pool_inline: u64,
    pub nentries: u32,
    pub inited: bool,
    pub pad: [u8; 3],
}

/// C-ABI mirror of `SiftPcontribCursor` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPcontribCursorC {
    pub dir_sec: *const SiftScopeSectionC,
    pub blob_sec: *const SiftScopeSectionC,
    pub dir_off: u64,
    pub nentries: u32,
    pub pos: u32,
    pub next_key_ord: u32,
    pub is_v3: bool,
    pub has_next: bool,
    pub pad: [u8; 2],
}

impl Default for SiftPcontribCursorC {
    fn default() -> Self {
        Self {
            dir_sec: core::ptr::null(),
            blob_sec: core::ptr::null(),
            dir_off: 0,
            nentries: 0,
            pos: 0,
            next_key_ord: 0,
            is_v3: false,
            has_next: false,
            pad: [0; 2],
        }
    }
}

/// C-ABI mirror of `SiftJoinSrc` (128 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftJoinSrcC {
    pub meta: *const SiftScopeMetaC,
    pub root: *const SiftScopeL2RootC,
    pub root_ord: u32,
    pub pad0: u32,
    pub dirty_node: *const bool,
    pub dirty_refs: *const u64,
    pub patched_nodes: *const SiftKeyNodeRecC,
    pub kept_cube: *const SiftScopeCubeAccC,
    pub kept_months: *const SiftScopeMonthTableC,
    pub kept_days: *const SiftScopeDayTableC,
    pub kept_excl: *const SiftKeyExclC,
    pub drop: *const u32,
    pub taken: *const u64,
    pub ndrop: u32,
    pub ntaken: u32,
    pub gidx_shift: u32,
    pub pad1: u32,
    pub part_gidx_map: *const c_void,
    pub npart_gidx_map: u32,
    pub slice_base: u32,
}

/// C-ABI mirror of `SiftMpostRec` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftMpostRecC {
    pub part_id: u64,
    pub member: i64,
    pub gidx: u32,
    pub pad: u32,
}

/// C-ABI mirror of `SiftMpostCoarse` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftMpostCoarseC {
    pub part_id: u64,
    pub member_lo: i64,
    pub member_hi: i64,
}

/// C-ABI mirror of `SiftMpostAcc` (3056 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct SiftMpostAccC {
    pub active: bool,
    pub pad0: [u8; 7],
    pub recs: [u64; 376],
    pub coarse: *mut SiftMpostCoarseC,
    pub ncoarse: u32,
    pub ccap: u32,
    pub rec_limit: u64,
    pub budget: *mut SiftScopePoolBudgetC,
    pub mcxt: *mut HostMemCtx,
}

impl core::fmt::Debug for SiftMpostAccC {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftMpostAccC")
            .field("active", &self.active)
            .field("ncoarse", &self.ncoarse)
            .finish_non_exhaustive()
    }
}

/// C-ABI mirror of `SiftMpostSpan` (12 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftMpostSpanC {
    pub global_base: u32,
    pub local_base: u32,
    pub ngranules: u32,
}

/// C-ABI mirror of `SiftMpostLayout` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftMpostLayoutC {
    pub part_id: u64,
    pub gen_hash: u64,
    pub ngranules: u32,
    pub pad0: u32,
    pub spans: *mut SiftMpostSpanC,
    pub nspans: u32,
    pub pad1: u32,
}

/// C-ABI mirror of `SiftMemberPostHdr` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftMemberPostHdrC {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub nparts: u32,
    pub reserved: u32,
    pub parts_off: u64,
    pub blocks_off: u64,
    pub data_off: u64,
}

/// C-ABI mirror of `SiftMemberPostPart` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftMemberPostPartC {
    pub part_id: u64,
    pub part_gen_hash: u64,
    pub member_lo: i64,
    pub member_hi: i64,
    pub base_granule: u32,
    pub ngranules: u32,
    pub block_first: u32,
    pub block_count: u32,
    pub nmembers: u32,
    pub flags: u16,
    pub pad: u16,
}

/// C-ABI mirror of `SiftMemberPostBlock` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftMemberPostBlockC {
    pub first_member: i64,
    pub data_off: u64,
    pub data_len: u32,
    pub nmembers: u16,
    pub flags: u16,
}

/// C-ABI mirror of `SiftMpostWriter` (1512 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct SiftMpostWriterC {
    pub parts: *mut SiftMemberPostPartC,
    pub nparts: u32,
    pub pcap: u32,
    pub blocks: *mut SiftMemberPostBlockC,
    pub nblocks: u32,
    pub bcap: u32,
    pub data: [u64; 184],
    pub use_v2: bool,
    pub pad: [u8; 7],
}

impl core::fmt::Debug for SiftMpostWriterC {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftMpostWriterC")
            .field("nparts", &self.nparts)
            .field("nblocks", &self.nblocks)
            .finish_non_exhaustive()
    }
}
