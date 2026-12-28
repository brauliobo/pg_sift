use core::ffi::c_void;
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
#[repr(C)]
#[derive(Default)]
pub struct RootScopeMapKey {
    pub loaded: bool,
    pub ord: u16,
    pub meta_gen: u64,
}
#[repr(C)]
#[derive(Default)]
pub struct RootReadScopeMap {
    pub found: bool,
    pub has_bins: bool,
    pub schema_hash: u32,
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
pub struct RootUpgradeInfo {
    pub eligible: bool,
    pub minor: u16,
}
#[repr(C)]
#[derive(Default)]
pub struct RootRelLocator {
    pub spc_oid: u32,
    pub db_oid: u32,
    pub rel_number: u32,
    pub temporary: bool,
}
#[repr(C)]
#[derive(Default)]
pub struct RootTryMetaLock {
    pub locked: bool,
    pub buf: i32,
}
#[repr(C)]
#[derive(Default)]
pub struct RootNewFormat {
    pub minor: u16,
    pub block_size: usize,
    pub modern: bool,
}
#[repr(C)]
#[derive(Default)]
pub struct RootErrorNote {
    pub sqlstate: u32,
    pub ts: i64,
}
#[repr(C)]
#[derive(Default)]
pub struct RootRefreshInfo {
    pub ts: i64,
    pub recovery: bool,
    pub derived: bool,
}
#[repr(C)]
#[derive(Default)]
pub struct RootHookRelops {
    pub relid: u32,
    pub subid: u32,
}
#[repr(C)]
#[derive(Default)]
pub struct RootRelIds {
    pub relid: u32,
    pub subid: u32,
}
#[repr(C)]
#[derive(Default)]
pub struct RootPhysicalIndex {
    pub physical: bool,
    pub oid: u32,
}
#[repr(C)]
#[derive(Default)]
pub struct RootRenameHash {
    pub renamed: u32,
    pub original: u32,
}
#[repr(C)]
#[derive(Default)]
pub struct RootSchemaHash {
    pub holds_rows: bool,
    pub hash: u32,
}
#[repr(C)]
#[derive(Default)]
pub struct RootBuildRel {
    pub defs: *mut c_void,
    pub is_json: *mut bool,
}
#[repr(C)]
#[derive(Default)]
pub struct RootRelSizes {
    pub preagg: usize,
    pub kll: usize,
    pub identity: usize,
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
pub struct RootTimeValue {
    pub found: bool,
    pub expression: bool,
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
pub struct RootIndexSize {
    pub ncols: i32,
    pub blocks: u32,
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
pub struct RootJournalInfo {
    pub index_oid: u32,
    pub heap_oid: u32,
    pub tracking: bool,
    pub has_origin: bool,
}
#[repr(C)]
#[derive(Default)]
pub struct RootNativeOrder {
    pub nkeys: i32,
    pub eligible: bool,
}
#[repr(C)]
#[derive(Default)]
pub struct RootDefFields {
    pub col_type: u8,
    pub lane: u8,
    pub kind: u8,
    pub flags: u16,
    pub path_empty: bool,
}
#[repr(C)]
#[derive(Default)]
pub struct RootScanOpen {
    pub snap: *mut sift_abi::HostSnap,
    pub slot: *mut sift_abi::HostSlot,
}
#[repr(C)]
#[derive(Default)]
pub struct RootAutoPaths {
    pub pending: bool,
    pub paths_pending: bool,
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
pub struct RootCompareShape {
    pub nargs: i32,
    pub nkeys: i32,
    pub present: bool,
}
#[repr(C)]
#[derive(Default)]
pub struct RootCompareTypes {
    pub left_type: u32,
    pub right_type: u32,
    pub matches: bool,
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
pub struct RootCardRange {
    pub has_range: bool,
    pub min_value: i64,
    pub max_value: i64,
}
#[repr(C)]
#[derive(Default)]
pub struct RootArrayValues {
    pub length: f64,
    pub fits: bool,
    pub count: i32,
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
pub struct RootNoteTid {
    pub spc_oid: u32,
    pub db_oid: u32,
    pub rel_number: u32,
    pub tid: u64,
    pub subid: u32,
    pub cid: u32,
    pub work_mem_kb: i32,
    pub tracking: bool,
}
#[repr(C)]
#[derive(Default)]
pub struct RootTakeTid {
    pub spc_oid: u32,
    pub db_oid: u32,
    pub rel_number: u32,
    pub tid: u64,
    pub cid: u32,
}
#[repr(C)]
#[derive(Default)]
pub struct RootBeginMemo {
    pub heap_oid: u32,
    pub index_oid: u32,
    pub generation: u64,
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
pub struct RootExtractKey {
    pub held: bool,
    pub has_bounds: bool,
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
pub struct RootChainTid {
    pub heap_only: bool,
    pub hi: u16,
    pub offset: u16,
    pub lo: u16,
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
pub struct RootFlushDelete {
    pub xid: u32,
    pub subid: u32,
}
#[repr(C)]
#[derive(Default)]
pub struct RootHearInfo {
    pub whole: bool,
    pub deaf: bool,
    pub tracking: bool,
    pub witness: u32,
    pub xmin: u32,
}
#[repr(C)]
#[derive(Default)]
pub struct RootOriginEvidence {
    pub found: bool,
    pub in_service: bool,
    pub ok: bool,
    pub ric: bool,
    pub first: u32,
    pub second: u32,
    pub trigger: u32,
    pub whole_address: bool,
}
#[repr(C)]
#[derive(Default)]
pub struct RootHearState {
    pub init: bool,
    pub track_on: bool,
    pub has_hear: bool,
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
pub struct RootXidBounds {
    pub oldest: u32,
    pub next: u64,
}
#[repr(C)]
#[derive(Default)]
pub struct RootSnapshotInfo {
    pub serializable: bool,
    pub mvcc: bool,
    pub inline_seal: bool,
}
#[repr(C)]
#[derive(Default)]
pub struct RootSealEligibility {
    pub eligible: bool,
    pub oid: u32,
    pub now: i64,
    pub nap_us: i64,
}
#[repr(C)]
#[derive(Default)]
pub struct RootOpenHeap {
    pub heap: *mut sift_abi::HostRel,
    pub valid: bool,
}
#[repr(C)]
#[derive(Default)]
pub struct RootReadiness {
    pub valid: bool,
    pub can_inline: bool,
    pub index_out: bool,
    pub ended: bool,
    pub pending: bool,
}
