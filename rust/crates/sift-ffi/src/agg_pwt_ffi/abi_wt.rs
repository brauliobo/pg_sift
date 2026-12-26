//! Exact C-ABI struct mirrors for parallel, window, and Top-N execution (`agg_pwt_ffi`).
//!
//! Layouts are verified automatically against C headers by `scripts/check/rust-abi.py`.

use core::ffi::{c_char, c_int, c_void};
use core::sync::atomic::AtomicU64;

use sift_abi::HostMemCtx;

use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::agg_exec_f2_ffi::{CSiftBatchSel, CSiftVec};
use crate::flip5_agg_exec::group_cmp::CSiftArena;
use crate::flip5_agg_exec::par_group_key::{CSiftParGroupRow, CSiftParGroupSpec};
use crate::flip5_agg_exec::par_tseries::{CSiftErr, CSiftParGroupBatch};
use crate::r3_aex_ffi::agg_abi::{CSiftAggScanStats, CSiftAggSpec};
use crate::r3_aex_ffi::group_abi::CSiftAggGroup;

use super::abi_par::{CSiftParPartHdr, CSiftParPlan, SIFT_TOURN_MAX_KEYS, SIFT_WIN_BATCH_CAP};

/// C-ABI mirror of `SiftAggScanSrc` (`src/agg/scan_src.h`, size 112).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftAggScanSrc {
    pub spec: *const CSiftAggSpec,
    pub heap: *mut c_void,
    pub index: *mut c_void,
    pub router: *const c_void,
    pub keys: *mut c_void,
    pub nkeys: c_int,
    _pad0: u32,
    pub rtkeys: *mut c_void,
    pub nrt: c_int,
    _pad1: u32,
    pub ops: *const CSiftStoreOps,
    pub quals: *mut c_void,
    pub fetch: *mut c_void,
    pub fetch_slot: *mut c_void,
    pub keep_cx: *mut HostMemCtx,
    pub keep_state: *mut c_void,
}

/// C-ABI mirror of `SiftStoreSchema` (`src/core/store/ops.h`, size 64).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftStoreSchema {
    pub natts: c_int,
    pub is_table: bool,
    pub has_jsonb: bool,
    _pad: [u8; 2],
    pub atts: *mut c_void,
    pub leaves: *const c_void,
    pub att_first: *const c_int,
    pub att_nleaves: *const c_int,
    pub att_opfamily: *const u32,
    pub leaf_kinds: *const c_void,
    pub leaf_hints: *const u8,
}

/// C-ABI mirror of `SiftOrderOps` (`src/core/store/ops.h`, size 56).
#[repr(C)]
pub struct CSiftOrderOps {
    pub sorted_by: Option<unsafe extern "C" fn(u32, bool, *const c_int, c_int) -> bool>,
    pub lead_att: Option<unsafe extern "C" fn(u32, bool) -> c_int>,
    pub scan_rows: Option<
        unsafe extern "C" fn(
            *const CSiftAggSpec,
            *mut c_void,
            *mut CSiftAggGroup,
            *mut c_void,
            *mut c_void,
            *mut c_void,
            *mut c_void,
            c_int,
            *const c_void,
            *mut c_void,
            *const c_void,
            *mut CSiftAggScanStats,
            *const c_void,
            *mut c_void,
            *mut c_void,
        ),
    >,
    pub rows_end: Option<unsafe extern "C" fn(*mut c_void)>,
    pub rows_serves: u8,
    _pad: [u8; 7],
    pub walk_rows: Option<unsafe extern "C" fn(*const CSiftAggSpec, f64) -> f64>,
    pub topn_open: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const CSiftAggTopNSpec,
            *const CSiftAggInput,
            *const c_void,
            *mut c_void,
            *mut CSiftAggTopNSource,
        ) -> bool,
    >,
}

/// C-ABI mirror of `SiftPreaggOps` (`src/core/store/ops.h`, size 40).
#[repr(C)]
pub struct CSiftPreaggOps {
    pub keeps_cubes: *const c_void,
    pub answered: *const c_void,
    pub stored_share: *const c_void,
    pub stored_read_cost: *const c_void,
    pub cohort_worth_stored:
        Option<unsafe extern "C" fn(*const *const CSiftAggSpec, c_int, f64, f64) -> bool>,
}

/// C-ABI mirror of `SiftZoneOps` (`src/core/store/ops.h`, size 64).
#[repr(C)]
pub struct CSiftZoneOps {
    pub table_text: bool,
    pub table_star: bool,
    pub table_json: bool,
    _pad: u8,
    pub batch_cols: c_int,
    pub in_keys_max: u32,
    _pad2: u32,
    pub compile_quals: Option<
        unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut HostMemCtx) -> *mut c_void,
    >,
    pub bind_quals: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void)>,
    pub quals_keys: *const c_void,
    pub scan_table: *const c_void,
    pub scan_run: *const c_void,
    pub scan_arms: *const c_void,
}

/// C-ABI mirror of `SiftStoreParOps` (`src/core/store/ops.h`, size 96).
#[repr(C)]
pub struct CSiftStoreParOps {
    pub begin: Option<
        unsafe extern "C" fn(
            *const CSiftAggSpec,
            *mut c_void,
            *mut c_void,
            *mut c_void,
            c_int,
            *const c_void,
            *mut c_void,
            *mut CSiftAggScanStats,
            *mut c_void,
            *mut c_void,
            Option<
                unsafe extern "C" fn(
                    *mut c_void,
                    *const CSiftBatchSel,
                    *const *mut CSiftVec,
                    *const *mut CSiftVec,
                ),
            >,
            *mut c_void,
        ) -> *mut c_void,
    >,
    pub plan: Option<unsafe extern "C" fn(*mut c_void, *const c_void, *mut CSiftParPlan)>,
    pub morsel_begin: Option<unsafe extern "C" fn(*mut c_void, *const u64, u32)>,
    pub morsel: Option<
        unsafe extern "C" fn(*mut c_void, *mut CSiftAggGroup, *const CSiftParPartHdr, u32, u32),
    >,
    pub unmatched: Option<unsafe extern "C" fn(*mut c_void)>,
    pub end: Option<unsafe extern "C" fn(*mut c_void)>,
    pub zones:
        Option<unsafe extern "C" fn(*mut c_void, *const CSiftParPlan, i16, *mut c_void) -> bool>,
    pub source_plan: *const c_void,
    pub plan_window: Option<unsafe extern "C" fn() -> usize>,
    pub plan_stream: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const c_void,
            usize,
            Option<unsafe extern "C" fn(*mut c_void, *const CSiftParPlan)>,
            *mut c_void,
        ),
    >,
    pub morsel_begin_stream: Option<
        unsafe extern "C" fn(
            *mut c_void,
            Option<unsafe extern "C" fn(*mut c_void, u64) -> bool>,
            *mut c_void,
        ),
    >,
    pub morsel_set_cdview: Option<
        unsafe extern "C" fn(
            *mut c_void,
            Option<unsafe extern "C" fn(*mut c_void, u32, *mut HostMemCtx) -> *mut c_void>,
            *mut c_void,
        ),
    >,
}

/// C-ABI mirror of `SiftJsonbOps` (`src/core/store/ops.h`, size 160).
#[repr(C)]
pub struct CSiftJsonbOps {
    pub key_leaf: *const c_void,
    pub member_leaf: *const c_void,
    _flags0: [u8; 8],
    pub paths_plan_cheap: *const c_void,
    pub paths_exact: *const c_void,
    pub recordset_exact: *const c_void,
    pub float8_paths_bounded: *const c_void,
    _flags1: [u8; 16],
    pub path_declared: *const c_void,
    pub unnest_run: *const c_void,
    pub unnest_arms: *const c_void,
    pub unnest_two_level: *const c_void,
    pub unnest_two_level_multi: *const c_void,
    pub two_lookup_distinct_ok: *const c_void,
    pub two_gran_set_new: *const c_void,
    pub two_scope_eligible: *const c_void,
    pub two_stream_specs: *const c_void,
    pub two_scope_level: *const c_void,
    pub unnest_par: *const CSiftStoreParOps,
}

/// C-ABI mirror of `SiftStoreOps` (`src/core/store/ops.h`, size 176).
#[repr(C)]
pub struct CSiftStoreOps {
    pub name: *const c_char,
    pub any_am: bool,
    _pad: [u8; 7],
    pub owns_rel: *const c_void,
    pub schema: Option<unsafe extern "C" fn(u32, bool, *mut CSiftStoreSchema) -> bool>,
    pub stats: *const c_void,
    pub open: *const c_void,
    pub leaf_holds: *const c_void,
    pub card_view: *const c_void,
    pub cached_open: *const c_void,
    pub range_prune: *const c_void,
    pub card_leaf: *const c_void,
    pub delta: *const c_void,
    pub order: *const CSiftOrderOps,
    pub preagg: *const CSiftPreaggOps,
    pub scope: *const c_void,
    pub hybrid: *const c_void,
    pub gpu: *const c_void,
    pub zone: *const CSiftZoneOps,
    pub dict: *const c_void,
    pub par: *const CSiftStoreParOps,
    pub jsonb: *const CSiftJsonbOps,
    pub conn: *const c_void,
}

/// C-ABI mirror of `SiftSpoolArena` (`src/core/spool.h`, size 40).
#[repr(C)]
pub struct CSiftSpoolArena {
    pub lock: u8,
    _pad: [u8; 7],
    pub next: usize,
    pub free: usize,
    pub live: AtomicU64,
    pub nblocks: usize,
}

/// C-ABI mirror of `SiftSpoolRef` (`src/core/spool.h`, size 24).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftSpoolRef {
    pub len: u64,
    pub mem: u64,
    pub first: usize,
}

/// C-ABI mirror of `SiftF2Bound` (`src/core/scan_types.h`, size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftF2Bound {
    pub active: bool,
    pub desc: bool,
    pub nulls_first: bool,
    pub ties: bool,
    pub worst_null: bool,
    _pad: [u8; 3],
    pub value: i64,
}

/// C-ABI mirror of `SiftAggAggPrice` (`src/agg/cost/card.h`, size 128).
#[repr(C)]
pub struct CSiftAggAggPrice {
    _head: [u8; 88],
    pub rows_in_units: f64,
    pub budget_rows: f64,
    pub granule_rows: f64,
    pub answered: f64,
    _tail: [u8; 8],
}

/// C-ABI mirror of `SiftColCardStats` (`src/agg/cost/card_est.h`, size 512).
#[repr(C)]
pub struct CSiftColCardStats {
    _head: [u8; 8],
    pub total_rows: u64,
    pub null_rows: u64,
    _mid: [u8; 8],
    pub unheld_rows: u64,
    _tail: [u8; 472],
}

/// C-ABI mirror of `SiftCardStatsView` (`src/agg/cost/card_est.h`, size 136).
#[repr(C)]
pub struct CSiftCardStatsView {
    _head: [u8; 24],
    pub ncols: u32,
    _mid: [u8; 20],
    pub cols: *const CSiftColCardStats,
    _ptrs: [usize; 4],
    pub ensure_col: Option<unsafe extern "C" fn(*const CSiftCardStatsView, u32)>,
    _tail: [u8; 40],
}

/// C-ABI mirror of `SiftScopeMemberWeight` (`src/agg/scope/scope.h`, size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopeMemberWeight {
    pub member: u64,
    pub count: u32,
    pub _pad: u32,
}

/// C-ABI mirror of `SiftScopeWeights` (`src/agg/scope/scope.h`, size 96).
#[repr(C)]
pub struct CSiftScopeWeights {
    pub col: CSiftAggCol,
    pub _pad0: [u8; 4],
    pub cmp: *const c_void,
    pub hash: *const c_void,
    pub entries: *mut CSiftScopeMemberWeight,
    pub mask: u32,
    pub typlen: i16,
    pub byval: bool,
    pub _pad1: [u8; 17],
}

/// C-ABI mirror of `SiftAggInCol` (`src/agg/batch_source.h`, size 40, align 8).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggInCol {
    pub attno: i16,
    pub _pad0: u16,
    pub typid: u32,
    pub vtype: u32,
    pub scale: i16,
    pub prec: u8,
    pub _pad1: u8,
    pub path: *const c_void,
    pub numeric_match: *const c_void,
    pub jsonb_cast: bool,
    pub jint: bool,
    pub _pad2: [u8; 6],
}

/// C-ABI mirror of `SiftAggInput` (`src/agg/batch_source.h`, size 10632, align 8).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftAggInput {
    pub indexoid: u32,
    pub is_table: bool,
    _pad0: [u8; 71],
    pub ncols: c_int,
    pub col: [CSiftAggInCol; 256],
    _tail: [u8; 312],
}

/// C-ABI mirror of `SiftAggRelSource` (`src/agg/source_rel.h`, size 10664).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftAggRelSource {
    pub reloid: u32,
    pub heapoid: u32,
    pub is_table: bool,
    _pad0: [u8; 3],
    pub scan_relid: u32,
    pub input: CSiftAggInput,
    pub ix: *mut c_void,
    pub part_att: *const i16,
}

/// C-ABI mirror of `SiftTournKey` (`src/agg/topn/tourn.h`, size 2).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTournKey {
    pub desc: bool,
    pub nulls_first: bool,
}

/// C-ABI mirror of `SiftTournSpec` (`src/agg/topn/tourn.h`, size 40).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTournSpec {
    pub nkeys: u8,
    pub keys: [CSiftTournKey; SIFT_TOURN_MAX_KEYS],
    pub _pad0: [u8; 7],
    pub offset: u64,
    pub limit: u64,
    pub with_ties: bool,
    pub _pad1: [u8; 7],
}

/// C-ABI mirror of `SiftTopNWinRow` (`src/agg/topn/tourn.h`, size 56).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTopNWinRow {
    pub key: [i64; SIFT_TOURN_MAX_KEYS],
    pub tid: u64,
    pub part_slot: u32,
    pub local_g: u16,
    pub row_ord: u16,
    pub nulls: u8,
    pub pad: [u8; 7],
}

/// C-ABI mirror of `SiftTournOps` (`src/agg/topn/tourn.h`, size 24).
#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct CSiftTournOps {
    pub expand: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_void)>,
    pub frontier_next: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_void)>,
    pub scan: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_void)>,
}

/// C-ABI mirror of `SiftTournStats` (`src/agg/topn/tourn.h`, size 144).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTournStats {
    pub frontier_pushes: u64,
    pub frontier_pops: u64,
    pub frontier_comparisons: u64,
    pub frontier_tokens: u32,
    pub frontier_capacity: u32,
    pub frontier_bytes: usize,
    pub source_bytes: usize,
    pub source_live: usize,
    pub tie_bytes: usize,
    pub unsorted_granules: u64,
    pub key_rows: u64,
    pub simd_pruned_rows: u64,
    pub secondary_rows_decoded: u64,
    pub partitions_pruned: u64,
    pub parts_pruned: u64,
    pub granules_pruned: u64,
    pub granules_scanned: u64,
    pub strides_skipped: u64,
    pub early_terminated: bool,
    _pad: [u8; 7],
}

/// C-ABI mirror of `SiftAggSkipStats` (`src/agg/topn/topn.h`, size 24).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggSkipStats {
    pub partitions: u64,
    pub parts: u64,
    pub granules: u64,
}

/// C-ABI mirror of `SiftAggTopNDevice` (`src/agg/topn/topn.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggTopNDevice {
    pub cand: *const c_void,
    pub ncand: u32,
    pub _pad0: u32,
    pub skip: *const u64,
    pub nskip: c_int,
    pub _pad1: u32,
}

/// C-ABI mirror of `SiftAggTopNSpec` (`src/agg/topn/topn.h`, size 320).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftAggTopNSpec {
    pub indexoid: u32,
    pub is_table: bool,
    _pad0: [u8; 3],
    pub rti: u32,
    pub nkeys: c_int,
    pub key: [CSiftAggCol; SIFT_TOURN_MAX_KEYS],
    pub order: [CSiftTournKey; SIFT_TOURN_MAX_KEYS],
    pub sortop: [u32; SIFT_TOURN_MAX_KEYS],
    pub collation: [u32; SIFT_TOURN_MAX_KEYS],
    pub keyexpr: [*mut c_void; SIFT_TOURN_MAX_KEYS],
    pub limit: *mut c_void,
    pub offset: *mut c_void,
    pub rows: u64,
    pub skip: u64,
    pub with_ties: bool,
    pub skips_offset: bool,
    _pad1: [u8; 6],
    pub desc: *mut c_void,
    pub serial_because: *const c_char,
}

/// C-ABI mirror of `SiftAggTopNSource` (`src/agg/topn/topn.h`, size 96).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftAggTopNSource {
    pub ops: CSiftTournOps,
    pub src: *mut c_void,
    pub device: Option<unsafe extern "C" fn(*mut c_void, *const CSiftAggTopNDevice)>,
    pub seed: Option<unsafe extern "C" fn(*mut c_void, *mut c_void)>,
    pub fetch: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const CSiftTopNWinRow,
            *const i16,
            c_int,
            *mut u64,
            *mut bool,
        ) -> bool,
    >,
    pub close: Option<unsafe extern "C" fn(*mut c_void)>,
    pub fetches: Option<unsafe extern "C" fn(*mut c_void) -> u64>,
    pub skips: *const CSiftAggSkipStats,
    pub skipped: u64,
    pub unsorted_f2: bool,
    pub global_order: bool,
    pub _pad: [u8; 6],
}

/// C-ABI mirror of `SiftTopNWinBatch` (`src/agg/topn/win_batch.h`, size 2080).
#[repr(C)]
pub struct CSiftTopNWinBatch {
    pub mcx: *mut HostMemCtx,
    pub min_slot: *mut c_void,
    pub tups: [*mut c_void; SIFT_WIN_BATCH_CAP],
    pub count: c_int,
    pub at: c_int,
    pub eof: bool,
    _pad: [u8; 7],
}

/// C-ABI mirror of `SiftAggGpu` (`src/agg/gpu.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftAggGpu {
    pub run: *mut c_void,
    pub _rest: [u64; 3],
}

/// C-ABI mirror of `SiftAggSplitQuals` (`src/agg/source_quals.h`, size 41632).
#[repr(C)]
pub struct CSiftAggSplitQuals {
    pub machine: [u8; 41616],
    pub has_machine: bool,
    _pad: [u8; 7],
    pub text: *mut c_void,
}

/// C-ABI mirror of `SiftAggPinCol` (`src/agg/par/pinrun.h`, size 8).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggPinCol {
    pub leaf: c_int,
    pub plain_int: bool,
    _pad: [u8; 3],
}

/// C-ABI mirror of `SiftAggPinDesc` (`src/agg/par/pinrun.h`, size 152).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftAggPinDesc {
    pub name: *const c_char,
    pub gs: CSiftParGroupSpec,
    pub leaf: *const c_int,
    pub nleaves: c_int,
    pub _pad: u32,
    pub scratch_bytes: usize,
    pub prepare: Option<unsafe extern "C" fn(*mut c_void, *mut HostMemCtx, c_int)>,
    pub fill: Option<
        unsafe extern "C" fn(
            *mut c_void,
            c_int,
            *const c_void,
            *mut CSiftArena,
            *mut CSiftParGroupBatch,
            *mut CSiftErr,
        ) -> bool,
    >,
    pub fold: Option<unsafe extern "C" fn(*mut c_void, *const CSiftParGroupRow)>,
    pub arg: *mut c_void,
    pub bulk: *mut CSiftAggGroup,
}

/// C-ABI mirror of `ParQual` (`src/agg/par/qual.h`, size 80).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CParQual {
    pub kind: u32,
    pub at: c_int,
    pub op: c_int,
    _pad: u32,
    pub ival: i64,
    pub text: [u8; 56],
}

/// C-ABI mirror of `SiftWinFrameSpec` (`src/agg/win/func.h`, size 12).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWinFrameSpec {
    pub range: bool,
    pub rows_frame: bool,
    pub _pad: [u8; 2],
    pub frame_start: i32,
    pub frame_end: i32,
}

/// C-ABI mirror of `SiftWinShapeFunc` (`src/agg/plan/shape.h`, size 12).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWinShapeFunc {
    pub kind: u32,
    pub arg_type: u32,
    pub has_filter: bool,
    pub known: bool,
    pub _pad: [u8; 2],
}

/// C-ABI mirror of `SiftWinShape` (`src/agg/plan/shape.h`, size 24).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftWinShape {
    pub nfuncs: c_int,
    pub _pad0: u32,
    pub func: *const CSiftWinShapeFunc,
    pub frame_from_start: bool,
    pub window_mode: bool,
    pub topk: bool,
    pub _pad1: [u8; 5],
}

/// C-ABI mirror of `TwoArm` (`src/agg/two/plan_int.h`, size 40).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CTwoArm {
    pub rel: *mut c_void,
    pub sub: *mut c_void,
    pub cols: *mut c_void,
    pub id: *mut c_void,
    pub path: *mut c_void,
}

/// C-ABI mirror of `TwoDim` (`src/agg/two/plan_int.h`, size 80).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CTwoDim {
    pub rel: *mut c_void,
    pub rels: *mut c_void,
    pub path: *mut c_void,
    pub kind: u32,
    _pad: u32,
    pub cell_keys: *mut c_void,
    pub spine_keys: *mut c_void,
    pub ops: *mut c_void,
    pub colls: *mut c_void,
    pub null_safe: *mut c_void,
    pub match_quals: *mut c_void,
}

/// C-ABI mirror of `TwoPlan` (`src/agg/two/plan_int.h`, size 160).
#[repr(C)]
pub struct CTwoPlan {
    pub root: *mut c_void,
    pub input: *mut c_void,
    pub rel: *mut c_void,
    pub srti: u32,
    pub ndims: c_int,
    pub dim: *mut CTwoDim,
    pub post_quals: *mut c_void,
    pub ncols: c_int,
    pub narms: c_int,
    pub arm_capacity: c_int,
    _pad0: u32,
    pub arm: *mut CTwoArm,
    pub spec: *mut CSiftAggSpec,
    pub inputs: *mut c_void,
    pub dist_bases: *mut c_void,
    pub scan_tlist: *mut c_void,
    pub group_exprs: *mut c_void,
    pub sorted: bool,
    _pad1: [u8; 7],
    pub sort: *mut c_void,
    pub sort_clauses: *mut c_void,
    pub why_code: u32,
    _pad2: u32,
    pub why: *mut c_char,
    pub candidate: bool,
    _pad3: [u8; 7],
}

/// C-ABI mirror of `SiftTextSlot` (`src/agg/group/ext.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftTextSlot {
    pub n: i64,
    pub v0: u64,
    pub v1: i64,
    pub pad: u64,
}

/// C-ABI mirror of `AggGen` (`src/agg/gen/gen.h`, size 112).
#[repr(C)]
pub struct CAggGen {
    _head: [u8; 64],
    pub agg: *mut *mut u8,
    pub limit: u64,
    _tail: [u8; 32],
}

pub(crate) const AGG_GEN_ONE_SORTED_OFF: usize = 191;

/// C-ABI mirror of `SiftParCfg` (`src/core/par/morsel.h`, size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParCfg {
    pub mode: u32,
    pub nthreads: u32,
    pub items: u32,
    pub ring_slots: u32,
}

/// C-ABI mirror of `SiftRecBuf` (`src/agg/ht/rec.h`, size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftRecBuf {
    pub p: *mut u8,
    pub cap: usize,
}
