use core::ffi::c_void;
pub use sift_f2_wire::root_outputs::{
    RootArrayValues, RootAutoPaths, RootBeginMemo, RootCardRange, RootChainTid, RootCompareShape,
    RootCompareTypes, RootDefFields, RootErrorNote, RootExtractKey, RootFlushDelete, RootHearInfo,
    RootHearState, RootHookRelops, RootIndexSize, RootJournalInfo, RootNativeOrder, RootNewFormat,
    RootNoteTid, RootOriginEvidence, RootPhysicalIndex, RootReadScopeMap, RootReadiness,
    RootRefreshInfo, RootRelIds, RootRelLocator, RootRelSizes, RootRenameHash, RootSchemaHash,
    RootScopeMapKey, RootSealEligibility, RootSnapshotInfo, RootTakeTid, RootTimeValue,
    RootTryMetaLock, RootUpgradeInfo, RootXidBounds,
};
#[repr(C)]
#[derive(Default)]
pub struct RootCacheEnv {
    pub spc_oid: u32,
    pub db_oid: u32,
    pub rel_number: u32,
    pub inval: u64,
    pub cid: u32,
    pub memo_cx: *mut sift_abi::HostMemCtx,
    pub plan_id: u64,
    pub is_unique: bool,
    pub stress: bool,
}
#[cfg(feature = "testing")]
#[repr(C)]
#[derive(Default)]
pub struct RootTestInitHash {
    pub idx: *mut sift_abi::HostRel,
    pub hash: u32,
}
#[cfg(feature = "testing")]
#[repr(C)]
#[derive(Default)]
pub struct RootTestTrackXid {
    pub idx: *mut sift_abi::HostRel,
    pub heap: *mut sift_abi::HostRel,
    pub snap: *mut sift_abi::HostSnap,
}
#[cfg(feature = "testing")]
#[repr(C)]
#[derive(Default)]
pub struct RootTestSeal {
    pub idx: *mut sift_abi::HostRel,
    pub heap: *mut sift_abi::HostRel,
    pub is_null: bool,
    pub allow_rearm: bool,
    pub ts: i64,
}
#[repr(C)]
#[derive(Default)]
pub struct RootSealOpen {
    pub has_top_xid: bool,
    pub workers_off: bool,
    pub keep: bool,
    pub heap: *mut sift_abi::HostRel,
    pub idx: *mut sift_abi::HostRel,
    pub top_xid: u32,
}
#[repr(C)]
#[derive(Default)]
pub struct RootBuildRel {
    pub defs: *mut c_void,
    pub is_json: *mut bool,
}
#[repr(C)]
#[derive(Default)]
pub struct RootJsonKey {
    pub doc: *mut sift_abi::handles::Jsonb,
    pub found: bool,
}
#[repr(C)]
#[derive(Default)]
pub struct RootMakeRow {
    pub detoasted: *mut c_void,
    pub schema: *mut c_void,
    pub vals: *mut c_void,
    pub elems: *mut c_void,
    pub tid: u64,
    pub det: u64,
    pub no_roots: bool,
}
#[repr(C)]
#[derive(Default)]
pub struct RootBoundsSpec {
    pub f: *mut c_void,
    pub nsort: i32,
    pub first_time: i32,
    pub second_time: i32,
    pub key_sig: u32,
}
#[repr(C)]
#[derive(Default)]
pub struct RootStageRow {
    pub r: *mut c_void,
    pub rowcxt: *mut sift_abi::HostMemCtx,
    pub stage: *mut sift_abi::HostTransactionStage,
    pub source: i32,
    pub tid: u64,
}
#[repr(C)]
#[derive(Default)]
pub struct RootOpenParent {
    pub parent: *mut sift_abi::HostRel,
    pub idx: *mut sift_abi::HostRel,
    pub tracking: bool,
}
#[repr(C)]
#[derive(Default)]
pub struct RootScanOpen {
    pub snap: *mut sift_abi::HostSnap,
    pub slot: *mut sift_abi::HostSlot,
}
#[repr(C)]
#[derive(Default)]
pub struct RootPlannerIndexes {
    pub indexes: *mut *mut sift_abi::HostIndexOptInfo,
    pub glob: *mut c_void,
    pub count: i32,
}
#[repr(C)]
#[derive(Default)]
pub struct RootOrderedPaths {
    pub paths: *mut *mut sift_abi::handles::Path,
    pub restrictions: *mut *mut sift_abi::handles::RestrictInfo,
    pub npaths: i32,
    pub nrestrictions: i32,
}
#[repr(C)]
#[derive(Default)]
pub struct RootCostInputs {
    pub irel: *mut sift_abi::HostRel,
    pub glob: *mut c_void,
    pub ncols: i32,
    pub nkeys: i32,
    pub lead_col: i32,
    pub nclauses: i32,
    pub nrest: i32,
    pub index_only: bool,
    pub has_pathkeys: bool,
    pub has_sortopfamily: bool,
    pub has_epoch: bool,
    pub buffers: u32,
    pub max_vals: u32,
    pub max_comp: u32,
    pub random_page_cost: f64,
    pub cpu_operator_cost: f64,
    pub cpu_index_tuple_cost: f64,
    pub seq_page_cost: f64,
    pub index_pages: f64,
    pub f_time: f64,
    pub sel: f64,
    pub f_mark: f64,
    pub rel_tuples: f64,
}
#[repr(C)]
#[derive(Default)]
pub struct RootColumnClauses {
    pub clauses: *mut *mut sift_abi::handles::RestrictInfo,
    pub count: i32,
    pub expr_type: u32,
    pub family: u32,
    pub selectivity: f64,
}
#[repr(C)]
#[derive(Default)]
pub struct RootFilterClause {
    pub kind: i32,
    pub estimate: i64,
    pub equality: bool,
    pub is_const: bool,
    pub use_or: bool,
    pub nonnull: bool,
    pub array: *mut sift_abi::PgNode,
    pub length: u32,
}
#[repr(C)]
#[derive(Default)]
pub struct RootPointClause {
    pub col: i32,
    pub deterministic: bool,
    pub expr: *mut sift_abi::PgNode,
    pub expr_type: u32,
    pub values: u32,
}
#[repr(C)]
#[derive(Default)]
pub struct RootTrigger {
    pub td: *mut c_void,
    pub entry: *mut c_void,
    pub tg_rel: *mut sift_abi::HostRel,
    pub trig_tup: *mut sift_abi::handles::HeapTupleData,
    pub new_tup: *mut sift_abi::handles::HeapTupleData,
    pub entry_cx: *mut sift_abi::HostMemCtx,
    pub old_state: *mut c_void,
    pub is_row: bool,
    pub is_update: bool,
    pub test_no_track: bool,
    pub muted: bool,
    pub index_oid: u32,
    pub generation: u64,
    pub cid: u32,
    pub epoch: u64,
    pub tgoid: u32,
}
#[repr(C)]
#[derive(Default)]
pub struct RootTrackTarget {
    pub index_oid: u32,
    pub spec: *mut c_void,
    pub cells: *mut c_void,
    pub direct: bool,
    pub plain: bool,
    pub journal_att: i16,
}
#[repr(C)]
#[derive(Default)]
pub struct RootPrepareTrack {
    pub info: *mut sift_abi::PgIndexInfo,
    pub estate: *mut sift_abi::PgExecutorState,
    pub slot: *mut sift_abi::HostSlot,
    pub pred: *mut sift_abi::handles::ExprState,
}
#[repr(C)]
#[derive(Default)]
pub struct RootRecursiveTrack {
    pub old: *mut sift_abi::HostMemCtx,
    pub cx: *mut sift_abi::HostMemCtx,
    pub hot: *mut c_void,
}
#[repr(C)]
#[derive(Default)]
pub struct RootLiveTarget {
    pub live: bool,
    pub idx: *mut sift_abi::HostRel,
    pub ready: bool,
}
#[repr(C)]
#[derive(Default)]
pub struct RootCopyTarget {
    pub idx: *mut sift_abi::HostRel,
    pub copy: bool,
    pub skip: bool,
}
#[repr(C)]
#[derive(Default)]
pub struct RootStageOpen {
    pub idx: *mut sift_abi::HostRel,
    pub spec: *mut c_void,
    pub next_tid: *mut c_void,
    pub tid: u64,
    pub next_id: u64,
    pub cmax: u32,
}
#[repr(C)]
#[derive(Default)]
pub struct RootSealState {
    pub ready: bool,
    pub unassignable: bool,
    pub valid: bool,
    pub busy: bool,
    pub now: i64,
    pub heap: *mut sift_abi::HostRel,
}
#[repr(C)]
#[derive(Default)]
pub struct RootOpenHeap {
    pub heap: *mut sift_abi::HostRel,
    pub valid: bool,
}
