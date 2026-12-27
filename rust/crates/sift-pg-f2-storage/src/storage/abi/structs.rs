//! Additional C-ABI struct mirrors for `f2d_storage_ffi`, verified by
//! `scripts/check/rust-abi.py` against the real C headers.

use crate::f2::storage::abi::granule::CStringInfoData;
use crate::f2::storage::build::stage_slice::CSliceStageDel;
use core::ffi::{c_char, c_int, c_void};

use sift_abi::{HostMemCtx, HostRel};

use crate::f2::storage::abi::base::{CColPromo, CDictEnc, CGranuleDesc};

/// Full C-ABI mirror of `SiftPartDesc` (`src/core/f2/manifest/manifest.h`, 312 bytes).
pub use crate::abi::sift_types::CSiftPartDesc;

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

pub use sift_pg_col::host::types::{CSiftF2PartPin, CSiftPart};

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
pub use crate::abi::sift_types::CSiftPartSpec;

pub use sift_pg_table::types::CSiftRowBuf;

pub use sift_pg_table::types::CSiftColRemap;

pub use sift_pg_table::types::CSiftPartitionEntry;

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

/// C-ABI mirror of `SiftDerivedListHdr` (`src/col/f2/lookup/deps.h`, 168 bytes).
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
    pub spill_file: *mut sift_abi::HostBufFile,
    pub owns_file: bool,
    pub _pad41: [u8; 3],
    pub next_fileno: c_int,
    pub next_offset: i64,
    pub mem_off: usize,
    pub nchunks: u32,
    pub chunk_idx: u32,
    pub chunk_hdrs: *mut c_void,
    pub streaming: bool,
    pub _pad81: [u8; 7],
    pub io_buf: *mut c_char,
    pub io_pos: u32,
    pub io_len: u32,
    pub io_cap: u32,
    pub _pad108: [u8; 4],
    pub comp_buf: *mut c_char,
    pub comp_cap: u32,
    pub _pad124: [u8; 4],
    pub comp_scratch: *mut CStringInfoData,
    pub raw_buf: *mut c_char,
    pub raw_cap: u32,
    pub _pad148: [u8; 4],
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
    pub dels: *const CSliceStageDel,
    pub all_frozen: bool,
    pub done: bool,
    pub _pad258: [u8; 6],
    pub key_hi: u64,
    pub key_lo: u64,
}
const _: () = assert!(core::mem::size_of::<CStageSliceCursor>() == 280);

pub use sift_pg_table::types::CSiftCompactCut;

/// C-ABI mirror of `SiftEpochSinkSlot` (`src/col/f2/compact/compact.h`, 104 bytes).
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

/// C-ABI mirror of `SiftEpochSink` (`src/col/f2/compact/compact.h`, 48 bytes).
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

pub use crate::f2::storage::compact::exec_core::pg_try::CSiftCompactIn;

/// C-ABI mirror of `SiftHybridOutGran` (`src/col/f2/compact/transform_log.h`, 344 bytes).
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

/// C-ABI mirror of `SiftHybClassItem` (`src/col/f2/compact/transform_log.h`, 120 bytes).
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

/// C-ABI mirror of `SiftHybridCtx` (`src/col/f2/compact/transform_log.h`, 13776 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftHybridCtx {
    pub rel: *mut HostRel,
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
    pub in_parts: *mut crate::f2::storage::compact::hybrid_emit::CSiftHybridIn,
    pub ngens: c_int,
    pub _pad1: u32,
    pub dp: crate::f2::storage::compact::hybrid_dict::CSiftHybridDictPlan,
    pub range_types: *const u32,
    pub pa_plan: crate::host::SiftPreaggPlan,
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
    pub out_cx: *mut HostMemCtx,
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

/// C-ABI mirror of `SiftCompactLineageSrc` (`src/col/f2/compact/compact.h`, 40 bytes).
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

/// C-ABI mirror of `SiftCompactLineageGran` (`src/col/f2/compact/compact.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCompactLineageGran {
    pub src_idx: u32,
    pub src_granule: u32,
    pub flags: u32,
    pub reserved: u32,
}

pub use sift_pg_table::types::CSiftColSchema;

pub use sift_pg_table::types::CSiftF2Rel;

pub use sift_pg_table::types::CSiftF2StoreOpts;

pub use sift_pg_table::types::CSiftF2HostOpsPrefix;

pub use sift_pg_table::types::CSiftF2Store;

pub use sift_pg_table::types::CSiftMarkRange;

pub use sift_pg_table::types::CSiftKeyPlan;

pub use sift_pg_table::types::CSiftL0Bounds;

pub use sift_pg_table::types::CSiftPartTailView;

const _: () = assert!(core::mem::size_of::<CSiftPartDesc>() == 312);
const _: () = assert!(core::mem::size_of::<CSiftColIn>() == 120);

const _: () = assert!(core::mem::size_of::<CSiftRows>() == 320);
const _: () = assert!(core::mem::size_of::<CSiftPartSpec>() == 176);

const _: () = assert!(core::mem::size_of::<CSiftManifestRead>() == 32);
const _: () = assert!(core::mem::size_of::<CSiftL0Flush>() == 56);
const _: () = assert!(core::mem::size_of::<CSiftDerivedListHdr>() == 168);
const _: () = assert!(core::mem::size_of::<CSiftPreaggSecHdr>() == 32);
const _: () = assert!(core::mem::size_of::<CStageColView>() == 80);
const _: () = assert!(core::mem::size_of::<CStageSliceCursor>() == 280);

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

pub use sift_pg_table::types::CColView;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftByteRange {
    pub off: u64,
    pub len: u32,
    pub dst_off: u32,
}
