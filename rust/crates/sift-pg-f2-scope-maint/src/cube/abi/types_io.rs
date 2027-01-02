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
#[derive(Debug)]
pub struct SiftKeyExclC {
    pub(crate) all: SiftScopeCubeAccC,
    pub(crate) years: SiftScopeYearTableC,
    pub(crate) months: SiftScopeMonthTableC,
    pub(crate) days: SiftScopeDayTableC,
    pub(crate) ring_excl_mask: [u64; SIFT_SCOPE_TOPK_RINGS_CAP],
}
sift_pg_base::from_zeros!(SiftKeyExclC);
/// C-ABI mirror of `SiftKeyRec` (240 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct SiftKeyRecC {
    pub(crate) root: SiftScopeL2RootC,
    pub(crate) nodes: *mut SiftKeyNodeRecC,
    pub(crate) nnodes: u32,
    pub(crate) pad0: u32,
    pub(crate) topk: *mut c_char,
    pub(crate) topk_wide: bool,
    pub(crate) pad1: [u8; 7],
    pub(crate) monthmap: *const c_char,
    pub(crate) from: *const crate::cube::abi::SiftScopeMetaC,
    pub(crate) from_ord: u32,
    pub(crate) pad2: u32,
    pub(crate) l2section: SiftScopeSectionC,
    pub(crate) l2block: *const c_char,
    pub(crate) l2block_len: u32,
    pub(crate) l2block_off: u32,
    pub(crate) l2_years: *mut SiftScopeYearTableC,
    pub(crate) l2_days: *mut SiftScopeDayTableC,
    pub(crate) excl: *mut SiftKeyExclC,
}
sift_pg_base::from_zeros!(SiftKeyRecC);
/// C-ABI mirror of PostgreSQL `StringInfoData`.
pub use crate::shared::StringInfoDataC;
pub use sift_pg_f2_storage::host::{
    Record, Section, SectionBytes, SectionRead, SiftScopeSectionC, record_bytes, record_bytes_mut,
};
/// C-ABI mirror of `SiftScopeYearEntry`.
#[repr(C)]
#[derive(Debug)]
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
impl SiftScopeYearTableC {
    #[inline]
    pub(crate) fn entries(&self) -> &[SiftScopeYearEntryC] {
        // SAFETY: `e` has at least `n` initialized entries.
        unsafe { sift_pg_base::guard::opt_slice(self.e, self.n as usize) }
    }
    #[inline]
    pub(crate) fn entries_mut(&mut self) -> &mut [SiftScopeYearEntryC] {
        // SAFETY: `e` has at least `n` initialized entries.
        unsafe { sift_pg_base::guard::opt_slice_mut(self.e, self.n as usize) }
    }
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
/// Staging buffer for pair-checkpoint v2 block encoding.
#[derive(Clone, Debug)]
pub struct SiftPck2StageC {
    pub members: [i64; SIFT_PAIR_CKPT_V2_BLOCK as usize],
    pub run_off: [u32; (SIFT_PAIR_CKPT_V2_BLOCK as usize) + 1],
    pub nmembers: u16,
    pub all_single: bool,
    pub has_mult: bool,
    pub keys: Vec<i64>,
    pub mults: Vec<u64>,
}
impl SiftPck2StageC {
    pub const fn default_empty() -> Self {
        Self {
            members: [0; SIFT_PAIR_CKPT_V2_BLOCK as usize],
            run_off: [0; (SIFT_PAIR_CKPT_V2_BLOCK as usize) + 1],
            nmembers: 0,
            all_single: true,
            has_mult: false,
            keys: Vec::new(),
            mults: Vec::new(),
        }
    }
    #[inline]
    pub fn nruns(&self) -> u32 {
        self.keys.len() as u32
    }
    #[inline]
    pub fn clear_runs(&mut self) {
        self.keys.clear();
        self.mults.clear();
    }
}
/// C-ABI mirror of `EmSpillRun`.
#[derive(Debug, Default)]
#[repr(C)]
pub struct EmSpillRunC {
    pub f: Option<sift_pg_base::pg::SpillFile>,
    pub n: u64,
}
/// C-ABI mirror of `EmPartFile`.
#[repr(C)]
#[derive(Debug, Default)]
pub struct EmPartFileC {
    pub f: Option<sift_pg_base::pg::SpillFile>,
    pub n: u64,
    pub frame: StringInfoDataC,
    pub used: u32,
    pub pad: u32,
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
#[derive(Debug)]
pub struct SiftScopePoolRefC {
    pub off: u64,
    pub len: u64,
    pub owned_off: u64,
    pub source: SiftScopeSectionC,
}
/// C-ABI mirror of `SiftScopePool` (1472 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct SiftScopePoolC {
    pub(crate) mcxt: *mut HostMemCtx,
    pub(crate) bytes: StringInfoDataC,
    pub(crate) len: u64,
    pub(crate) limit: u64,
    pub(crate) owned_len: u64,
    pub(crate) shared: *mut SiftScopePoolBudgetC,
    pub(crate) shared_held: u64,
    pub(crate) borrow_source: *const c_void,
    pub(crate) refs: *mut SiftScopePoolRefC,
    pub(crate) nrefs: u32,
    pub(crate) cap_refs: u32,
    pub(crate) spill: crate::f2::cube::spill::Spill,
}
sift_pg_base::from_zeros!(SiftScopePoolC);
impl SiftScopePoolC {
    #[inline]
    pub(crate) fn refs(&self) -> &[SiftScopePoolRefC] {
        // SAFETY: `refs` and `nrefs` are managed exclusively by `SiftScopePoolC`.
        unsafe { sift_pg_base::guard::opt_slice(self.refs, self.nrefs as usize) }
    }
    #[inline]
    pub(crate) fn owned_bytes(&self) -> &[u8] {
        // SAFETY: `bytes.data` has `bytes.len` initialized bytes.
        unsafe { sift_pg_base::guard::opt_slice(self.bytes.data.cast::<u8>(), self.bytes.len as usize) }
    }
}
impl Default for SiftScopePoolC {
    fn default() -> Self {
        sift_pg_base::zero::FromZeros::new_zeroed()
    }
}
pub use crate::cube::pool::sort::SiftScopeSortC;
/// C-ABI mirror of `SiftEmit` (792 bytes).
#[repr(C)]
#[derive(Debug, Default)]
pub struct SiftEmitC {
    pub(crate) hdr: SiftScopeMetaHeaderC,
    pub(crate) map_meas: *const c_void,
    pub(crate) base_bins: *const c_void,
    pub(crate) list_meas: *const c_void,
    pub(crate) absorbed: *const SiftScopeAbsorbedC,
    pub(crate) dim_desc: *const SiftScopeDimDescC,
    pub(crate) ndims_meta: u16,
    pub(crate) pad0: [u8; 6],
    pub(crate) rollup_def: *const SiftScopeRollupDefC,
    pub(crate) nrollups_meta: u8,
    pub(crate) pad1: [u8; 7],
    pub(crate) parts: *const SiftScopePartMapEntryC,
    pub(crate) l0: SiftScopeSectionC,
    pub(crate) l0_entries: *const SiftScopeL0SliceEntryC,
    pub(crate) l0_entries_sec: SiftScopeSectionC,
    pub(crate) l0_entries_untimed: bool,
    pub(crate) legacy_f2: bool,
    pub(crate) opt_stream_v2: bool,
    pub(crate) no_opt_streams: bool,
    pub(crate) l0_nentries: u32,
    pub(crate) dict: SiftScopeSectionC,
    pub(crate) dict_src: *const SiftScopeDictC,
    pub(crate) route: *const c_char,
    pub(crate) route_len: u64,
    pub(crate) route_parts: SiftScopeSectionC,
    pub(crate) route_merge: bool,
    pub(crate) pad2: [u8; 7],
    pub(crate) route_a: SiftScopeSectionC,
    pub(crate) route_b: SiftScopeSectionC,
    pub(crate) route_union: *const SiftScopeSectionC,
    pub(crate) route_nunion: u32,
    pub(crate) directory_bytes: u32,
    pub(crate) route_max_gen: u64,
    pub(crate) retired_gens: *const u64,
    pub(crate) nretired_gens: u32,
    pub(crate) pad4: u32,
    pub(crate) pairs: *const SiftScopePairMapC,
    pub(crate) pair_ckpt_v2: SiftScopeSectionC,
    pub(crate) member_postings: SiftScopeSectionC,
    pub(crate) entity_month: SiftScopeSectionC,
    pub(crate) part_owners: *const u64,
    pub(crate) part_phys_first: *const u32,
    pub(crate) part_contrib: SiftScopeSectionC,
    pub(crate) list_cube: SiftScopeSectionC,
    pub(crate) member_list_cube: SiftScopeSectionC,
    pub(crate) source: *const c_void,
}
sift_pg_base::from_zeros!(SiftEmitC);
impl SiftEmitC {
    /// A second emit record over the same sections.
    ///
    /// # Safety
    /// The sources of this record must outlive the copy.
    pub(crate) const unsafe fn alias(&self) -> Self {
        // SAFETY: the record owns nothing that drops.
        unsafe { core::ptr::read(self) }
    }
}

sift_pg_base::from_zeros!(EmPartFileC, SiftScopeSortC);
