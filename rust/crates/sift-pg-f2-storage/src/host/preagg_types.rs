use super::*;
pub use sift_pg_base::abi::shared_types::CPart;
pub use sift_pg_col::host::types::SiftPreaggDecl;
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
    pub required: *mut c_void,
}
sift_pg_base::from_zeros!(CDerivedBase);
/// C-ABI mirror of `SiftDerivedPredicate` (`src/col/f2/derived/derived.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDerivedPredicate {
    pub estate: *mut sift_abi::PgExecutorState,
    pub context: *mut c_void,
    pub qual: *mut c_void,
    pub slot: *mut c_void,
    pub attrs: *mut c_void,
}
sift_pg_base::from_zeros!(CDerivedPredicate);
/// C-ABI mirror of `SiftF2HostOps` (`src/col/f2/part/ffi.h`, 128 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF2HostOps {
    pub host_kind: c_int,
    pub _pad0: [u8; 100],
    pub build_col_remap: core::option::Option<
        unsafe extern "C" fn(
            *const CF2Store,
            *mut c_void,
            *const CPart,
            *mut c_void,
        ) -> *mut crate::f2::storage::abi::structs::CSiftColRemap,
    >,
    pub _tail: [u8; 16],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStoreScopeDecl {
    pub _pad0: u64,
    pub member_leaf: i32,
    pub time_leaf: i32,
}
/// C-ABI mirror of `SiftF2Store` (`src/col/f2/part/ffi.h`, 592 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF2Store {
    pub _head: [u8; 16],
    pub host: *const CF2HostOps,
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
    pub spec: crate::f2::storage::l0::rowbuf::CPartSpec,
    pub host_data: *mut c_void,
}
/// C-ABI mirror of `SiftListLookupSource` (`src/col/f2/ffi.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CListLookupSource {
    pub index: *mut sift_abi::HostRel,
    pub base: *mut c_void,
    pub schema: *const CColSchema,
    pub decl: *const c_void,
}
/// Inline mirror of `SiftDerivedPayloadRange`.
#[derive(Copy, Clone, Debug, Default)]
pub struct DerivedPayloadRange {
    pub payload_id: u64,
    pub logical_start: u32,
    pub physical_start: u32,
    pub len: u32,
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
sift_pg_base::from_zeros!(SiftPreaggSketchSpec);
/// C-ABI mirror of `SiftConnStamp` in `src/col/api/meta.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftConnStamp {
    pub lineage: u64,
    pub xmin: u32,
    pub reserved: u32,
}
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
/// C-ABI mirror of `SiftDerivedLedger` in `src/col/f2/derived/derived.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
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
sift_pg_base::from_zeros!(SiftDerivedLedger);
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
sift_pg_base::from_zeros!(SiftDerivedRecord);
/// C-ABI mirror of `SiftDerivedResumeCursor` in `src/col/f2/derived/derived.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftDerivedResumeCursor {
    pub src_gen: u64,
    pub granule: u32,
    pub flags: u32,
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
sift_pg_base::from_zeros!(SiftDerivedSourcePart);
/// C-ABI mirror of `SiftVmClearRange` in `src/table/f2/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftVmClearRange {
    pub lo: u32,
    pub hi: u32,
}
/// C-ABI mirror of `SiftDerivedEpoch` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDerivedEpoch {
    pub src_gen: u64,
    pub dv_gen: u64,
    pub ndead: u64,
    pub part_id: u32,
    pub settled: u32,
}
/// C-ABI mirror of `SiftDerivedWatermark` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftDerivedWatermark {
    pub part_gen: u64,
    pub head: u32,
    pub count: u32,
}
#[repr(C)]
#[derive(Debug)]
pub struct DerivedOutputPrefix {
    pub records: *mut c_void,
    pub sort: *mut c_void,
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
/// C-ABI mirror of `SiftDerivedGranDeps` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftDerivedGranDeps {
    pub fk_min: i64,
    pub fk_max: i64,
    pub fk_bloom: u64,
    pub map_bloom: u64,
    pub n_fks: u32,
    pub n_maps: u32,
}
/// C-ABI mirror of `SiftDerivedListHdr` (168 bytes, 8-byte aligned).
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug)]
pub struct SiftDerivedListHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub pad_mid: [u8; 116],
    pub lk_attr_attnum: i16,
    pub lk_key_attnum: [i16; 2],
    pub pad_tail: [u8; 38],
}
/// C-ABI mirror of `SiftDerivedListPart` (408 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDerivedListPart {
    pub cx: *mut c_void,
    pub source: *mut c_void,
    pub part: *const sift_pg_col::host::types::CSiftPart,
    pub hdr: SiftDerivedListHdr,
    pub dict: [SiftPartDictC; 2],
    pub preagg: *mut c_void,
    pub raw_cube: *mut c_void,
    pub where_str: *mut c_char,
    pub dependent: *const u8,
    pub refs: *const SiftDerivedListRefSpan,
    pub ref_data: *const u8,
    pub deps_v2_hdr: *const SiftLookupDepsHdr,
    pub deps_v2_slots: *const SiftLookupDepsSlot,
    pub deps_v2_data: *const u8,
    pub deps_v2_len: u64,
    pub deps_pool_nstrings: u32,
    pub _pad_pool: u32,
    pub deps_pool_offs: *const u32,
    pub deps_pool_bytes: *const c_char,
    pub rdep_data: *const c_char,
    pub rdep_len: u64,
    pub rdep_dirty_bm: *mut u8,
    pub rdep_dirty_ready: bool,
    pub lookup_stale: bool,
    pub mvcc_cached: bool,
    pub has_raw_cube: bool,
    pub raw_cube_loaded: bool,
    pub deps_loaded: bool,
    pub _pad_tail: [u8; 2],
}
sift_pg_base::from_zeros!(SiftDerivedListPart);
/// C-ABI mirror of `SiftDerivedListRefSpan` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftDerivedListRefSpan {
    pub off: u32,
    pub len: u32,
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
/// C-ABI mirror of `SiftLookupDepsHdr` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftLookupDepsHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub ngranules: u32,
    pub directory_off: u32,
    pub spec: u64,
    pub data_bytes: u64,
}
/// C-ABI mirror of `SiftLookupDepsSlot` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftLookupDepsSlot {
    pub fk_min: i64,
    pub fk_max: i64,
    pub fk_bloom: u64,
    pub map_bloom: u64,
    pub nfks: u32,
    pub nmaps: u32,
    pub fk_off: u32,
    pub map_off: u32,
    pub refs_off: u32,
    pub refs_len: u32,
    pub fk_codec: u16,
    pub map_codec: u16,
    pub flags: u32,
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
    pub cx: *mut c_void,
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
    pub fact_pk: *const c_void,
    pub entity_wide_cx: *mut sift_abi::HostMemCtx,
    pub entity_idx: *mut c_void,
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
/// C-ABI mirror of `SiftPlanBudget` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPlanBudget {
    pub cap: u64,
    pub spent: u64,
    pub exhausted: bool,
}
/// C-ABI mirror of `SiftPartDict` in `src/col/granule/granule.h` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPartDictC {
    pub col: u16,
    pub kind: u8,
    pub _pad0: u8,
    pub n: u32,
    pub off: *mut u32,
    pub bytes: *mut c_char,
    pub fsst: *mut c_void,
    pub zstd_ddict: *const c_void,
}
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
    pub entries: *mut c_void,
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
sift_pg_base::from_zeros!(SiftPreaggPlan);
/// C-ABI mirror of `SiftPreaggShare` (13544 bytes, align 8).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggShare {
    pub planned: bool,
    pub pad0: [u8; 7],
    pub plan: SiftPreaggPlan,
    pub tail_pad: [u8; 64],
}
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
sift_pg_base::from_zeros!(SiftRows);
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
/// C-ABI mirror of `SiftPreaggSketchRef` in `src/col/f2/preagg/v2.h` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggSketchRef {
    pub off: u32,
    pub len: u32,
}
/// C-ABI mirror of `SiftPreaggGranNulls` in `src/col/f2/preagg/v2.h` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftPreaggGranNulls {
    pub n: u16,
    pub pat: [u16; 3],
}
sift_pg_base::from_zeros!(SiftPreaggGranNulls);
/// C-ABI mirror of `SiftPreaggSecHdr` in `src/col/f2/preagg/v2.h` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggSecHdr {
    pub magic: u32,
    pub version: u16,
    pub ncubes: u16,
    pub ngranules: u32,
    pub flags: u32,
    pub cubes_off: u64,
    pub dist_off: u64,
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
