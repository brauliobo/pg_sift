//! C-ABI scan/filter/views struct mirrors for Format 2.0 store scans.

use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};

use crate::f2::storage::abi::base::CColPred;
use crate::f2::storage::abi::structs::{
    CColView, CSiftF2PartPin, CSiftF2Rel, CSiftF2Store, CSiftKeyPlan, CSiftPartDesc,
    CSiftPartitionEntry,
};
use crate::f2::storage::build::scan::types::{CSiftCfiltPred, CSiftF2Spans, CSiftPointCands};
use crate::f2::storage::meta::lazy::SiftLazyFilter;
use crate::f2::storage::part::prune::CF2TimeWin;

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
pub use crate::abi::sift_types::CSiftStrCell;
const _: () = assert!(size_of::<CSiftStrCell>() == 16);

pub use crate::f2::storage::abi::{CSiftChunkRef, CSiftDynStats, CSiftDynZone};

/// Mirror of `SiftGranuleView` (64 bytes).
pub use crate::f2::storage::abi::granule::CGranuleView as CSiftGranuleView;
const _: () = assert!(size_of::<CSiftGranuleView>() == 64);
const _: () = assert!(offset_of!(CSiftGranuleView, hdr) == 16);

pub use sift_pg_table::types::CSiftF2GranuleBuf;

/// Mirror of `SiftColDeltaGranMap` (40 bytes).
pub use crate::f2::storage::col_delta::delta_reader::CSiftColDeltaGranMap;
const _: () = assert!(size_of::<CSiftColDeltaGranMap>() == 40);

/// Mirror of `SiftColDeltaPatch` (16 bytes).
pub use crate::abi::sift_types::CSiftColDeltaPatch;
const _: () = assert!(size_of::<CSiftColDeltaPatch>() == 16);

/// Mirror of `SiftPartDict` (40 bytes).
pub use crate::f2::storage::abi::base::CPartDict as CSiftPartDict;
const _: () = assert!(size_of::<CSiftPartDict>() == 40);
const _: () = assert!(offset_of!(CSiftPartDict, n) == 4);

/// Mirror of `SiftGranuleDict` (40 bytes).
pub use crate::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;
const _: () = assert!(size_of::<CSiftGranuleDict>() == 40);

pub use sift_pg_table::types::CSiftDictPredCache;

pub use sift_pg_table::types::CSiftDynPred;

/// Mirror of `SiftTidBridge` (240 bytes).
pub use crate::bm25::eval_abi::CSiftTidBridge;
const _: () = assert!(size_of::<CSiftTidBridge>() == 240);

pub use sift_pg_table::types::CSiftTblVis;

/// Mirror of `dlist_node` / `dlist_head` (16 bytes).
pub use crate::abi::sift_types::CDlistNode;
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

pub use sift_pg_table::types::CSiftStoreScanOpts;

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

pub use crate::f2::storage::root::scan::par_host::CSiftParPartRef;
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
