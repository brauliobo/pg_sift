//! ABI-verified `#[repr(C)]` mirrors for `src/col/f2/derived/` structs.
//!
//! Verified automatically against C headers by `scripts/check/rust-abi.py`.

use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};

use crate::f2_derived_compact_ffi::SiftPartDesc;

use super::derived_dirty::SiftPreaggDirtyRange;
use super::derived_epochs::{SiftDerivedEpoch, SiftDerivedWatermark};

pub const GRANULE_DIR_LEVELS: usize = 4;

/// C-ABI mirror of `SiftConnStamp` in `src/col/api/meta.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftConnStamp {
    pub lineage: u64,
    pub xmin: u32,
    pub reserved: u32,
}

const _: () = assert!(size_of::<SiftConnStamp>() == 16);

/// C-ABI mirror of `SiftDerivedLinkHeader` in `src/core/f2/meta.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftDerivedLinkHeader {
    pub base_relnumber: u32,
    pub base_spc_oid: u32,
    pub base_schema_hash: u32,
    pub spec_hash: u32,
    pub derived_state: u8,
    pub link_mode: u8,
    pub global_derived_bytes: [u8; 6],
    pub synced_base_manifest_version: u64,
    pub total_linked_rows: u64,
    pub total_derived_bytes: u64,
}

const _: () = assert!(size_of::<SiftDerivedLinkHeader>() == 48);

/// C-ABI mirror of `SiftDerivedLinkEntry` in `src/core/f2/meta.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftDerivedLinkEntry {
    pub src_gen: u64,
    pub derived_gen: u64,
    pub src_dv_gen: u64,
    pub src_ndead: u32,
    pub flags: u32,
}

const _: () = assert!(size_of::<SiftDerivedLinkEntry>() == 32);

/// C-ABI mirror of `SiftDerivedRecord` in `src/col/f2/derived/derived.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDerivedRecord {
    pub link: SiftDerivedLinkEntry,
    pub part: SiftPartDesc,
    pub granule: u32,
    pub payload_slice: u32,
    pub lookup_stamp: [SiftConnStamp; 2],
}

const _: () = assert!(size_of::<SiftDerivedRecord>() == 384);
const _: () = assert!(offset_of!(SiftDerivedRecord, part) == 32);
const _: () = assert!(offset_of!(SiftDerivedRecord, granule) == 344);

/// C-ABI mirror of `SiftDerivedResumeCursor` in `src/col/f2/derived/derived.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftDerivedResumeCursor {
    pub src_gen: u64,
    pub granule: u32,
    pub flags: u32,
}

const _: () = assert!(size_of::<SiftDerivedResumeCursor>() == 16);

/// C-ABI mirror of `SiftDerivedLedger` in `src/col/f2/derived/derived.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDerivedLedger {
    pub header: SiftDerivedLinkHeader,
    pub records: *mut SiftDerivedRecord,
    pub output: *mut c_void,
    pub input: *mut c_void,
    pub legacy: c_int,
    pub directory: bool,
    pub keyed: bool,
    pub v3: bool,
    pub v4: bool,
    pub has_dv: bool,
    pub has_batch_cd: bool,
    pub lookup_certified: bool,
    pub has_diag: bool,
    pub gens_valid: bool,
    pub links_base_rows: bool,
    pub scope_absorbed: bool,
    pub epochs_rev: bool,
    pub diag_flags: u16,
    pub epoch_levels: u16,
    pub diag_dirty_granules: u32,
    pub epoch_pages: u32,
    pub epoch_digest: u64,
    pub total_slack_bytes: u64,
    pub root_blk: u32,
    pub certified_lookup: [SiftConnStamp; 2],
    pub validated: SiftDerivedWatermark,
    pub resume: SiftDerivedResumeCursor,
    pub corr_ack_seq: u64,
    pub next_slice_id: u32,
    pub epochs: *mut SiftDerivedEpoch,
    pub epoch_nleaves: c_int,
    pub epoch_leaf_end: *mut c_int,
    pub verdict: *mut c_void,
    pub nleaves: c_int,
    pub leaf_end: *mut c_int,
    pub blocks: *mut u32,
    pub n: c_int,
    pub gens: c_int,
    pub nblocks: c_int,
    pub hint_pos: c_int,
    pub hint_gen: u64,
    pub hint_valid: bool,
}

const _: () = assert!(size_of::<SiftDerivedLedger>() == 296);

/// C-ABI prefix mirror of `SiftDerivedBuild` in `src/col/f2/derived/derived.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDerivedBuildPrefix {
    pub ledger: SiftDerivedLedger,
    pub previous: *const SiftDerivedLedger,
    pub plan: *const c_void,
    pub lookup_view: *mut c_void,
    pub am_state: *mut c_void,
    pub capacity: c_int,
    pub budget: u64,
    pub mem: *mut c_void,
    pub publication_cost: u64,
    pub publication_admitted: bool,
    pub cow_clean: bool,
    pub base_rows_rescanned: u64,
    pub copied_rows: u64,
    pub carried_rows: u64,
    pub reused_batches: u64,
    pub rebuilt_batches: u64,
    pub written_bytes: u64,
    pub source_written_bytes: u64,
    pub seen_payloads: *mut c_void,
    pub unchanged: *const c_void,
    pub trigger: u32,
    pub granules_read: u64,
    pub scan_cap: u64,
    pub scanned_bytes: u64,
    pub progress_rows: u64,
    pub plan_dirty_bits: *const u64,
    pub settled: *mut SiftDerivedEpoch,
    pub nsettled: u32,
    pub resume_granule: u32,
    pub yield_granule: u32,
    pub yielded: bool,
    pub no_yield: bool,
    pub report_progress: bool,
    pub partial_step: bool,
    pub global_member_invalidated: bool,
    pub checked_missing_prev: bool,
    pub has_missing_prev: bool,
    pub repacked_global_delta: c_int,
}

const _: () = assert!(size_of::<SiftDerivedBuildPrefix>() == 520);

/// C-ABI mirror of `SiftDerivedSourcePart` in `src/col/f2/derived/derived.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDerivedSourcePart {
    pub part: SiftPartDesc,
    pub part_id: u32,
    pub patched: bool,
    pub reuse: bool,
    pub unchanged: bool,
}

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
