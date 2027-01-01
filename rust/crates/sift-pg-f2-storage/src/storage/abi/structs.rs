/// Full C-ABI mirror of `SiftPartDesc` (`src/core/f2/meta.h`, 312 bytes).
pub use crate::abi::sift_types::CSiftPartDesc;
use crate::f2::storage::abi::base::{CColPromo, CDictEnc, CGranuleDesc};
use core::ffi::{c_char, c_int, c_void};
use sift_abi::{HostMemCtx, HostRel};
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
sift_pg_base::from_zeros!(CSiftColIn);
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
    pub sources: *const crate::storage::granule::part::write_abi::CGranuleSource,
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
sift_pg_base::from_zeros!(CSiftRows);
/// C-ABI mirror of `SiftPartSpec` (`src/col/f2/preagg/v2.h`, 176 bytes).
pub use crate::abi::sift_types::CSiftPartSpec;
pub use sift_pg_table::types::{CSiftColRemap, CSiftPartitionEntry};

pub use crate::f2::storage::l0::rowbuf::CRowBuf as CSiftRowBuf;
/// C-ABI mirror of `SiftManifestRead` (`src/core/f2/meta.h`, 32 bytes).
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
sift_pg_base::from_zeros!(CSiftManifestRead);
pub use crate::f2::storage::compact::runner::pg_try::CSiftCompactIn;
pub use sift_f2_wire::abi_structs_abi_types::{
    CSiftByteRange, CSiftCompactLineageGran, CSiftCompactLineageSrc, CSiftDerivedListHdr, CSiftPreaggSecHdr,
    CSiftTransformEvent, CSiftTransformState,
};
pub use sift_pg_table::types::CSiftCompactCut;
/// C-ABI mirror of `SiftHybridOutGran` (`src/col/f2/journal.h`, 344 bytes).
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
    pub spilled: bool,
    pub _pad0: [u8; 3],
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
    pub spill_off: u64,
}
sift_pg_base::from_zeros!(CSiftHybridOutGran);
/// State of one hybrid compaction.
#[derive(Debug)]
pub struct CSiftHybridCtx<'a> {
    pub rel: &'a HostRel,
    pub part_id: u64,
    pub spec: &'a CSiftPartSpec,
    pub cut: &'a CSiftCompactCut,
    pub split: bool,
    pub single_out: bool,
    pub bounds_hold: bool,
    pub hc: &'a mut crate::host::CXidHorizonCache,
    pub mem: &'a mut sift_pg_base::abi::engine::CMemTracker,
    pub slack: u64,
    pub km: sift_f2_wire::key_marks::SiftKeySpec,
    pub in_parts: Vec<crate::f2::storage::compact::hybrid::emit::HybridInput<'a>>,
    pub dp: crate::f2::storage::compact::hybrid::dict::HybridDicts,
    pub range_types: *const u32,
    pub pa_plan: crate::host::SiftPreaggPlan,
    pub has_preagg: bool,
    pub derived: Option<&'a crate::storage::lookup::route::CDerivedListBuildView>,
    pub derived_cubes: Option<&'a crate::storage::preagg::v2_wire::CPreaggPart>,
    pub has_tstride: bool,
    pub any_tid_hash: bool,
    pub fold: crate::storage::compact::CompactFold,
    pub fold_release: sift_pg_core::sys::root::extent::SiftExtVec,
    pub wide: sift_pg_core::sys::root::extent::SiftExtVec,
    pub out_cx: &'a HostMemCtx,
    pub has_draft: bool,
    pub corr_buf: crate::storage::compact::corr_row::CorrRows,
    pub spill_file: *mut sift_abi::HostBufFile,
    pub spill_pos: u64,
}
/// C-ABI mirror of `SiftTransformEventView` (`src/col/f2/journal.h`, 184 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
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
sift_pg_base::from_zeros!(CSiftTransformEventView);
pub use sift_pg_table::types::{
    CSiftColSchema, CSiftF2Rel, CSiftF2Store, CSiftF2StoreOpts, CSiftKeyPlan, CSiftMarkRange, CSiftPartTailView,
};
const _: () = assert!(core::mem::size_of::<CSiftPartDesc>() == 312);
const _: () = assert!(core::mem::size_of::<CSiftColIn>() == 120);
const _: () = assert!(core::mem::size_of::<CSiftRows>() == 320);
const _: () = assert!(core::mem::size_of::<CSiftPartSpec>() == 176);
const _: () = assert!(core::mem::size_of::<CSiftManifestRead>() == 32);
const _: () = assert!(core::mem::size_of::<CSiftCompactIn>() == 416);
const _: () = assert!(core::mem::size_of::<CSiftHybridOutGran>() == 352);
const _: () = assert!(core::mem::size_of::<CSiftTransformEventView>() == 184);
const _: () = assert!(core::mem::size_of::<CSiftColSchema>() == 48);
const _: () = assert!(core::mem::size_of::<CSiftF2Rel>() == 312);
const _: () = assert!(core::mem::size_of::<CSiftF2StoreOpts>() == 96);
const _: () = assert!(core::mem::size_of::<CSiftF2Store>() == 592);
const _: () = assert!(core::mem::size_of::<CSiftMarkRange>() == 83);
const _: () = assert!(core::mem::size_of::<CSiftKeyPlan>() == 1368);
const _: () = assert!(core::mem::size_of::<CSiftPartTailView>() == 264);
pub use sift_pg_table::types::CColView;
