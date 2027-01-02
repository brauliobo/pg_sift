use crate::cube::abi::Section;
use crate::cube::abi::*;
use crate::cube::out::OutRef;
pub use sift_f2_cube::abi_types_core::{
    ScopeGenerationRunV3C, ScopeKeyPartEntryC, ScopeKeyPartRouteHdrC, ScopePartitionV3C, ScopeStreamV3C,
    SiftArrivalRangeC, SiftEntHomeC, SiftEntRouteHeaderC, SiftEntRoutePartRecC, SiftEntRoutePartTripleC,
    SiftEntRoutePartsHdrC, SiftScopeL2ExtraTopKC, SiftScopeMonthMapHeaderC, SiftScopePartContribBlobHdrC,
    SiftScopePartContribBoundsC, SiftScopePartContribEntryC, SiftScopePartContribHdrC, SiftScopeRingCandC,
    SiftScopeTailC, SiftScopeTopKDescC, SiftScopeZoneC,
};
/// C-ABI mirror of `SiftMemberFold` (1704 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct SiftMemberFoldC {
    pub(crate) member: i64,
    pub(crate) all: SiftScopeCubeAccC,
    pub(crate) months: SiftScopeMonthTableC,
    pub(crate) days: SiftScopeDayTableC,
    pub(crate) excl_all: SiftScopeCubeAccC,
    pub(crate) excl_months: SiftScopeMonthTableC,
    pub(crate) excl_days: SiftScopeDayTableC,
    pub(crate) ninc: u32,
    pub(crate) nexcl: u32,
    pub(crate) has_inc: bool,
    pub(crate) has_excl: bool,
    pub(crate) pad0: [u8; 6],
}
/// C-ABI mirror of `SiftScopeBaseBins` (2064 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeBaseBinsC {
    pub bin_meas: SiftMeasMaskC,
    pub bin_cut: [[f64; 2]; SIFT_SCOPE_MEAS_CAP as usize],
}
sift_pg_base::from_zeros!(SiftScopeBaseBinsC);
#[derive(Copy, Clone, Debug)]
pub struct SiftBuildSpecSnapC {
    pub(crate) shape: SiftScopeShapeC,
    pub(crate) bin_cut_ptr: *const [f64; 2],
    pub(crate) map_meas: *const c_void,
    pub(crate) list_meas: *const c_void,
    pub list_meas_n: u32,
    pub list_meas_avg0: u32,
    pub(crate) dset_filter_meas: i16,
    pub(crate) scope_ord: u8,
    pub(crate) topk: u8,
    pub(crate) flags: u32,
    pub(crate) member_leaf: i16,
    pub(crate) time_leaf: i16,
    pub(crate) null_filter_leaf: i16,
    pub(crate) extra_leaf: [i16; SIFT_SCOPE_TOPK_RINGS_CAP - 1],
    pub(crate) ntopk_rings: u8,
    pub(crate) store_l0: bool,
    pub(crate) row_filter: bool,
    pub(crate) legacy_f2: bool,
    pub(crate) opt_stream_v2: bool,
    pub(crate) no_opt_streams: bool,
    pub(crate) partial: bool,
    pub(crate) multi_part_ids: bool,
    pub(crate) l1_full_shape: bool,
    pub has_envelope: bool,
    pub pad0: [u8; 2],
    pub(crate) schema_hash: u64,
    pub(crate) meta_epoch: u64,
    pub(crate) mem_budget: u64,
    pub(crate) pool_limit: u64,
    pub(crate) nrows: u64,
    pub(crate) slice_base: u32,
    pub(crate) key_shard_id: u32,
    pub(crate) key_shard_n: u32,
    pub(crate) append_dict_n: u32,
    pub(crate) pool_budget: *mut SiftScopePoolBudgetC,
    pub(crate) stamps: [u64; 9],
    pub(crate) dim_desc: *const SiftScopeDimDescC,
    pub(crate) rollup_def: *const SiftScopeRollupDefC,
    pub(crate) append_dict: *const *const c_char,
    pub(crate) append_dict_len: *const u32,
    pub(crate) output: OutRef,
    pub(crate) em_hll: *mut u8,
    pub(crate) em_dropped: *mut u32,
    pub(crate) end_peak_bytes: *mut u64,
    pub(crate) absorbed: *const SiftScopeAbsorbedC,
    pub(crate) source: *const c_void,
    pub(crate) source_granules: u32,
    pub(crate) source_has_write_owners: bool,
    pub(crate) source_multi_part_ids: bool,
    pub pad1: [u8; 2],
}
sift_pg_base::from_zeros!(SiftBuildSpecSnapC);
pub use sift_pg_f2_storage::host::ScopeRootV3C;
pub use sift_pg_f2_storage::host::{SiftScopeL1NodeC, SiftScopeL2RootC, SiftScopePartMapEntryC};
/// C-ABI mirror of `SiftScopeGranRef`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeGranRefC {
    pub global_granule_idx: u32,
    pub slice_id: u32,
}
sift_pg_base::from_zeros!(SiftScopeGranRefC);
/// C-ABI mirror of `SiftScopeMonthBucket`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeMonthBucketC {
    pub month_id: i32,
    pub flags: u16,
    pub count: u16,
    pub data_off: u32,
}
sift_pg_base::from_zeros!(SiftScopeMonthBucketC);
/// C-ABI mirror of `SiftScopeGranHead` (208 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeGranHeadC {
    pub nrows: u32,
    pub pad0: u32,
    pub member: SiftScopeZoneC,
    pub member_distinct: u32,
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
sift_pg_base::from_zeros!(SiftScopeGranHeadC);
/// C-ABI mirror of full `SiftScopeRows` (`src/col/f2/del/pend.h`, 2392 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeRowsFullC {
    pub(crate) n: u32,
    pub(crate) member: *const i64,
    pub(crate) member_null: *const u8,
    pub(crate) time: *const i64,
    pub(crate) time_null: *const u8,
    pub(crate) dim: [*const i64; SIFT_SCOPE_DIMS_CAP],
    pub(crate) meas: [*const i64; SIFT_SCOPE_MEAS_CAP as usize],
    pub(crate) meas_null: [*const u8; SIFT_SCOPE_MEAS_CAP as usize],
    pub(crate) dset: [*const i64; SIFT_SCOPE_DSETS_CAP],
    pub(crate) dset_null: [*const u8; SIFT_SCOPE_DSETS_CAP],
    pub(crate) want_extra: u8,
    pub(crate) extra: [*const i64; 3],
    pub(crate) extra_null: [*const u8; 3],
    pub(crate) want_filter: bool,
    pub(crate) excluded: *const u8,
    pub(crate) has_need: bool,
    pub(crate) need: SiftScopeNeedMaskC,
    pub(crate) span: *const c_void,
    pub(crate) dset_filter_meas_p1: u8,
    pub(crate) dset_ovf_mask: u8,
    pub(crate) first_owned_row: u32,
    pub(crate) has_first_owners: bool,
    pub(crate) first_owners_pm: *const c_void,
    pub(crate) first_owners_pos: u64,
    pub(crate) first_owners_end: u64,
}
sift_pg_base::from_zeros!(SiftScopeRowsFullC);
impl Default for SiftScopeRowsFullC {
    fn default() -> Self {
        Self {
            n: 0,
            member: core::ptr::null(),
            member_null: core::ptr::null(),
            time: core::ptr::null(),
            time_null: core::ptr::null(),
            dim: [core::ptr::null(); SIFT_SCOPE_DIMS_CAP],
            meas: [core::ptr::null(); SIFT_SCOPE_MEAS_CAP as usize],
            meas_null: [core::ptr::null(); SIFT_SCOPE_MEAS_CAP as usize],
            dset: [core::ptr::null(); SIFT_SCOPE_DSETS_CAP],
            dset_null: [core::ptr::null(); SIFT_SCOPE_DSETS_CAP],
            want_extra: 0,
            extra: [core::ptr::null(); 3],
            extra_null: [core::ptr::null(); 3],
            want_filter: false,
            excluded: core::ptr::null(),
            has_need: false,
            need: Default::default(),
            span: core::ptr::null(),
            dset_filter_meas_p1: 0,
            dset_ovf_mask: 0,
            first_owned_row: 0,
            has_first_owners: false,
            first_owners_pm: core::ptr::null(),
            first_owners_pos: 0,
            first_owners_end: 0,
        }
    }
}
impl SiftScopeRowsFullC {
    #[inline]
    pub fn as_rows(&self) -> &SiftScopeRowsC {
        unsafe { &*core::ptr::from_ref(self).cast::<SiftScopeRowsC>() }
    }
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
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftRouteViewC<'a> {
    pub h: SiftEntRouteHeaderC,
    pub s: Section<'a>,
    pub keys: u64,
    pub fences: u64,
    pub ids: u64,
    pub refs: u64,
    pub over: u64,
}
/// C-ABI mirror of `SiftScopeEdit`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeEditC {
    pub changed: *mut i64,
    pub nchanged: u32,
    pub pad0: u32,
    pub own: *mut i64,
    pub nown: u32,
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
#[derive(Copy, Clone, Debug, Default)]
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
sift_pg_base::from_zeros!(SiftScopeDeltaStatsC);
/// C-ABI mirror of `SiftTimeStride`.
pub use crate::abi::sift_types::CTimeStride as SiftTimeStrideC;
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
    pub(crate) n: u32,
    pub(crate) cap: u32,
    pub(crate) last: u32,
    pub(crate) unsorted: bool,
    pub(crate) pad: [u8; 3],
    pub(crate) ht: *mut u32,
    pub(crate) ht_cap: u32,
    pub(crate) pad2: u32,
    pub(crate) e: *mut SiftMonthMapEntryC,
}
sift_pg_base::from_zeros!(SiftMonthMapAccC);
impl SiftMonthMapAccC {
    pub(crate) fn entries(&self) -> &[SiftMonthMapEntryC] {
        unsafe { sift_pg_base::guard::opt_slice(self.e, self.n as usize) }
    }
    pub(crate) fn entries_mut(&mut self) -> &mut [SiftMonthMapEntryC] {
        unsafe { sift_pg_base::guard::opt_slice_mut(self.e, self.n as usize) }
    }
}

sift_pg_base::from_zeros!(SiftScopeEditC);
impl SiftBuildSpecSnapC {
    pub(crate) fn bin_cuts(&self) -> &[[f64; 2]] {
        unsafe { sift_pg_base::guard::opt_slice(self.bin_cut_ptr, self.shape.nmeas as usize) }
    }
}
