use super::*;
use crate::f2::storage::lookup::route::LookupView;
use core::cell::Cell;
pub use sift_f2_preagg::host_abi_types::{
    CStoreScopeDecl, DerivedPayloadRange, SiftConnStamp, SiftDerivedEpoch, SiftDerivedGranDeps, SiftDerivedLinkEntry,
    SiftDerivedLinkHeader, SiftDerivedResumeCursor, SiftDerivedWatermark, SiftPreaggGranNulls, SiftPreaggSecHdr,
    SiftPreaggSketchRef, SiftVmClearRange,
};
use sift_pg_base::abi::counted::CountedArray;
pub use sift_pg_col::host::types::CSiftPart as CPart;
pub use sift_pg_col::host::types::SiftPreaggDecl;
use sift_pg_core::sys::runtime::spool::RecordSpool;
use sift_pg_table::types::CPlanSnapshot;
use std::collections::HashSet;
/// C-ABI mirror of `SiftColSchema` (`src/col/api/predicate.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CColSchema {
    pub ncols: c_int,
    pub _pad4: [u8; 12],
    pub cols: *mut crate::f2::storage::abi::base::CColDef,
    pub _pad24: [u8; 16],
    pub hash: u32,
    pub _pad44: [u8; 4],
}
/// C-ABI mirror of `SiftDerivedBase` (`src/col/f2/derived/derived.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDerivedBase {
    pub rel: *mut sift_abi::HostRel,
    pub store: *mut CF2Store,
    pub leaf: *mut i16,
    pub required: *mut sift_abi::PgBitmapset,
}
/// C-ABI mirror of `SiftDerivedPredicate` (`src/col/f2/derived/derived.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDerivedPredicate {
    pub estate: *mut sift_abi::PgExecutorState,
    pub context: *mut sift_abi::PgExprContext,
    pub qual: *mut sift_pg_sys::pg::ExprState,
    pub slot: *mut sift_abi::HostSlot,
    pub attrs: *mut sift_abi::PgBitmapset,
}
/// C-ABI mirror of `SiftF2Store` (`src/col/f2/part/ffi.h`, 592 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF2Store {
    pub _head: [u8; 16],
    pub host: *const sift_pg_table::leaf::CSiftF2HostOps,
    pub _mid0: [u8; 112],
    pub schema: *mut CColSchema,
    pub _mid1: [u8; 36],
    pub ncols: c_int,
    pub natts: c_int,
    pub _pad0: u32,
    pub att_first: *mut c_int,
    pub leaf_attno: *mut i16,
    pub _mid2: [u8; 67],
    pub headerless: bool,
    pub key_cols: [u16; 8],
    pub nkey: i32,
    pub _mid3: [u8; 24],
    pub nscopes: i32,
    pub _pad1: u32,
    pub scopes: *const CStoreScopeDecl,
    pub _mid4: [u8; 72],
    pub spec: crate::abi::sift_types::CSiftPartSpec,
    pub host_data: *mut c_void,
}
impl sift_pg_base::pg::Held for CF2Store {
    const KIND: &'static str = "column store";
}
/// C-ABI mirror of `SiftListLookupSource` (`src/col/f2/ffi.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CListLookupSource {
    pub index: *mut sift_abi::HostRel,
    pub base: *mut u8,
    pub schema: *const CColSchema,
    pub decl: *const c_void,
}
#[cfg(feature = "testing")]
/// C-ABI mirror of `SiftPreaggReadStats` in `src/core/runtime.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggReadStats {
    pub source_traversals: u64,
    pub gran_reads: u64,
    pub payload_cache_hits: u64,
    pub cell_allocs: u64,
    pub cell_borrows: u64,
    pub fold_scratch_allocs: u64,
    pub whole_part_folds: u64,
    pub lookup_qual_parses: u64,
    pub lookup_qual_hits: u64,
    pub stored_opens: u64,
    pub stored_reuses: u64,
    pub shared_pass_hits: u64,
    pub shared_dim_hits: u64,
    pub shared_dist_hits: u64,
    pub shared_comp_hits: u64,
    pub cell_pass_evals: u64,
    pub worker_reduced_cells: u64,
    pub worker_reduced_groups: u64,
    pub spine_probe_hits: u64,
    pub spine_probe_misses: u64,
    pub rank_sort_skips: u64,
    pub soa_cells_decoded: u64,
    pub rollup_priced: u64,
    pub rollup_priced_pages: u64,
}
#[cfg(feature = "testing")]
/// C-ABI mirror of `SiftPreaggRefreshStats` in `src/col/f2/preagg/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggRefreshStats {
    pub base_granules_decoded: i64,
    pub summary_granules_reused: i64,
    pub lookup_exact_matches: i64,
    pub summary_only_compaction_merges: i64,
    pub payload_bytes_written: i64,
    pub dict_reverse_lookups: i64,
    pub pred_measure_decodes_skipped: i64,
    pub pred_measure_decodes_unnecessary: i64,
    pub prior_payload_opens: i64,
    pub base_rows_rescanned: i64,
    pub dep_postings_decoded: i64,
    pub logical_slices_changed: i64,
    pub intermediate_cube_remaps: i64,
    pub contrib_children_merged: i64,
    pub contrib_tree_fallbacks: i64,
    pub unchanged_payload_bytes_rewritten: i64,
    pub blocks_read: i64,
    pub blocks_pruned: i64,
    pub stream_bytes_decoded: i64,
    pub svec_dict32_batches: i64,
    pub raw_cube_reads: i64,
    pub deps_sec_validations: i64,
    pub rdep_payload_evals: i64,
    pub rdep_parts_written: i64,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftPreaggSketchSpec {
    pub leaf: u16,
    pub kind: u16,
    pub k: u16,
    pub pad: u16,
}
/// What one build of a derived index keeps.
#[repr(C)]
#[derive(Debug)]
pub struct SiftDerivedBuild<'a> {
    pub ledger: SiftDerivedLedger,
    pub previous: Option<&'a SiftDerivedLedger>,
    /// The parts of the base that the refresh sees.
    pub plan: Option<&'a CPlanSnapshot>,
    pub lookup_view: Option<LookupView<'a>>,
    pub am_state: *mut c_void,
    pub budget: u64,
    pub mem: BuildMem,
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
    /// The payloads that the ledger has counted, when granules may share them.
    pub seen_payloads: Option<&'static mut HashSet<u64>>,
    /// The sources, sorted, whose epochs the last complete refresh validated.
    pub unchanged: CountedArray<u64>,
    pub trigger: u32,
    pub granules_read: u64,
    pub scan_cap: u64,
    pub scanned_bytes: u64,
    pub progress_rows: u64,
    /// The granules of the source at hand that the plan says to build. It is empty when it does not say.
    pub plan_dirty: CountedArray<u64>,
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
    pub guard: crate::manifest::fsm::release_guard::UncommittedGuard,
}
/// Where the last search of a ledger ended. No source has generation 0.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct LedgerHint {
    pub src_gen: u64,
    pub pos: c_int,
}
/// What a derived index says about itself, and the records that were read from it or are to be written.
///
/// C knows its size and its header (`SiftDerivedLedger` in `postgres/include/col/f2/preagg/ffi.h`).
#[repr(C)]
#[derive(Clone, Debug, Default)]
pub struct SiftDerivedLedger {
    pub header: SiftDerivedLinkHeader,
    /// The records in memory: all `n` of them, or none when they were not read or are in a spool.
    pub records: CountedArray<SiftDerivedRecord>,
    /// The sources that the last complete refresh saw, `validated.count` of them unless they were not read.
    pub epochs: CountedArray<SiftDerivedEpoch>,
    pub blocks: CountedArray<u32>,
    pub leaf_ends: CountedArray<c_int>,
    pub epoch_leaf_ends: CountedArray<c_int>,
    pub output: SiftDerivedOutput,
    /// The records that did not fit in memory when they were read.
    pub input: Option<RecordSpool<SiftDerivedRecord>>,
    pub verdict: *mut c_void,
    pub epoch_digest: u64,
    pub total_slack_bytes: u64,
    pub corr_ack_seq: u64,
    pub certified_lookup: [SiftConnStamp; 2],
    pub validated: SiftDerivedWatermark,
    pub resume: SiftDerivedResumeCursor,
    pub hint: Cell<LedgerHint>,
    pub legacy: c_int,
    pub diag_dirty_granules: u32,
    pub epoch_pages: u32,
    pub root_blk: u32,
    pub next_slice_id: u32,
    pub n: c_int,
    /// How many sources the records are about, once they were counted.
    pub gens: Cell<c_int>,
    pub diag_flags: u16,
    pub epoch_levels: u16,
    pub directory: bool,
    pub keyed: bool,
    pub v3: bool,
    pub v4: bool,
    pub has_dv: bool,
    pub has_batch_cd: bool,
    pub lookup_certified: bool,
    pub has_diag: bool,
    pub gens_valid: Cell<bool>,
    pub links_base_rows: bool,
    pub scope_absorbed: bool,
    pub epochs_rev: bool,
}
impl SiftDerivedLedger {
    /// Whether both ledgers have their records in the same place, so that they are the same records.
    pub fn shares_records(&self, other: &Self) -> bool {
        (self.n == 0 && other.n == 0)
            || (self.input.is_some() && self.input == other.input)
            || (!self.records.is_empty() && core::ptr::eq(self.records.as_ptr(), other.records.as_ptr()))
    }
}
/// C-ABI mirror of `SiftDerivedRecord` in `src/col/f2/derived/derived.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftDerivedRecord {
    pub link: SiftDerivedLinkEntry,
    pub part: crate::f2::storage::abi::SiftPartDesc,
    pub granule: u32,
    pub payload_slice: u32,
    pub lookup_stamp: [SiftConnStamp; 2],
}
/// C-ABI mirror of `SiftDerivedSourcePart` in `src/col/f2/derived/derived.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDerivedSourcePart {
    pub part: crate::f2::storage::abi::SiftPartDesc,
    pub part_id: u32,
    pub patched: bool,
    pub reuse: bool,
    pub unchanged: bool,
}
/// C-ABI mirror of `SiftDictEnc` in `src/col/granule/granule.h` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDictEnc {
    pub n: u32,
    pub p: *mut *const c_char,
    pub len: *mut u32,
    pub row_codes: *mut u32,
    pub nrows: c_int,
}
/// C-ABI mirror of `SiftConnKeys` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftConnKeys {
    pub keys: *mut i64,
    pub kept: *mut bool,
    pub added: *mut bool,
    pub n: u32,
    pub cap: u32,
    pub nkept: u64,
}
/// C-ABI mirror of `SiftGranDepsBuf`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftGranDepsBuf {
    pub fks: *mut i64,
    pub n_fks: u32,
    pub cap_fks: u32,
    pub maps: *mut i64,
    pub n_maps: u32,
    pub cap_maps: u32,
}
/// C-ABI mirror of `SiftLookupDirtyView` (136 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftLookupDirtyView {
    pub key_raw: [u8; 32],
    pub entity_exact: bool,
    pub entity_unkeyed_add: bool,
    pub entity_unchanged: bool,
    pub lookup_exact: bool,
    pub lookup_unchanged: bool,
    pub entity_ids: SiftConnKeys,
    pub map_hashes: SiftConnKeys,
    pub entity_bloom_union: u64,
    pub map_bloom_union: u64,
}
#[repr(C)]
#[derive(Debug)]
pub struct CDerivedListCache {
    pub validation: *mut c_void,
    pub cx: *mut sift_abi::HostMemCtx,
    pub _mid0: [u8; 24],
    pub rs_cache: *mut c_void,
    pub str_cx: *mut sift_abi::HostMemCtx,
    pub lookup_cx: *mut sift_abi::HostMemCtx,
    pub scan_cx: *mut sift_abi::HostMemCtx,
    pub scratch_cx: *mut sift_abi::HostMemCtx,
    pub r: CListLookupResolved,
    pub h: crate::f2::storage::lookup::raw_map::CDerivedListHdr,
    pub dirty_cx: *mut sift_abi::HostMemCtx,
    pub ncols: c_int,
    pub _pad0: u32,
    pub snap: *mut sift_abi::HostSnap,
    pub _mid1: [u8; 8],
    pub fact_pk: *const sift_abi::PgBitmapset,
    pub entity_wide_cx: *mut sift_abi::HostMemCtx,
    pub entity_idx: *mut sift_abi::HostRel,
    pub _mid2: [u8; 769],
    pub published: bool,
    pub _pad1: [u8; 2],
    pub next_part_id: u32,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CListLookupResolved {
    pub heap: [*mut c_void; 2],
    pub journal: [*mut c_void; 2],
    pub _mid0: [u8; 10],
    pub key: [i16; 2],
    pub _mid1: [u8; 6],
    pub fk: c_int,
    pub group: c_int,
    pub raw: [c_int; 2],
    pub bypass: c_int,
    pub _mid2: [u8; 24],
    pub where_str: *const c_char,
}
pub use crate::f2::storage::lookup::raw_map::CDerivedListHdr as SiftDerivedListHdr;
pub use sift_pg_col::host::types::part::CPartDict as SiftPartDictC;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPdlLookupEntry {
    pub key: CPdlLookupKey,
    pub charge: usize,
    pub out: [*const c_void; 2],
    pub dict_code: [u32; 2],
    pub dict_gen: u32,
    pub found: bool,
    pub invalid: bool,
    pub _pad: [u8; 2],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPdlLookupKey {
    pub p: [*const c_char; 3],
    pub len: [u32; 3],
    pub _pad: u32,
}
#[repr(C)]
#[derive(Debug)]
pub struct SiftJournalVerdict {
    pub entries: *mut sift_pg_sys::pg::HTAB,
    pub lookup_certified: bool,
    pub _pad0: [u8; 7],
    pub certified_lookup: [SiftConnStamp; 2],
    pub certified_checked: bool,
    pub certified_current: bool,
    pub _pad1: [u8; 6],
    pub certified_snap: *mut c_void,
    pub certified_completions: u64,
    pub certified_cid: u32,
    pub _pad2: u32,
}
/// C-ABI mirror of `SiftColIn` (120 bytes, align 8).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftColIn {
    pub kind: u32,
    pub pad0: u32,
    pub i: *const i64,
    pub f: *const f64,
    pub s: *const *const c_char,
    pub slen: *const u32,
    pub isnull: *const bool,
    pub tag: *const u8,
    pub hint: u8,
    pub key_leaf: bool,
    pub scale: u8,
    pub pad1: u8,
    pub group1: u16,
    pub pad2: u16,
    pub eoff: *const u32,
    pub pad3: [u8; 16],
    pub dcode: *const u32,
    pub pdict: *const c_void,
    pub astext: bool,
    pub pad4: [u8; 7],
    pub promo: *const c_void,
}
/// C-ABI mirror of `SiftPreaggPlan` (13472 bytes, align 8).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggPlan {
    pub packed_distinct: bool,
    pub extrema_counts: bool,
    pub _pad_head: u16,
    pub ncubes: c_int,
    pub ncols: c_int,
    pub pad_mid: u32,
    pub exempt: u64,
    pub keep_rollups: u64,
    pub cube: [crate::f2::storage::preagg::types::SiftPreaggCubeDesc; SIFT_PREAGG_MAX_CUBES],
    pub sketches: [[SiftPreaggSketchSpec; SIFT_PREAGG_MAX_SKETCHES]; SIFT_PREAGG_MAX_CUBES],
}
/// C-ABI mirror of `SiftPreaggShare` (13544 bytes, align 8).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggShare {
    pub planned: bool,
    pub pad0: [u8; 7],
    pub plan: SiftPreaggPlan,
    pub budget: crate::f2::storage::preagg::v2_stage::CPreaggBudget,
}
sift_pg_base::from_zeros!(SiftPreaggShare);
const _: () = assert!(core::mem::size_of::<SiftPreaggShare>() == 13_544);
/// C-ABI mirror of `SiftRows` (320 bytes, align 8).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftRows {
    pub nrows: c_int,
    pub ncols: c_int,
    pub pad0: [u8; 24],
    pub cols: *const SiftColIn,
    pub pad1: [u8; 8],
    pub sort_cols: *const u16,
    pub pad2: [u8; 8],
    pub nsort: c_int,
    pub pad3: [u8; 28],
    pub preagg_decl: *const SiftPreaggDecl,
    pub pad4: [u8; 8],
    pub preagg_share: *mut SiftPreaggShare,
    pub map_key: *const bool,
    pub pad5: [u8; 4],
    pub time_cols: [c_int; 2],
    pub tail_pad: [u8; 180],
}
/// C-ABI mirror of `SiftProjColumn` (`src/col/f2/proj/proj.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftProjColumnC {
    pub name: *const c_char,
    pub kind: c_int,
    pub scale: u8,
    pub numeric: bool,
    pub boolean: bool,
    pub usable: bool,
}
/// C-ABI mirror of `SiftProjColumns` (`src/col/f2/proj/proj.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftProjColumnsC {
    pub n: c_int,
    pub _pad0: u32,
    pub col: *const SiftProjColumnC,
}
/// C-ABI mirror of `SiftPreaggSoaGran` in `src/col/f2/journal.h` (432 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggSoaGran {
    pub ncells: u32,
    pub row_count: *mut u64,
    pub dim_null_mask: *mut u16,
    pub grp_flags: *mut u8,
    pub dim_mask: u16,
    pub dim_i64: [*mut i64; SIFT_PREAGG_MAX_DIMS],
    pub dim_u32: [*mut u32; SIFT_PREAGG_MAX_DIMS],
    pub meas_mask: u16,
    pub meas: [*mut crate::f2::storage::preagg::types::SiftPreaggMeasure; SIFT_PREAGG_MAX_MEAS],
}

sift_pg_base::from_zeros!(SiftPreaggPlan);

sift_pg_base::from_zeros!(SiftRows);

sift_pg_base::from_zeros!(SiftDerivedRecord);
sift_pg_base::from_zeros!(SiftDerivedSourcePart);

sift_pg_base::from_zeros!(SiftDerivedLedger);

sift_pg_base::from_zeros!(SiftDerivedBuild<'_>);

sift_pg_base::from_zeros!(SiftPreaggSketchSpec);
