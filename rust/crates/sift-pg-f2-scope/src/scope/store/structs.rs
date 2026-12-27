//! Exact verified C-ABI mirrors for the core internal F2 scope runtime structs
//! (`SiftF2Scope`, `SiftF2ScopeCfg`, `SiftF2ScopeSlot`, `SiftF2ScopeParts`,
//! `SiftF2ScopeRowSet`, `SiftDvDeltaEntry`, `SiftSlabCacheEntry`, `SiftDv`).
//!
//! Uses `core::mem::offset_of!` compile-time assertions so Rust field reads/writes
//! stay 100% layout-locked to `src/col/f2/scope/{scope.h,int.h,hot_cache.h}`.

use core::ffi::c_void;
use core::mem::{offset_of, size_of};

use sift_abi::ffi::CRelFileLocator;

use crate::f2::cube::abi::{
    SiftScopeMetaC, SiftScopeNeedMaskC, SiftScopeReadMaskC, SiftScopeRowsFullC, SiftScopeShapeC,
};
use crate::shared::CSiftPartTailView;
use sift_pg_base::abi::sift_types::CSiftPartDesc;

use super::caches::CSiftScopeSpan;
use crate::scope::store::over::core::CSiftMeasMask;

/// Exact C ABI mirror of `SiftScopeEntity` (168 bytes).
#[repr(C)]
pub(crate) struct CScopeEntity {
    pub arg: *mut crate::scope::store::structs::CScopeParts,
    pub _pad0: [u8; 96],
    pub added_cube: *const c_void,
    pub _pad1: [u8; 56],
}

/// Exact C ABI mirror of `SiftF2Scope` (23016 bytes).
#[repr(C)]
pub(crate) struct CScopeHandle {
    pub patched_leaves: *const bool,
    pub summary: *mut c_void,
    pub rel: *mut sift_abi::HostRel,
    pub cx: *mut sift_abi::HostMemCtx,
    pub ord: i32,
    pub _pad0: u32,
    pub meta: SiftScopeMetaC,
    pub changed: *mut i64,
    pub nchanged: u32,
    pub _pad1: u32,
    pub entity: CScopeEntity,
    pub source_arg: *mut c_void,
    pub _source_rest: [u8; 56],
    pub snap: *mut sift_abi::HostSnap,
    pub max_part_gen: u64,
    pub heap: *mut sift_abi::HostRel,
    pub member_leaf: i32,
    pub dset_filter_meas: i32,
    pub nrings: i32,
    pub ring_col: [i32; 4],
    pub _pad2: u32,
}

/// Exact C ABI mirror of `SiftF2ScopeCfg` (3072 bytes).
#[repr(C)]
pub(crate) struct CScopeCfg {
    pub ord: i32,
    pub summary: CRelFileLocator,
    pub owner: *mut c_void,
    pub spec: *const c_void,
    pub mem: *mut c_void,
    pub member_leaf: i32,
    pub time_leaf: i32,
    pub time_unit: i64,
    pub topk: i32,
    pub _pad0: [u8; 44],
    pub shape: SiftScopeShapeC,
    pub nrings: i32,
    pub ring_leaf: [i32; 3],
    pub _ring_unit: [i64; 3],
    pub meas_leaf: [i32; 128],
    pub path_meas: CSiftMeasMask,
    pub map_meas: *const c_void,
    pub list_meas: *const c_void,
    pub list_slot_mask: CSiftMeasMask,
    pub dset_filter_meas: i32,
    pub _pad1: u32,
    pub bin_cut: [[f64; 2]; 128],
    pub dim_leaf: [i32; 8],
    pub _rest0: [u8; 192],
    pub report_progress: bool,
    pub _rest1: [u8; 15],
}

/// Exact C ABI mirror of `SiftF2ScopeSpanMask` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CScopeSpanMask {
    pub span: CSiftScopeSpan,
    pub mask: SiftScopeReadMaskC,
}

/// Exact C ABI mirror of `SiftF2ScopeSlot` (1112 bytes).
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
    pub _pad1: [u8; 24],
    pub excl_zones: *mut c_void,
    pub excl_all_null: bool,
    pub dirty: bool,
    pub _pad2: [u8; 6],
    pub dv: *mut CScopeDv,
    pub _pad3: [u8; 40],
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
    pub _pad5b: [u8; 4],
    pub map_code_known: CSiftMeasMask,
    pub map_code: [i32; 128],
    pub map_codes: *mut c_void,
    pub _pad6: [u8; 32],
    pub scan: *mut c_void,
    pub window: *mut sift_abi::HostMemCtx,
    pub _pad7: [u8; 8],
    pub end: u32,
    pub _pad8: [u8; 4],
}

/// Exact C ABI mirror of `SiftF2ScopeParts` (7728 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CScopeParts {
    pub(crate) predicate: *mut c_void,
    pub(crate) rel: *mut sift_abi::HostRel,
    pub(crate) store: *mut sift_pg_table::types::CSiftF2Store,
    pub(crate) sc: *const CScopeCfg,
    pub(crate) s: *mut CScopeSlot,
    pub(crate) n: i32,
    pub(crate) nadd: i32,
    pub(crate) cap: i32,
    pub(crate) any_dirty: bool,
    pub(crate) bridged: bool,
    pub(crate) _pad0: [u8; 2],
    pub(crate) bridge_rows: u32,
    pub(crate) _pad1: u32,
    pub(crate) gcx: *mut sift_abi::HostMemCtx,
    pub(crate) _pad2: [u8; 2472],
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) heap: *mut sift_abi::HostRel,
    pub(crate) km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub(crate) pm: *mut c_void,
    pub(crate) pm_object: *mut c_void,
    pub(crate) pair_unknown: *const i64,
    pub(crate) npair_unknown: u32,
    pub(crate) _pad3a: u32,
    pub(crate) pair_changed: *const i64,
    pub(crate) npair_changed: u32,
    pub(crate) _pad3b: u32,
    pub(crate) meta: *const SiftScopeMetaC,
    pub(crate) absorbed: *mut c_void,
    pub(crate) absorbed_old: *mut c_void,
    pub(crate) view: i32,
    pub(crate) _pad4a: u32,
    pub(crate) views: [[u64; 2]; 3],
    pub(crate) dim_plan: *const c_void,
    pub(crate) fkeys: *const i64,
    pub(crate) nfkeys: u32,
    pub(crate) _pad5: u32,
    pub(crate) changed: *const i64,
    pub(crate) nchanged: u32,
    pub(crate) _pad6: u32,
    pub(crate) key_edits: *mut c_void,
    pub(crate) nkey_edits: u32,
    pub(crate) _pad7a: u32,
    pub(crate) membership_epoch: u64,
    pub(crate) pair_gen: u64,
    pub(crate) _pad8: [u8; 3336],
    pub(crate) batch_mem: *mut c_void,
    pub(crate) build: *mut crate::cube::abi::RustScopeBuild,
    pub(crate) meta_dual_excl: bool,
    pub(crate) meta_excl_covered: bool,
    pub(crate) need_summary_excl: bool,
    pub(crate) _pad9: [u8; 5],
    pub(crate) path_meas: CSiftMeasMask,
    pub(crate) map_meas: CSiftMeasMask,
    pub(crate) map_strings: *mut c_void,
    pub(crate) sibling_preagg: *mut c_void,
    pub(crate) _pad10: [u8; 24],
    pub(crate) need: SiftScopeNeedMaskC,
    pub(crate) added_span: CSiftScopeSpan,
    pub(crate) keys_mask: [CScopeSpanMask; 2],
    pub(crate) keys_mask_next: u32,
    pub(crate) excl_leaf: i32,
    pub(crate) _pad11: [u8; 1056],
    pub(crate) added: *mut CScopeRowSet,
    pub(crate) gone: *mut CScopeRowSet,
    pub(crate) gone_cx: *mut sift_abi::HostMemCtx,
    pub(crate) gone_span: CSiftScopeSpan,
    pub(crate) gone_loaded: CSiftScopeSpan,
    pub(crate) gone_many: bool,
    pub(crate) _pad12a: [u8; 7],
    pub(crate) cd_cx: *mut sift_abi::HostMemCtx,
    pub(crate) _pad12b: [u8; 32],
    pub(crate) has_replacements: bool,
    pub(crate) _pad12c: [u8; 7],
    pub(crate) patched_leaves: *mut bool,
    pub(crate) moved: *mut c_void,
    pub(crate) tails: *const CSiftPartTailView,
    pub(crate) mr_entries: *const c_void,
    pub(crate) mr_n: i32,
    pub(crate) _mr_pad: u32,
    pub(crate) mr_version: u64,
    pub(crate) _mr_rest: [u8; 8],
    pub(crate) part_id_map: crate::scope::store::types::CGenMap,
    pub(crate) _pad13: [u8; 16],
    pub(crate) gone_read: bool,
    pub(crate) _pad14: [u8; 31],
    pub(crate) lazy_v3: bool,
    pub(crate) _pad15: [u8; 7],
    pub(crate) lazy_old: *const crate::cube::abi::SiftScopeMetaC,
    pub(crate) lazy_loaded: *mut bool,
    pub(crate) slot_order: *mut i32,
    pub(crate) lazy_extra_rows: u64,
}

pub use sift_pg_f2_storage::host::CScopeKeyDecl;

/// Exact C ABI mirror of `struct SiftF2ScopeRowSet` (4848 bytes).
#[repr(C)]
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
    pub _pad1: [u8; 2120],
    pub rows: SiftScopeRowsFullC,
    pub nruns: u32,
    pub _pad2: u32,
    pub run_first: *mut u32,
    pub nkeys: u32,
    pub _pad3: u32,
    pub key_val: *mut i64,
    pub key_off: *mut u32,
    pub key_run: *mut u32,
    pub _pad4: [u8; 128],
    pub src: *mut u32,
    pub g: *mut u32,
    pub row: *mut u32,
    pub bufs: *mut *mut c_void,
    pub _pad5: [u8; 8],
    pub cslabs: *mut c_void,
    pub _pad6: [u8; 24],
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
    assert!(size_of::<CScopeHandle>() == 23016);
    assert!(offset_of!(CScopeHandle, meta) == 40);
    assert!(offset_of!(CScopeHandle, changed) == 22712);
    assert!(offset_of!(CScopeHandle, entity) == 22728);
    assert!(offset_of!(CScopeHandle, source_arg) == 22896);
    assert!(offset_of!(CScopeHandle, dset_filter_meas) == 22988);
    assert!(size_of::<CScopeCfg>() == 3072);
    assert!(offset_of!(CScopeCfg, shape) == 104);
    assert!(offset_of!(CScopeCfg, nrings) == 176);
    assert!(offset_of!(CScopeCfg, map_meas) == 744);
    assert!(offset_of!(CScopeCfg, bin_cut) == 784);
    assert!(offset_of!(CScopeCfg, report_progress) == 3056);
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
    assert!(offset_of!(CScopeParts, gone_read) == 7656);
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
};
