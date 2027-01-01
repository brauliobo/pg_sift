use crate::cube::views::PartMap;
pub(crate) mod cube;
pub(crate) mod cube_reads;
use crate::cube::abi::{
    KeyAccC, NodeRecC, SIFT_SCOPE_DIMS_CAP, SIFT_SCOPE_MEAS_CAP, SIFT_SCOPE_TOPK_RINGS_CAP, SiftBuildSpecSnapC,
    SiftCubeKeyPlanC, SiftEntityMonthAccC, SiftHomeSetC, SiftMaxHeapC, SiftMpostAccC, SiftPartContribWriterC,
    SiftRefreshSpecInfoC, SiftScopeAbsorbedC, SiftScopeDimDescC, SiftScopeGranMaskC, SiftScopePairMapC,
    SiftScopePartContribHdrC, SiftScopePartMapEntryC, SiftScopePoolBudgetC, SiftScopePoolC, SiftScopeSectionC,
    SiftScopeShapeC, SiftScopeSortC, StringInfoDataC,
};
use crate::cube::out::OutRef;
use crate::cube::out::ScopeOut;
use crate::f2::cube::palloc;
use crate::host::sift_mem_budget_bytes;
use core::ffi::{c_char, c_void};
use core::mem::{offset_of, size_of};
use sift_abi::{HostMemCtx, SiftStatus};
pub use sift_pg_agg_abi::externs::BufFileTell;
use sift_pg_base::abi::engine::CMemTracker;
#[allow(clashing_extern_declarations)]
pub use sift_pg_base::pg::externs::{sift_format_version, temp_file_limit};
unsafe extern "C" {
    #[cfg(feature = "testing")]
    pub static mut sift_preagg_refresh_stats: [i64; 24];
    pub fn SlabContextCreate(
        parent: *mut HostMemCtx,
        name: *const c_char,
        block_size: usize,
        chunk_size: usize,
    ) -> *mut HostMemCtx;
}
pub type PairWriteFn = unsafe fn(*mut u8, &mut dyn ScopeOut) -> Result<(), sift_host::SiftError>;
pub type PairScanFn = unsafe fn(*mut u8, i64, i64, PairVisitor<'_>) -> Result<(), sift_host::SiftError>;

pub type PairVisitor<'a> = &'a mut dyn FnMut(i64, i64) -> Result<(), sift_host::SiftError>;
/// C-ABI mirror of `SiftScopePairProbe` (`col/f2/cube/int.h`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftScopePairProbeC {
    pub arg: *mut u8,
    #[cfg(feature = "testing")]
    pub lookups: core::cell::Cell<u64>,
    #[cfg(feature = "testing")]
    pub quiet: bool,
    pub lower_bound: Option<unsafe extern "C" fn(*mut u8, i64) -> u32>,
    pub member_at: Option<unsafe extern "C" fn(*mut u8, u32) -> crate::cube::abi::SiftScopeMemberSpanC>,
    pub key_at: Option<unsafe extern "C" fn(*mut u8, u32) -> i64>,
    pub ordinal_at: Option<unsafe extern "C" fn(*mut u8, u64) -> u32>,
    pub close: Option<unsafe extern "C" fn(*mut u8)>,
    pub lookup_member: Option<unsafe extern "C" fn(*mut u8, i64, *mut u64, *mut u64) -> bool>,
    pub range_hits: Option<unsafe extern "C" fn(*mut u8, i64, i64) -> bool>,
    pub write_pck2: Option<PairWriteFn>,
    pub materialize: Option<unsafe extern "C" fn(*mut u8) -> *mut SiftScopePairMapC>,
    pub scan_range: Option<PairScanFn>,
    pub nsingle: u32,
    pub repeat: bool,
    pub has_multi: bool,
    pub lazy_keys: bool,
    pub first_multi: i64,
}

pub use crate::pg::externs::{
    MemoryContextMemAllocated, sift_cf2_rt_spin_acquire, sift_cf2_rt_spin_init, sift_cf2_rt_spin_release,
};
#[inline]
pub(crate) unsafe fn f2a_fit_cube_if_ok(
    meta: &crate::cube::abi::SiftScopeMetaC,
    out: &mut crate::cube::abi::SiftScopeCubeAccC,
    ok_out: &mut bool,
    res: Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        res?;
        if *ok_out {
            crate::cube::abi::sift_f2a_scope_meta_fit(meta, &mut *out)?;
        }
        Ok(())
    }
}
#[inline]
pub(crate) fn f2a_lower_bound(len: u32, key: u32, end_at: impl Fn(u32) -> u32) -> u32 {
    sift_host::sort::partition_point_usize(0, len as usize, |mid| end_at(mid as u32) <= key) as u32
}
/// C-ABI mirror of `SiftScopePartSource` (64 bytes, `col/f2/cube/int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopePartSourceC {
    pub nparts: u32,
    pub granules: u32,
    pub max_gen: u64,
    pub active_gen: u64,
    pub active_part_id: u64,
    pub multi_part_ids: bool,
    pub pad0: [u8; 7],
    pub parts: Option<core::ptr::NonNull<dyn PartSource>>,
    pub has_owners: bool,
    pub pad1: [u8; 7],
}
/// Writes the part map of a build whose parts are too many to hold in memory.
pub trait PartSource {
    fn write_parts(&mut self, out: &mut dyn ScopeOut) -> Result<(), sift_host::SiftError>;
    fn write_owners(&mut self, out: &mut dyn ScopeOut) -> Result<(), sift_host::SiftError>;
}
impl SiftScopePartSourceC {
    /// # Safety
    /// The source of the parts is alive, and nobody else uses it during the write.
    pub unsafe fn writer<'a>(&self) -> Result<&'a mut dyn PartSource, sift_host::SiftError> {
        self.parts
            .map(|mut parts| unsafe { parts.as_mut() } as _)
            .ok_or_else(|| sift_host::SiftError::invariant("scope parts: no source"))
    }
}
pub use crate::cube::gran_source::SiftScopeGranSourceC;
/// C-ABI mirror of `SiftPartGidxMap` (12 bytes, `col/f2/cube/int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPartGidxMapC {
    pub local_base: u32,
    pub ngranules: u32,
    pub global_base: u32,
}
/// Prefix C-ABI mirror of `SiftScopeListMeasures` (`n` + `entry[0].avg_slot`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeListMeasuresPrefixC {
    pub n: u16,
    pub _pad: [u16; 3],
    pub entry0_parent_leaf: u16,
    pub entry0_val_leaf: u16,
    pub entry0_avg_slot: u16,
    pub entry0_cnt_slot: u16,
}
/// C-ABI mirror of `SiftScopeBuildSpec` (2696 bytes, `col/f2/cube/meta.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeBuildSpecC {
    pub shape: SiftScopeShapeC,
    pub bin_cut: [[f64; 2]; SIFT_SCOPE_MEAS_CAP as usize],
    pub map_meas: *const c_void,
    pub list_meas: *const SiftScopeListMeasuresPrefixC,
    pub dset_filter_meas: i16,
    pub scope_ord: u8,
    pub pad_fl: u8,
    pub flags: u32,
    pub member_leaf: i16,
    pub time_leaf: i16,
    pub null_filter_leaf: i16,
    pub topk: u8,
    pub store_l0: bool,
    pub row_filter: bool,
    pub legacy_f2: bool,
    pub opt_stream_v2: bool,
    pub delta_journal_ok: bool,
    pub pad_do: [u8; 4],
    pub delta_out: *mut StringInfoDataC,
    pub no_opt_streams: bool,
    pub ntopk_rings: u8,
    pub extra_leaf: [i16; SIFT_SCOPE_TOPK_RINGS_CAP - 1],
    pub schema_hash: u64,
    pub meta_epoch: u64,
    pub mem_budget: u64,
    pub pool_limit: u64,
    pub pool_budget: *mut SiftScopePoolBudgetC,
    pub nrows: u64,
    pub slice_base: u32,
    pub stamps_u32: [u32; 18],
    pub dim_desc: [SiftScopeDimDescC; SIFT_SCOPE_DIMS_CAP],
    pub pad_ad: u32,
    pub append_dict: *const *const c_char,
    pub append_dict_len: *const u32,
    pub append_dict_n: u32,
    pub pad_out: u32,
    pub output: OutRef,
    pub scratch: *mut SiftScopePoolC,
    pub partial: bool,
    pub multi_part_ids: bool,
    pub l1_full_shape: bool,
    pub pad_ks: u8,
    pub key_shard_id: u32,
    pub key_shard_n: u32,
    pub pad_em: u32,
    pub em_hll: *mut u8,
    pub em_dropped: *mut u32,
    pub end_peak_bytes: *mut u64,
    pub envelope: *mut CMemTracker,
    pub dirty_keys_out: *mut *mut i64,
    pub ndirty_keys_out: *mut u32,
    pub rebuild_cost: *const c_void,
    pub rebuild_arg: *mut c_void,
    pub defer_rebuild: *mut bool,
    pub defer_rebuild_reason: *mut *const c_char,
    pub remapped_compaction: bool,
    pub retired_lossless: bool,
    pub pad_ab: [u8; 6],
    pub absorbed: *const SiftScopeAbsorbedC,
    pub old_src: *const crate::cube::abi::SiftScopeGranSourceC,
    pub taken_src: *const crate::cube::abi::SiftScopeGranSourceC,
    pub moves: bool,
    pub pad_hl: [u8; 7],
    pub held: *const c_void,
    pub source: *const SiftScopePartSourceC,
}
const _: () = {
    assert!(size_of::<SiftScopePartSourceC>() == 64);
    assert!(size_of::<SiftScopeGranSourceC>() == 32);
    assert!(size_of::<SiftScopeBuildSpecC>() == 2696);
    assert!(offset_of!(SiftScopeBuildSpecC, bin_cut) == 72);
    assert!(offset_of!(SiftScopeBuildSpecC, map_meas) == 2120);
    assert!(offset_of!(SiftScopeBuildSpecC, flags) == 2140);
    assert!(offset_of!(SiftScopeBuildSpecC, delta_out) == 2160);
    assert!(offset_of!(SiftScopeBuildSpecC, schema_hash) == 2176);
    assert!(offset_of!(SiftScopeBuildSpecC, stamps_u32) == 2228);
    assert!(offset_of!(SiftScopeBuildSpecC, dim_desc) == 2300);
    assert!(offset_of!(SiftScopeBuildSpecC, append_dict) == 2496);
    assert!(offset_of!(SiftScopeBuildSpecC, output) == 2520);
    assert!(offset_of!(SiftScopeBuildSpecC, scratch) == 2536);
    assert!(offset_of!(SiftScopeBuildSpecC, key_shard_id) == 2548);
    assert!(offset_of!(SiftScopeBuildSpecC, em_hll) == 2560);
    assert!(offset_of!(SiftScopeBuildSpecC, dirty_keys_out) == 2592);
    assert!(offset_of!(SiftScopeBuildSpecC, defer_rebuild) == 2624);
    assert!(offset_of!(SiftScopeBuildSpecC, absorbed) == 2648);
    assert!(offset_of!(SiftScopeBuildSpecC, source) == 2688);
};
/// Base 16 `u64` fields of `SiftScopeBuildStats` (`col/f2/cube/meta.h`).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct SiftScopeBuildStatsBaseC {
    pub core: [u64; 16],
}
#[derive(Copy, Clone, Debug)]
pub struct KeyIdxSlot {
    pub ord: u32,
    pub idx: u32,
    pub used: bool,
}
#[derive(Copy, Clone, Debug)]
pub struct KeyIdxTab {
    pub slots: *mut KeyIdxSlot,
    pub cap: u32,
    pub len: u32,
}
impl KeyIdxTab {
    pub unsafe fn init(&mut self, cx: *mut HostMemCtx, init_cap: u32) -> Result<(), sift_host::SiftError> {
        let cap = init_cap.next_power_of_two().max(64);
        let bytes = (cap as usize) * size_of::<KeyIdxSlot>();
        let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx) };
        let mem = unsafe { palloc(bytes, true) }.cast::<KeyIdxSlot>();
        drop(_mcxt);
        if mem.is_null() {
            return Err(crate::err_of(SiftStatus::ErrOom, "key_index palloc failed"));
        }
        self.slots = mem;
        self.cap = cap;
        self.len = 0;
        Ok(())
    }
    #[inline]
    fn hash_u32(mut x: u32) -> u32 {
        x = (x ^ (x >> 16)).wrapping_mul(0x45d9_f3b);
        x = (x ^ (x >> 16)).wrapping_mul(0x45d9_f3b);
        x ^ (x >> 16)
    }
    pub unsafe fn insert(
        &mut self,
        cx: *mut HostMemCtx,
        ord: u32,
        idx: u32,
    ) -> Result<Option<u32>, sift_host::SiftError> {
        if self.cap == 0 || (self.len + 1) * 10 >= self.cap * 7 {
            let new_cap = if self.cap == 0 { 128 } else { self.cap * 2 };
            let old_slots = self.slots;
            let old_cap = self.cap;
            unsafe { self.init(cx, new_cap) }?;
            let mask = self.cap - 1;
            for &s in unsafe { sift_pg_base::guard::opt_slice(old_slots, old_cap as usize) } {
                if s.used {
                    let mut p = Self::hash_u32(s.ord) & mask;
                    loop {
                        let dst = unsafe {
                            &mut sift_pg_base::guard::opt_slice_mut(self.slots, (self.cap) as usize)[p as usize]
                        };
                        if !dst.used {
                            *dst = s;
                            self.len += 1;
                            break;
                        }
                        p = (p + 1) & mask;
                    }
                }
            }
            if !old_slots.is_null() {
                unsafe { crate::f2::cube::pfree(old_slots) };
            }
        }
        let mask = self.cap - 1;
        let mut p = Self::hash_u32(ord) & mask;
        loop {
            let slot = unsafe { &mut sift_pg_base::guard::opt_slice_mut(self.slots, (self.cap) as usize)[p as usize] };
            if !slot.used {
                slot.used = true;
                slot.ord = ord;
                slot.idx = idx;
                self.len += 1;
                return Ok(None);
            }
            if slot.ord == ord {
                return Ok(Some(slot.idx));
            }
            p = (p + 1) & mask;
        }
    }
}
#[repr(C)]
#[derive(Debug)]
pub struct RustEndWork {
    pub nodes: SiftScopePoolC,
    pub ordered: SiftScopeSortC,
    pub remap: SiftScopeSortC,
    pub time_order: SiftScopeSortC,
    pub time_cubes: SiftScopePoolC,
    pub time_directory: SiftScopePoolC,
    pub time_block: SiftScopePoolC,
}
#[derive(Debug)]
pub struct RustScopeBuild {
    pub mcxt: *mut HostMemCtx,
    pub out_cx: *mut HostMemCtx,
    pub run_cx: *mut HostMemCtx,
    pub acc_cx: *mut HostMemCtx,
    pub gran_cx: *mut HostMemCtx,
    pub excl_cx: *mut HostMemCtx,
    pub fold_cx: *mut HostMemCtx,
    pub caller: *mut HostMemCtx,
    pub spec: SiftScopeBuildSpecC,
    pub pm: *const SiftScopePairMapC,
    pub mask: *const SiftScopeGranMaskC,
    pub ring_order: *const c_void,
    pub mem: CMemTracker,
    pub key_index: KeyIdxTab,
    pub keys: *mut core::ptr::NonNull<KeyAccC>,
    pub nactive: u32,
    pub capkeys: u32,
    pub open_size: *mut usize,
    pub l2m_size: *mut usize,
    pub live: usize,
    pub open_live: usize,
    pub l2m_live: usize,
    pub budget: usize,
    pub room: usize,
    pub env_cap: usize,
    pub acc_limit: usize,
    pub gran_peak: usize,
    pub acc_room: usize,
    pub step_from: usize,
    pub granule_max: usize,
    pub write_max: usize,
    pub run_granules: u32,
    pub in_granule: bool,
    pub evictions: u64,
    pub raw: [SiftScopePoolC; 2],
    pub raw_at: u32,
    pub run_end: *mut u64,
    pub nruns: u32,
    pub capruns: u32,
    pub open: SiftMaxHeapC,
    pub open_small: SiftMaxHeapC,
    pub l2m_heap: SiftMaxHeapC,
    pub spills: SiftScopePoolC,
    pub spills_open: bool,
    pub l0pool: SiftScopePoolC,
    pub entries_pool: SiftScopePoolC,
    pub l1pool: SiftScopePoolC,
    pub pool_budget: *mut SiftScopePoolBudgetC,
    pub nodes: *mut NodeRecC,
    pub nnodes: u32,
    pub capnodes: u32,
    pub parts: *mut SiftScopePartMapEntryC,
    pub list_cube: SiftScopeSectionC,
    pub member_list_cube: SiftScopeSectionC,
    pub part_ids: *mut u64,
    pub part_phys_first: *mut u32,
    pub first_part_id: u64,
    pub has_part_ids: bool,
    pub multi_part_ids: bool,
    pub cur_part_id: u64,
    pub cur_part_gen: u64,
    pub pcw: SiftPartContribWriterC,
    pub pcw_sec: SiftScopeSectionC,
    pub pcw_hdr: SiftScopePartContribHdrC,
    pub pcw_ready: bool,
    pub nparts: u32,
    pub cap_parts: u32,
    pub total_granules: u32,
    pub dict: crate::cube::abi::SiftScopeDictC,
    pub stats_core: [u64; 16],
    #[cfg(feature = "testing")]
    pub(crate) fanout: crate::cube::fanout::Fanout,
    pub testing_before_evict: usize,
    pub nrings: u32,
    pub depth: [u32; SIFT_SCOPE_TOPK_RINGS_CAP],
    pub homes: SiftHomeSetC,
    pub mpost: SiftMpostAccC,
    pub em: *mut SiftEntityMonthAccC,
    pub closed: bool,
    pub end_work: core::ptr::NonNull<RustEndWork>,
}
#[derive(Debug)]
pub struct RustRefreshJob<'a> {
    pub old: &'a crate::cube::abi::SiftScopeMetaC,
    pub spec: &'a SiftScopeBuildSpecC,
    pub(crate) sub: Option<crate::cube::pairmap::PairSubset<'a>>,
    pub pairs: &'a SiftScopePairMapC,
    pub plans: *mut SiftCubeKeyPlanC,
    pub nplans: u32,
    pub parts: *mut SiftScopePartMapEntryC,
    pub part_ids: *mut u64,
    pub part_phys_first: *mut u32,
    pub base_order: Vec<u32>,
    pub nparts: u32,
    pub total_granules: u32,
    pub max_part_gen: u64,
    pub all_lo: u32,
    pub all_hi: u32,
    pub pass: *const u32,
    pub npass: u32,
    pub retired_gens: *const u64,
    pub nretired_gens: u32,
    pub changed: *mut i64,
    pub nchanged: u32,
    pub dirty_part_ids: *mut u64,
    pub ndirty_part_ids: u32,
    pub sub_granules: u64,
    pub new_l0_slices: u32,
    pub kept: SiftScopePoolC,
    pub exact_posting_hit_granules: u64,
    pub granules_after_part_expand: u64,
    pub granules_after_key_expand: u64,
    pub em_repair_rows: u64,
}
#[derive(Debug)]
pub struct RustPcwPools {
    pub blob_pool: SiftScopePoolC,
    pub dir_pool: SiftScopePoolC,
    pub entry_sort: SiftScopeSortC,
    pub last_key_ord: u32,
    pub last_part_id: u64,
}
#[inline]
pub(crate) fn shape_needs_pcontrib(shape: SiftScopeShapeC) -> bool {
    shape.ndims > 0 || shape.nrollups > 0 || shape.ndsets > 0
}
#[inline]
pub(crate) fn part_ids_has_multi(part_ids: &[u64]) -> bool {
    let mut ids = part_ids.iter().copied().filter(|&id| id != 0);
    ids.next().is_some_and(|first| ids.any(|id| id != first))
}
pub(crate) fn fill_spec_snap(sp: &SiftScopeBuildSpecC, out: &mut SiftBuildSpecSnapC) {
    let (lm_n, lm_avg0) = if sp.list_meas.is_null() {
        (0, 0)
    } else {
        let lm = unsafe { &*sp.list_meas };
        (u32::from(lm.n), if lm.n > 0 { u32::from(lm.entry0_avg_slot) } else { 0 })
    };
    let (src_grans, src_wo, src_multi) = if sp.source.is_null() {
        (0, false, false)
    } else {
        let s = unsafe { &*sp.source };
        (s.granules, s.has_owners, s.multi_part_ids)
    };
    let mut stamps = [0u64; 9];
    unsafe {
        sift_pg_base::guard::copy_opt(sp.stamps_u32.as_ptr().cast::<u8>(), stamps.as_mut_ptr().cast::<u8>(), 72);
    }
    *out = SiftBuildSpecSnapC {
        shape: sp.shape,
        bin_cut_ptr: sp.bin_cut.as_ptr(),
        map_meas: sp.map_meas,
        list_meas: sp.list_meas.cast(),
        list_meas_n: lm_n,
        list_meas_avg0: lm_avg0,
        dset_filter_meas: sp.dset_filter_meas,
        scope_ord: sp.scope_ord,
        topk: sp.topk,
        flags: sp.flags,
        member_leaf: sp.member_leaf,
        time_leaf: sp.time_leaf,
        null_filter_leaf: sp.null_filter_leaf,
        extra_leaf: sp.extra_leaf,
        ntopk_rings: sp.ntopk_rings,
        store_l0: sp.store_l0,
        row_filter: sp.row_filter,
        legacy_f2: sp.legacy_f2,
        opt_stream_v2: sp.opt_stream_v2,
        no_opt_streams: sp.no_opt_streams,
        partial: sp.partial,
        multi_part_ids: sp.multi_part_ids,
        l1_full_shape: sp.l1_full_shape,
        has_envelope: !sp.envelope.is_null(),
        pad0: [0; 2],
        schema_hash: sp.schema_hash,
        meta_epoch: sp.meta_epoch,
        mem_budget: sp.mem_budget,
        pool_limit: sp.pool_limit,
        nrows: sp.nrows,
        slice_base: sp.slice_base,
        key_shard_id: sp.key_shard_id,
        key_shard_n: sp.key_shard_n,
        append_dict_n: sp.append_dict_n,
        pool_budget: sp.pool_budget,
        stamps,
        dim_desc: sp.dim_desc.as_ptr(),
        rollup_def: sp.shape.rollup.as_ptr(),
        append_dict: sp.append_dict,
        append_dict_len: sp.append_dict_len,
        output: sp.output,
        em_hll: sp.em_hll,
        em_dropped: sp.em_dropped,
        end_peak_bytes: sp.end_peak_bytes,
        absorbed: sp.absorbed,
        source: sp.source.cast(),
        source_granules: src_grans,
        source_has_write_owners: src_wo,
        source_multi_part_ids: src_multi,
        pad1: [0; 2],
    };
}
pub(crate) fn fill_refresh_spec_info(sp: &SiftScopeBuildSpecC, out: &mut SiftRefreshSpecInfoC) {
    let mut stamps = [0u64; 9];
    unsafe {
        sift_pg_base::guard::copy_opt(sp.stamps_u32.as_ptr().cast::<u8>(), stamps.as_mut_ptr().cast::<u8>(), 72);
    }
    let em_budget = if sp.mem_budget > 0 {
        (sp.mem_budget as usize) / 4
    } else {
        sift_mem_budget_bytes(sift_pg_base::pg::BudgetKind::MAINT_MEM.as_raw(), 4, 1)
    };
    *out = SiftRefreshSpecInfoC {
        shape: sp.shape,
        bin_cut_ptr: sp.bin_cut.as_ptr(),
        flags: sp.flags,
        time_leaf: sp.time_leaf,
        null_filter_leaf: sp.null_filter_leaf,
        ntopk_rings: u32::from(sp.ntopk_rings),
        row_filter: sp.row_filter,
        legacy_f2: sp.legacy_f2,
        opt_stream_v2: sp.opt_stream_v2,
        delta_journal_ok: sp.delta_journal_ok,
        remapped_compaction: sp.remapped_compaction,
        has_defer_rebuild: !sp.defer_rebuild.is_null(),
        has_dirty_keys_out: !sp.dirty_keys_out.is_null(),
        pad0: 0,
        schema_hash: sp.schema_hash,
        meta_epoch: sp.meta_epoch,
        mem_budget: sp.mem_budget,
        em_budget,
        stamps,
        absorbed: sp.absorbed,
        held: sp.held,
        delta_out: sp.delta_out,
        output: sp.output,
        scratch: sp.scratch,
    };
}
sift_pg_base::from_zeros!(SiftScopeBuildSpecC);

impl<'a> RustRefreshJob<'a> {
    pub(crate) fn new(
        old: &'a crate::cube::abi::SiftScopeMetaC,
        spec: &'a SiftScopeBuildSpecC,
        pairs: &'a SiftScopePairMapC,
    ) -> Self {
        Self {
            old,
            spec,
            pairs,
            sub: None,
            kept: sift_pg_base::zero::FromZeros::new_zeroed(),
            plans: Default::default(),
            nplans: 0,
            parts: Default::default(),
            part_ids: Default::default(),
            part_phys_first: Default::default(),
            base_order: Default::default(),
            nparts: 0,
            total_granules: 0,
            max_part_gen: 0,
            all_lo: 0,
            all_hi: 0,
            pass: Default::default(),
            npass: 0,
            retired_gens: Default::default(),
            nretired_gens: 0,
            changed: Default::default(),
            nchanged: 0,
            dirty_part_ids: Default::default(),
            ndirty_part_ids: 0,
            sub_granules: 0,
            new_l0_slices: 0,
            exact_posting_hit_granules: 0,
            granules_after_part_expand: 0,
            granules_after_key_expand: 0,
            em_repair_rows: 0,
        }
    }
    pub(crate) unsafe fn part_map(&self) -> PartMap<'_> {
        unsafe { PartMap::from_raw(self.parts, self.part_ids, self.nparts) }
    }
    pub(crate) fn subset(&self) -> Result<&SiftScopePairMapC, sift_host::SiftError> {
        self.sub.as_deref().ok_or_else(|| sift_host::SiftError::invariant("scope refresh: missing key subset"))
    }
}
