use crate::types::{
    CColPred, CGranuleView, CSiftF2PartPin, CSiftF2Store, CSiftPartTailView, CSiftPartitionEntry,
    CSiftTidBridge, CXidCache, SIFT_F2_MAX_RANGES,
};
use core::ffi::{c_char, c_int, c_void};
use sift_abi::ffi::CSiftRowVer;
use sift_pg_base::zero::FromZeros;
pub use sift_pg_col::host::types::CGranuleWideVisitFn;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDefaultVal {
    pub attnum: i16,
    pub kind: u8,
    pub isnull: bool,
    pub _pad0: u32,
    pub i: i64,
    pub f: f64,
    pub s: *const u8,
    pub slen: u32,
    pub _pad1: u32,
}
sift_pg_base::from_zeros!(CDefaultVal);
const _: () = assert!(core::mem::size_of::<crate::types::CDefaultVal>() == 40);
#[repr(C)]
#[derive(Debug)]
pub struct CSchemaDefaults {
    pub n: c_int,
    pub cap: c_int,
    pub e: *mut crate::types::CDefaultVal,
    pub ndropped: c_int,
    pub dropcap: c_int,
    pub dropped: *mut i16,
    pub values_bytes: u64,
    pub stamp: u32,
    pub _pad: u32,
}
sift_pg_base::from_zeros!(CSchemaDefaults);
const _: () = assert!(core::mem::size_of::<crate::types::CSchemaDefaults>() == 48);
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CCompactCut {
    pub slot: c_int,
    pub _pad0: c_int,
    pub at: i64,
    pub tier: bool,
    pub _pad1: [u8; 3],
    pub epoch_kind: i32,
    pub epoch_mult: i32,
    pub _pad2: c_int,
    pub time_unit: i64,
}
const _: () = assert!(core::mem::size_of::<crate::types::CCompactCut>() == 40);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF2KeyRange {
    pub lo: [u8; sift_abi::format::SIFT_BOUND_BYTES],
    pub hi: [u8; sift_abi::format::SIFT_BOUND_BYTES],
    pub has_lo: bool,
    pub has_hi: bool,
    pub null_only: bool,
    pub _pad: [u8; 5],
    pub ilo: i64,
    pub ihi: i64,
}
sift_pg_base::from_zeros!(CF2KeyRange);
impl Default for crate::types::CF2KeyRange {
    fn default() -> Self {
        Self {
            lo: [0; sift_abi::format::SIFT_BOUND_BYTES],
            hi: [0; sift_abi::format::SIFT_BOUND_BYTES],
            has_lo: false,
            has_hi: false,
            null_only: false,
            _pad: [0; 5],
            ilo: 0,
            ihi: 0,
        }
    }
}
const _: () = assert!(core::mem::size_of::<crate::types::CF2KeyRange>() == 104);
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CF2KeySet {
    pub n: c_int,
    pub _pad0: c_int,
    pub range: [crate::types::CF2KeyRange; SIFT_F2_MAX_RANGES],
    pub extra: crate::types::CKeySetExtra,
    pub n_in_vals: u32,
    pub flags: u32,
    pub hull: crate::types::CF2KeyRange,
    pub bound_plan: *const c_void,
    pub nbound_keys: u8,
    pub bound_flags: [u8; 3],
    pub _pad1: u32,
    pub trusted_gen: u64,
}
sift_pg_base::from_zeros!(CF2KeySet);
impl core::fmt::Debug for crate::types::CF2KeySet {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("CF2KeySet")
            .field("n", &self.n)
            .field("n_in_vals", &self.n_in_vals)
            .field("trusted_gen", &self.trusted_gen)
            .finish()
    }
}
const _: () = assert!(core::mem::size_of::<crate::types::CF2KeySet>() == 1816);
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CF2TimeWin {
    pub ruse: [bool; sift_pg_base::abi::consts_shared::SIFT_MANIFEST_TIME_COLS],
    pub _pad: [u8; 6],
    pub lo: [i64; sift_pg_base::abi::consts_shared::SIFT_MANIFEST_TIME_COLS],
    pub hi: [i64; sift_pg_base::abi::consts_shared::SIFT_MANIFEST_TIME_COLS],
}
sift_pg_base::from_zeros!(CF2TimeWin);
const _: () = assert!(core::mem::size_of::<crate::types::CF2TimeWin>() == 40);
#[repr(C)]
#[derive(Copy, Clone)]
pub union CKeySetExtra {
    pub overflow: *mut crate::types::CF2KeyRange,
    pub in_vals: *mut i64,
}
impl core::fmt::Debug for crate::types::CKeySetExtra {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("CKeySetExtra(..)")
    }
}
pub type CTidHashMatchFn = unsafe extern "C" fn(arg: *mut c_void, granule: u32, row: u16);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPendDelIndex {
    pub tid_min: u64,
    pub tid_max: u64,
    pub blk_bloom: u64,
    pub n: u32,
    pub mask: u32,
    pub htab: *const u64,
    pub lookup: Option<unsafe extern "C" fn(*mut c_void, u64) -> bool>,
    pub arg: *mut c_void,
    pub parent: *const CSiftPendDelIndex,
}
const _: () = assert!(core::mem::size_of::<crate::types::CSiftPendDelIndex>() == 64);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPlanSnapshot {
    pub _pad0: [u8; 16],
    pub manifest_version: u64,
    pub _pad1: [u8; 8],
    pub total_rows: u64,
    pub total_dead: u64,
    pub total_bytes: u64,
    pub _pad2: [u8; 28],
    pub npartitions: c_int,
    pub partitions: *const CSiftPartitionEntry,
    pub partlists: *const crate::types::CStorePlanPartList,
    pub tails: *const CSiftPartTailView,
    pub _pad3: [u8; 400],
    pub slabs_in_memory: bool,
    pub _pad4: [u8; 95],
}
sift_pg_base::from_zeros!(CPlanSnapshot);
const _: () = assert!(core::mem::size_of::<crate::types::CPlanSnapshot>() == 608);
const _: () = assert!(core::mem::offset_of!(crate::types::CPlanSnapshot, manifest_version) == 16);
const _: () = assert!(core::mem::offset_of!(crate::types::CPlanSnapshot, total_rows) == 32);
const _: () = assert!(core::mem::offset_of!(crate::types::CPlanSnapshot, total_dead) == 40);
const _: () = assert!(core::mem::offset_of!(crate::types::CPlanSnapshot, total_bytes) == 48);
const _: () = assert!(core::mem::offset_of!(crate::types::CPlanSnapshot, npartitions) == 84);
const _: () = assert!(core::mem::offset_of!(crate::types::CPlanSnapshot, partitions) == 88);
const _: () = assert!(core::mem::offset_of!(crate::types::CPlanSnapshot, partlists) == 96);
const _: () = assert!(core::mem::offset_of!(crate::types::CPlanSnapshot, tails) == 104);
const _: () = assert!(core::mem::offset_of!(crate::types::CPlanSnapshot, slabs_in_memory) == 512);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStorePlanPartList {
    pub part_id: u64,
    pub _pad0: [u8; 8],
    pub nparts: c_int,
    pub _pad1: u32,
    pub parts: *const sift_pg_base::abi::sift_types::CSiftPartDesc,
}
const _: () = assert!(core::mem::size_of::<crate::types::CStorePlanPartList>() == 32);
const _: () = assert!(core::mem::offset_of!(crate::types::CStorePlanPartList, nparts) == 16);
const _: () = assert!(core::mem::offset_of!(crate::types::CStorePlanPartList, parts) == 24);
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDictPredCache {
    pub _pad0: u32,
    pub n_matches: u32,
    pub n_maybe: u32,
    pub _pad1: [u8; 36],
}
const _: () = assert!(core::mem::size_of::<crate::types::CSiftDictPredCache>() == 48);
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
const _: () = assert!(core::mem::size_of::<crate::types::CSiftDynPred>() == 56);
pub use sift_pg_base::abi::shared_types::CSiftF2Bound;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftF2GranCounts {
    pub scanned: u64,
    pub pruned_zone: u64,
    pub pruned_bloom: u64,
    pub pruned_skip: u64,
    pub pruned_dict: u64,
    pub pruned_search: u64,
    pub pruned_tid: u64,
    pub pruned_router: u64,
    pub l0_slabs_read: u64,
    pub bytes_compressed: u64,
    pub bytes_decoded: u64,
    pub cache_hits: [u64; 4],
    pub cache_misses: [u64; 4],
    pub bridge_rows: u64,
    pub point_rows: u64,
    pub aio_batches: u64,
    pub aio_blocks: u64,
    pub dirty_rows: u64,
    pub sparse_decodes: u64,
}
const _: () = assert!(core::mem::size_of::<crate::types::CSiftF2GranCounts>() == 200);
const _: () = {
    assert!(core::mem::offset_of!(CSiftF2GranCounts, pruned_tid) == 48);
    assert!(core::mem::offset_of!(CSiftF2GranCounts, point_rows) == 160);
    assert!(core::mem::offset_of!(CSiftF2GranCounts, aio_batches) == 168);
    assert!(core::mem::offset_of!(CSiftF2GranCounts, aio_blocks) == 176);
};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2GranuleBuf {
    pub cache_hold: *mut u8,
    pub refcnt: u32,
    pub _pad0a: u32,
    pub cx: *mut sift_abi::HostMemCtx,
    pub store: *const CSiftF2Store,
    pub pin: *mut CSiftF2PartPin,
    pub _pad1: [u8; 32],
    pub granule_id: u32,
    pub nrows: u16,
    pub ncols: u16,
    pub rec: *mut c_char,
    pub chunk_slices: *mut *mut c_void,
    pub nchunks: u32,
    pub prefix_len: u32,
    pub gran_base: u64,
    pub view: CGranuleView,
    pub _gdesc_pad: [u8; 64],
    pub tids: *mut u64,
    pub vers: *mut CSiftRowVer,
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
    pub col_s: *mut *mut sift_pg_base::abi::sift_types::CSiftStrCell,
    pub col_tag: *mut *mut u8,
    pub col_isnull: *mut *mut bool,
    pub patch: *mut c_void,
    pub patch_arg: *mut c_void,
    pub lazy: *mut u8,
    pub tids_sorted: bool,
    pub _pad5a: [u8; 7],
    pub tid_ht: *mut u16,
    pub tid_ht_mask: u32,
    pub cached: bool,
    pub _pad5b: [u8; 3],
    pub cache_entry: *mut u8,
    pub on_idle: *const u8,
    pub xact_node: [*mut u8; 2],
    pub subid: u32,
    pub on_xact_list: bool,
    pub _pad5c: [u8; 3],
    pub ext_holds: c_int,
    pub _pad6: [u8; 4],
}
const _: () = assert!(core::mem::size_of::<crate::types::CSiftF2GranuleBuf>() == 416);
const _: () = assert!(core::mem::offset_of!(crate::types::CSiftF2GranuleBuf, refcnt) == 8);
const _: () = assert!(core::mem::offset_of!(crate::types::CSiftF2GranuleBuf, cx) == 16);
const _: () = assert!(core::mem::offset_of!(crate::types::CSiftF2GranuleBuf, store) == 24);
const _: () = assert!(core::mem::offset_of!(crate::types::CSiftF2GranuleBuf, pin) == 32);
const _: () = assert!(core::mem::offset_of!(crate::types::CSiftF2GranuleBuf, granule_id) == 72);
const _: () = assert!(core::mem::offset_of!(crate::types::CSiftF2GranuleBuf, nrows) == 76);
const _: () = assert!(core::mem::offset_of!(crate::types::CSiftF2GranuleBuf, ncols) == 78);
const _: () = assert!(core::mem::offset_of!(crate::types::CSiftF2GranuleBuf, chunk_slices) == 88);
const _: () = assert!(core::mem::offset_of!(crate::types::CSiftF2GranuleBuf, prefix_len) == 100);
const _: () = assert!(core::mem::offset_of!(crate::types::CSiftF2GranuleBuf, gran_base) == 104);
const _: () = assert!(core::mem::offset_of!(crate::types::CSiftF2GranuleBuf, view) == 112);
const _: () = assert!(core::mem::offset_of!(crate::types::CSiftF2GranuleBuf, tids) == 240);
const _: () = assert!(core::mem::offset_of!(crate::types::CSiftF2GranuleBuf, vers) == 248);
const _: () = assert!(core::mem::offset_of!(crate::types::CSiftF2GranuleBuf, single_xmin) == 256);
const _: () =
    assert!(core::mem::offset_of!(crate::types::CSiftF2GranuleBuf, is_single_xact) == 264);
const _: () = assert!(core::mem::offset_of!(crate::types::CSiftF2GranuleBuf, is_all_frozen) == 265);
const _: () = assert!(core::mem::offset_of!(crate::types::CSiftF2GranuleBuf, col_decoded) == 272);
const _: () = assert!(core::mem::offset_of!(crate::types::CSiftF2GranuleBuf, col_isnull) == 312);
const _: () = assert!(core::mem::offset_of!(crate::types::CSiftF2GranuleBuf, patch) == 320);
const _: () = assert!(core::mem::offset_of!(crate::types::CSiftF2GranuleBuf, patch_arg) == 328);
const _: () = assert!(core::mem::offset_of!(crate::types::CSiftF2GranuleBuf, lazy) == 336);
const _: () = assert!(core::mem::offset_of!(crate::types::CSiftF2GranuleBuf, tids_sorted) == 344);
const _: () = assert!(core::mem::offset_of!(crate::types::CSiftF2GranuleBuf, cached) == 364);
const _: () = assert!(core::mem::offset_of!(crate::types::CSiftF2GranuleBuf, cache_entry) == 368);
const _: () = assert!(core::mem::offset_of!(crate::types::CSiftF2GranuleBuf, on_idle) == 376);
const _: () = assert!(core::mem::offset_of!(crate::types::CSiftF2GranuleBuf, ext_holds) == 408);

/// Tail fields of `SiftTxnStage` (`postgres/include/col/f2/f2.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTxnStageHostFields {
    pub _pad0: [u8; 544],
    pub host_stage: *mut u8,
    pub host_event: *mut u8,
    pub host_holds_in: *const u8,
    pub bulk_rows: u32,
    pub _pad1: u32,
    pub bulk_budget: u64,
    pub host_pending: u32,
    pub _pad2: u32,
    pub host_mem: u64,
    pub row_source: c_int,
    pub sub_max: u32,
}
const _: () = {
    assert!(core::mem::size_of::<CSiftTxnStageHostFields>() == 608);
    assert!(core::mem::offset_of!(CSiftTxnStageHostFields, host_stage) == 544);
    assert!(core::mem::offset_of!(CSiftTxnStageHostFields, host_event) == 552);
    assert!(core::mem::offset_of!(CSiftTxnStageHostFields, host_holds_in) == 560);
    assert!(core::mem::offset_of!(CSiftTxnStageHostFields, bulk_rows) == 568);
    assert!(core::mem::offset_of!(CSiftTxnStageHostFields, bulk_budget) == 576);
    assert!(core::mem::offset_of!(CSiftTxnStageHostFields, host_pending) == 584);
    assert!(core::mem::offset_of!(CSiftTxnStageHostFields, host_mem) == 592);
};
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftStoreScanOpts {
    pub rel: *mut sift_abi::HostRel,
    pub store: *mut CSiftF2Store,
    pub snap: *mut sift_abi::HostSnap,
    pub scan: *mut sift_abi::HostIndexScan,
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
    pub plan: *const crate::types::CPlanSnapshot,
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
    pub dyn_preds: *const crate::types::CSiftDynPred,
    pub ndyn_preds: c_int,
    pub _pad6: u32,
    pub grans: *mut crate::types::CSiftF2GranCounts,
    pub bound: *const crate::types::CSiftF2Bound,
    pub bound_leaf: c_int,
    pub _pad7: u32,
    pub dict_leaves: *const bool,
    pub part_dict_sink: *mut c_void,
}
sift_pg_base::from_zeros!(CSiftStoreScanOpts);
const _: () = assert!(core::mem::size_of::<crate::types::CSiftStoreScanOpts>() == 280);
const _: () =
    assert!(core::mem::offset_of!(crate::types::CSiftStoreScanOpts, part_dict_sink) == 272);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTblVis {
    pub rel: *mut sift_abi::HostRel,
    pub snap: *mut sift_abi::HostSnap,
    pub xc: CXidCache,
    pub snap_xmin: u64,
    pub serializable: bool,
    pub _pad2a: [u8; 7],
    pub pd_epoch: u64,
    pub pd_cid: u32,
    pub _pad2b: u32,
}
sift_pg_base::from_zeros!(CSiftTblVis);
const _: () = assert!(core::mem::size_of::<crate::types::CSiftTblVis>() == 584);
const _: () = assert!(core::mem::offset_of!(crate::types::CSiftTblVis, rel) == 0);
const _: () = assert!(core::mem::offset_of!(crate::types::CSiftTblVis, snap) == 8);
const _: () = assert!(core::mem::offset_of!(crate::types::CSiftTblVis, xc) == 16);
const _: () = assert!(core::mem::offset_of!(crate::types::CSiftTblVis, snap_xmin) == 552);
const _: () = assert!(core::mem::offset_of!(crate::types::CSiftTblVis, serializable) == 560);
const _: () = assert!(core::mem::offset_of!(crate::types::CSiftTblVis, pd_epoch) == 568);
const _: () = assert!(core::mem::offset_of!(crate::types::CSiftTblVis, pd_cid) == 576);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTtlPolicy {
    pub col: *mut c_char,
    pub retention_us: i64,
}
sift_pg_base::from_zeros!(CSiftTtlPolicy);
impl Default for crate::types::CSiftTtlPolicy {
    fn default() -> Self {
        FromZeros::new_zeroed()
    }
}
