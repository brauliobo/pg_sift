use core::ffi::c_char;
use sift_abi::{HostMemCtx, PgNode};

#[repr(C)]
pub(super) struct ScopeMarker {
    pub ord: i32,
    pub member_col: i32,
    pub keys: *mut PgNode,
    pub why: *const c_char,
    pub left: *const c_char,
    pub qual: *mut PgNode,
    pub router: *const sift_abi::handles::SiftScopeRouter,
    pub members: i64,
    pub units_skipped: i64,
}

#[repr(C)]
pub(super) struct ScopeRelation {
    pub schema: *mut c_char,
    pub name: *mut c_char,
    pub a: *mut c_char,
    pub b: *mut c_char,
    pub index_name: *mut c_char,
}
#[repr(C)]
pub(super) struct ScopeSpec {
    pub key_name: *mut c_char,
    pub fk: *mut c_char,
    pub rel: ScopeRelation,
    pub joined: *mut ScopeRelation,
    pub via: *mut ScopeRelation,
    pub cols: *mut sift_pg_sys::pg::List,
    pub max_multiplicity: f64,
    pub text: *mut c_char,
}
#[repr(C)]
pub(super) struct ScopeDeclarations {
    pub n: i32,
    pub items: [*mut ScopeSpec; crate::abi::consts::SIFT_SCOPE_MAX],
}
#[repr(C)]
pub(super) struct MemoRing {
    pub ring: *mut ScopeMemoHeader,
    pub stride: usize,
    pub n: i32,
}
#[repr(C)]
pub(super) struct ScopeMemoHeader {
    pub cx: *mut HostMemCtx,
    pub used: u64,
}
#[repr(C)]
pub(super) struct TextQual {
    pub like: bool,
    pub negate: bool,
    pub shape: u32,
    pub bytes: *const u8,
    pub len: u32,
    pub needle: sift_pg_core::shred::CSiftLikeNeedle,
}
pub(super) use sift_f2_agg::preagg_abi_types::CSiftRefusalCandidate as Candidate;
#[repr(C)]
pub(super) struct Refusal {
    pub arm: *const c_char,
    pub slug: *const c_char,
    pub reason: *const c_char,
    pub candidate: *const c_char,
    pub candidate_oid: u32,
    pub candidate_name: *const c_char,
    pub candidate_am: *const c_char,
    pub cube_ordinal: i32,
    pub scan_cost: f64,
    pub normal_cost: f64,
    pub coverage: f64,
    pub linked_ratio: f64,
}

use crate::plan::abi::star::SIFT_STAR_MAX_KEYS;
use sift_pg_sys::pg as sys;
#[repr(C)]
pub(super) struct LazyIndex {
    cx: *mut HostMemCtx,
    dim_cx: *mut HostMemCtx,
    probe_cx: *mut HostMemCtx,
    heap: *mut sys::RelationData,
    pub index: *mut sys::RelationData,
    pub close_index: bool,
    limit_ps: *mut sys::PlanState,
    iss_ps: *mut sys::PlanState,
    snapshot: *mut sys::SnapshotData,
    pub spec: crate::plan::star::lazy::SiftRsLazySpecPrefix,
    iscan: *mut sys::IndexScanDescData,
    range_iscan: *mut sys::IndexScanDescData,
    can_range: bool,
    range_ge_proc: u32,
    range_le_proc: u32,
    slot: *mut sys::TupleTableSlot,
    best_slot: *mut sys::TupleTableSlot,
    econtext: *mut sys::ExprContext,
    qual: *mut sys::ExprState,
    rd: crate::plan::scope::scan_shell::CStarRead,
    npay: i32,
    pub const_skey: [sys::ScanKeyData; SIFT_STAR_MAX_KEYS],
    pub idx_col: [i16; SIFT_STAR_MAX_KEYS],
    col_to_key: [u8; SIFT_STAR_MAX_KEYS],
    pub key_eq_proc: [u32; SIFT_STAR_MAX_KEYS],
}
#[repr(C)]
pub(super) struct RawStmt {
    tag: sys::NodeTag,
    pub stmt: *mut sys::Node,
    location: i32,
    len: i32,
}
#[repr(C)]
pub(super) struct AggInfo {
    tag: sys::NodeTag,
    pub aggrefs: *mut sys::List,
    pub transno: i32,
}
#[repr(C)]
pub(super) struct IndexClause {
    tag: sys::NodeTag,
    pub rinfo: *mut sys::RestrictInfo,
    indexquals: *mut sys::List,
    lossy: bool,
    pub indexcol: i16,
    indexcols: *mut sys::List,
}
#[repr(C)]
pub(super) struct StatisticExtInfo {
    tag: sys::NodeTag,
    oid: u32,
    inherit: bool,
    rel: *mut sys::RelOptInfo,
    pub kind: u8,
}
