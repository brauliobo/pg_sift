//! Additional C-ABI struct mirrors for `f2d_storage_ffi`, verified by
//! `scripts/check/rust-abi.py` against the real C headers.

use core::ffi::{c_char, c_int, c_void};

use sift_abi::HostMemCtx;

use crate::f2d_storage_ffi::abi::{
    CColDef, CColPromo, CDictEnc, CDv, CExtent, CGranuleDesc, CPartDesc, CPartHeaderData,
    CRangeZone, CRelFileLocator, CSecDirEntry, CVariantExcSummary,
};

/// Full C-ABI mirror of `SiftPartDesc` (`src/core/f2/manifest/manifest.h`, 312 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPartDesc {
    pub part_gen: u64,
    pub level: u8,
    pub ext_flags: u8,
    pub flags: u16,
    pub header_blk: u32,
    pub dv_blk: u32,
    pub dv_nblocks: u32,
    pub dv_gen: u64,
    pub min_xid: u64,
    pub max_xid: u64,
    pub dv_max_xid: u64,
    pub nrows: u64,
    pub ndead: u64,
    pub nbytes: u64,
    pub key_lo: [u8; 40],
    pub key_hi: [u8; 40],
    pub time_min: [i64; 2],
    pub time_max: [i64; 2],
    pub tid_min: u64,
    pub tid_max: u64,
    pub col_delta_blk: u32,
    pub col_delta_nblocks: u32,
    pub col_delta_gen: u64,
    pub ngranules: u32,
    pub section_flags: u32,
    pub dv_nrows: u64,
    pub dv_time_min: i64,
    pub dv_time_max: i64,
    pub variant_exact_mask: u64,
    pub member_min: i64,
    pub member_max: i64,
    pub member_bloom: [u64; 4],
}

/// Full C-ABI mirror of `SiftColIn` (`src/col/granule/granule.h`, 120 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColIn {
    pub kind: i32,
    pub _pad0: u32,
    pub i: *const i64,
    pub f: *const f64,
    pub s: *const *const c_char,
    pub slen: *const u32,
    pub isnull: *const bool,
    pub tag: *const u8,
    pub hint: u8,
    pub key_leaf: bool,
    pub scale: i8,
    pub _pad2: u8,
    pub group1: u16,
    pub _pad3: u16,
    pub eoff: *const u32,
    pub xpay: *const *const c_char,
    pub xplen: *const u32,
    pub dcode: *const u32,
    pub pdict: *const CDictEnc,
    pub astext: bool,
    pub _pad4: [u8; 7],
    pub promo: *const CColPromo,
}

/// C-ABI mirror of `SiftPart` (`src/col/f2/part/format.h`, 264 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPart {
    pub hdr: CPartHeaderData,
    pub pin: *mut CSiftF2PartPin,
    pub secdir: *mut CSecDirEntry,
    pub extents: *mut CExtent,
    pub pagestart: *mut u64,
    pub header_blk: u32,
    pub _pad0: u32,
    pub extlist_pages: *mut u32,
    pub nextlist_pages: c_int,
    pub _pad1: u32,
    pub inline_payload: *mut c_char,
    pub inline_len: u32,
    pub is_packed: bool,
    pub pack_slot: u8,
    pub _pad2: u16,
    pub remote: *mut c_void,
    pub wide: *mut c_void,
    pub dicts: *mut c_void,
    pub key_marks: *mut c_void,
    pub key_marks_read: bool,
    pub read_uncached: bool,
    pub _pad3: [u8; 6],
    pub aux: *mut c_void,
    pub read_page: *mut c_void,
    pub read_page_mask: u8,
    pub _pad4: [u8; 7],
    pub decoded: *mut c_void,
    pub zone_cache: *mut *mut c_void,
    pub io_mode: c_int,
    pub _pad5: u32,
}

/// C-ABI mirror of `SiftF2PartPin` (`src/col/f2/gbuf/gbuf.h`, 720 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2PartPin {
    pub locator: CRelFileLocator,
    pub _pad0: u32,
    pub part_gen: u64,
    pub part_id: u32,
    pub refcnt: u32,
    pub stale: bool,
    pub uncached: bool,
    pub _pad1: [u8; 6],
    pub lru_tick: u64,
    pub cx: *mut HostMemCtx,
    pub dv_cx: *mut HostMemCtx,
    pub dv_old: *mut HostMemCtx,
    pub entry: *mut c_void,
    pub gidx: *mut c_void,
    pub xact_node: [*mut c_void; 2],
    pub subid: u32,
    pub on_xact_list: bool,
    pub _pad2: [u8; 3],
    pub ext_holds: c_int,
    pub _pad3: u32,
    pub gone: [*mut c_void; 3],
    pub holds: [*mut c_void; 2],
    pub part: *mut CSiftPart,
    pub desc: CPartDesc,
    pub gdir: *mut CGranuleDesc,
    pub tidx: *mut c_void,
    pub tid_hash: [u32; 4],
    pub col_map: *mut c_void,
    pub tid_min: u64,
    pub tid_max: u64,
    pub dv_current: bool,
    pub _pad4: [u8; 3],
    pub dv_blk: u32,
    pub dv_gen: u64,
    pub dv_len: u32,
    pub _pad5: u32,
    pub dv: *mut CDv,
    pub dv_cov_bits: *mut u64,
    pub dv_cov_nwords: u32,
    pub dv_cov_len: u32,
    pub dv_cov_gen: u64,
    pub dv_cov_blk: u32,
    pub dv_cov_valid: bool,
    pub _pad6: [u8; 3],
    pub exc: *mut CVariantExcSummary,
    pub nexc: c_int,
    pub exc_read: bool,
    pub _pad7: [u8; 3],
    pub exc_class: *mut c_void,
    pub range_zones: *const CRangeZone,
    pub nrange_zones: c_int,
    pub range_zones_read: bool,
    pub _pad8: [u8; 3],
    pub zones: *mut *mut c_void,
    pub point: *mut c_void,
    pub point_read: bool,
    pub _pad9: [u8; 7],
    pub tdir: *mut c_void,
    pub tdir_denied: bool,
    pub _pad10: [u8; 7],
    pub rescan: *mut c_void,
    pub r#dyn: *mut c_void,
    pub dyn_read: bool,
    pub _pad11: [u8; 7],
    pub daymask: *mut c_void,
    pub daymask_read: bool,
    pub _pad12: [u8; 7],
}

/// C-ABI mirror of `SiftRows` (`src/col/granule/granule.h`, 320 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftRows {
    pub nrows: c_int,
    pub ncols: c_int,
    pub tid: *const u64,
    pub xmin: *const u32,
    pub cmin: *const u32,
    pub cols: *const CSiftColIn,
    pub keys: *const [u8; 40],
    pub sort_cols: *const u16,
    pub sort_flags: *const u8,
    pub nsort: c_int,
    pub _pad0: u32,
    pub key_lo: *const u8,
    pub key_hi: *const u8,
    pub preagg: bool,
    pub defer_preagg: bool,
    pub _pad1: [u8; 6],
    pub preagg_decl: *const c_void,
    pub derived: *mut c_void,
    pub preagg_share: *mut c_void,
    pub map_key: *const bool,
    pub time_col: c_int,
    pub time_cols: [c_int; 2],
    pub part_flags: u32,
    pub compress_alg: c_int,
    pub _pad2: u32,
    pub adopt_dicts: *const c_void,
    pub adopt_str_dicts: bool,
    pub _pad3: [u8; 7],
    pub kll: *const c_void,
    pub skip_decl: *const u8,
    pub col_ids: *const c_void,
    pub ncol_ids: c_int,
    pub _pad4: u32,
    pub sources: *const c_void,
    pub source_order: bool,
    pub _pad5: [u8; 3],
    pub nsource_gens: c_int,
    pub granule_ends: *const u32,
    pub ngranule_ends: c_int,
    pub _pad6: u32,
    pub compact_lineage: *const c_void,
    pub compact_lineage_len: u64,
    pub transform_event: *const c_void,
    pub transform_event_len: u64,
    pub granule_state: *const c_void,
    pub granule_state_len: u64,
    pub bulk_tail: bool,
    pub _pad7: [u8; 7],
    pub defaults: *const c_void,
    pub defaults_len: u64,
    pub defaults_stamp: u32,
    pub _pad8: u32,
    pub admission: *const c_void,
}

/// C-ABI mirror of `SiftPartSpec` (`src/col/f2/rowbuf/rowbuf.h`, 176 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPartSpec {
    pub ncols: c_int,
    pub _pad0: u32,
    pub kinds: *const i32,
    pub nsort: c_int,
    pub _pad1: u32,
    pub sort_cols: *const u16,
    pub sort_flags: [u8; 8],
    pub sort_without_tid: bool,
    pub preagg: bool,
    pub _pad2: [u8; 6],
    pub preagg_decl: *const c_void,
    pub hints: *const u8,
    pub scales: *const u8,
    pub key_leaf: *const bool,
    pub map_key: *const bool,
    pub time_col: c_int,
    pub time_cols: [c_int; 2],
    pub compress_alg: c_int,
    pub parent: *const i16,
    pub kll: *const c_void,
    pub skip_decl: *const u8,
    pub col_ids: *const c_void,
    pub ncol_ids: c_int,
    pub _pad3: u32,
    pub defaults: *const c_void,
    pub defaults_len: u64,
    pub defaults_stamp: u32,
    pub _pad4: u32,
    pub r#gen: u64,
}

/// C-ABI mirror of `SiftRowBuf` (`src/col/f2/rowbuf/rowbuf.h`, 272 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftRowBuf {
    pub ncols: c_int,
    pub _pad0: u32,
    pub kinds: *mut i32,
    pub n: c_int,
    pub max: c_int,
    pub tid: *mut u64,
    pub xmin: *mut u32,
    pub cmin: *mut u32,
    pub subxid: *mut u32,
    pub keys: *mut [u8; 40],
    pub i: *mut *mut i64,
    pub f: *mut *mut f64,
    pub s: *mut *mut *const c_char,
    pub slen: *mut *mut u32,
    pub isnull: *mut *mut bool,
    pub tag: *mut *mut u8,
    pub xpay: *mut *mut *const c_char,
    pub xplen: *mut *mut u32,
    pub parent: *mut i16,
    pub ngroups: i16,
    pub _pad1: [u8; 6],
    pub groups: *mut i16,
    pub child_off: *mut i16,
    pub children: *mut i16,
    pub estart: *mut *mut u32,
    pub nelem: *mut u32,
    pub ecap: *mut u32,
    pub dropped_refs: bool,
    pub _pad2: [u8; 7],
    pub mem_bytes: u64,
    pub row_slot_bytes: u32,
    pub _pad3: u32,
    pub cx: *mut HostMemCtx,
    pub strs: [u64; 6],
}

/// C-ABI mirror of `SiftColRemap` (`src/col/f2/rowbuf/rowbuf.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColRemap {
    pub ncols: c_int,
    pub _pad0: u32,
    pub phys: *const i16,
    pub missing: *const c_void,
    pub num64_scale: *const i16,
    pub incomplete: bool,
    pub _pad1: [u8; 7],
}

/// C-ABI mirror of `SiftPartitionEntry` (`src/core/f2/manifest/manifest.h`, 192 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPartitionEntry {
    pub part_id: u64,
    pub key_lo: [u8; 40],
    pub key_hi: [u8; 40],
    pub manifest_blk: u32,
    pub nparts: u32,
    pub manifest_gen: u64,
    pub l0_slab_blk: u32,
    pub pend_del_blk: u32,
    pub flags: u32,
    pub l1_count_low: u16,
    pub l0_count: u16,
    pub total_rows: u64,
    pub total_dead: u64,
    pub total_bytes: u64,
    pub min_xid: u64,
    pub max_xid: u64,
    pub time_min: [i64; 2],
    pub time_max: [i64; 2],
}

/// C-ABI mirror of `SiftManifestRead` (`src/core/f2/manifest/manifest.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftManifestRead {
    pub entries: *mut CSiftPartitionEntry,
    pub n: c_int,
    pub pages: c_int,
    pub version: u64,
    pub path_hi: u32,
    pub _pad0: u32,
}

/// C-ABI mirror of `SiftL0Flush` (`src/col/f2/l0/shard_dir.h`, 56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftL0Flush {
    pub io: *const c_void,
    pub gc: *mut c_void,
    pub shm: *mut c_void,
    pub old_dir: u32,
    pub active_dir: u32,
    pub replacement: u32,
    pub _pad0: u32,
    pub floor: u64,
    pub flush_now_pages: u32,
    pub _pad1: u32,
}

/// C-ABI mirror of `SiftDerivedListHdr` (`src/col/f2/lookup/sec.h`, 168 bytes).
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDerivedListHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub _mid: [u8; 148],
    pub preagg_off: u32,
    pub preagg_len: u32,
    pub _tail: u32,
}

/// C-ABI mirror of `SiftPreaggSecHdr` (`src/col/f2/preagg/v2.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggSecHdr {
    pub magic: u32,
    pub version: u16,
    pub ncubes: u16,
    pub ngranules: u32,
    pub flags: u32,
    pub cubes_off: u64,
    pub dist_off: u64,
}

/// C-ABI mirror of `StageColView` (`src/col/f2/build/stage_int.h`, 80 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStageColView {
    pub all_null: bool,
    pub _pad0: [u8; 7],
    pub isnull: *const bool,
    pub tag: *const u8,
    pub i: *const i64,
    pub f: *const f64,
    pub s: *mut *const c_char,
    pub slen: *const u32,
    pub xpay: *mut *const c_char,
    pub xplen: *const u32,
    pub estart: *mut u32,
}

/// C-ABI mirror of `StageSliceCursor` (`src/col/f2/build/stage_int.h`, 280 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStageSliceCursor {
    pub slice: *const c_void,
    pub spec: *const CSiftPartSpec,
    pub is_group_parent: *const bool,
    pub mem_base: *const c_char,
    pub spill_file: *mut c_void,
    pub owns_file: bool,
    pub _pad0: [u8; 3],
    pub next_fileno: c_int,
    pub next_offset: i64,
    pub mem_off: usize,
    pub nchunks: u32,
    pub chunk_idx: u32,
    pub chunk_hdrs: *mut c_void,
    pub streaming: bool,
    pub _pad1: [u8; 7],
    pub io_buf: *mut c_char,
    pub io_pos: u32,
    pub io_len: u32,
    pub io_cap: u32,
    pub _pad2: u32,
    pub comp_buf: *mut c_char,
    pub comp_cap: u32,
    pub _pad3: u32,
    pub comp_scratch: *mut c_void,
    pub raw_buf: *mut c_char,
    pub raw_cap: u32,
    pub _pad4: u32,
    pub scratch_buf: *mut c_char,
    pub scratch_used: usize,
    pub scratch_cap: usize,
    pub scratch_ovf: *mut c_void,
    pub scratch_ovf_bytes: usize,
    pub chunk_nrows: u32,
    pub row: u32,
    pub keys: *const [u8; 40],
    pub tid: *const u64,
    pub xmin: *const u32,
    pub cmin: *const u32,
    pub cols: *mut CStageColView,
    pub ndels: u32,
    pub del_at: u32,
    pub dels: *const c_void,
    pub all_frozen: bool,
    pub done: bool,
    pub _pad5: [u8; 6],
    pub key_hi: u64,
    pub key_lo: u64,
}

/// C-ABI mirror of `SiftCompactCut` (`src/col/f2/compact/epoch.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCompactCut {
    pub slot: c_int,
    pub _pad0: u32,
    pub at: i64,
    pub tier: bool,
    pub _pad1: [u8; 3],
    pub epoch_kind: c_int,
    pub epoch_mult: u32,
    pub _pad2: u32,
    pub time_unit: i64,
}

/// C-ABI mirror of `SiftEpochSinkSlot` (`src/col/f2/compact/epoch.h`, 104 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftEpochSinkSlot {
    pub epoch_id: i64,
    pub rb: *mut CSiftRowBuf,
    pub preagg: *mut c_void,
    pub join_slots: [c_int; 16],
    pub join_count: c_int,
    pub _pad0: u32,
    pub join_bytes: u64,
}

/// C-ABI mirror of `SiftEpochSink` (`src/col/f2/compact/epoch.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftEpochSink {
    pub items: *mut CSiftEpochSinkSlot,
    pub nbuckets: c_int,
    pub cap: c_int,
    pub slack: u64,
    pub cx: *mut HostMemCtx,
    pub ht: *mut c_int,
    pub ht_cap: c_int,
    pub _pad0: u32,
}

/// C-ABI mirror of `SiftCompactIn` (`src/col/f2/compact/dead.h`, 416 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCompactIn {
    pub d: CPartDesc,
    pub part: *mut CSiftPart,
    pub cx: *mut HostMemCtx,
    pub dir: *const CGranuleDesc,
    pub ngranules: u32,
    pub g_lo: u32,
    pub g_hi: u32,
    pub _pad0: u32,
    pub grows: *mut u16,
    pub _dead_and_tail: [u64; 7],
}

/// C-ABI mirror of `SiftHybridOutGran` (`src/col/f2/compact/hybrid.h`, 344 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftHybridOutGran {
    pub is_pass: bool,
    pub has_lineage_src: bool,
    pub has_col_lineage: bool,
    pub remapped: bool,
    pub key_cut: bool,
    pub km_broken: bool,
    pub src_part: u16,
    pub src_g: u32,
    pub _pad0: u32,
    pub col_diff_bloom: u64,
    pub out_col_digests: *mut c_void,
    pub epoch_id: i64,
    pub gd: CGranuleDesc,
    pub tix: [u64; 3],
    pub tid_end: u32,
    pub key_lo: [u8; 40],
    pub key_hi: [u8; 40],
    pub _pad1: u32,
    pub rec: *mut c_char,
    pub zones: *mut c_void,
    pub tids: *mut u64,
    pub vers: *mut c_void,
    pub tstrides: *mut c_void,
    pub ntstrides: u32,
    pub _pad2: u32,
    pub rz: *mut c_void,
    pub nrz: c_int,
    pub _pad3: c_int,
    pub excs: *mut c_void,
    pub nexcs: c_int,
    pub _pad4: c_int,
    pub rew_pa_sec: *mut c_void,
    pub rew_pa_len: u64,
    pub rew_skip_sec: *mut c_void,
    pub rew_skip_len: u64,
    pub derived_sec: *const c_void,
    pub derived_len: u64,
}

/// C-ABI mirror of `SiftHybClassItem` (`src/col/f2/compact/hybrid.h`, 120 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftHybClassItem {
    pub p: u16,
    pub _pad0: u16,
    pub g: u32,
    pub rewrite: bool,
    pub epoch_ok: bool,
    pub small: bool,
    pub _pad1: u8,
    pub live_rows: u32,
    pub src_nrows: u32,
    pub rows_in_epoch: bool,
    pub _pad2: [u8; 3],
    pub epoch_id: i64,
    pub src_col_digests: *mut c_void,
    pub lo: [u8; 40],
    pub hi: [u8; 40],
}

/// C-ABI mirror of `SiftHybridCtx` (`src/col/f2/compact/hybrid.h`, 13776 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftHybridCtx {
    pub rel: *mut c_void,
    pub part_id: u64,
    pub spec: *const CSiftPartSpec,
    pub cut: *const CSiftCompactCut,
    pub split: bool,
    pub single_out: bool,
    pub bounds_hold: bool,
    pub _pad0: [u8; 5],
    pub hc: *mut c_void,
    pub mem: *mut c_void,
    pub slack: u64,
    pub km_spec_ncols: u8,
    pub km_spec_key_bytes: u8,
    pub _km_rest: [u8; 22],
    pub in_parts: *mut crate::f2d_storage_ffi::hybrid_emit_ffi::CSiftHybridIn,
    pub ngens: c_int,
    pub _pad1: u32,
    pub dp: crate::f2d_storage_ffi::hybrid_dict_ffi::CSiftHybridDictPlan,
    pub range_types: *const u32,
    pub pa_plan: [u8; 13_472],
    pub has_preagg: bool,
    pub _pad2: [u8; 7],
    pub derived: *mut c_void,
    pub derived_cubes: *const c_void,
    pub has_tstride: bool,
    pub any_tid_hash: bool,
    pub _pad3: [u8; 6],
    pub fold: *mut c_void,
    pub fold_release: *mut c_void,
    pub nfold_release: c_int,
    pub _pad4: u32,
    pub wide: [u8; 16],
    pub out_cx: *mut c_void,
    pub out_cap: c_int,
    pub _pad5: u32,
    pub draft: *mut c_void,
    pub corr_buf: *mut c_void,
}

/// C-ABI mirror of `SiftTransformEvent` (`src/col/f2/compact/transform_log.h`, 80 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTransformEvent {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub bytes: u32,
    pub crc32c: u32,
    pub seq: u64,
    pub manifest_before: u64,
    pub manifest_after: u64,
    pub part_id: u64,
    pub nsrc: u32,
    pub nout: u32,
    pub nruns: u32,
    pub nstates: u32,
    pub ndicts: u32,
    pub ncodes: u32,
    pub ncorrections: u32,
    pub ncol_digests: u32,
}

/// C-ABI mirror of `SiftTransformState` (`src/col/f2/compact/transform_log.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTransformState {
    pub src_idx: u32,
    pub granule: u32,
    pub dv_gen: u64,
    pub delta_cut: u64,
    pub delta_hash_lo: u64,
    pub delta_hash_hi: u64,
    pub ndead: u32,
    pub flags: u32,
}

/// C-ABI mirror of `SiftTransformEventView` (`src/col/f2/compact/transform_log.h`, 184 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTransformEventView {
    pub hdr: CSiftTransformEvent,
    pub srcs: *const c_void,
    pub outs: *const c_void,
    pub runs: *const c_void,
    pub states: *const CSiftTransformState,
    pub dicts: *const c_void,
    pub codes: *const u32,
    pub col_digests: *const c_void,
    pub ncol_digests: u32,
    pub _pad0: u32,
    pub backing: *mut c_void,
    pub corrs: *const c_void,
    pub corr_payload: *const u8,
    pub corr_payload_bytes: u32,
    pub _pad1: u32,
    pub corr_backing: *mut c_void,
}

/// C-ABI mirror of `SiftCompactLineageSrc` (`src/col/f2/compact/lineage.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCompactLineageSrc {
    pub src_gen: u64,
    pub dv_gen: u64,
    pub live_rows: u64,
    pub ndead: u32,
    pub ngranules: u32,
    pub flags: u32,
    pub reserved: u32,
}

/// C-ABI mirror of `SiftCompactLineageGran` (`src/col/f2/compact/lineage.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCompactLineageGran {
    pub src_idx: u32,
    pub src_granule: u32,
    pub flags: u32,
    pub reserved: u32,
}

/// C-ABI mirror of `SiftColSchema` (`src/col/api/schema.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColSchema {
    pub ncols: c_int,
    pub ngroups: c_int,
    pub contain: bool,
    pub wide: bool,
    pub kinds: bool,
    pub connected: bool,
    pub coded: bool,
    pub scoped: bool,
    pub _pad0: [u8; 2],
    pub cols: *mut CColDef,
    pub child_off: *mut i16,
    pub children: *mut i16,
    pub hash: u32,
    pub _pad1: u32,
}

/// C-ABI mirror of `SiftF2Rel` (`src/col/f2/f2.h`, 312 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2Rel {
    pub ncols: c_int,
    pub _pad0: u32,
    pub kinds: *mut i32,
    pub hints: *mut u8,
    pub scales: *mut u8,
    pub key_cols: [u16; 8],
    pub nkey: c_int,
    pub _pad1: u32,
    pub parent: *mut i16,
    pub key_leaf: *mut bool,
    pub key: *mut *const c_char,
    pub key_len: *mut u16,
    pub key_attno: *mut i16,
    pub has_keys: bool,
    pub has_groups: bool,
    pub _pad2: [u8; 6],
    pub time_unit: [i64; 2],
    pub epoch_kind: c_int,
    pub epoch_mult: u32,
    pub kll: *mut c_void,
    pub spec: CSiftPartSpec,
}

/// C-ABI mirror of `SiftF2StoreOpts` (`src/col/f2/store/store.h`, 96 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2StoreOpts {
    pub key_order: *mut c_char,
    pub paths: *mut c_char,
    pub compression: *mut c_char,
    pub scope: *mut c_char,
    pub connect: *mut c_char,
    pub preagg: *mut c_char,
    pub sketches: *mut c_char,
    pub skip_index: *mut c_char,
    pub time_slice: *mut c_char,
    pub compact_l0_threshold: c_int,
    pub _pad0: u32,
    pub dead_scale_factor: f64,
    pub dead_rewrite_pct: c_int,
    pub auto_maint: bool,
    pub vacuum_truncate: bool,
    pub track_changes: bool,
    pub _pad1: u8,
}

/// C-ABI prefix mirror of `SiftF2HostOps` (`src/col/f2/store/store.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2HostOpsPrefix {
    pub host_kind: c_int,
    pub am_kind: c_int,
    pub base_compat_flags: u64,
    pub hot_tier: bool,
    pub _pad0: [u8; 7],
}

/// C-ABI mirror of `SiftF2Store` (`src/col/f2/store/store.h`, 592 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2Store {
    pub relid: u32,
    pub locator: CRelFileLocator,
    pub host: *const CSiftF2HostOpsPrefix,
    pub cx: *mut HostMemCtx,
    pub row_cx: *mut HostMemCtx,
    pub opts: CSiftF2StoreOpts,
    pub schema: *mut CSiftColSchema,
    pub shred: *mut c_void,
    pub paths: *mut c_void,
    pub path_first: *mut c_int,
    pub path_def: *mut CColDef,
    pub schema_hash: u32,
    pub ncols: c_int,
    pub natts: c_int,
    pub _pad0: u32,
    pub att_first: *mut c_int,
    pub leaf_attno: *mut i16,
    pub kinds: *mut i32,
    pub hints: *mut u8,
    pub scales: *mut u8,
    pub parent: *mut i16,
    pub key_leaf: *mut bool,
    pub key_name: *mut *const c_char,
    pub key_len: *mut u16,
    pub key_attno: *mut i16,
    pub has_keys: bool,
    pub has_groups: bool,
    pub has_jsonb: bool,
    pub headerless: bool,
    pub key_cols: [u16; 8],
    pub nkey: c_int,
    pub time_unit: [i64; 2],
    pub epoch_kind: c_int,
    pub epoch_mult: u32,
    pub nscopes: c_int,
    pub _pad1: u32,
    pub scopes: *mut c_void,
    pub nconns: c_int,
    pub _pad2: u32,
    pub conns: *mut c_void,
    pub packers: *mut c_void,
    pub npackers: c_int,
    pub _pad3: u32,
    pub comp_policy: *mut c_void,
    pub skip_policy: *mut c_void,
    pub sketch_policy: *mut c_void,
    pub opfamily: *mut u32,
    pub eq_opno: *mut u32,
    pub spec: CSiftPartSpec,
    pub host_data: *mut c_void,
}

/// C-ABI mirror of `SiftMarkRange` (`src/col/f2/key/plan.h`, 83 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftMarkRange {
    pub lo: [u8; 40],
    pub hi: [u8; 40],
    pub has_lo: bool,
    pub has_hi: bool,
    pub hi_exact: bool,
}

/// C-ABI mirror of `SiftKeyPlan` (`src/col/f2/key/plan.h`, 1368 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftKeyPlan {
    pub state: c_int,
    pub n: c_int,
    pub range: [CSiftMarkRange; 16],
    pub extra: *mut CSiftMarkRange,
    pub cap: c_int,
    pub _pad0: u32,
    pub lead: *mut c_void,
    pub prefix_cols: c_int,
    pub range_col: bool,
    pub _pad1: [u8; 3],
}

/// C-ABI mirror of `SiftL0Bounds` (`src/core/f2/manifest/tail.h`, 120 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftL0Bounds {
    pub time_min: [i64; 2],
    pub time_max: [i64; 2],
    pub key_lo: [u8; 40],
    pub key_hi: [u8; 40],
    pub flags: u32,
    pub key_sig: u32,
}

/// C-ABI mirror of `SiftPartTailView` (`src/core/f2/manifest/tail.h`, 264 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPartTailView {
    pub tail_blk: u32,
    pub _pad0: u32,
    pub tail_gen: u64,
    pub tail_seq: u64,
    pub tail_ver: u16,
    pub _pad1: u16,
    pub l0_head: u32,
    pub l0_pages: u32,
    pub _pad2: u32,
    pub l0_rows: u64,
    pub pd_head: u32,
    pub pd_pages: u32,
    pub pd_recs: u64,
    pub col_delta: [u64; 4],
    pub l0_bounds: CSiftL0Bounds,
    pub tail_backed: bool,
    pub has_col_delta: bool,
    pub _pad3: [u8; 6],
    pub cd_entries: *mut c_void,
    pub ncd_entries: c_int,
    pub _pad4: u32,
    pub cd_cov: *mut c_void,
    pub ncd_cov: u32,
    pub cd_cov_complete: bool,
    pub _pad5: [u8; 3],
    pub cd_mask: u32,
    pub _pad6: u32,
}

const _: () = assert!(core::mem::size_of::<CSiftPartDesc>() == 312);
const _: () = assert!(core::mem::size_of::<CSiftColIn>() == 120);
const _: () = assert!(core::mem::size_of::<CSiftPart>() == 264);
const _: () = assert!(core::mem::size_of::<CSiftF2PartPin>() == 720);
const _: () = assert!(core::mem::size_of::<CSiftRows>() == 320);
const _: () = assert!(core::mem::size_of::<CSiftPartSpec>() == 176);
const _: () = assert!(core::mem::size_of::<CSiftRowBuf>() == 272);
const _: () = assert!(core::mem::size_of::<CSiftColRemap>() == 40);
const _: () = assert!(core::mem::size_of::<CSiftPartitionEntry>() == 192);
const _: () = assert!(core::mem::size_of::<CSiftManifestRead>() == 32);
const _: () = assert!(core::mem::size_of::<CSiftL0Flush>() == 56);
const _: () = assert!(core::mem::size_of::<CSiftDerivedListHdr>() == 168);
const _: () = assert!(core::mem::size_of::<CSiftPreaggSecHdr>() == 32);
const _: () = assert!(core::mem::size_of::<CStageColView>() == 80);
const _: () = assert!(core::mem::size_of::<CStageSliceCursor>() == 280);
const _: () = assert!(core::mem::size_of::<CSiftCompactCut>() == 40);
const _: () = assert!(core::mem::size_of::<CSiftEpochSinkSlot>() == 104);
const _: () = assert!(core::mem::size_of::<CSiftEpochSink>() == 48);
const _: () = assert!(core::mem::size_of::<CSiftCompactIn>() == 416);
const _: () = assert!(core::mem::size_of::<CSiftHybridOutGran>() == 344);
const _: () = assert!(core::mem::size_of::<CSiftHybClassItem>() == 120);
const _: () = assert!(core::mem::size_of::<CSiftHybridCtx>() == 13_776);
const _: () = assert!(core::mem::size_of::<CSiftTransformEvent>() == 80);
const _: () = assert!(core::mem::size_of::<CSiftTransformState>() == 48);
const _: () = assert!(core::mem::size_of::<CSiftTransformEventView>() == 184);
const _: () = assert!(core::mem::size_of::<CSiftCompactLineageSrc>() == 40);
const _: () = assert!(core::mem::size_of::<CSiftCompactLineageGran>() == 16);
const _: () = assert!(core::mem::size_of::<CSiftColSchema>() == 48);
const _: () = assert!(core::mem::size_of::<CSiftF2Rel>() == 312);
const _: () = assert!(core::mem::size_of::<CSiftF2StoreOpts>() == 96);
const _: () = assert!(core::mem::size_of::<CSiftF2Store>() == 592);
const _: () = assert!(core::mem::size_of::<CSiftMarkRange>() == 83);
const _: () = assert!(core::mem::size_of::<CSiftKeyPlan>() == 1368);
const _: () = assert!(core::mem::size_of::<CSiftL0Bounds>() == 120);
const _: () = assert!(core::mem::size_of::<CSiftPartTailView>() == 264);
