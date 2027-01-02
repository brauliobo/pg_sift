use super::*;
pub use sift_f2_cube::abi_types_meta::{
    SiftMemberPostBlockC, SiftMemberPostHdrC, SiftMemberPostPartC, SiftMemberRunC, SiftMembershipC, SiftMpostCoarseC,
    SiftMpostRecC, SiftMpostSpanC, SiftScopeDimsMetaHdrC, SiftScopeGranRangeC, SiftScopeRowHitC, SiftScopeTrailerC,
};
pub use sift_pg_f2_storage::host::SiftScopeMetaHeaderC;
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
sift_pg_base::from_zeros!(SiftScopeSecEntryC);
pub use sift_pg_f2_storage::host::SiftScopeDimDescC;
pub use sift_pg_f2_storage::host::SiftScopeL0SliceEntryC;
/// C-ABI mirror of `SiftPatchedPartContrib`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPatchedPartContribC {
    pub(crate) part_id: u64,
    pub(crate) bytes: *mut c_char,
    pub(crate) len: u32,
    pub(crate) pad: u32,
}
/// C-ABI mirror of `SiftKeyNodeRec` (152 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftKeyNodeRecC {
    pub(crate) node: SiftScopeL1NodeC,
    pub(crate) block: *const c_char,
    pub(crate) block_len: u32,
    pub(crate) pad0: u32,
    pub(crate) block_off: u64,
    pub(crate) from: *const c_void,
    pub(crate) from_ord: u32,
    pub(crate) pad1: u32,
}
sift_pg_base::from_zeros!(SiftKeyNodeRecC);
/// C-ABI mirror of `SiftCubeKeyPlan` (280 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCubeKeyPlanC {
    pub(crate) key: i64,
    pub(crate) old: *const SiftScopeL2RootC,
    pub(crate) old_root: SiftScopeL2RootC,
    pub(crate) old_ord: u32,
    pub(crate) from_overlay: bool,
    pub(crate) pad0: [u8; 3],
    pub(crate) dirty_node: *mut bool,
    pub(crate) dirty_refs: *mut u64,
    pub(crate) patched_nodes: *mut SiftKeyNodeRecC,
    pub(crate) drop: *mut u32,
    pub(crate) dead_slices: *mut u32,
    pub(crate) mask: *mut u32,
    pub(crate) ndrop: u32,
    pub(crate) ndead: u32,
    pub(crate) nmask: u32,
    pub(crate) kept_len: u32,
    pub(crate) taken: *mut u64,
    pub(crate) slices: *mut c_void,
    pub(crate) ntaken: u32,
    pub(crate) nslices: u32,
    pub(crate) kept_cube: *mut SiftScopeCubeAccC,
    pub(crate) kept_months: *mut SiftScopeMonthTableC,
    pub(crate) kept_days: *mut SiftScopeDayTableC,
    pub(crate) kept_excl: *mut SiftKeyExclC,
    pub(crate) kept_off: u64,
    pub(crate) rebuilt_parts: *mut u64,
    pub(crate) nrebuilt_parts: u32,
    pub(crate) npatched_pcontrib: u32,
    pub(crate) patched_pcontrib: *mut SiftPatchedPartContribC,
}
impl SiftCubeKeyPlanC {
    pub(in crate::cube) fn old_root_ref(&self) -> &SiftScopeL2RootC {
        unsafe { &*self.old }
    }
    /// Whole-node dirtiness and the dirty reference mask of L1 node `i`.
    ///
    /// # Safety
    /// `dirty_node`, and `dirty_refs` when non-null, must each hold `count` elements.
    pub(in crate::cube) fn node_dirt(&self, i: u32, count: u32) -> (bool, u64) {
        unsafe {
            (
                sift_pg_base::guard::opt_slice(self.dirty_node, count as usize)[i as usize],
                if self.dirty_refs.is_null() {
                    0
                } else {
                    sift_pg_base::guard::opt_slice(self.dirty_refs, count as usize)[i as usize]
                },
            )
        }
    }
}
/// C-ABI mirror of `SiftScopeRowHits`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeRowHitsC {
    pub(crate) v: *mut SiftScopeRowHitC,
    pub(crate) n: u32,
    pub(crate) cap: u32,
}
/// C-ABI mirror of `SiftScopeGranCube`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeGranCubeC {
    pub(crate) all: *const SiftScopeCubeAccC,
    pub(crate) months: *const SiftScopeMonthTableC,
    pub(crate) days: *const SiftScopeDayTableC,
}
sift_pg_base::from_zeros!(SiftScopeGranCubeC);
impl Default for SiftScopeGranCubeC {
    fn default() -> Self {
        Self { all: core::ptr::null(), months: core::ptr::null(), days: core::ptr::null() }
    }
}
#[derive(Copy, Clone)]
pub enum DsetGone<'a> {
    Never,
    Dirty(&'a SiftScopeDirtyC),
    Custom(&'a dyn Fn(u32, i64, i32, u64) -> bool),
}
impl core::fmt::Debug for DsetGone<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Never => f.write_str("DsetGone::Never"),
            Self::Dirty(d) => f.debug_tuple("DsetGone::Dirty").field(d).finish(),
            Self::Custom(_) => f.write_str("DsetGone::Custom(..)"),
        }
    }
}
impl DsetGone<'_> {
    pub(crate) fn is_gone(&self, d: u32, id: i64, month: i32, part_id: u64) -> bool {
        match *self {
            Self::Never => false,
            Self::Dirty(dr) => {
                if dr.nmembers == 0 || dr.members.is_null() {
                    return false;
                }
                let s = unsafe { sift_pg_base::guard::opt_slice(dr.members, dr.nmembers as usize) };
                s.binary_search(&id).is_ok()
            }
            Self::Custom(f) => f(d, id, month, part_id),
        }
    }
}
/// C-ABI mirror of `SiftSliceSwap`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSliceSwapC {
    pub(crate) slice_id: u32,
    pub(crate) pad: u32,
    pub(crate) entry: SiftScopeL0SliceEntryC,
    pub(crate) bytes: *mut c_char,
}
/// C-ABI mirror of `SiftKeySubState` (1000 bytes).
#[repr(C)]
#[derive(Debug, Default)]
pub struct SiftKeySubStateC {
    pub(crate) all: SiftScopeCubeAccC,
    pub(crate) months: SiftScopeMonthTableC,
    pub(crate) days: SiftScopeDayTableC,
    pub(crate) excl: *mut SiftKeyExclC,
    pub(crate) has_time: bool,
    pub(crate) dual_excl: bool,
    pub(crate) null_filt: bool,
    pub(crate) pad: [u8; 5],
    pub(crate) shape: SiftScopeShapeC,
    pub(crate) l1_sh: SiftScopeShapeC,
}
sift_pg_base::from_zeros!(SiftKeySubStateC);
impl SiftKeySubStateC {
    pub(crate) fn excl_mut(&mut self) -> Option<&mut SiftKeyExclC> {
        unsafe { self.excl.as_mut() }
    }
}
/// C-ABI mirror of `SiftMemberships` (120 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct SiftMembershipsC {
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) file: Option<sift_pg_base::pg::SpillFile>,
    pub(crate) items: *mut SiftMembershipC,
    pub(crate) runs: *mut SiftMemberRunC,
    pub(crate) mtab: *mut c_void,
    pub(crate) nuniq: u32,
    pub(crate) nruns: u32,
    pub(crate) capruns: u32,
    pub(crate) n: u32,
    pub(crate) cap: u32,
    pub(crate) pad0: u32,
    pub(crate) total: u64,
    pub(crate) row_total: u64,
    pub(crate) pos: u64,
    pub(crate) head: u64,
    pub(crate) peak: usize,
    pub(crate) sorted: bool,
    pub(crate) no_uid: bool,
    pub(crate) pad1: [u8; 6],
    pub(crate) last_key: u64,
}
/// C-ABI mirror of `KeyExclAcc` (840 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct KeyExclAccC {
    pub(crate) all: SiftScopeCubeAccC,
    pub(crate) months: SiftScopeMonthTableC,
    pub(crate) days: SiftScopeDayTableC,
}
/// C-ABI mirror of `KeyAcc` (2448 bytes).
#[repr(C)]
pub struct KeyAccC {
    pub(crate) ord: u32,
    pub(crate) idx: u32,
    pub(crate) scope_key: i64,
    pub(crate) narrivals: u32,
    pub(crate) refs: [SiftScopeGranRefC; SIFT_SCOPE_L1_CAP],
    pub(crate) nrefs: u16,
    pub(crate) impure: bool,
    pub(crate) has_null_time: bool,
    pub(crate) members_unknown: bool,
    pub(crate) pad0: [u8; 7],
    pub(crate) mlo: i64,
    pub(crate) mhi: i64,
    pub(crate) mcount: u32,
    pub(crate) pad1: u32,
    pub(crate) last_member: i64,
    pub(crate) members: *mut i64,
    pub(crate) nmembers: u32,
    pub(crate) capmembers: u32,
    pub(crate) first_arrival: u32,
    pub(crate) pad2: u32,
    pub(crate) l1_all: SiftScopeCubeAccC,
    pub(crate) l1_months: SiftScopeMonthTableC,
    pub(crate) l1_days: SiftScopeDayTableC,
    pub(crate) l1_rows: StringInfoDataC,
    pub(crate) l2_all: SiftScopeCubeAccC,
    pub(crate) l2_months: SiftScopeMonthTableC,
    pub(crate) l2_days: SiftScopeDayTableC,
    pub(crate) l1_excl: *mut KeyExclAccC,
    pub(crate) excl: *mut KeyExclAccC,
    pub(crate) member_total: u64,
    pub(crate) ring: *mut SiftTopKHeapC,
    pub(crate) mmap: SiftMonthMapAccC,
    pub(crate) est_base: usize,
    pub(crate) est_open: usize,
    pub(crate) est_l2m: usize,
    pub(crate) spill_file: i32,
    pub(crate) spill_pad: i32,
    pub(crate) spill_off: i64,
    pub(crate) l2_from_l1: bool,
    pub(crate) pad3: [u8; 3],
    pub(crate) spill_arrival: u32,
    pub(crate) open_part_id: u64,
    pub(crate) open_part_gen: u64,
    pub(crate) pcontrib_flushed: bool,
    pub(crate) pad4: [u8; 7],
}
impl KeyAccC {
    pub(crate) fn members(&self) -> &[i64] {
        unsafe { sift_pg_base::guard::opt_slice(self.members, self.nmembers as usize) }
    }
    pub(crate) fn rings(&self, nrings: usize) -> &[SiftTopKHeapC] {
        unsafe { sift_pg_base::guard::opt_slice(self.ring, nrings) }
    }
    pub(crate) fn rings_mut(&mut self, nrings: usize) -> &mut [SiftTopKHeapC] {
        unsafe { sift_pg_base::guard::opt_slice_mut(self.ring, nrings) }
    }
    pub(crate) fn l1_excl_mut(&mut self) -> Option<&mut KeyExclAccC> {
        unsafe { self.l1_excl.as_mut() }
    }
}
impl core::fmt::Debug for KeyAccC {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("KeyAccC").field("ord", &self.ord).field("nrefs", &self.nrefs).finish_non_exhaustive()
    }
}
/// C-ABI mirror of `NodeRec` (144 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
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
sift_pg_base::from_zeros!(NodeRecC);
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
    pub(crate) out: crate::f2::cube::out::OutRef,
    pub(crate) l1_start: u64,
    pub(crate) wide: bool,
    pub(crate) pad0: [u8; 3],
    pub(crate) nrings: u32,
    pub(crate) has_time: bool,
    pub(crate) has_excl: bool,
    pub(crate) pad1: [u8; 6],
    pub(crate) mm_pool: *mut crate::cube::abi::SiftScopePoolC,
    pub(crate) l2_pool: *mut crate::cube::abi::SiftScopePoolC,
    pub(crate) year_pool: *mut crate::cube::abi::SiftScopePoolC,
    pub(crate) year_desc_pool: *mut crate::cube::abi::SiftScopePoolC,
    pub(crate) nyears: *mut u32,
    pub(crate) day_pool: *mut crate::cube::abi::SiftScopePoolC,
    pub(crate) day_desc_pool: *mut crate::cube::abi::SiftScopePoolC,
    pub(crate) ndays: *mut u32,
    pub(crate) excl_pool: *mut crate::cube::abi::SiftScopePoolC,
    pub(crate) excl_key_pool: *mut crate::cube::abi::SiftScopePoolC,
    pub(crate) excl_year_pool: *mut crate::cube::abi::SiftScopePoolC,
    pub(crate) excl_month_pool: *mut crate::cube::abi::SiftScopePoolC,
    pub(crate) excl_db_pool: *mut crate::cube::abi::SiftScopePoolC,
    pub(crate) nexcl_keys: *mut u32,
    pub(crate) nexcl_years: *mut u32,
    pub(crate) nexcl_months: *mut u32,
    pub(crate) nexcl_dbs: *mut u32,
    pub(crate) nkeys: *mut u32,
    pub(crate) nnodes: *mut u32,
}
sift_pg_base::from_zeros!(SiftEmitStreamStitchC);
/// C-ABI mirror of `SiftScopePoolBudget` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopePoolBudgetC {
    pub(crate) used: u64,
    pub(crate) peak: u64,
    pub(crate) limit: u64,
    pub(crate) live_cx: *mut sift_abi::HostMemCtx,
}
/// C-ABI mirror of `SiftPartContribWriter` (72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPartContribWriterC {
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) own_cx: *mut HostMemCtx,
    pub(crate) local_budget: SiftScopePoolBudgetC,
    pub(crate) p: *mut c_void,
    pub(crate) pool_inline: u64,
    pub(crate) nentries: u32,
    pub(crate) inited: bool,
    pub(crate) pad: [u8; 3],
}
sift_pg_base::from_zeros!(SiftPartContribWriterC);
/// C-ABI mirror of `SiftJoinSrc` (128 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftJoinSrcC {
    pub(crate) meta: *const SiftScopeMetaC,
    pub(crate) root: *const SiftScopeL2RootC,
    pub(crate) root_ord: u32,
    pub(crate) pad0: u32,
    pub(crate) dirty_node: *const bool,
    pub(crate) dirty_refs: *const u64,
    pub(crate) patched_nodes: *const SiftKeyNodeRecC,
    pub(crate) kept_cube: *const SiftScopeCubeAccC,
    pub(crate) kept_months: *const SiftScopeMonthTableC,
    pub(crate) kept_days: *const SiftScopeDayTableC,
    pub(crate) kept_excl: *const SiftKeyExclC,
    pub(crate) drop: *const u32,
    pub(crate) taken: *const u64,
    pub(crate) ndrop: u32,
    pub(crate) ntaken: u32,
    pub(crate) gidx_shift: u32,
    pub(crate) pad1: u32,
    pub(crate) part_gidx_map: *const c_void,
    pub(crate) npart_gidx_map: u32,
    pub(crate) slice_base: u32,
}
sift_pg_base::from_zeros!(SiftJoinSrcC);
/// C-ABI mirror of `SiftMpostAcc` (3056 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct SiftMpostAccC {
    pub(crate) active: bool,
    pub(crate) pad0: [u8; 7],
    pub(crate) recs: [u64; 376],
    pub(crate) coarse: *mut SiftMpostCoarseC,
    pub(crate) ncoarse: u32,
    pub(crate) ccap: u32,
    pub(crate) rec_limit: u64,
    pub(crate) budget: *mut SiftScopePoolBudgetC,
    pub(crate) mcxt: *mut HostMemCtx,
}
sift_pg_base::from_zeros!(SiftMpostAccC);
impl core::fmt::Debug for SiftMpostAccC {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftMpostAccC")
            .field("active", &self.active)
            .field("ncoarse", &self.ncoarse)
            .finish_non_exhaustive()
    }
}
/// C-ABI mirror of `SiftMpostLayout` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftMpostLayoutC {
    pub(crate) part_id: u64,
    pub(crate) gen_hash: u64,
    pub(crate) ngranules: u32,
    pub(crate) pad0: u32,
    pub(crate) spans: *mut SiftMpostSpanC,
    pub(crate) nspans: u32,
    pub(crate) pad1: u32,
}
sift_pg_base::from_zeros!(SiftMpostLayoutC);
/// C-ABI mirror of `SiftMpostWriter` (1512 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct SiftMpostWriterC {
    pub(crate) parts: *mut SiftMemberPostPartC,
    pub(crate) nparts: u32,
    pub(crate) pcap: u32,
    pub(crate) blocks: *mut SiftMemberPostBlockC,
    pub(crate) nblocks: u32,
    pub(crate) bcap: u32,
    pub(crate) data: [u64; 184],
    pub(crate) use_v2: bool,
    pub(crate) pad: [u8; 7],
}
sift_pg_base::from_zeros!(SiftMpostWriterC);
impl core::fmt::Debug for SiftMpostWriterC {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftMpostWriterC")
            .field("nparts", &self.nparts)
            .field("nblocks", &self.nblocks)
            .finish_non_exhaustive()
    }
}

sift_pg_base::from_zeros!(SiftCubeKeyPlanC);
