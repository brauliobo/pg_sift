use super::caches::CSiftScopeSpan;
use super::sibling_preagg_rt::CPreaggPart;
use super::slot_abi::{CCachedSlabRef, CChainStamp, CScopeRowsFull, CSiftZone};
use super::types::CGenMap;
use crate::f2::cube::abi::{
    SiftScopeCubeAccC, SiftScopeDayTableC, SiftScopeGranSourceC, SiftScopeMetaC, SiftScopeMonthTableC,
    SiftScopeNeedMaskC, SiftScopeReadMaskC, SiftScopeRowsFullC, SiftScopeShapeC,
};
use crate::f2::scope::common::SIFT_F2S_EXCL_SLOTS;
use crate::scope::store::cfg::structs::{CRowBuf, CScopeCfgFull};
use crate::scope::store::list::meas_rt::CVariantExcSummary;
use crate::scope::store::over::core::CSiftMeasMask;
use crate::shared::{CSiftPartTailView, CXidCache};
use core::ffi::{c_char, c_void};
use core::mem::{offset_of, size_of};
use sift_abi::HostMemCtx;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
/// Exact C ABI mirror of `SiftScopeEntity` (168 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CScopeEntity {
    pub arg: *mut CScopeParts,
    pub live: *const c_void,
    pub strides: *const c_void,
    pub scan_stride: *const c_void,
    pub member_cube: *const c_void,
    pub part_dirty: *const c_void,
    pub dead_count: *const c_void,
    pub dead_rows: *const c_void,
    pub granule_rows: *const c_void,
    pub granule_cube: *const c_void,
    pub owns: *const c_void,
    pub ring_zone: *const c_void,
    pub scan_ring: *const c_void,
    pub added_cube: *const c_void,
    pub added_months: *const c_void,
    pub gone_cube: *const c_void,
    pub owns_count: *const c_void,
    pub members_cubes: *const c_void,
    pub old_owns: *const c_void,
    pub any_dirty: *const c_void,
    pub meta_excl_covered: bool,
    pub _pad: [u8; 7],
}
/// Exact C ABI mirror of `SiftF2Scope` (23096 bytes).
#[repr(C)]
pub struct ScopeHandle {
    pub(crate) patched_leaves: *const bool,
    pub(crate) summary: *mut c_void,
    pub(crate) rel: *mut sift_abi::HostRel,
    pub(crate) cx: *mut sift_abi::HostMemCtx,
    pub(crate) ord: i32,
    pub(crate) _pad0: u32,
    pub(crate) meta: SiftScopeMetaC,
    pub(crate) changed: *mut i64,
    pub(crate) nchanged: u32,
    pub(crate) _pad1: u32,
    pub(crate) entity: CScopeEntity,
    pub(crate) source: SiftScopeGranSourceC,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) max_part_gen: u64,
    pub(crate) heap: *mut sift_abi::HostRel,
    pub(crate) member_leaf: i32,
    pub(crate) dset_filter_meas: i32,
    pub(crate) nrings: i32,
    pub(crate) ring_col: [i32; 4],
    pub(crate) _pad2: u32,
}
impl core::fmt::Debug for ScopeHandle {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ScopeHandle").field("ord", &self.ord).finish_non_exhaustive()
    }
}
/// Exact C ABI mirror of `SiftF2ScopeExcl` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CScopeExcl {
    pub slot: i32,
    pub g: u32,
    pub for_summary: bool,
    pub _pad0: [u8; 3],
    pub view: i32,
    pub n: u32,
    pub _pad1: u32,
    pub rows: *mut u16,
}
/// Exact C ABI mirror of `SiftF2ScopeSlot` (full 1112 bytes with all Wave 5A fields).
#[repr(C)]
pub(crate) struct CScopeSlot {
    pub part_gen: u64,
    pub part_id: u64,
    pub d: CSiftPartDesc,
    pub base: u32,
    pub ng: u32,
    pub phys_first: u32,
    pub _pad0: u32,
    pub part: *mut sift_pg_col::host::types::CSiftPart,
    pub map: *mut c_void,
    pub map_read: bool,
    pub _pad1: [u8; 7],
    pub gdir: *mut CSiftGranuleDesc,
    pub zones: *mut *mut CSiftZone,
    pub excl_zones: *mut CSiftZone,
    pub excl_all_null: bool,
    pub dirty: bool,
    pub _pad2: [u8; 6],
    pub dv: *mut CScopeDv,
    pub dv_stream_len: u32,
    pub dv_read: bool,
    pub dv_stamp_read: bool,
    pub _pad3: [u8; 2],
    pub dv_stamp: CChainStamp,
    pub bridge_dead: *const c_void,
    pub px: *const c_void,
    pub tix: *mut c_void,
    pub px_gran: *mut u32,
    pub px_ngran: u32,
    pub px_gran_built: bool,
    pub unseen: bool,
    pub px_lazy: bool,
    pub _pad4: u8,
    pub partition: i32,
    pub pruned: bool,
    pub _pad5: [u8; 3],
    pub replaced: *mut u64,
    pub nreplaced: u32,
    pub _pad5b: u32,
    pub map_code_known: CSiftMeasMask,
    pub map_code: [i32; 128],
    pub map_codes: *mut c_void,
    pub exc_read: bool,
    pub _pad6: [u8; 3],
    pub nexc: u32,
    pub exc: *const CVariantExcSummary,
    pub preagg: *const CPreaggPart,
    pub preagg_read: bool,
    pub _pad6b: [u8; 7],
    pub scan: *mut c_void,
    pub window: *mut sift_abi::HostMemCtx,
    pub first: u32,
    pub count: u32,
    pub end: u32,
    pub _pad8: u32,
}
/// Exact C ABI mirror of `SiftF2ScopeSpanMask` (48 bytes).
#[derive(Copy, Clone, Debug)]
#[repr(C)]
pub(crate) struct CScopeSpanMask {
    pub span: CSiftScopeSpan,
    pub mask: SiftScopeReadMaskC,
}
/// Exact C ABI mirror of `SiftF2ScopeParts` (7728 bytes).
#[repr(C)]
pub struct CScopeParts {
    pub(crate) predicate: *mut c_void,
    pub(crate) rel: *mut sift_abi::HostRel,
    pub(crate) store: *mut sift_pg_table::types::CSiftF2Store,
    pub sc: *const CScopeCfgFull,
    pub(crate) s: *mut CScopeSlot,
    pub(crate) n: i32,
    pub(crate) nadd: i32,
    pub(crate) cap: i32,
    pub(crate) any_dirty: bool,
    pub(crate) bridged: bool,
    pub(crate) bridge_rows: u32,
    pub(crate) gcx: *mut HostMemCtx,
    pub(crate) xcx: *mut HostMemCtx,
    pub(crate) scx: *mut HostMemCtx,
    pub(crate) dcx: *mut HostMemCtx,
    pub(crate) dead_rows: *mut *mut CScopeRowsFull,
    pub(crate) dcx2: *mut HostMemCtx,
    pub(crate) dec_rows: CScopeRowsFull,
    pub(crate) dec_slot: i32,
    pub(crate) dec_g: u32,
    pub(crate) gen_map: CGenMap,
    pub(crate) gen_map_n: i32,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) heap: *mut sift_abi::HostRel,
    pub(crate) km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub(crate) pm: *mut c_void,
    pub(crate) pm_object: *mut c_void,
    pub(crate) pair_unknown: *const i64,
    pub(crate) npair_unknown: u32,
    pub(crate) pair_changed: *const i64,
    pub(crate) npair_changed: u32,
    pub(crate) meta: *const SiftScopeMetaC,
    pub(crate) absorbed: *mut c_void,
    pub(crate) absorbed_old: *mut c_void,
    pub(crate) view: i32,
    pub(crate) views: [[u64; 2]; 3],
    pub(crate) dim_plan: *const c_void,
    pub(crate) fkeys: *const i64,
    pub(crate) nfkeys: u32,
    pub(crate) changed: *const i64,
    pub(crate) nchanged: u32,
    pub(crate) key_edits: *mut c_void,
    pub(crate) nkey_edits: u32,
    pub(crate) membership_epoch: u64,
    pub(crate) pair_gen: u64,
    pub(crate) all: SiftScopeCubeAccC,
    pub(crate) months: SiftScopeMonthTableC,
    pub(crate) days: SiftScopeDayTableC,
    pub(crate) cube_live: bool,
    pub(crate) last_cx: *mut HostMemCtx,
    pub(crate) last_gidx: u32,
    pub(crate) has_last_gidx: bool,
    pub(crate) last_view: i32,
    pub(crate) last_rows: CScopeRowsFull,
    pub(crate) mem_cx: *mut HostMemCtx,
    pub(crate) mem_gidx: u32,
    pub(crate) has_mem_gidx: bool,
    pub(crate) mem_n: u32,
    pub(crate) mem_vals: *const i64,
    pub(crate) mem_nulls: *const u8,
    pub(crate) batch_cx: *mut HostMemCtx,
    pub(crate) batch_slot: i32,
    pub(crate) batch_g0: u32,
    pub(crate) batch_g1: u32,
    pub(crate) batch_headers: *mut c_char,
    pub(crate) batch_mem: *mut c_void,
    pub(crate) build: *mut crate::cube::abi::RustScopeBuild,
    pub(crate) meta_dual_excl: bool,
    pub(crate) meta_excl_covered: bool,
    pub(crate) need_summary_excl: bool,
    pub(crate) path_meas: CSiftMeasMask,
    pub(crate) map_meas: CSiftMeasMask,
    pub(crate) map_strings: *mut c_void,
    pub(crate) sibling_preagg: *mut c_void,
    pub(crate) list_meas: CSiftMeasMask,
    pub(crate) need_complete_maps: bool,
    pub(crate) need: SiftScopeNeedMaskC,
    pub(crate) added_span: CSiftScopeSpan,
    pub(crate) keys_mask: [CScopeSpanMask; 2],
    pub(crate) keys_mask_next: u32,
    pub(crate) excl_leaf: i32,
    pub(crate) xcache: [CScopeExcl; SIFT_F2S_EXCL_SLOTS],
    pub(crate) xscratch: *mut u16,
    pub(crate) xc: CXidCache,
    pub(crate) added: *mut CScopeRowSet,
    pub(crate) gone: *mut CScopeRowSet,
    pub(crate) gone_cx: *mut HostMemCtx,
    pub(crate) gone_span: CSiftScopeSpan,
    pub(crate) gone_loaded: CSiftScopeSpan,
    pub(crate) gone_many: bool,
    pub(crate) cd_cx: *mut HostMemCtx,
    pub(crate) cd_slot: *mut CScopeSlot,
    pub(crate) cd: *mut c_void,
    pub(crate) live_overlay: bool,
    pub(crate) skipped_missing: bool,
    pub(crate) read_slab: *mut bool,
    pub(crate) has_replacements: bool,
    pub(crate) patched_leaves: *mut bool,
    pub(crate) moved: *mut c_void,
    pub(crate) tails: *const CSiftPartTailView,
    pub(crate) mr_entries: *const c_void,
    pub(crate) mr_n: i32,
    pub(crate) _mr_pad: u32,
    pub(crate) mr_version: u64,
    pub(crate) _mr_rest: [u8; 8],
    pub(crate) part_id_map: CGenMap,
    pub(crate) px_part: *mut *const c_void,
    pub(crate) px_built: *mut bool,
    pub(crate) gone_read: bool,
    pub(crate) live_sig_ready: bool,
    pub(crate) live_dv_sig: u64,
    pub(crate) live_all_settled: bool,
    pub(crate) live_settled_after: u64,
    pub(crate) lazy_v3: bool,
    pub(crate) lazy_old: *const SiftScopeMetaC,
    pub(crate) lazy_loaded: *mut bool,
    pub(crate) slot_order: *mut i32,
    pub(crate) lazy_extra_rows: u64,
}
impl core::fmt::Debug for CScopeParts {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("CScopeParts").field("n", &self.n).finish_non_exhaustive()
    }
}
sift_pg_base::from_zeros!(CScopeParts);
pub use sift_pg_f2_storage::host::CScopeKeyDecl;
/// Exact C ABI mirror of `SiftF2ScopeRowSet` (4848 bytes) with full fields.
#[repr(C)]
#[derive(Debug)]
pub(crate) struct CScopeRowSet {
    pub n: u32,
    pub cap: u32,
    pub member: *mut i64,
    pub time: *mut i64,
    pub time_null: *mut u8,
    pub want_rings: bool,
    pub _pad0: [u8; 7],
    pub ring: [*mut i64; 3],
    pub ring_null: [*mut u8; 3],
    pub tid: *mut u64,
    pub dim: [*mut i64; 8],
    pub meas: [*mut i64; 128],
    pub meas_null: [*mut u8; 128],
    pub rows: SiftScopeRowsFullC,
    pub nruns: u32,
    pub _pad2: u32,
    pub run_first: *mut u32,
    pub nkeys: u32,
    pub _pad3: u32,
    pub key_val: *mut i64,
    pub key_off: *mut u32,
    pub key_run: *mut u32,
    pub shape: SiftScopeShapeC,
    pub sc: *const CScopeCfgFull,
    pub need: SiftScopeNeedMaskC,
    pub src: *mut u32,
    pub g: *mut u32,
    pub row: *mut u32,
    pub bufs: *mut *mut CRowBuf,
    pub nbufs: u32,
    pub _pad5: u32,
    pub cslabs: *mut CCachedSlabRef,
    pub ncslabs: u32,
    pub cur_slot: i32,
    pub cur_g: u32,
    pub _pad6: u32,
    pub only_keys: *mut CScopeParts,
}
/// Exact C ABI mirror of `SiftDvDeltaEntry` (2160 bytes).
#[repr(C)]
pub(crate) struct CScopeDvDeltaEntry {
    pub nrows: u32,
    pub nselected: u32,
    pub selected: *mut u64,
    pub nmeas: u16,
    pub ndims: u16,
    pub has_time: bool,
    pub _pad0: [u8; 3],
    pub member: *mut i64,
    pub time: *mut i64,
    pub time_null: *mut u8,
    pub dim: [*mut i64; 8],
    pub meas: [*mut i64; 128],
    pub meas_null: [*mut u8; 128],
}
sift_pg_base::from_zeros!(CScopeDvDeltaEntry);
/// Exact C ABI mirror of `SiftSlabCacheEntry` (2296 bytes).
#[repr(C)]
pub(crate) struct CScopeSlabCacheEntry {
    pub columns: CScopeDvDeltaEntry,
    pub nrings: u8,
    pub is_href: bool,
    pub _pad0: [u8; 6],
    pub exact: [u8; 40],
    pub time_min: i64,
    pub time_max: i64,
    pub tid: *mut u64,
    pub raw_row: *mut u32,
    pub granule: *mut u32,
    pub ring: [*mut i64; 3],
    pub ring_null: [*mut u8; 3],
}
sift_pg_base::from_zeros!(CScopeSlabCacheEntry);
/// Exact C ABI mirror of `SiftDvGran` (40 bytes, align 8).
#[repr(C)]
pub(crate) struct CScopeDvGran {
    pub granule_id: u32,
    pub granule_rows: u16,
    pub _pad0: u16,
    pub ndead: i32,
    pub _pad1: u32,
    pub rows: *mut u16,
    pub xmax: *mut c_void,
    pub xid_max: u64,
}
/// Exact C ABI mirror of `SiftDv` (48 bytes).
#[repr(C)]
pub(crate) struct CScopeDv {
    pub _pad0: [u8; 20],
    pub ndirty: i32,
    pub _pad1: [u8; 16],
    pub gran: *mut CScopeDvGran,
}
const _: () = {
    assert!(size_of::<CScopeEntity>() == 168);
    assert!(offset_of!(CScopeEntity, added_cube) == 104);
    assert!(size_of::<ScopeHandle>() == 23096);
    assert!(offset_of!(ScopeHandle, meta) == 40);
    assert!(offset_of!(ScopeHandle, changed) == 22792);
    assert!(offset_of!(ScopeHandle, entity) == 22808);
    assert!(offset_of!(ScopeHandle, source) == 22976);
    assert!(offset_of!(ScopeHandle, dset_filter_meas) == 23068);
    assert!(size_of::<CScopeSlot>() == 1112);
    assert!(offset_of!(CScopeSlot, scan) == 1080);
    assert!(offset_of!(CScopeSlot, window) == 1088);
    assert!(offset_of!(CScopeSlot, end) == 1104);
    assert!(offset_of!(CScopeSlot, base) == 328);
    assert!(offset_of!(CScopeSlot, part) == 344);
    assert!(offset_of!(CScopeSlot, excl_zones) == 384);
    assert!(offset_of!(CScopeSlot, dirty) == 393);
    assert!(offset_of!(CScopeSlot, dv) == 400);
    assert!(offset_of!(CScopeSlot, bridge_dead) == 448);
    assert!(offset_of!(CScopeSlot, px) == 456);
    assert!(offset_of!(CScopeSlot, px_gran) == 472);
    assert!(offset_of!(CScopeSlot, px_gran_built) == 484);
    assert!(offset_of!(CScopeSlot, unseen) == 485);
    assert!(offset_of!(CScopeSlot, pruned) == 492);
    assert!(offset_of!(CScopeSlot, replaced) == 496);
    assert!(offset_of!(CScopeSlot, nreplaced) == 504);
    assert!(offset_of!(CScopeSlot, map) == 352);
    assert!(offset_of!(CScopeSlot, map_code_known) == 512);
    assert!(offset_of!(CScopeSlot, map_code) == 528);
    assert!(offset_of!(CScopeSlot, map_codes) == 1040);
    assert!(size_of::<CScopeParts>() == 7728);
    assert!(offset_of!(CScopeParts, gcx) == 64);
    assert!(offset_of!(CScopeParts, snap) == 2544);
    assert!(offset_of!(CScopeParts, pm) == 2568);
    assert!(offset_of!(CScopeParts, meta) == 2616);
    assert!(offset_of!(CScopeParts, pair_unknown) == 2584);
    assert!(offset_of!(CScopeParts, npair_unknown) == 2592);
    assert!(offset_of!(CScopeParts, pair_changed) == 2600);
    assert!(offset_of!(CScopeParts, npair_changed) == 2608);
    assert!(offset_of!(CScopeParts, membership_epoch) == 2752);
    assert!(offset_of!(CScopeParts, part_id_map) == 7616);
    assert!(offset_of!(CScopeParts, gone_read) == 7656);
    assert!(offset_of!(CScopeParts, lazy_v3) == 7688);
    assert!(offset_of!(CScopeParts, lazy_old) == 7696);
    assert!(offset_of!(CScopeParts, lazy_loaded) == 7704);
    assert!(offset_of!(CScopeParts, slot_order) == 7712);
    assert!(offset_of!(CScopeParts, lazy_extra_rows) == 7720);
    assert!(size_of::<CScopeKeyDecl>() == 96);
    assert!(offset_of!(CScopeKeyDecl, joined) == 56);
    assert!(offset_of!(CScopeKeyDecl, cols) == 72);
    assert!(offset_of!(CScopeParts, fkeys) == 2704);
    assert!(offset_of!(CScopeParts, changed) == 2720);
    assert!(offset_of!(CScopeParts, key_edits) == 2736);
    assert!(offset_of!(CScopeParts, pair_gen) == 2760);
    assert!(offset_of!(CScopeParts, meta_dual_excl) == 6120);
    assert!(offset_of!(CScopeParts, path_meas) == 6128);
    assert!(offset_of!(CScopeParts, map_strings) == 6160);
    assert!(offset_of!(CScopeParts, need) == 6200);
    assert!(offset_of!(CScopeParts, added_span) == 6248);
    assert!(offset_of!(CScopeParts, keys_mask) == 6272);
    assert!(offset_of!(CScopeParts, excl_leaf) == 6372);
    assert!(offset_of!(CScopeParts, added) == 7432);
    assert!(offset_of!(CScopeParts, gone) == 7440);
    assert!(offset_of!(CScopeParts, gone_span) == 7456);
    assert!(offset_of!(CScopeParts, gone_loaded) == 7480);
    assert!(offset_of!(CScopeParts, gone_many) == 7504);
    assert!(offset_of!(CScopeParts, tails) == 7576);
    assert!(offset_of!(CScopeParts, mr_entries) == 7584);
    assert!(size_of::<CScopeRowSet>() == 4848);
    assert!(offset_of!(CScopeRowSet, ring) == 40);
    assert!(offset_of!(CScopeRowSet, rows) == 2208);
    assert!(offset_of!(CScopeRowSet, nruns) == 4600);
    assert!(offset_of!(CScopeRowSet, key_val) == 4624);
    assert!(offset_of!(CScopeRowSet, src) == 4776);
    assert!(offset_of!(CScopeRowSet, bufs) == 4800);
    assert!(offset_of!(CScopeRowSet, cslabs) == 4816);
    assert!(size_of::<CScopeDvDeltaEntry>() == 2160);
    assert!(offset_of!(CScopeDvDeltaEntry, dim) == 48);
    assert!(offset_of!(CScopeDvDeltaEntry, meas) == 112);
    assert!(offset_of!(CScopeDvDeltaEntry, meas_null) == 1136);
    assert!(size_of::<CScopeSlabCacheEntry>() == 2296);
    assert!(offset_of!(CScopeSlabCacheEntry, tid) == 2224);
    assert!(offset_of!(CScopeSlabCacheEntry, ring) == 2248);
    assert!(size_of::<CScopeDv>() == 48);
    assert!(offset_of!(CScopeDv, ndirty) == 20);
    assert!(offset_of!(CScopeDv, gran) == 40);
    assert!(size_of::<CScopeDvGran>() == 40);
    assert!(size_of::<CScopeExcl>() == 32);
    assert!(offset_of!(CScopeSlot, map_read) == 360);
    assert!(offset_of!(CScopeSlot, gdir) == 368);
    assert!(offset_of!(CScopeSlot, dv_stream_len) == 408);
    assert!(offset_of!(CScopeSlot, dv_stamp) == 416);
    assert!(offset_of!(CScopeSlot, exc_read) == 1048);
    assert!(offset_of!(CScopeSlot, preagg) == 1064);
    assert!(offset_of!(CScopeSlot, first) == 1096);
    assert!(offset_of!(CScopeRowSet, tid) == 88);
    assert!(offset_of!(CScopeRowSet, meas) == 160);
    assert!(offset_of!(CScopeRowSet, shape) == 4648);
    assert!(offset_of!(CScopeRowSet, sc) == 4720);
    assert!(offset_of!(CScopeRowSet, only_keys) == 4840);
    assert!(offset_of!(CScopeParts, xcx) == 72);
    assert!(offset_of!(CScopeParts, scx) == 80);
    assert!(offset_of!(CScopeParts, dcx) == 88);
    assert!(offset_of!(CScopeParts, dead_rows) == 96);
    assert!(offset_of!(CScopeParts, dcx2) == 104);
    assert!(offset_of!(CScopeParts, dec_rows) == 112);
    assert!(offset_of!(CScopeParts, dec_slot) == 2504);
    assert!(offset_of!(CScopeParts, dec_g) == 2508);
    assert!(offset_of!(CScopeParts, gen_map) == 2512);
    assert!(offset_of!(CScopeParts, gen_map_n) == 2536);
    assert!(offset_of!(CScopeParts, all) == 2768);
    assert!(offset_of!(CScopeParts, months) == 3432);
    assert!(offset_of!(CScopeParts, days) == 3480);
    assert!(offset_of!(CScopeParts, cube_live) == 3608);
    assert!(offset_of!(CScopeParts, last_cx) == 3616);
    assert!(offset_of!(CScopeParts, last_gidx) == 3624);
    assert!(offset_of!(CScopeParts, has_last_gidx) == 3628);
    assert!(offset_of!(CScopeParts, last_view) == 3632);
    assert!(offset_of!(CScopeParts, last_rows) == 3640);
    assert!(offset_of!(CScopeParts, mem_cx) == 6032);
    assert!(offset_of!(CScopeParts, mem_gidx) == 6040);
    assert!(offset_of!(CScopeParts, has_mem_gidx) == 6044);
    assert!(offset_of!(CScopeParts, mem_n) == 6048);
    assert!(offset_of!(CScopeParts, mem_vals) == 6056);
    assert!(offset_of!(CScopeParts, mem_nulls) == 6064);
    assert!(offset_of!(CScopeParts, batch_cx) == 6072);
    assert!(offset_of!(CScopeParts, batch_slot) == 6080);
    assert!(offset_of!(CScopeParts, batch_g0) == 6084);
    assert!(offset_of!(CScopeParts, batch_g1) == 6088);
    assert!(offset_of!(CScopeParts, batch_headers) == 6096);
    assert!(offset_of!(CScopeParts, list_meas) == 6176);
    assert!(offset_of!(CScopeParts, need_complete_maps) == 6192);
    assert!(offset_of!(CScopeParts, xcache) == 6376);
    assert!(offset_of!(CScopeParts, xscratch) == 6888);
    assert!(offset_of!(CScopeParts, xc) == 6896);
    assert!(offset_of!(CScopeParts, cd_slot) == 7520);
    assert!(offset_of!(CScopeParts, cd) == 7528);
    assert!(offset_of!(CScopeParts, live_overlay) == 7536);
    assert!(offset_of!(CScopeParts, read_slab) == 7544);
    assert!(offset_of!(CScopeParts, px_part) == 7640);
    assert!(offset_of!(CScopeParts, px_built) == 7648);
    assert!(offset_of!(CScopeParts, live_sig_ready) == 7657);
    assert!(offset_of!(CScopeParts, live_dv_sig) == 7664);
    assert!(offset_of!(CScopeParts, live_all_settled) == 7672);
    assert!(offset_of!(CScopeParts, live_settled_after) == 7680);
};

sift_pg_base::from_zeros!(CScopeSlot);
