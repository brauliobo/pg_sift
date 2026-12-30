//! Pure-Rust C-ABI leaf output structs for Format 2 root operations (`#![forbid(unsafe_code)]`).

#[repr(C)]
#[derive(Debug, Default)]
pub struct RootScopeMapKey {
    pub loaded: bool,
    pub ord: u16,
    pub meta_gen: u64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct RootReadScopeMap {
    pub found: bool,
    pub has_bins: bool,
    pub schema_hash: u32,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct RootUpgradeInfo {
    pub eligible: bool,
    pub minor: u16,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct RootRelLocator {
    pub spc_oid: u32,
    pub db_oid: u32,
    pub rel_number: u32,
    pub temporary: bool,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct RootTryMetaLock {
    pub locked: bool,
    pub buf: i32,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct RootNewFormat {
    pub minor: u16,
    pub block_size: usize,
    pub modern: bool,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct RootErrorNote {
    pub sqlstate: u32,
    pub ts: i64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct RootRefreshInfo {
    pub ts: i64,
    pub recovery: bool,
    pub derived: bool,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct RootHookRelops {
    pub relid: u32,
    pub subid: u32,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct RootRelIds {
    pub relid: u32,
    pub subid: u32,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct RootPhysicalIndex {
    pub physical: bool,
    pub oid: u32,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct RootRenameHash {
    pub renamed: u32,
    pub original: u32,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct RootSchemaHash {
    pub holds_rows: bool,
    pub hash: u32,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct RootRelSizes {
    pub preagg: usize,
    pub kll: usize,
    pub identity: usize,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct RootTimeValue {
    pub found: bool,
    pub expression: bool,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct RootIndexSize {
    pub ncols: i32,
    pub blocks: u32,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct RootJournalInfo {
    pub index_oid: u32,
    pub heap_oid: u32,
    pub tracking: bool,
    pub has_origin: bool,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct RootNativeOrder {
    pub nkeys: i32,
    pub eligible: bool,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct RootDefFields {
    pub col_type: u8,
    pub lane: u8,
    pub kind: u8,
    pub flags: u16,
    pub path_empty: bool,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct RootAutoPaths {
    pub pending: bool,
    pub paths_pending: bool,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct RootCompareShape {
    pub nargs: i32,
    pub nkeys: i32,
    pub present: bool,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct RootCompareTypes {
    pub left_type: u32,
    pub right_type: u32,
    pub matches: bool,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct RootCardRange {
    pub has_range: bool,
    pub min_value: i64,
    pub max_value: i64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct RootArrayValues {
    pub length: f64,
    pub fits: bool,
    pub count: i32,
}

#[repr(C)]
#[derive(Debug, Default)]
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
#[derive(Debug, Default)]
pub struct RootTakeTid {
    pub spc_oid: u32,
    pub db_oid: u32,
    pub rel_number: u32,
    pub tid: u64,
    pub cid: u32,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct RootBeginMemo {
    pub heap_oid: u32,
    pub index_oid: u32,
    pub generation: u64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct RootExtractKey {
    pub held: bool,
    pub has_bounds: bool,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct RootChainTid {
    pub heap_only: bool,
    pub hi: u16,
    pub offset: u16,
    pub lo: u16,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct RootFlushDelete {
    pub xid: u32,
    pub subid: u32,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct RootHearInfo {
    pub whole: bool,
    pub deaf: bool,
    pub tracking: bool,
    pub witness: u32,
    pub xmin: u32,
}

#[repr(C)]
#[derive(Debug, Default)]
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
#[derive(Debug, Default)]
pub struct RootHearState {
    pub init: bool,
    pub track_on: bool,
    pub has_hear: bool,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct RootXidBounds {
    pub oldest: u32,
    pub next: u64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct RootSnapshotInfo {
    pub serializable: bool,
    pub mvcc: bool,
    pub inline_seal: bool,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct RootSealEligibility {
    pub eligible: bool,
    pub oid: u32,
    pub now: i64,
    pub nap_us: i64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct RootReadiness {
    pub valid: bool,
    pub can_inline: bool,
    pub index_out: bool,
    pub ended: bool,
    pub pending: bool,
}
