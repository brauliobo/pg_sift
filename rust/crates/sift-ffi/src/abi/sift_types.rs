//! Canonical Sift C-ABI `#[repr(C)]` struct mirrors verified by `scripts/check/rust-abi.py`.

use core::ffi::{c_char, c_int, c_void};
use core::sync::atomic::AtomicU64;

use super::consts::SIFT_MAINT_MAX_WORKERS;

/// C-ABI mirror of `SiftGranuleDict` (`src/core/scan_types.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftGranuleDict {
    pub n: u32,
    pub off: *const u32,
    pub bytes: *const c_char,
    pub part: bool,
    pub gcx_gen: u64,
}

/// C-ABI mirror of `SiftKeyDict` (`src/agg/group/fast.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftKeyDict {
    pub d: SiftGranuleDict,
    pub r#gen: u64,
}

/// C-ABI mirror of `SiftChunkRef` (`src/col/granule/granule.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftChunkRef {
    pub off: u32,
    pub len: u32,
    pub enc: u16,
    pub flags: u16,
    pub nnonnull: u32,
}

/// C-ABI mirror of `SiftPlanPartList` (`src/col/f2/cache.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPlanPartList {
    pub part_id: u64,
    pub manifest_gen: u64,
    pub nparts: c_int,
    pub parts: *mut c_void,
}

/// C-ABI mirror of `SiftColDeltaPatch` (`src/core/f2/col_delta/col_delta.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaPatch {
    pub row_ordinal: u16,
    pub attnum: i16,
    pub flags: u8,
    pub tag: u8,
    pub vlen: u16,
    pub val_bits: u64,
}

/// C-ABI mirror of `SiftCatalog` (`src/core/catalog.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftCatalog {
    pub am: u32,
    pub col_am: u32,
    pub proj_am: u32,
    pub preagg_am: u32,
    pub scope_am: u32,
    pub tbl_am: u32,
    pub match_op: u32,
    pub match_func: u32,
    pub match_idx_func: u32,
    pub score_func: u32,
    pub max_score_func: u32,
    pub json_build_object_func: u32,
}

/// C-ABI mirror of `SiftMaintOptions` (`src/core/maint/options.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftMaintOptions {
    pub vl_len: i32,
    pub enabled: bool,
    pub delay: c_int,
    pub wal_rate: c_int,
}

/// C-ABI mirror of `SiftColDef` (`src/col/api/leaf.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColDef {
    pub id: i16,
    pub parent: i16,
    pub kind: u8,
    pub store: u8,
    pub flags: u16,
    pub attno: i16,
    pub col_type: u8,
    pub path: *const c_char,
    pub scale: u8,
    pub lanes: u8,
    pub lane: u8,
    pub name: *const c_char,
}

/// C-ABI mirror of `SiftAggKey` (`src/agg/unique_key.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggKey {
    pub expr: *const c_void,
    pub opno: u32,
    pub collid: u32,
    pub null_safe: bool,
}

/// C-ABI mirror of `SiftColVerSum` (`src/col/f1/ver.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftColVerSum {
    pub any: bool,
    pub frozen_rows: bool,
    pub _pad: [u8; 2],
    pub xmin_lo: u32,
    pub xmin_hi: u32,
    pub cmin_hi: u32,
}

/// C-ABI mirror of `SiftTblScanState` (`src/table/f1/table.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTblScanState {
    pub st: *mut c_void,
    pub wbuf: *mut c_void,
    pub nwbuf: c_int,
    pub _pad: u32,
    pub vers: *mut c_void,
    pub snapshot: *mut c_void,
}

/// Shared worker claim-slot array for local maintenance fallback.
#[repr(C)]
#[derive(Debug)]
pub struct CWorkerSlotsLocal {
    pub claim: [AtomicU64; SIFT_MAINT_MAX_WORKERS],
}

/// Shared admission-budget atomic ledger (`src/core/shm/budget.h`).
#[repr(C, align(128))]
#[derive(Debug)]
pub struct CAdmitLedger {
    pub committed: AtomicU64,
    pub admit_spills: AtomicU64,
    pub admit_denials: AtomicU64,
}

const _: () = {
    assert!(core::mem::size_of::<SiftGranuleDict>() == 40);
    assert!(core::mem::size_of::<SiftKeyDict>() == 48);
    assert!(core::mem::size_of::<SiftChunkRef>() == 16);
    assert!(core::mem::size_of::<SiftPlanPartList>() == 32);
    assert!(core::mem::size_of::<CSiftColDeltaPatch>() == 16);
    assert!(core::mem::size_of::<CSiftCatalog>() == 48);
    assert!(core::mem::size_of::<CSiftColVerSum>() == 16);
    assert!(core::mem::size_of::<CSiftTblScanState>() == 40);
};
