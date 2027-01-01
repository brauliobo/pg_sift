use crate::abi::par::{CSiftParPartHdr, CSiftParPlan, SIFT_TOURN_MAX_KEYS};
use crate::abi::spec::{CSiftAggScanStats, CSiftAggSpec};
use crate::abi::vec::CSiftBatchSel;
use crate::group::abi::CSiftAggGroup;
use crate::group::cmp::CSiftArena;
use crate::par::group_key::{CSiftParGroupRow, CSiftParGroupSpec};
use crate::par::tseries::{CSiftErr, CSiftParGroupBatch};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::shared::exec_vexpr_expr_str::CSiftAggCol;
use core::ffi::{c_char, c_int, c_void};
use core::sync::atomic::AtomicU64;
use sift_abi::{HostMemCtx, HostRel, PgList};
#[macro_export]
macro_rules! c_callback {
    ($($arg:ty),* $(,)? => $ret:ty) => { Option<unsafe extern "C" fn($($arg),*) -> $ret> };
    ($($arg:ty),* $(,)?) => { Option<unsafe extern "C" fn($($arg),*)> };
}
pub use sift_agg_exec::win_topn_abi_types::{
    CSiftAggPinCol, CSiftAggSkipStats, CSiftColCardStats, CSiftTextSlot, CSiftTournKey, CSiftTournStats,
    CSiftWinFrameSpec, CSiftWinShapeFunc,
};
/// C-ABI mirror of `SiftAggScanSrc` (`src/agg/ffi.h`, size 112).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CSiftAggScanSrc {
    pub spec: *const CSiftAggSpec,
    pub heap: *mut HostRel,
    pub index: *mut HostRel,
    pub router: *const sift_abi::handles::SiftScopeRouter,
    pub keys: *mut sift_pg_base::sys::pg::ScanKeyData,
    pub nkeys: c_int,
    _pad0: u32,
    pub rtkeys: *mut sift_pg_base::sys::pg::IndexRuntimeKeyInfo,
    pub nrt: c_int,
    _pad1: u32,
    pub ops: *const CSiftStoreOps,
    pub quals: *mut sift_abi::handles::SiftStoreQuals,
    pub fetch: *mut sift_pg_base::sys::pg::IndexFetchTableData,
    pub fetch_slot: *mut sift_abi::HostSlot,
    pub keep_cx: *mut HostMemCtx,
    pub keep_state: *mut c_void,
}
/// C-ABI mirror of `SiftStoreSchema` (`src/core/store/ops.h`, size 64).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CSiftStoreSchema {
    pub natts: c_int,
    pub is_table: bool,
    pub has_jsonb: bool,
    pub _pad: [u8; 2],
    pub atts: *mut c_void,
    pub leaves: *const c_void,
    pub att_first: *const c_int,
    pub att_nleaves: *const c_int,
    pub att_opfamily: *const u32,
    pub leaf_kinds: *const u32,
    pub leaf_hints: *const u8,
}
sift_pg_base::from_zeros!(CSiftStoreSchema);
/// C-ABI mirror of `SiftOrderOps` (`src/core/store/ops.h`, size 56).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftOrderOps {
    pub sorted_by: Option<unsafe extern "C" fn(u32, bool, *const c_int, c_int) -> bool>,
    pub lead_att: crate::c_callback!(u32, bool => c_int),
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
    pub walk_rows: Option<unsafe extern "C" fn(*const CSiftAggSpec, f64) -> f64>,
    pub topn_open: Option<
        unsafe extern "C" fn(
            *mut sift_abi::PgExecutorState,
            *const CSiftAggTopNSpec,
            *const CSiftAggInput,
            *const c_void,
            *mut PgList,
            *mut CSiftAggTopNSource,
        ) -> bool,
    >,
}
/// C-ABI mirror of `SiftPreaggOps` (`src/core/store/ops.h`, size 40).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftPreaggOps {
    pub keeps_cubes: *const c_void,
    pub answered: *const c_void,
    pub stored_share: *const c_void,
    pub stored_read_cost: *const c_void,
    pub cohort_worth_stored: Option<unsafe extern "C" fn(*const *const CSiftAggSpec, c_int, f64, f64) -> bool>,
}
/// C-ABI mirror of `SiftZoneOps` (`src/core/store/ops.h`, size 64).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftZoneOps {
    pub table_text: bool,
    pub table_star: bool,
    pub table_json: bool,
    _pad: u8,
    pub batch_cols: c_int,
    pub in_keys_max: u32,
    _pad2: u32,
    pub compile_quals:
        Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut HostMemCtx) -> *mut c_void>,
    pub bind_quals: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void)>,
    pub quals_keys: *const (),
    pub scan_table: ZoneScanTable,
    pub scan_run: ZoneScanRun,
    pub scan_arms: *const c_void,
}
pub type PageFn = unsafe extern "C" fn(*mut c_void, *const CSiftParPlan);
pub type StagedDeadFn = unsafe extern "C" fn(*mut c_void, u64) -> bool;
pub type ScanEmit = unsafe extern "C" fn(*mut c_void, *const CSiftBatchSel, *const *mut CSiftVec, *const *mut CSiftVec);
pub type ZoneScanTable = crate::c_callback!(
    *const CSiftAggSpec,
    *mut CSiftAggGroup,
    *mut HostRel,
    *const sift_abi::handles::SiftStoreQuals,
    *mut sift_abi::HostSnap,
    *const u64,
    c_int,
    *mut CSiftAggScanStats,
    *mut sift_abi::handles::SiftAggStarRun,
    *const c_void,
    *mut c_void,
);
pub type ZoneScanRun = crate::c_callback!(
    *const CSiftAggSpec,
    *mut CSiftAggGroup,
    *mut HostRel,
    *mut HostRel,
    *mut sift_pg_base::sys::pg::ScanKeyData,
    c_int,
    *mut sift_abi::HostSnap,
    *const u64,
    c_int,
    *const sift_abi::handles::SiftScopeRouter,
    *mut CSiftAggScanStats,
    *mut sift_abi::handles::SiftAggStarRun,
    *const c_void,
    *mut c_void,
);
#[repr(C)]
#[derive(Debug)]
pub struct CSiftStoreParOps {
    pub begin: Option<
        unsafe extern "C" fn(
            *const CSiftAggSpec,
            *mut HostRel,
            *mut HostRel,
            *mut sift_pg_base::sys::pg::ScanKeyData,
            c_int,
            *const sift_abi::handles::SiftStoreQuals,
            *mut sift_abi::HostSnap,
            *mut CSiftAggScanStats,
            *mut sift_abi::handles::SiftAggStarRun,
            *mut sift_abi::handles::SiftAggRows,
            Option<ScanEmit>,
            *mut c_void,
        ) -> *mut sift_abi::handles::SiftAggScan,
    >,
    pub plan: Option<
        unsafe extern "C" fn(
            *mut sift_abi::handles::SiftAggScan,
            *const sift_abi::handles::SiftScopeRouter,
            *mut CSiftParPlan,
        ),
    >,
    pub morsel_begin: Option<unsafe extern "C" fn(*mut sift_abi::handles::SiftAggScan, *const u64, u32)>,
    pub morsel: Option<
        unsafe extern "C" fn(*mut sift_abi::handles::SiftAggScan, *mut CSiftAggGroup, *const CSiftParPartHdr, u32, u32),
    >,
    pub unmatched: Option<unsafe extern "C" fn(*mut sift_abi::handles::SiftAggScan)>,
    pub end: Option<unsafe extern "C" fn(*mut sift_abi::handles::SiftAggScan)>,
    pub zones: Option<
        unsafe extern "C" fn(
            *mut sift_abi::handles::SiftAggScan,
            *const CSiftParPlan,
            i16,
            *mut crate::shared::f2::scan_unit_zones::CSiftUnitZone,
        ) -> bool,
    >,
    pub source_plan: Option<
        unsafe extern "C" fn(
            *mut sift_abi::PgExecutorState,
            *const sift_abi::handles::SiftAggInput,
            *mut sift_abi::handles::SiftParPlan,
        ),
    >,
    pub plan_window: Option<unsafe extern "C" fn() -> usize>,
    pub plan_stream: Option<
        unsafe extern "C" fn(
            *mut sift_abi::handles::SiftAggScan,
            *const sift_abi::handles::SiftScopeRouter,
            usize,
            Option<PageFn>,
            *mut c_void,
        ),
    >,
    pub morsel_begin_stream:
        Option<unsafe extern "C" fn(*mut sift_abi::handles::SiftAggScan, Option<StagedDeadFn>, *mut c_void)>,
    pub morsel_set_cdview: Option<
        unsafe extern "C" fn(*mut sift_abi::handles::SiftAggScan, core::ptr::NonNull<sift_abi::handles::SiftSpool>),
    >,
}
const _: () = assert!(core::mem::size_of::<CSiftStoreParOps>() == 12 * core::mem::size_of::<usize>());
/// Aggregates a relation joined with the elements of its rows into a group.
pub type UnnestRun = unsafe extern "C" fn(
    *const sift_abi::handles::SiftAggSpec,
    *mut sift_abi::handles::SiftAggGroup,
    *mut HostRel,
    *mut HostRel,
    *mut sift_pg_sys::pg::ScanKeyData,
    c_int,
    *mut sift_abi::HostSnap,
    *const sift_abi::handles::SiftScopeRouter,
    *mut sift_abi::handles::SiftAggScanStats,
    *mut sift_abi::handles::SiftAggStarRun,
);
pub type TwoScopeEligibleFn = unsafe extern "C" fn(*const crate::abi::spec::CSiftAggSpec) -> bool;
/// C-ABI mirror of `SiftJsonbOps` (`src/core/store/ops.h`, size 160).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftJsonbOps {
    pub key_leaf: c_callback!(u32, bool, c_int, *const PgList => c_int),
    pub member_leaf: c_callback!(u32, c_int, *const PgList => c_int),
    pub key_exists: bool,
    pub key_presence: bool,
    pub exact_values: bool,
    pub array_length: bool,
    pub unnest_keys: bool,
    pub paths_plan_cheap: *const c_void,
    pub paths_exact: *const c_void,
    pub recordset_exact: *const c_void,
    pub float8_paths_bounded: *const c_void,
    pub int_casts: bool,
    pub doc_presence: bool,
    pub row_quals: bool,
    pub path_casts: bool,
    pub raise_after_quals: bool,
    pub raise_after_filter: bool,
    pub raise_in_groups: bool,
    pub unnest_raise_rows: bool,
    pub tests_raise_in_groups: bool,
    pub streams: bool,
    pub where_flags: bool,
    pub table_elems: bool,
    pub path_declared: c_callback!(u32, bool, c_int, *const PgList => bool),
    pub unnest_run: Option<UnnestRun>,
    pub unnest_arms: *const c_void,
    pub unnest_two_level: *const c_void,
    pub unnest_two_level_multi: *const c_void,
    pub two_lookup_distinct_ok: *const c_void,
    pub two_gran_set_new: *const c_void,
    pub two_scope_eligible: Option<TwoScopeEligibleFn>,
    pub two_stream_specs: *const c_void,
    pub two_scope_level: *const c_void,
    pub unnest_par: *const CSiftStoreParOps,
}
/// C-ABI mirror of `SiftStoreOps` (`src/core/store/ops.h`, size 176).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftStoreOps {
    pub name: *const c_char,
    pub any_am: bool,
    _pad: [u8; 7],
    pub owns_rel: *const c_void,
    pub schema: Option<unsafe extern "C" fn(u32, bool, *mut CSiftStoreSchema) -> bool>,
    pub stats: Option<unsafe extern "C" fn(u32, bool, *mut c_void) -> bool>,
    pub open: *const c_void,
    pub leaf_holds: c_callback!(u32, bool, c_int, c_int => bool),
    pub card_view: *const c_void,
    pub cached_open: c_callback!(u32 => bool),
    pub range_prune: *const c_void,
    pub card_leaf: *const c_void,
    pub delta: *const c_void,
    pub order: *const CSiftOrderOps,
    pub preagg: *const CSiftPreaggOps,
    pub scope: *const c_void,
    pub hybrid: *const crate::abi::spec::CSiftHybridOps,
    /// The device can read its parts.
    pub gpu: bool,
    pub zone: *const CSiftZoneOps,
    pub dict: *const c_void,
    pub par: *const CSiftStoreParOps,
    pub jsonb: *const CSiftJsonbOps,
    pub conn: *const c_void,
}
/// C-ABI mirror of `SiftSpoolArena` (`src/core/spool.h`, size 40).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftSpoolArena {
    pub lock: u8,
    _pad: [u8; 7],
    pub next: usize,
    pub free: usize,
    pub live: AtomicU64,
    pub nblocks: usize,
}
pub use super::cost::CSiftAggAggPrice;
pub use sift_pg_base::abi::engine::CSiftSpoolRef;
pub use sift_pg_base::abi::shared_types::CSiftF2Bound;
/// C-ABI mirror of `SiftCardStatsView` (`src/agg/ext.h`, size 136).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftCardStatsView {
    _head: [u8; 24],
    pub ncols: u32,
    _mid: [u8; 20],
    pub cols: *const CSiftColCardStats,
    _ptrs: [usize; 4],
    pub ensure_col: Option<unsafe extern "C" fn(*const CSiftCardStatsView, u32)>,
    _tail: [u8; 40],
}
pub use crate::shared::ile_keys_src::CSiftAggRelSource;
pub use crate::shared::plan::abi_unnest::CSiftAggInCol;
pub use crate::shared::plan::expr_lower::CSiftAggInput;
/// C-ABI mirror of `SiftTournSpec` (`src/agg/two/ffi.h`, size 40).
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
pub use crate::win::plan_exports::CSiftTopNWinRow;
/// C-ABI mirror of `SiftTournOps` (`src/agg/two/ffi.h`, size 24).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CSiftTournOps {
    pub expand: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_void)>,
    pub frontier_next: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_void)>,
    pub scan: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_void)>,
}
pub use crate::gpu::query_api::CSiftAggTopNDevice;
/// C-ABI mirror of `SiftAggTopNSpec` (`src/agg/two/ffi.h`, size 320).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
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
    pub limit: *mut sift_abi::PgNode,
    pub offset: *mut sift_abi::PgNode,
    pub rows: u64,
    pub skip: u64,
    pub with_ties: bool,
    pub skips_offset: bool,
    _pad1: [u8; 6],
    pub desc: *mut PgList,
    pub serial_because: *const c_char,
}
sift_pg_base::from_zeros!(CSiftAggTopNSpec);
/// C-ABI mirror of `SiftAggTopNSource` (`src/agg/two/ffi.h`, size 96).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggTopNSource {
    pub ops: CSiftTournOps,
    pub src: *mut u8,
    pub device: Option<unsafe extern "C" fn(*mut c_void, *const CSiftAggTopNDevice)>,
    pub seed: Option<unsafe extern "C" fn(*mut c_void, *mut c_void)>,
    pub fetch: Option<
        unsafe extern "C" fn(*mut c_void, *const CSiftTopNWinRow, *const i16, c_int, *mut u64, *mut bool) -> bool,
    >,
    pub close: Option<unsafe extern "C" fn(*mut c_void)>,
    pub fetches: Option<unsafe extern "C" fn(*mut c_void) -> u64>,
    pub skips: *const CSiftAggSkipStats,
    pub skipped: u64,
    pub unsorted_f2: bool,
    pub global_order: bool,
    pub _pad: [u8; 6],
}
sift_pg_base::from_zeros!(CSiftAggTopNSource);
pub use crate::gpu::query_api::CSiftAggGpu;
/// C-ABI mirror of `SiftAggSplitQuals` (`src/agg/ffi.h`, size 41632).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggSplitQuals {
    pub machine: [u8; 41616],
    pub has_machine: bool,
    _pad: [u8; 7],
    pub text: *mut PgList,
}
sift_pg_base::from_zeros!(CSiftAggSplitQuals);
/// C-ABI mirror of `SiftAggPinDesc` (`src/agg/par/ffi.h`, size 152).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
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
/// C-ABI mirror of `ParQual` (`src/agg/par/ffi.h`, size 80).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CParQual {
    pub kind: u32,
    pub at: c_int,
    pub op: c_int,
    _pad: u32,
    pub ival: i64,
    pub text: [u8; 56],
}
sift_pg_base::from_zeros!(CParQual);
/// C-ABI mirror of `SiftWinShape` (`src/agg/expr/pg.h`, size 24).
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
/// C-ABI mirror of `TwoArm` (`src/agg/two/ffi.h`, size 40).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CTwoArm {
    pub rel: *mut HostRel,
    pub sub: *mut sift_abi::HostPlannerInfo,
    pub cols: *mut PgList,
    pub id: *mut PgList,
    pub path: *mut sift_pg_base::sys::pg::Path,
}
pub use crate::abi::vec::CSiftRecBuf;
pub use crate::generic::eval::CAggGen;
pub use crate::two::abi::{CTwoDim, CTwoPlan};
