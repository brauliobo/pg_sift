//! C-ABI scan/filter/views struct mirrors for Format 2.0 store scans.

use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};

use crate::f2_storage::lazy::SiftLazyFilter;
use crate::f2d_storage_ffi::abi::CColPred;
use crate::f2d_storage_ffi::abi_structs::{
    CSiftF2PartPin, CSiftF2Rel, CSiftF2Store, CSiftKeyPlan, CSiftPartDesc, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::prune_ffi::CF2TimeWin;
use crate::f2e_f2agg_ffi::pred::CColView;
use crate::r3_f2_gp_ffi::scan_ffi::types::{CSiftCfiltPred, CSiftF2Spans, CSiftPointCands};

use super::types::{CPlanSnapshot, CSiftCell, SIFT_DV_MASK_WORDS};

/// Mirror of `SiftF2ColMap` (72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2ColMap {
    pub _hdr: [u8; 16],
    pub phys_col: *mut i16,
    pub mode: *const c_int,
    pub old_scale: *mut u8,
    pub phys_kind: *mut u8,
    pub _pad1: [u8; 16],
    pub missing_cell: *mut CSiftCell,
}
const _: () = assert!(size_of::<CSiftF2ColMap>() == 72);
const _: () = assert!(offset_of!(CSiftF2ColMap, phys_col) == 16);
const _: () = assert!(offset_of!(CSiftF2ColMap, old_scale) == 32);
const _: () = assert!(offset_of!(CSiftF2ColMap, phys_kind) == 40);
const _: () = assert!(offset_of!(CSiftF2ColMap, missing_cell) == 64);

/// Mirror of `SiftStrCell` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStrCell {
    pub p: *const c_char,
    pub len: u32,
    pub _pad: u32,
}
const _: () = assert!(size_of::<CSiftStrCell>() == 16);

/// Mirror of `SiftChunkRef` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftChunkRef {
    pub off: u32,
    pub len: u32,
    pub _rest: [u8; 8],
}
const _: () = assert!(size_of::<CSiftChunkRef>() == 16);

/// Mirror of `SiftGranuleView` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGranuleView {
    pub _pad0: [u64; 2],
    pub hdr: *const u8,
    pub _rest: [u8; 40],
}
const _: () = assert!(size_of::<CSiftGranuleView>() == 64);
const _: () = assert!(offset_of!(CSiftGranuleView, hdr) == 16);

/// Mirror of `SiftF2GranuleBuf` (416 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2GranuleBuf {
    pub _pad0: [u8; 32],
    pub pin: *mut CSiftF2PartPin,
    pub _pad1: [u8; 32],
    pub granule_id: u32,
    pub nrows: u16,
    pub _pad2: [u8; 10],
    pub chunk_slices: *mut *mut c_void,
    pub _pad3: [u8; 4],
    pub prefix_len: u32,
    pub gran_base: u64,
    pub view: CSiftGranuleView,
    pub _gdesc_pad: [u8; 64],
    pub tids: *mut u64,
    pub vers: *mut sift_abi::ffi::CSiftRowVer,
    pub single_xmin: u32,
    pub single_cmin: u32,
    pub is_single_xact: bool,
    pub is_all_frozen: bool,
    pub maint_io: bool,
    pub _pad4a: u8,
    pub point_reads: u16,
    pub _pad4b: u16,
    pub col_decoded: *mut bool,
    pub col_i: *mut *mut i64,
    pub col_f: *mut *mut f64,
    pub col_s: *mut *mut CSiftStrCell,
    pub col_tag: *mut *mut u8,
    pub col_isnull: *mut *mut bool,
    pub patch: *mut c_void,
    pub patch_arg: *mut c_void,
    pub _pad5: [u8; 72],
    pub ext_holds: c_int,
    pub _pad6: [u8; 4],
}
const _: () = assert!(size_of::<CSiftF2GranuleBuf>() == 416);
const _: () = assert!(offset_of!(CSiftF2GranuleBuf, pin) == 32);
const _: () = assert!(offset_of!(CSiftF2GranuleBuf, granule_id) == 72);
const _: () = assert!(offset_of!(CSiftF2GranuleBuf, nrows) == 76);
const _: () = assert!(offset_of!(CSiftF2GranuleBuf, chunk_slices) == 88);
const _: () = assert!(offset_of!(CSiftF2GranuleBuf, prefix_len) == 100);
const _: () = assert!(offset_of!(CSiftF2GranuleBuf, gran_base) == 104);
const _: () = assert!(offset_of!(CSiftF2GranuleBuf, view) == 112);
const _: () = assert!(offset_of!(CSiftF2GranuleBuf, tids) == 240);
const _: () = assert!(offset_of!(CSiftF2GranuleBuf, vers) == 248);
const _: () = assert!(offset_of!(CSiftF2GranuleBuf, single_xmin) == 256);
const _: () = assert!(offset_of!(CSiftF2GranuleBuf, is_single_xact) == 264);
const _: () = assert!(offset_of!(CSiftF2GranuleBuf, is_all_frozen) == 265);
const _: () = assert!(offset_of!(CSiftF2GranuleBuf, col_decoded) == 272);
const _: () = assert!(offset_of!(CSiftF2GranuleBuf, col_isnull) == 312);
const _: () = assert!(offset_of!(CSiftF2GranuleBuf, patch) == 320);
const _: () = assert!(offset_of!(CSiftF2GranuleBuf, patch_arg) == 328);
const _: () = assert!(offset_of!(CSiftF2GranuleBuf, ext_holds) == 408);

/// Mirror of `SiftColDeltaGranMap` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaGranMap {
    pub _pad0: [u8; 8],
    pub attnum_bloom: u64,
    pub _pad1: [u8; 24],
}
const _: () = assert!(size_of::<CSiftColDeltaGranMap>() == 40);

/// Mirror of `SiftColDeltaPatch` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaPatch {
    pub _pad0: [u8; 4],
    pub flags: u8,
    pub tag: u8,
    pub vlen: u16,
    pub val_bits: u64,
}
const _: () = assert!(size_of::<CSiftColDeltaPatch>() == 16);

/// Mirror of `SiftF2GranCounts` (200 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2GranCounts {
    pub scanned: u64,
    pub pruned_zone: u64,
    pub pruned_bloom: u64,
    pub pruned_skip: u64,
    pub _pad0: [u8; 128],
    pub point_rows: u64,
    pub _pad1: [u8; 32],
}
const _: () = assert!(size_of::<CSiftF2GranCounts>() == 200);
const _: () = assert!(offset_of!(CSiftF2GranCounts, point_rows) == 160);

/// Mirror of `SiftF2Bound` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2Bound {
    pub active: bool,
    pub desc: bool,
    pub nulls_first: bool,
    pub _pad: [u8; 5],
    pub bound: i64,
}
const _: () = assert!(size_of::<CSiftF2Bound>() == 16);

/// Mirror of `SiftPartDict` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPartDict {
    pub col: u16,
    pub kind: u8,
    pub _pad0: u8,
    pub n: u32,
    pub off: *const u32,
    pub bytes: *const c_char,
    pub fsst: *mut c_void,
    pub zstd_ddict: *const c_void,
}
const _: () = assert!(size_of::<CSiftPartDict>() == 40);
const _: () = assert!(offset_of!(CSiftPartDict, n) == 4);

/// Mirror of `SiftGranuleDict` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGranuleDict {
    pub n: u32,
    pub _pad0: u32,
    pub off: *const u32,
    pub bytes: *const c_char,
    pub part: bool,
    pub _pad1: [u8; 15],
}
const _: () = assert!(size_of::<CSiftGranuleDict>() == 40);

/// Mirror of `SiftDictPredCache` (48 bytes).
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDictPredCache {
    pub _pad0: u32,
    pub n_matches: u32,
    pub n_maybe: u32,
    pub _pad1: [u8; 36],
}
const _: () = assert!(size_of::<CSiftDictPredCache>() == 48);

/// Mirror of `SiftDynStats` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftDynStats {
    pub nrows: u32,
    pub ngranules: u32,
    pub n_distinct_keys: u32,
    pub n_subcols: u32,
    pub raw_input_bytes: u64,
    pub subcol_bytes: u64,
    pub residual_bytes: u64,
    pub _pad1: [u64; 2],
}
const _: () = assert!(size_of::<CSiftDynStats>() == 56);
const _: () = assert!(offset_of!(CSiftDynStats, residual_bytes) == 32);

/// Mirror of `SiftDynZone` (80 bytes).
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDynZone {
    pub _pad0: [u8; 72],
    pub type_mask: u16,
    pub flags: u16,
    pub _pad1: [u8; 4],
}
const _: () = assert!(size_of::<CSiftDynZone>() == 80);

/// Mirror of `SiftDynPred` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDynPred {
    pub attno: i16,
    pub _pad0: [u8; 6],
    pub key: *const c_char,
    pub klen: u32,
    pub kind: c_int,
    pub lo: i64,
    pub hi: i64,
    pub str: *const c_char,
    pub slen: u32,
    pub guarded_num: bool,
    pub unambig_str: bool,
    pub _pad1: [u8; 2],
}
const _: () = assert!(size_of::<CSiftDynPred>() == 56);

/// Mirror of `SiftTidBridge` (240 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTidBridge {
    pub _pad0: [u8; 96],
    pub scores: *const f32,
    pub _pad1: [u8; 136],
}
const _: () = assert!(size_of::<CSiftTidBridge>() == 240);

/// Mirror of `SiftTblVis` (584 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTblVis {
    pub rel: *mut c_void,
    pub snap: *mut c_void,
    pub xc: crate::r3_core_ffi::xid_cache::CXidCache,
    pub snap_xmin: u64,
    pub serializable: bool,
    pub _pad2a: [u8; 7],
    pub pd_epoch: u64,
    pub pd_cid: u32,
    pub _pad2b: u32,
}
const _: () = assert!(size_of::<CSiftTblVis>() == 584);
const _: () = assert!(offset_of!(CSiftTblVis, rel) == 0);
const _: () = assert!(offset_of!(CSiftTblVis, snap) == 8);
const _: () = assert!(offset_of!(CSiftTblVis, xc) == 16);
const _: () = assert!(offset_of!(CSiftTblVis, snap_xmin) == 552);
const _: () = assert!(offset_of!(CSiftTblVis, serializable) == 560);
const _: () = assert!(offset_of!(CSiftTblVis, pd_epoch) == 568);
const _: () = assert!(offset_of!(CSiftTblVis, pd_cid) == 576);

/// Mirror of `dlist_node` / `dlist_head` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDlistNode {
    pub prev: *mut CDlistNode,
    pub next: *mut CDlistNode,
}
const _: () = assert!(size_of::<CDlistNode>() == 16);

/// Mirror of `MemoryContextCallback` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMemCtxCallback {
    pub func: Option<unsafe extern "C" fn(*mut c_void)>,
    pub arg: *mut c_void,
    pub next: *mut CMemCtxCallback,
}
const _: () = assert!(size_of::<CMemCtxCallback>() == 24);

/// Mirror of `RowVis` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CRowVis {
    pub granule: Option<unsafe extern "C" fn(*mut CSiftStorePart)>,
    pub row: Option<unsafe extern "C" fn(*mut CSiftStorePart, u16) -> bool>,
}

/// Mirror of `SiftStoreScanOpts` (280 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStoreScanOpts {
    pub rel: *mut c_void,
    pub store: *mut CSiftF2Store,
    pub snap: *mut c_void,
    pub scan: *mut c_void,
    pub preds: *const CColPred,
    pub npreds: c_int,
    pub _pad0: u32,
    pub leaves: *const c_int,
    pub nan_leaves: *const bool,
    pub nleaves: c_int,
    pub _pad1: u32,
    pub skip_gens: *const u64,
    pub nskip_gens: c_int,
    pub _pad2: u32,
    pub row_mask: *const c_void,
    pub bridge: *const CSiftTidBridge,
    pub router: *const c_void,
    pub bridge_seen: *mut u64,
    pub bridge_skipped: *mut u64,
    pub tid_range: bool,
    pub _pad3: [u8; 7],
    pub tid_lo: u64,
    pub tid_hi: u64,
    pub plan: *const CPlanSnapshot,
    pub tids_unneeded: bool,
    pub deferred_leaves: bool,
    pub emit_maybe: bool,
    pub ext_recheck: bool,
    pub _pad4: [u8; 4],
    pub pinwin: *mut c_void,
    pub pinwin_done: *mut c_void,
    pub gran_sink: *mut c_void,
    pub gran_flush: *mut c_void,
    pub gran_arg: *mut c_void,
    pub zones: *const u8,
    pub nzones: c_int,
    pub _pad5: u32,
    pub dyn_preds: *const CSiftDynPred,
    pub ndyn_preds: c_int,
    pub _pad6: u32,
    pub grans: *mut CSiftF2GranCounts,
    pub bound: *const CSiftF2Bound,
    pub bound_leaf: c_int,
    pub _pad7: u32,
    pub dict_leaves: *const bool,
    pub part_dict_sink: *mut c_void,
}
const _: () = assert!(size_of::<CSiftStoreScanOpts>() == 280);
const _: () = assert!(offset_of!(CSiftStoreScanOpts, part_dict_sink) == 272);

/// Mirror of `SiftStoreScan` (4528 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStoreScan {
    pub o: *const CSiftStoreScanOpts,
    pub store: *mut CSiftF2Store,
    pub vis: *const CRowVis,
    pub cx: *mut c_void,
    pub live: CDlistNode,
    pub cb: CMemCtxCallback,
    pub f: CSiftF2Rel,
    pub ks: [u8; 1816],
    pub plan: CSiftKeyPlan,
    pub tw: CF2TimeWin,
    pub tvis: CSiftTblVis,
    pub delta: *mut c_void,
    pub staged_px: *const c_void,
    pub morsel: *mut CMorselPart,
    pub want: *mut bool,
    pub out_want: *mut bool,
    pub pred_want: *mut bool,
    pub psets: *mut c_void,
    pub cf: *mut CSiftCfiltPred,
    pub cf_ok: *mut bool,
    pub lf: SiftLazyFilter,
    pub check_cols: *mut c_int,
    pub ncheck: c_int,
    pub possible: bool,
    pub _pad0: [u8; 3],
    pub sink: *mut c_void,
    pub sink_arg: *mut c_void,
    pub replaying: bool,
    pub _pad1: [u8; 7],
    pub offer_decided: *mut bool,
    pub offer_zones: *mut *const c_void,
    pub offer_exceptions: *mut bool,
    pub view: *const CPlanSnapshot,
    pub next: c_int,
    pub _pad2: u32,
    pub run: *mut c_void,
    pub pxs: *mut c_void,
}
const _: () = assert!(size_of::<CSiftStoreScan>() == 4528);
const _: () = assert!(offset_of!(CSiftStoreScan, lf) == 4264);
const _: () = assert!(offset_of!(CSiftStoreScan, view) == 4496);
const _: () = assert!(offset_of!(CSiftStoreScan, pxs) == 4520);

/// Mirror of `SiftPartRead` (3632 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPartRead {
    pub row_mask: *const u64,
    pub gcx: *mut c_void,
    pub spans: CSiftF2Spans,
    pub nspans: c_int,
    pub span: c_int,
    pub g: u32,
    pub pf_span: c_int,
    pub pf_g: u32,
    pub pf_win: u32,
    pub pf_checked_g: [u32; 32],
    pub pf_checked_ans: [bool; 32],
    pub pf_nchecked: u8,
    pub pf_check_cur: u8,
    pub _pad0: [u8; 6],
    pub phys: *const i16,
    pub phys_want: *const bool,
    pub phys_pred_want: *const bool,
    pub all_phys_want: bool,
    pub has_out_only: bool,
    pub _pad1: [u8; 6],
    pub phys_preds: *mut CColPred,
    pub cf: *mut CSiftCfiltPred,
    pub cf_ok: *mut bool,
    pub leaves: *mut sift_f2_part::store_filter::SiftPruneLeaf,
    pub skip: *mut c_void,
    pub sq: *mut *mut c_void,
    pub cands: CSiftPointCands,
    pub has_cands: bool,
    pub part_pruned: bool,
    pub _pad2: [u8; 6],
    pub decided: *mut bool,
    pub exceptions: *mut bool,
    pub gb: *mut CSiftF2GranuleBuf,
    pub tids: *const u64,
    pub active: *mut c_int,
    pub nactive: c_int,
    pub _pad3: u32,
    pub views: *mut CColView,
    pub pend_hit: bool,
    pub any_dead: bool,
    pub _pad4: [u8; 6],
    pub dead: [u64; SIFT_DV_MASK_WORDS],
    pub live: [u64; SIFT_DV_MASK_WORDS],
    pub maybe: [u64; SIFT_DV_MASK_WORDS],
    pub order: *mut u32,
    pub norder: u32,
    pub next: u32,
}
const _: () = assert!(size_of::<CSiftPartRead>() == 3632);
const _: () = assert!(offset_of!(CSiftPartRead, cands) == 424);
const _: () = assert!(offset_of!(CSiftPartRead, dead) == 544);
const _: () = assert!(offset_of!(CSiftPartRead, order) == 3616);

/// Mirror of `SiftStorePart` (128 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStorePart {
    pub s: *mut CSiftStoreScan,
    pub node: CDlistNode,
    pub e: *const CSiftPartitionEntry,
    pub d: *const CSiftPartDesc,
    pub px: *const c_void,
    pub pin: *mut CSiftF2PartPin,
    pub pin_slot: [u8; 32],
    pub remote_pf: *mut c_void,
    pub cx: *mut c_void,
    pub r: *mut CSiftPartRead,
    pub started: bool,
    pub has_col_delta: bool,
    pub _pad0: [u8; 6],
    pub rank: i64,
}
const _: () = assert!(size_of::<CSiftStorePart>() == 128);
const _: () = assert!(offset_of!(CSiftStorePart, rank) == 120);

/// Mirror of `SiftParPartRef` (456 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParPartRef {
    pub _pad0: [u8; 16],
    pub desc: CSiftPartDesc,
    pub part_id: u64,
    pub _pad1: [u8; 8],
    pub manifest_ver: u64,
    pub _pad2: [u8; 40],
    pub g_base: u32,
    pub _pad3: [u8; 12],
    pub pd_head: u32,
    pub _pad4: [u8; 40],
    pub cd_view_off: u32,
}
const _: () = assert!(size_of::<CSiftParPartRef>() == 456);
const _: () = assert!(offset_of!(CSiftParPartRef, desc) == 16);
const _: () = assert!(offset_of!(CSiftParPartRef, part_id) == 328);
const _: () = assert!(offset_of!(CSiftParPartRef, manifest_ver) == 344);
const _: () = assert!(offset_of!(CSiftParPartRef, g_base) == 392);
const _: () = assert!(offset_of!(CSiftParPartRef, pd_head) == 408);
const _: () = assert!(offset_of!(CSiftParPartRef, cd_view_off) == 452);

/// Internal state of a parallel morsel participant (`MorselPart`).
#[repr(C)]
#[derive(Debug)]
pub struct CMorselPart {
    pub part: *mut CSiftStorePart,
    pub view: *const u64,
    pub cdview_read: *mut c_void,
    pub cdview_arg: *mut c_void,
    pub cdview_buf: *mut c_void,
    pub e: CSiftPartitionEntry,
    pub d: CSiftPartDesc,
    pub px: *mut c_void,
    pub have_px: bool,
}
