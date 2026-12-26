//! ABI-verified `#[repr(C)]` mirrors for `src/col/f2/derived/` structs.
//!
//! Verified automatically against C headers by `scripts/check/rust-abi.py`.

use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};

use super::derived_dirty::SiftPreaggDirtyRange;
use super::derived_epochs::SiftDerivedWatermark;

pub const GRANULE_DIR_LEVELS: usize = 4;

pub use sift_pg_f2_storage::host::SiftConnStamp;

const _: () = assert!(size_of::<SiftConnStamp>() == 16);

pub use sift_pg_f2_storage::host::SiftDerivedLinkHeader;

const _: () = assert!(size_of::<SiftDerivedLinkHeader>() == 48);

pub use sift_pg_f2_storage::host::SiftDerivedLinkEntry;

const _: () = assert!(size_of::<SiftDerivedLinkEntry>() == 32);

pub use sift_pg_f2_storage::host::SiftDerivedRecord;

const _: () = assert!(size_of::<SiftDerivedRecord>() == 384);
const _: () = assert!(offset_of!(SiftDerivedRecord, part) == 32);
const _: () = assert!(offset_of!(SiftDerivedRecord, granule) == 344);

pub use sift_pg_f2_storage::host::SiftDerivedResumeCursor;

const _: () = assert!(size_of::<SiftDerivedResumeCursor>() == 16);

pub use sift_pg_f2_storage::host::SiftDerivedLedger;

const _: () = assert!(size_of::<SiftDerivedLedger>() == 296);

pub use sift_pg_f2_storage::host::SiftDerivedBuildPrefix;

const _: () = assert!(size_of::<SiftDerivedBuildPrefix>() == 520);

pub use sift_pg_f2_storage::host::SiftDerivedSourcePart;

const _: () = assert!(size_of::<SiftDerivedSourcePart>() == 320);

/// C-ABI mirror of `SiftDerivedPartPlan` in `src/col/f2/derived/dirty_plan.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDerivedPartPlan {
    pub source: SiftDerivedSourcePart,
    pub reuse: bool,
    pub unsettled_carry: bool,
    pub has_old: bool,
    pub covered: bool,
    pub has_lineage: bool,
    pub before_cursor: bool,
    pub after_target: bool,
    pub budget_deferred: bool,
    pub ngranules: u32,
    pub dirty_granules: u32,
    pub lookup_dirty_granules: u32,
    pub lookup_kinds: u32,
    pub nwords: u32,
    pub dirty_bits: *mut u64,
    pub dirty_rows: u64,
    pub candidate_rows: u64,
    pub candidate_bytes: u64,
    pub est_rewrite_bytes: u64,
    pub rebuild_reasons: u16,
    pub defer_reasons: u16,
}

const _: () = assert!(size_of::<SiftDerivedPartPlan>() == 400);
const _: () = assert!(offset_of!(SiftDerivedPartPlan, dirty_bits) == 352);

/// C-ABI mirror of `SiftPreaggSplitOut` in `src/col/f2/preagg/index_range.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggSplitOut {
    pub carried: *mut c_void,
    pub ncarried: c_int,
    pub carried_cap: c_int,
    pub _carried_tail: [u8; 16],
    pub dirty: *mut SiftPreaggDirtyRange,
    pub ndirty: c_int,
    pub dirty_cap: c_int,
    pub priors: *mut c_void,
    pub npriors: c_int,
    pub priors_cap: c_int,
}

const _: () = assert!(size_of::<SiftPreaggSplitOut>() == 64);
const _: () = assert!(offset_of!(SiftPreaggSplitOut, dirty) == 32);
const _: () = assert!(offset_of!(SiftPreaggSplitOut, ndirty) == 40);
const _: () = assert!(offset_of!(SiftPreaggSplitOut, dirty_cap) == 44);

/// C-ABI mirror of `DerivedBranchEntry` in `src/col/f2/derived/ledger_dir_int.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DerivedBranchEntry {
    pub max_src_gen: u64,
    pub max_subkey: u64,
    pub child_blk: u32,
    pub subtree_records: u32,
}

const _: () = assert!(size_of::<DerivedBranchEntry>() == 24);

/// C-ABI mirror of `DerivedRootV3` in `src/col/f2/derived/ledger_dir_int.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct DerivedRootV3 {
    pub validated: SiftDerivedWatermark,
    pub resume: SiftDerivedResumeCursor,
    pub certified_lookup: [SiftConnStamp; 2],
    pub flags: u32,
    pub next_slice_id: u32,
    pub corr_ack_seq: u64,
    pub total_slack_bytes: u64,
    pub diag_version: u32,
    pub diag_dirty_granules: u32,
}

const _: () = assert!(size_of::<DerivedRootV3>() == 96);

/// C-ABI mirror of `DerivedRootV4` in `src/col/f2/derived/ledger_dir_int.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct DerivedRootV4 {
    pub v3: DerivedRootV3,
    pub epoch_digest: u64,
    pub epoch_levels: u16,
    pub v4_flags: u16,
    pub epoch_pages: u32,
}

const _: () = assert!(size_of::<DerivedRootV4>() == 112);

/// C-ABI mirror of `GranuleDirPage` header in `src/col/f2/derived/ledger_dir_int.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct GranuleDirPageHeader {
    pub magic: u32,
    pub level: u16,
    pub n: u16,
    pub crc32c: u32,
    pub ordinal: u32,
    pub root: SiftDerivedLinkHeader,
}

const _: () = assert!(size_of::<GranuleDirPageHeader>() == 64);

/// C-ABI mirror of `DirShape` in `src/col/f2/derived/ledger_dir_int.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct DirShape {
    pub nrecords: c_int,
    pub fan: c_int,
    pub keyed: bool,
    pub v3: bool,
    pub v4: bool,
    pub end: *mut c_int,
    pub prior: *mut c_int,
    pub levels: c_int,
    pub npages: c_int,
    pub count: [c_int; GRANULE_DIR_LEVELS],
    pub offset: [c_int; GRANULE_DIR_LEVELS],
}

const _: () = assert!(size_of::<DirShape>() == 72);
