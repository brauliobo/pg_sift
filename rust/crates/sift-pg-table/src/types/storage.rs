//! Types the table code shares with the storage layer of `sift-ffi`.

use core::ffi::c_int;
#[cfg(feature = "host-pg")]
use core::ffi::{c_char, c_void};
#[cfg(feature = "host-pg")]
use sift_abi::HostMemCtx;
#[cfg(feature = "host-pg")]
use sift_abi::ffi::CRelFileLocator;

#[cfg(feature = "host-pg")]
pub use sift_pg_base::pg::frame::pg_rs_call;

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftColDef` (`src/col/api/leaf.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CColDef {
    pub id: i16,
    pub parent: i16,
    pub kind: u8,
    pub store: u8,
    pub flags: u16,
    pub attno: i16,
    pub r#type: u8,
    pub _pad0: [u8; 5],
    pub path: *const c_char,
    pub scale: u8,
    pub lanes: u8,
    pub lane: u8,
    pub _pad1: [u8; 5],
    pub name: *const c_char,
}

#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CColPred;

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CColPred>() == 32);

#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CColValue;

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CColValue>() == 48);

#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CDvXmaxEntry;

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CDvXmaxEntry>() == 8);

#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CGranuleDesc;

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CGranuleDesc>() == 64);

#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CPartDesc;

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CPartDesc>() == 312);

#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CPartHeaderData;

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CPartHeaderData>() == 104);

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftPendDelRec` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPendDelRec {
    pub tid: u64,
    pub xmax: u32,
    pub cmax: u32,
}

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CPendDelRec>() == 16);

#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CRangeZone;

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CRangeZone>() == 48);

#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CSecDirEntry;

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSecDirEntry>() == 24);

#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CVariantExcSummary;

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CVariantExcSummary>() == 16);

pub const SIFT_F2_MAX_RANGES: usize = 16;

pub const SIFT_PD_CHAIN_ALL: c_int = 0;

#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CGranuleHeader;

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CGranuleHeader>() == 16);

#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CGranulePartDict;

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CGranulePartDict>() == 40);

#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CGranuleView;

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CGranuleView>() == 64);

#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CLoadDictFn;

#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CPartDicts;

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CPartDicts>() == 24);

#[cfg(feature = "host-pg")]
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

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftColRemap>() == 40);

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftColSchema` (`src/col/api/schema.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColSchema<Col = crate::types::CColDef> {
    pub ncols: c_int,
    pub ngroups: c_int,
    pub contain: bool,
    pub wide: bool,
    pub kinds: bool,
    pub connected: bool,
    pub coded: bool,
    pub scoped: bool,
    pub _pad0: [u8; 2],
    pub cols: *mut Col,
    pub child_off: *mut i16,
    pub children: *mut i16,
    pub hash: u32,
    pub _pad1: u32,
}

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftColSchema>() == 48);

#[cfg(feature = "host-pg")]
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

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftCompactCut>() == 40);

#[cfg(feature = "host-pg")]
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

#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CSiftF2PartPin;

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftF2PartPin>() == 720);

#[cfg(feature = "host-pg")]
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
    pub spec: sift_pg_base::abi::sift_types::CSiftPartSpec,
}

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftF2Rel>() == 312);

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftF2Store` (`src/col/f2/store/store.h`, 592 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2Store {
    pub relid: u32,
    pub locator: CRelFileLocator,
    pub host: *const crate::types::CSiftF2HostOpsPrefix,
    pub cx: *mut HostMemCtx,
    pub row_cx: *mut HostMemCtx,
    pub opts: crate::types::CSiftF2StoreOpts,
    pub schema: *mut crate::types::CSiftColSchema,
    pub shred: *mut c_void,
    pub paths: *mut c_void,
    pub path_first: *mut c_int,
    pub path_def: *mut crate::types::CColDef,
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
    pub spec: sift_pg_base::abi::sift_types::CSiftPartSpec,
    pub host_data: *mut c_void,
}

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftF2Store>() == 592);

#[cfg(feature = "host-pg")]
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

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftF2StoreOpts>() == 96);

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftKeyPlan` (`src/col/f2/key/plan.h`, 1368 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftKeyPlan {
    pub state: c_int,
    pub n: c_int,
    pub range: [crate::types::CSiftMarkRange; 16],
    pub extra: *mut crate::types::CSiftMarkRange,
    pub cap: c_int,
    pub _pad0: u32,
    pub lead: *mut c_void,
    pub prefix_cols: c_int,
    pub range_col: bool,
    pub _pad1: [u8; 3],
}

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftKeyPlan>() == 1368);

#[cfg(feature = "host-pg")]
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

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftL0Bounds>() == 120);

#[cfg(feature = "host-pg")]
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

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftMarkRange>() == 83);

#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CSiftPart;

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftPart>() == 264);

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftPartTailView>() == 264);

#[cfg(feature = "host-pg")]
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

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftPartitionEntry>() == 192);

#[cfg(feature = "host-pg")]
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

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftRowBuf>() == 272);

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftF2Loc` (`src/col/f2/gbuf/gbuf.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2Loc {
    pub entry: crate::types::CSiftPartitionEntry,
    pub gb: *mut c_void,
    pub row: u16,
    pub _pad0: [u8; 6],
    pub captured_version: u64,
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftColDeltaGranMap` (`src/core/f2/col_delta/col_delta.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaGranMap {
    pub granule_id: u32,
    pub npatches: u32,
    pub attnum_bloom: u64,
    pub delta_cut: u64,
    pub patches: *mut sift_pg_base::abi::sift_types::CSiftColDeltaPatch,
    pub under: *const CSiftColDeltaGranMap,
}

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftColDeltaGranMap>() == 40);
