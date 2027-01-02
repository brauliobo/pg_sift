use super::*;
use crate::cube::out::OutRef;
pub use sift_f2_cube::abi_types_refresh::{
    SiftHandoffLenC, SiftScopeAbsorbedCellC, SiftScopeAbsorbedDeltaC, SiftScopeAbsorbedDeltasHdrC,
    SiftScopeAbsorbedEntC, SiftScopeAbsorbedHdrC, SiftScopeExclFooterC, SiftScopeExclMonthCellC, SiftScopeMemberKeyC,
    SiftScopeMonthCellC, SiftScopeNewPartC, SiftScopeOptStreamStatsC, SiftScopeParMergeItemC, SiftScopeTopKEntryC,
    SiftScopeTopKEntryWideC, SiftScopeYearCellC,
};
/// C-ABI mirror of `SiftScopeMergeSrc` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeMergeSrcC {
    pub(crate) meta: *const SiftScopeMetaC,
    pub(crate) gidx_shift: u32,
    pub(crate) pad0: u32,
    pub(crate) part_gidx_map: *const c_void,
    pub(crate) npart_gidx_map: u32,
    pub(crate) pad1: u32,
}
/// C-ABI mirror of `SiftScopeMergeJob` (88 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeMergeJobC {
    pub(crate) spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    pub(crate) pm: *const SiftScopePairMapC,
    pub(crate) parts: *const SiftScopePartMapEntryC,
    pub(crate) part_ids: *const u64,
    pub(crate) nparts: u32,
    pub(crate) pad0: u32,
    pub(crate) src: *const SiftScopeMergeSrcC,
    pub(crate) nsrc: u32,
    pub(crate) pad1: u32,
    pub(crate) peak_bytes: *mut u64,
    pub(crate) range_done: *const c_void,
    pub(crate) await_ranges: *const c_void,
    pub(crate) range_arg: *mut c_void,
}
impl SiftScopeMergeSrcC {
    #[inline]
    pub(crate) fn meta(&self) -> &crate::cube::abi::SiftScopeMetaC {
        // SAFETY: `meta` is initialized by the merge job owner.
        unsafe { &*self.meta }
    }
}
impl SiftScopeMergeJobC {
    #[inline]
    pub(crate) fn spec(&self) -> &crate::cube::abi::SiftScopeBuildSpecC {
        // SAFETY: `spec` is initialized by the merge job owner.
        unsafe { &*self.spec }
    }
    #[inline]
    pub(crate) fn sources(&self) -> &[SiftScopeMergeSrcC] {
        // SAFETY: `src` and `nsrc` are initialized together by the merge job owner.
        unsafe { sift_pg_base::guard::opt_slice(self.src, self.nsrc as usize) }
    }
    #[inline]
    pub(crate) fn parts(&self) -> &[SiftScopePartMapEntryC] {
        // SAFETY: `parts` and `nparts` are initialized together by the merge job owner.
        unsafe { sift_pg_base::guard::opt_slice(self.parts, self.nparts as usize) }
    }
    #[inline]
    pub(crate) fn part_ids(&self) -> &[u64] {
        // SAFETY: `part_ids` and `nparts` are initialized together by the merge job owner.
        unsafe { sift_pg_base::guard::opt_slice(self.part_ids, self.nparts as usize) }
    }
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
    pub depth: [u32; SIFT_SCOPE_TOPK_RINGS_CAP],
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
/// C-ABI mirror of `SiftScopePartSwap` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopePartSwapC {
    pub(crate) old_gens: *const u64,
    pub(crate) nold: u32,
    pub(crate) pad0: u32,
    pub(crate) added: *const SiftScopeNewPartC,
    pub(crate) nadded: u32,
    pub(crate) pad1: u32,
}
/// C-ABI mirror of `SiftScopeGranMask` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeGranMaskC {
    pub(crate) off: *const u32,
    pub(crate) gidx: *const u32,
    pub(crate) all_lo: u32,
    pub(crate) all_hi: u32,
}
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftRefreshSpecInfoC {
    pub(crate) shape: SiftScopeShapeC,
    pub(crate) bin_cut_ptr: *const [f64; 2],
    pub(crate) flags: u32,
    pub(crate) time_leaf: i16,
    pub(crate) null_filter_leaf: i16,
    pub(crate) ntopk_rings: u32,
    pub(crate) row_filter: bool,
    pub(crate) legacy_f2: bool,
    pub(crate) opt_stream_v2: bool,
    pub(crate) delta_journal_ok: bool,
    pub(crate) remapped_compaction: bool,
    pub(crate) has_defer_rebuild: bool,
    pub(crate) has_dirty_keys_out: bool,
    pub pad0: u8,
    pub(crate) schema_hash: u64,
    pub(crate) meta_epoch: u64,
    pub(crate) mem_budget: u64,
    pub(crate) em_budget: usize,
    pub(crate) stamps: [u64; 9],
    pub(crate) absorbed: *const SiftScopeAbsorbedC,
    pub(crate) held: *const c_void,
    pub(crate) delta_out: *mut StringInfoDataC,
    pub(crate) output: OutRef,
    pub(crate) scratch: *mut SiftScopePoolC,
}
sift_pg_base::from_zeros!(SiftRefreshSpecInfoC);
/// C-ABI mirror of `SiftEntityMonthAcc`.
#[repr(C)]
#[derive(Debug)]
pub struct SiftEntityMonthAccC {
    pub(crate) mcxt: *mut HostMemCtx,
    pub(crate) shape: SiftScopeShapeC,
    pub(crate) has_cut: bool,
    pub(crate) bin_cut: [[f64; 2]; SIFT_SCOPE_MEAS_CAP as usize],
    pub(crate) budget: usize,
    pub(crate) fan_in: u32,
    pub(crate) frame_blk: u32,
    pub(crate) slot_size: usize,
    pub(crate) bin_slot: [i8; SIFT_SCOPE_MEAS_CAP as usize],
    pub(crate) nbins: u8,
    pub(crate) max_entries: u32,
    pub(crate) sparse: bool,
    pub(crate) map_sparse: bool,
    pub(crate) abort_flag: *mut u32,
    pub(crate) shard_id: u32,
    pub(crate) shard_n: u32,
    pub(crate) calls: u32,
    pub(crate) hll_adds: u32,
    pub(crate) hll: [u8; EM_HLL_M],
    pub(crate) global_hll: [u8; EM_HLL_M],
    pub(crate) shared_hll: *mut u8,
    pub(crate) slots: *mut c_char,
    pub(crate) slot_dims: *mut SiftScopeDimC,
    pub(crate) ndim_all: u32,
    pub(crate) dim_bytes: usize,
    pub(crate) n: u32,
    pub(crate) cap: u32,
    pub(crate) ht: *mut u32,
    pub(crate) ht_cap: u32,
    pub(crate) runs: [EmSpillRunC; EM_MAX_RUNS],
    pub(crate) nruns: u32,
    pub(crate) spills: u64,
    pub(crate) nparts: u32,
    pub(crate) part_bits: u32,
    pub(crate) part_used: u32,
    pub(crate) parted: bool,
    pub(crate) parts: [EmPartFileC; EM_PARTS_MAX],
    pub(crate) pend: *mut EmPartFileC,
    pub(crate) npend: u32,
    pub(crate) pend_cap: u32,
    pub(crate) cur_part_id: u64,
    pub(crate) nparts_seen: u32,
    pub(crate) drop_part_id: bool,
    pub(crate) last_key: EmKeyC,
    pub(crate) last_idx: u32,
    pub(crate) last_valid: bool,
}
pub use sift_pg_f2_storage::host::{SiftOptStreamCacheC, SiftScopeOptStreamFooterC};
/// C-ABI mirror of `SiftOptStreamWriter` (embeds three opaque 1472-byte `SiftScopePool`s).
#[repr(C)]
#[derive(Debug)]
pub struct SiftOptStreamWriterC {
    pub(crate) magic: u32,
    pub(crate) nframes: u32,
    pub(crate) nrestarts: u32,
    pub(crate) active: bool,
    pub(crate) mcxt: *mut HostMemCtx,
    pub(crate) limit: u64,
    pub(crate) budget: *mut c_void,
    pub(crate) payload: [u64; 184],
    pub(crate) restarts: [u64; 184],
    pub(crate) lengths: [u64; 184],
    pub(crate) base_sec: SiftScopeSectionC,
    pub(crate) base_dir_sec: SiftScopeSectionC,
    pub(crate) base_nframes: u32,
    pub(crate) base_nrestarts: u32,
    pub(crate) base_pay_len: u64,
    pub(crate) base_restarts_off: u64,
    pub(crate) base_lengths_off: u64,
}
/// C-ABI mirror of `SiftOptWriters`.
#[repr(C)]
#[derive(Debug)]
pub struct SiftOptWritersC {
    pub(crate) dset: SiftOptStreamWriterC,
    pub(crate) group: SiftOptStreamWriterC,
    pub(crate) base_src: *const crate::cube::abi::SiftScopeMetaC,
    pub(crate) v2: bool,
}
sift_pg_base::from_zeros!(SiftOptWritersC);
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
    pub ring_excl_mask: [u64; SIFT_SCOPE_TOPK_RINGS_CAP],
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
sift_pg_base::from_zeros!(SiftScopeSubLossC);
/// C-ABI mirror of `SiftScopeMonthEntry`.
#[repr(C)]
#[derive(Debug)]
pub struct SiftScopeMonthEntryC {
    pub month_id: i32,
    pub cube: SiftScopeCubeAccC,
}
/// C-ABI mirror of `SiftScopeMonthTable`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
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
sift_pg_base::from_zeros!(SiftScopeMonthTableC);
impl SiftScopeMonthTableC {
    #[inline]
    pub fn entries(&self) -> &[SiftScopeMonthEntryC] {
        // SAFETY: `e` has at least `n` initialized entries.
        unsafe { sift_pg_base::guard::opt_slice(self.e, self.n as usize) }
    }
    #[inline]
    pub fn entries_mut(&mut self) -> &mut [SiftScopeMonthEntryC] {
        // SAFETY: `e` has at least `n` initialized entries.
        unsafe { sift_pg_base::guard::opt_slice_mut(self.e, self.n as usize) }
    }
}
/// C-ABI mirror of `SiftMaxHeap`.
#[repr(C)]
#[derive(Debug, Default)]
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
sift_pg_base::from_zeros!(SiftScopeNewestC);
sift_pg_f2_storage::records! {SiftScopeNewestC{time,gidx,row_ord}}
/// C-ABI mirror of `SiftTopKOrder`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftTopKOrderC {
    pub(crate) base: *mut u32,
    pub(crate) rank: *mut u32,
    pub(crate) nparts: u32,
    pub(crate) cap: u32,
}
/// C-ABI mirror of `SiftTopKHeap`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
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
impl SiftTopKHeapC {
    #[inline]
    pub(crate) fn entries(&self) -> &[SiftScopeNewestC] {
        // SAFETY: `e` has at least `n` initialized entries.
        unsafe { sift_pg_base::guard::opt_slice(self.e, self.n as usize) }
    }
}
/// C-ABI mirror of `SiftScopeDict`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeDictC {
    pub(crate) n: u32,
    pub(crate) cap: u32,
    pub(crate) str_arr: *mut *mut c_char,
    pub(crate) len: *mut u32,
    pub(crate) slot: *mut u32,
    pub(crate) nslot: u32,
    pub(crate) mcxt: *mut HostMemCtx,
}
/// C-ABI mirror of `SiftScopeAbsorbed`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeAbsorbedC {
    pub(crate) nentries: u32,
    pub(crate) ndeltas: u32,
    pub(crate) nrows: u64,
    pub(crate) ent: *mut SiftScopeAbsorbedEntC,
    pub(crate) rows: *mut u16,
    pub(crate) deltas: *mut SiftScopeAbsorbedDeltaC,
    pub(crate) ncells: u64,
    pub(crate) cells: *mut SiftScopeAbsorbedCellC,
    pub(crate) seen: u64,
}
impl SiftScopeAbsorbedC {
    #[inline]
    pub(crate) fn entries(&self) -> &[SiftScopeAbsorbedEntC] {
        // SAFETY: `ent` and `nentries` are managed exclusively by `SiftScopeAbsorbedC`.
        unsafe { sift_pg_base::guard::opt_slice(self.ent, self.nentries as usize) }
    }
    #[inline]
    pub(crate) fn deltas(&self) -> &[SiftScopeAbsorbedDeltaC] {
        // SAFETY: `deltas` and `ndeltas` are managed exclusively by `SiftScopeAbsorbedC`.
        unsafe { sift_pg_base::guard::opt_slice(self.deltas, self.ndeltas as usize) }
    }
}
/// C-ABI mirror of `SiftScopeMemberSpan`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftScopeMemberSpanC {
    pub id: i64,
    pub first: u64,
    pub end: u64,
}
sift_pg_base::from_zeros!(SiftScopeMemberSpanC);
/// C-ABI mirror of `SiftScopeOwners`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeOwnersC {
    pub(crate) pm: *const SiftScopePairMapC,
    pub(crate) pos: u64,
    pub(crate) end: u64,
}
sift_pg_base::from_zeros!(SiftScopeOwnersC);
/// C-ABI mirror of `SiftScopeDirty`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeDirtyC {
    pub(crate) key: i64,
    pub(crate) members: *const i64,
    pub(crate) nmembers: u32,
    pub(crate) held: *const i64,
    pub(crate) nheld: u32,
    pub(crate) rows_only: bool,
}
impl SiftScopeDirtyC {
    #[inline]
    pub(crate) fn members(&self) -> &[i64] {
        // SAFETY: `members` and `nmembers` are initialized together by the dirty-key builder.
        unsafe { sift_pg_base::guard::opt_slice(self.members, self.nmembers as usize) }
    }
    #[inline]
    pub(crate) fn held(&self) -> &[i64] {
        // SAFETY: `held` and `nheld` are initialized together by the dirty-key builder.
        unsafe { sift_pg_base::guard::opt_slice(self.held, self.nheld as usize) }
    }
}
pub use sift_pg_f2_storage::host::SiftScopePairMapC;
pub type SiftKeepPartFnC = unsafe fn(arg: *mut c_void, part_gen: u64) -> bool;

sift_pg_base::from_zeros!(SiftScopeParMergePlanC, SiftOptStreamWriterC, SiftScopeDictC, SiftScopeAbsorbedC);
