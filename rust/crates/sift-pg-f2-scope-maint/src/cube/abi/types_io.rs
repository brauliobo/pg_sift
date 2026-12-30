use super::*;
pub use sift_f2_cube::abi_types_io::{
    EmKeyC, SiftEmDayMaskHdrC, SiftPairBlockV2C, SiftParShardFooterC, SiftScopeCubeHeaderC, SiftScopeDayBlockEntryC,
    SiftScopeEntityMonthEntryC, SiftScopeEntityMonthHeaderC, SiftScopeSpanC, SiftScopeTopKBlock64C,
    SiftScopeTopKBlockC,
};
pub use sift_pg_f2_storage::host::SiftScopeMetaC;
pub use sift_pg_f2_storage::host::SiftScopeReadMaskC;
/// C-ABI mirror of `SiftKeyExcl` (888 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftKeyExclC {
    pub all: SiftScopeCubeAccC,
    pub years: SiftScopeYearTableC,
    pub months: SiftScopeMonthTableC,
    pub days: SiftScopeDayTableC,
    pub ring_excl_mask: [u64; SIFT_SCOPE_TOPK_RINGS_CAP],
}
sift_pg_base::from_zeros!(SiftKeyExclC);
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
    pub from: *const crate::cube::abi::SiftScopeMetaC,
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
sift_pg_base::from_zeros!(SiftKeyRecC);
/// C-ABI mirror of PostgreSQL `StringInfoData`.
pub use crate::shared::StringInfoDataC;
pub use sift_pg_f2_storage::host::SiftScopeSectionC;
/// C-ABI mirror of `SiftScopeYearEntry`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeYearEntryC {
    pub year: i32,
    pub cube: SiftScopeCubeAccC,
}
sift_pg_base::from_zeros!(SiftScopeYearEntryC);
/// C-ABI mirror of `SiftScopeYearTable`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeYearTableC {
    pub n: u32,
    pub cap: u32,
    pub e: *mut SiftScopeYearEntryC,
}
sift_pg_base::from_zeros!(SiftScopeYearTableC);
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
sift_pg_base::from_zeros!(SiftEmDayMasksC);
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
sift_pg_base::from_zeros!(SiftPairCkptV2HdrC);
/// C-ABI mirror of `SiftPairRun`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPairRunC {
    pub member: i64,
    pub key: i64,
    pub mult: u64,
}
sift_pg_base::from_zeros!(SiftPairRunC);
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
    pub out: *mut crate::cube::abi::SiftScopeWriteC,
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
sift_pg_base::from_zeros!(EmOutC);
/// C-ABI mirror of `EmSpillRun`.
#[derive(Copy, Clone, Debug)]
#[repr(C)]
pub struct EmSpillRunC {
    pub f: *mut sift_abi::HostBufFile,
    pub n: u64,
}
/// C-ABI mirror of `EmPartFile`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct EmPartFileC {
    pub f: *mut sift_abi::HostBufFile,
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
    pub file: *mut sift_abi::HostBufFile,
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
sift_pg_base::from_zeros!(SiftScopePoolC);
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
pub use sift_pg_f2_storage::host::SiftScopeWriteC;
/// C-ABI mirror of `SiftEmit` (792 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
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
    pub member_list_cube: SiftScopeSectionC,
    pub source: *const c_void,
}
sift_pg_base::from_zeros!(SiftEmitC);

sift_pg_base::from_zeros!(EmPartFileC, SiftScopeSortC);
