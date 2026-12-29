pub(crate) mod cube;
pub(crate) mod cube_reads;
use crate::cube::abi::{
    KeyAccC, NodeRecC, SIFT_SCOPE_DIMS_CAP, SIFT_SCOPE_MEAS_CAP, SIFT_SCOPE_TOPK_RINGS_CAP,
    SiftBuildSpecSnapC, SiftBuildViewC, SiftCubeKeyPlanC, SiftEntityMonthAccC, SiftHomeSetC,
    SiftMaxHeapC, SiftMpostAccC, SiftPartContribWriterC, SiftRefreshJobSnapC, SiftRefreshSpecInfoC,
    SiftScopeAbsorbedC, SiftScopeDimDescC, SiftScopeGranMaskC, SiftScopePairMapC,
    SiftScopePartContribHdrC, SiftScopePartMapEntryC, SiftScopePoolBudgetC, SiftScopePoolC,
    SiftScopeSectionC, SiftScopeShapeC, SiftScopeSortC, SiftScopeWriteC, StringInfoDataC,
};
use crate::f2::cube::{palloc, set_err};
use crate::host::sift_mem_budget_bytes;
use core::ffi::{c_char, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
pub use sift_pg_agg_abi::externs::BufFileTell;
use sift_pg_base::abi::engine::CMemTracker;
#[allow(clashing_extern_declarations)]
pub use sift_pg_base::pg::externs::{sift_format_version, temp_file_limit};
unsafe extern "C" {
    #[cfg_attr(not(feature = "testing"), allow(dead_code))]
    pub static MyProcPid: core::ffi::c_int;
    #[cfg(feature = "testing")]
    pub static mut sift_preagg_refresh_stats: [i64; 24];
    pub fn hash_bytes_uint32_extended(k: u32, seed: u64) -> u64;
    pub fn SlabContextCreate(
        parent: *mut HostMemCtx,
        name: *const c_char,
        block_size: usize,
        chunk_size: usize,
    ) -> *mut HostMemCtx;
    pub fn sift_opt_writers_emit_v2(
        w: *mut crate::cube::abi::SiftOptWritersC,
        out: *mut SiftScopeWriteC,
        dir: *mut crate::cube::abi::SiftScopeSecEntryC,
        nsec: *mut u32,
    );
}

/// C-ABI mirror of `SiftScopePairProbe` (`col/f2/cube/int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopePairProbeC {
    pub arg: *mut u8,
    #[cfg(feature = "testing")]
    pub lookups: u64,
    #[cfg(feature = "testing")]
    pub quiet: bool,
    pub lower_bound: Option<unsafe extern "C" fn(*mut u8, i64) -> u32>,
    pub member_at:
        Option<unsafe extern "C" fn(*mut u8, u32) -> crate::cube::abi::SiftScopeMemberSpanC>,
    pub key_at: Option<unsafe extern "C" fn(*mut u8, u32) -> i64>,
    pub ordinal_at: Option<unsafe extern "C" fn(*mut u8, u64) -> u32>,
    pub close: Option<unsafe extern "C" fn(*mut u8)>,
    pub lookup_member: Option<unsafe extern "C" fn(*mut u8, i64, *mut u64, *mut u64) -> bool>,
    pub range_hits: Option<unsafe extern "C" fn(*mut u8, i64, i64) -> bool>,
    pub write_pck2: Option<unsafe extern "C" fn(*mut u8, *mut SiftScopeWriteC)>,
    pub materialize: Option<unsafe extern "C" fn(*mut u8) -> *mut SiftScopePairMapC>,
    pub scan_range: Option<
        unsafe extern "C" fn(*mut u8, i64, i64, unsafe extern "C" fn(*mut u8, i64, i64), *mut u8),
    >,
    pub nsingle: u32,
    pub repeat: bool,
    pub has_multi: bool,
    pub lazy_keys: bool,
    pub first_multi: i64,
}

/// C-ABI mirror of `SiftScopeEntity` (168 bytes, `col/f2/del/pend.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeEntityC {
    pub arg: *mut u8,
    pub live: Option<unsafe extern "C" fn(*mut u8, u32, u32) -> bool>,
    pub strides: Option<
        unsafe extern "C" fn(*mut u8, u32, *mut *const crate::cube::abi::SiftTimeStrideC) -> u32,
    >,
    pub scan_stride: Option<
        unsafe extern "C" fn(
            *mut u8,
            u32,
            u32,
            bool,
            i64,
            *mut crate::cube::abi::SiftScopeNewestC,
        ) -> u32,
    >,
    pub member_cube: Option<
        unsafe extern "C" fn(
            *mut u8,
            i64,
            crate::cube::abi::SiftScopeSpanC,
            *mut crate::cube::abi::SiftScopeCubeAccC,
        ) -> bool,
    >,
    pub part_dirty: Option<unsafe extern "C" fn(*mut u8, u64) -> bool>,
    pub dead_count: Option<unsafe extern "C" fn(*mut u8, u32, *mut u32) -> u32>,
    pub dead_rows: Option<
        unsafe extern "C" fn(
            *mut u8,
            u32,
            *mut crate::cube::abi::SiftScopeRowsFullC,
            *mut *const crate::cube::abi::SiftScopeDictMapC,
        ),
    >,
    pub granule_rows: Option<
        unsafe extern "C" fn(
            *mut u8,
            u32,
            *mut crate::cube::abi::SiftScopeRowsFullC,
            *mut *const u8,
            *mut *const crate::cube::abi::SiftScopeDictMapC,
        ),
    >,
    pub granule_cube: Option<
        unsafe extern "C" fn(
            *mut u8,
            u32,
            i32,
            *mut crate::cube::abi::SiftScopeCubeAccC,
            *mut *const crate::cube::abi::SiftScopeDictMapC,
        ) -> bool,
    >,
    pub owns: Option<unsafe extern "C" fn(*mut u8, i64, i64) -> bool>,
    pub ring_zone: Option<unsafe extern "C" fn(*mut u8, u32, u32, *mut i64, *mut i64) -> bool>,
    pub scan_ring: Option<
        unsafe extern "C" fn(
            *mut u8,
            u32,
            u32,
            bool,
            i64,
            i64,
            i64,
            *mut crate::cube::abi::SiftScopeNewestC,
        ) -> u32,
    >,
    pub added_cube: Option<
        unsafe extern "C" fn(
            *mut u8,
            i64,
            crate::cube::abi::SiftScopeSpanC,
            *mut crate::cube::abi::SiftScopeCubeAccC,
        ) -> bool,
    >,
    pub added_months: Option<unsafe extern "C" fn(*mut u8, i64, *mut *const i32) -> u32>,
    pub gone_cube: Option<
        unsafe extern "C" fn(*mut u8, i64, i32, *mut crate::cube::abi::SiftScopeCubeAccC) -> u32,
    >,
    pub owns_count: *const u8,
    pub members_cubes: Option<
        unsafe extern "C" fn(
            *mut u8,
            *const i64,
            u32,
            crate::cube::abi::SiftScopeSpanC,
            *mut crate::cube::abi::SiftScopeCubeAccC,
            *mut bool,
        ),
    >,
    pub old_owns: Option<unsafe extern "C" fn(*mut u8, i64, i64, *mut bool) -> bool>,
    pub any_dirty: Option<unsafe extern "C" fn(*mut u8) -> bool>,
    pub meta_excl_covered: bool,
}
const _: () = {
    assert!(size_of::<SiftScopeEntityC>() == 168);
};
#[cfg(feature = "testing")]
pub use crate::pg::externs::hash_bytes_extended;
pub use crate::pg::externs::{
    BufFileClose, MemoryContextMemAllocated, sift_cf2_rt_spin_acquire, sift_cf2_rt_spin_init,
    sift_cf2_rt_spin_release,
};
#[inline]
pub(crate) unsafe fn sift_buffile_close_unwind(fp: *mut *mut sift_abi::HostBufFile) {
    unsafe {
        cube_reads::sift_pg_cube_read_buffile_close_unwind(fp.cast());
    }
}
#[inline]
pub(crate) unsafe fn f2a_fit_cube_if_ok(
    meta: *const crate::cube::abi::SiftScopeMetaC,
    out: *mut crate::cube::abi::SiftScopeCubeAccC,
    ok_out: *mut bool,
    res: Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        res?;
        if *ok_out {
            crate::cube::abi::sift_f2a_scope_meta_fit(meta, out)?;
        }
        Ok(())
    }
}
#[inline]
pub(crate) fn f2a_lower_bound(len: u32, key: u32, end_at: impl Fn(u32) -> u32) -> u32 {
    let (mut lo, mut hi) = (0u32, len);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if end_at(mid) <= key {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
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
    pub arg: *mut c_void,
    pub write: *const c_void,
    pub write_owners: *const c_void,
}
/// C-ABI mirror of `SiftScopeGranSource` (64 bytes, `col/f2/cube/meta.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeGranSourceC {
    pub arg: *mut c_void,
    pub head: *const c_void,
    pub cube: *const c_void,
    pub tail_ring: *const c_void,
    pub rows: *const c_void,
    pub runs: *const c_void,
    pub member_mask: *const c_void,
    pub part_preagg: *const c_void,
}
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
/// C-ABI mirror of `SiftScopeBuildSpec` (2688 bytes, `col/f2/cube/meta.h`).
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
    pub output: *mut SiftScopeWriteC,
    pub scratch: *mut SiftScopeWriteC,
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
    assert!(size_of::<SiftScopeGranSourceC>() == 64);
    assert!(size_of::<SiftScopeBuildSpecC>() == 2688);
    assert!(offset_of!(SiftScopeBuildSpecC, bin_cut) == 72);
    assert!(offset_of!(SiftScopeBuildSpecC, map_meas) == 2120);
    assert!(offset_of!(SiftScopeBuildSpecC, flags) == 2140);
    assert!(offset_of!(SiftScopeBuildSpecC, delta_out) == 2160);
    assert!(offset_of!(SiftScopeBuildSpecC, schema_hash) == 2176);
    assert!(offset_of!(SiftScopeBuildSpecC, stamps_u32) == 2228);
    assert!(offset_of!(SiftScopeBuildSpecC, dim_desc) == 2300);
    assert!(offset_of!(SiftScopeBuildSpecC, append_dict) == 2496);
    assert!(offset_of!(SiftScopeBuildSpecC, output) == 2520);
    assert!(offset_of!(SiftScopeBuildSpecC, key_shard_id) == 2540);
    assert!(offset_of!(SiftScopeBuildSpecC, em_hll) == 2552);
    assert!(offset_of!(SiftScopeBuildSpecC, dirty_keys_out) == 2584);
    assert!(offset_of!(SiftScopeBuildSpecC, defer_rebuild) == 2616);
    assert!(offset_of!(SiftScopeBuildSpecC, absorbed) == 2640);
    assert!(offset_of!(SiftScopeBuildSpecC, source) == 2680);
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
    pub unsafe fn init(
        &mut self,
        cx: *mut HostMemCtx,
        init_cap: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        let cap = init_cap.next_power_of_two().max(64);
        let bytes = (cap as usize) * size_of::<KeyIdxSlot>();
        let old = unsafe { crate::cube::abi::sift_f2a_mcxt_switch(cx) };
        let mem = unsafe { palloc(bytes, true) }.cast::<KeyIdxSlot>();
        unsafe { crate::cube::abi::sift_f2a_mcxt_switch(old) };
        if mem.is_null() {
            return set_err(err, SiftStatus::ErrOom, "key_index palloc failed");
        }
        self.slots = mem;
        self.cap = cap;
        self.len = 0;
        SiftStatus::Ok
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
        idx_io: &mut u32,
        found_out: &mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        if self.cap == 0 || (self.len + 1) * 10 >= self.cap * 7 {
            let new_cap = if self.cap == 0 { 128 } else { self.cap * 2 };
            let old_slots = self.slots;
            let old_cap = self.cap;
            crate::try_status!(unsafe { self.init(cx, new_cap, err) });
            let mask = self.cap - 1;
            for &s in unsafe { sift_pg_base::guard::opt_slice(old_slots, old_cap as usize) } {
                if s.used {
                    let mut p = Self::hash_u32(s.ord) & mask;
                    loop {
                        let dst = unsafe { &mut *self.slots.add(p as usize) };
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
            let slot = unsafe { &mut *self.slots.add(p as usize) };
            if !slot.used {
                slot.used = true;
                slot.ord = ord;
                slot.idx = *idx_io;
                self.len += 1;
                *found_out = false;
                return SiftStatus::Ok;
            }
            if slot.ord == ord {
                *idx_io = slot.idx;
                *found_out = true;
                return SiftStatus::Ok;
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
    pub pm: *mut SiftScopePairMapC,
    pub mask: *const SiftScopeGranMaskC,
    pub ring_order: *const c_void,
    pub mem: CMemTracker,
    pub key_index: KeyIdxTab,
    pub keys: *mut *mut KeyAccC,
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
    pub local_pool_budget: SiftScopePoolBudgetC,
    pub pool_budget: *mut SiftScopePoolBudgetC,
    pub nodes: *mut NodeRecC,
    pub nnodes: u32,
    pub capnodes: u32,
    pub parts: *mut SiftScopePartMapEntryC,
    pub list_cube: SiftScopeSectionC,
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
    pub testing_before_evict: usize,
    pub nrings: u32,
    pub depth: [u32; SIFT_SCOPE_TOPK_RINGS_CAP],
    pub homes: SiftHomeSetC,
    pub mpost: SiftMpostAccC,
    pub em: *mut SiftEntityMonthAccC,
    pub closed: bool,
    pub end_work: RustEndWork,
    pub directory_hash: u64,
    pub memberships: u64,
    pub membership_spills: u64,
}
#[derive(Debug)]
pub struct RustRefreshJob {
    pub old: *const crate::cube::abi::SiftScopeMetaC,
    pub spec: SiftScopeBuildSpecC,
    pub sub: *mut SiftScopePairMapC,
    pub pairs: *const SiftScopePairMapC,
    pub plans: *mut SiftCubeKeyPlanC,
    pub nplans: u32,
    pub parts: *mut SiftScopePartMapEntryC,
    pub part_ids: *mut u64,
    pub part_phys_first: *mut u32,
    pub base_order: *mut u32,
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
        (
            u32::from(lm.n),
            if lm.n > 0 {
                u32::from(lm.entry0_avg_slot)
            } else {
                0
            },
        )
    };
    let (src_grans, src_wo, src_multi) = if sp.source.is_null() {
        (0, false, false)
    } else {
        let s = unsafe { &*sp.source };
        (s.granules, !s.write_owners.is_null(), s.multi_part_ids)
    };
    let mut stamps = [0u64; 9];
    unsafe {
        ptr::copy_nonoverlapping(
            sp.stamps_u32.as_ptr().cast::<u8>(),
            stamps.as_mut_ptr().cast::<u8>(),
            72,
        );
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
        ptr::copy_nonoverlapping(
            sp.stamps_u32.as_ptr().cast::<u8>(),
            stamps.as_mut_ptr().cast::<u8>(),
            72,
        );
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
pub(crate) fn fill_bld_view(b: &mut RustScopeBuild, v: &mut SiftBuildViewC) {
    *v = SiftBuildViewC {
        mcxt: b.mcxt,
        out_cx: b.out_cx,
        run_cx: b.run_cx,
        acc_cx: b.acc_cx,
        gran_cx: b.gran_cx,
        excl_cx_ptr: &raw mut b.excl_cx,
        fold_cx_ptr: &raw mut b.fold_cx,
        caller_ptr: &raw mut b.caller,
        pm: b.pm,
        mask_ptr: &raw mut b.mask,
        ring_order_ptr: &raw mut b.ring_order,
        keys_ptr: &raw mut b.keys,
        nactive: &raw mut b.nactive,
        capkeys: &raw mut b.capkeys,
        open_size_ptr: &raw mut b.open_size,
        l2m_size_ptr: &raw mut b.l2m_size,
        live: &raw mut b.live,
        open_live: &raw mut b.open_live,
        l2m_live: &raw mut b.l2m_live,
        budget: &raw mut b.budget,
        room: &raw mut b.room,
        env_cap: &raw mut b.env_cap,
        acc_limit: &raw mut b.acc_limit,
        gran_peak: &raw mut b.gran_peak,
        acc_room: &raw mut b.acc_room,
        run_granules: &raw mut b.run_granules,
        in_granule: &raw mut b.in_granule,
        evictions: &raw mut b.evictions,
        raw0: &raw mut b.raw[0],
        raw1: &raw mut b.raw[1],
        raw_at: &raw mut b.raw_at,
        run_end_ptr: &raw mut b.run_end,
        nruns: &raw mut b.nruns,
        capruns: &raw mut b.capruns,
        open: &raw mut b.open,
        open_small: &raw mut b.open_small,
        l2m_heap: &raw mut b.l2m_heap,
        spills: &raw mut b.spills,
        spills_open: &raw mut b.spills_open,
        l0pool: &raw mut b.l0pool,
        entries_pool: &raw mut b.entries_pool,
        l1pool: &raw mut b.l1pool,
        local_pool_budget: &raw mut b.local_pool_budget,
        pool_budget_ptr: &raw mut b.pool_budget,
        nodes_ptr: &raw mut b.nodes,
        nnodes: &raw mut b.nnodes,
        capnodes: &raw mut b.capnodes,
        parts_ptr: &raw mut b.parts,
        list_cube: &raw mut b.list_cube,
        part_ids_ptr: &raw mut b.part_ids,
        part_phys_first_ptr: &raw mut b.part_phys_first,
        first_part_id: &raw mut b.first_part_id,
        has_part_ids: &raw mut b.has_part_ids,
        multi_part_ids: &raw mut b.multi_part_ids,
        cur_part_id: &raw mut b.cur_part_id,
        cur_part_gen: &raw mut b.cur_part_gen,
        pcw: &raw mut b.pcw,
        nparts: &raw mut b.nparts,
        cap_parts: &raw mut b.cap_parts,
        total_granules: &raw mut b.total_granules,
        dict: &raw mut b.dict,
        stats_core: b.stats_core.as_mut_ptr(),
        nrings: &raw mut b.nrings,
        depth: b.depth.as_mut_ptr(),
        homes: &raw mut b.homes,
        mpost: &raw mut b.mpost,
        em_ptr: &raw mut b.em,
        closed: &raw mut b.closed,
        end_nodes: &raw mut b.end_work.nodes,
        end_ordered: &raw mut b.end_work.ordered,
        end_remap: &raw mut b.end_work.remap,
        end_time_order: &raw mut b.end_work.time_order,
        end_time_block: &raw mut b.end_work.time_block,
        spec_flags: &raw mut b.spec.flags,
        spec_ptr: (&raw const b.spec).cast(),
    };
}
#[inline]
pub(crate) fn fill_rjob_snap(j: &RustRefreshJob, out: &mut SiftRefreshJobSnapC) {
    *out = SiftRefreshJobSnapC {
        old: j.old,
        spec_ptr: (&raw const j.spec),
        sub: j.sub,
        pairs: j.pairs,
        plans: j.plans,
        nplans: j.nplans,
        nparts: j.nparts,
        parts: j.parts,
        part_ids: j.part_ids,
        part_phys_first: j.part_phys_first,
        base_order: j.base_order,
        total_granules: j.total_granules,
        all_lo: j.all_lo,
        max_part_gen: j.max_part_gen,
        all_hi: j.all_hi,
        npass: j.npass,
        pass: j.pass,
        retired_gens: j.retired_gens,
        nretired_gens: j.nretired_gens,
        nchanged: j.nchanged,
        changed: j.changed,
        dirty_part_ids: j.dirty_part_ids,
        ndirty_part_ids: j.ndirty_part_ids,
        new_l0_slices: j.new_l0_slices,
        sub_granules: j.sub_granules,
    };
}
sift_pg_base::from_zeros!(SiftScopeBuildSpecC);

sift_pg_base::from_zeros!(SiftScopeGranSourceC);
