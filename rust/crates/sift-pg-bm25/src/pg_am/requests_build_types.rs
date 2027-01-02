//! Shared `#[repr(C)]` request and parallel-build structures for `pg_am::requests_build`.

use super::*;
use crate::SiftSegEntry;
use crate::index_access::host::build::{Bm25aRangesInfo, Bm25aSharedInfo};
use crate::index_access::host::system::Bm25aIndexInfo;
use crate::runs::CSiftSpoolRef;
use crate::seg_abi::CSiftScoreRef;
use sift_bm25::seg_read_plan::CTermCut;
use sift_pg_sys::pg::{
    self, ConditionVariable, IndexInfo, LOCKMODE, ParallelContext, SharedFileSet, TupleTableSlot, shm_toc, slock_t,
};

pub(super) const MAX_MERGE_FANIN: usize = 256;
pub(super) const MAX_RANGES: usize = 64;
pub(super) const SIFT_AV_UNKNOWN: u8 = 0;
pub(super) const SIFT_AV_VALUE: u8 = 1;
pub(super) const SIFT_AV_NULL: u8 = 2;
pub(super) const TSL_FILTER: u16 = 0x04;
pub(super) const LP_REDIRECT: u32 = 2;
pub(super) const INVALID_PROC_NUMBER: c_int = -1;

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(crate) struct ParPaceC {
    pub(super) paced: bool,
    pub(super) wal_only: bool,
    pub(super) tier: c_int,
    pub(super) delay: c_int,
    pub(super) wal_rate: c_int,
    pub(super) bucket_rel: pg::Oid,
    pub(super) queue_rel: pg::Oid,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(crate) struct ParCommonC {
    pub(super) heaprelid: pg::Oid,
    pub(super) indexrelid: pg::Oid,
    pub(super) isconcurrent: bool,
    pub(super) heaplock: LOCKMODE,
    pub(super) indexlock: LOCKMODE,
    pub(super) pace: ParPaceC,
}

#[repr(C)]
pub(crate) struct ParLeaderC {
    pub(super) pcxt: *mut ParallelContext,
    pub(super) aux_workers: c_int,
    pub(super) paced: bool,
    pub(super) snapshot: pg::Snapshot,
    pub(super) shared: *mut Bm25BuildShared,
    pub(super) parts: *mut Bm25BuildPart,
    pub(super) walusage: *mut u8,
    pub(super) bufferusage: *mut u8,
}

#[repr(C)]
pub(crate) struct ParWorkerC {
    pub(super) toc: *mut shm_toc,
    pub(super) shared: *mut Bm25BuildShared,
    pub(super) parts: *mut Bm25BuildPart,
    pub(super) heap: pg::Relation,
    pub(super) index: pg::Relation,
    pub(super) info: *mut IndexInfo,
    pub(super) snapshot: pg::Snapshot,
    pub(super) heaplock: LOCKMODE,
    pub(super) indexlock: LOCKMODE,
    pub(super) restored: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(super) struct BuildRangeRun {
    pub(super) worker: c_int,
    pub(super) id: c_int,
    pub(super) storage: CSiftSpoolRef,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(super) struct BuildRangeSlot {
    pub(super) fin: bool,
    pub(super) ent_read: bool,
    pub(super) post: CSiftSpoolRef,
    pub(super) ent: CSiftSpoolRef,
    pub(super) nterms: u64,
    #[cfg(feature = "testing")]
    pub(super) worker_postings: u64,
    #[cfg(feature = "testing")]
    pub(super) start_bytes: pg::Size,
}

#[repr(C)]
pub(super) struct Bm25BuildRanges {
    pub(super) cv: ConditionVariable,
    pub(super) gen_id: c_int,
    pub(super) closed: bool,
    pub(super) nruns: c_int,
    pub(super) run: [BuildRangeRun; MAX_MERGE_FANIN],
    pub(super) starts: CSiftSpoolRef,
    pub(super) nsegs: c_int,
    pub(super) seg: [SiftSegEntry; MAX_MERGE_FANIN],
    pub(super) score_ref: CSiftScoreRef,
    pub(super) nranges: c_int,
    pub(super) cut: [CTermCut; MAX_RANGES - 1],
    pub(super) next: c_int,
    pub(super) writers: c_int,
    pub(super) stream: bool,
    pub(super) stream_done: c_int,
    pub(super) writer_mem: pg::Size,
    pub(super) external_fst: bool,
    pub(super) fst_claimed: bool,
    pub(super) fst_finished: bool,
    pub(super) fst: CSiftSpoolRef,
    pub(super) fst_estimate: u64,
    pub(super) range: [BuildRangeSlot; MAX_RANGES],
}

#[repr(C)]
pub(crate) struct Bm25BuildShared {
    pub(super) common: ParCommonC,
    pub(super) nparticipants: c_int,
    pub(super) budget: pg::Size,
    pub(super) scan_budget: pg::Size,
    pub(super) spool_offset: pg::Size,
    pub(super) queue_offset: pg::Size,
    pub(super) resident_budget: pg::Size,
    pub(super) unique_offset: pg::Size,
    #[cfg(feature = "testing")]
    pub(super) part_live_offset: pg::Size,
    #[cfg(feature = "testing")]
    pub(super) parts_live: pg::Size,
    pub(super) unique_partitions: c_int,
    pub(super) unique_sources: c_int,
    pub(super) unique_next: c_int,
    pub(super) unique_done: c_int,
    pub(super) fileset: SharedFileSet,
    pub(super) mutex: slock_t,
    pub(super) reltuples: f64,
    pub(super) indexed: f64,
    pub(super) scan_cv: ConditionVariable,
    pub(super) nscanned: c_int,
    pub(super) peak_kb: c_int,
    pub(super) f21: bool,
    pub(super) ranges: Bm25BuildRanges,
}

#[repr(C)]
pub(super) struct Bm25BuildPart {
    pub(super) nruns: c_int,
    pub(super) runs: CSiftSpoolRef,
}

#[repr(C)]
pub(super) struct BuildParLayout {
    pub(super) participants: pg::Size,
    pub(super) partitions: pg::Size,
    pub(super) unique_offset: pg::Size,
    pub(super) parts_offset: pg::Size,
    pub(super) spool_offset: pg::Size,
    pub(super) spool_budget: pg::Size,
    pub(super) queue_offset: pg::Size,
    pub(super) shared_size: pg::Size,
    pub(super) budget: pg::Size,
    pub(super) resident_budget: pg::Size,
}

#[repr(C)]
pub(super) struct DirChangeArg {
    pub(super) fn_cb: Option<unsafe extern "C" fn(*mut u8, *mut u8, *mut u8, *mut u8)>,
    pub(super) arg: *mut u8,
    pub(super) release: *mut u8,
    pub(super) nrelease: c_int,
    pub(super) extra: i32,
    pub(super) immediate: bool,
    pub(super) _pad: [u8; 3],
}

#[repr(C)]
pub(super) struct MetaPageHead {
    pub(super) magic: u32,
    pub(super) format_major: u16,
    pub(super) format_minor: u16,
    pub(super) k1: f32,
    pub(super) b: f32,
    pub(super) analyzer_hash: u32,
    pub(super) flags: u32,
    pub(super) next_gen: u64,
    pub(super) ndocs: u64,
    pub(super) sum_dl: u64,
}

#[repr(C)]
pub(super) struct DirPageHead {
    pub(super) version: u32,
    pub(super) nsegs: u16,
    pub(super) reserved: u16,
}

#[repr(C)]
pub(super) struct DictSubState {
    pub(super) isend: bool,
    pub(super) getnext: bool,
    pub(super) private_state: *mut u8,
}

#[repr(C)]
pub struct VisitPhaseReq {
    pub phase: i64,
}
#[repr(C)]
pub struct IndexInfoReq {
    pub relation: *mut HostRel,
    pub info: *mut Bm25aIndexInfo,
}
#[repr(C)]
pub struct RegConfigReq {
    pub valid: bool,
    pub name: *const c_char,
    pub oid: u64,
}
#[repr(C)]
pub struct ConfigMapReq {
    pub token: i64,
    pub count: i64,
    pub config: u64,
    pub lookup_token: bool,
}
#[repr(C)]
pub struct IncludedColsReq {
    pub keys: i64,
    pub count: i64,
    pub index: *mut HostRel,
    pub types: *mut pg::Oid,
    pub attributes: *mut pg::AttrNumber,
}
#[repr(C)]
pub struct ReadAttrsReq {
    pub rows: i64,
    pub columns: i64,
    pub heap: *mut HostRel,
    pub offsets: *const u16,
    pub attributes: *const pg::AttrNumber,
    pub types: *const pg::Oid,
    pub intlike: *const bool,
    pub values: *mut i64,
    pub status: *mut u8,
    pub slot: *mut TupleTableSlot,
    pub block: u64,
    pub use_table: bool,
}
#[repr(C)]
pub struct LockConflictsReq {
    pub wait: bool,
    pub conflict: bool,
    pub relation: u64,
}
#[repr(C)]
pub struct CheckHeapReq {
    pub heap: *mut HostRel,
}
#[repr(C)]
pub struct BuildProgressReq {
    pub phase: i64,
}
#[repr(C)]
pub struct BuildNoticeReq {
    pub message: *const c_char,
}
#[repr(C)]
pub struct PublishDirReq {
    pub count: i64,
    pub index: *mut HostRel,
    pub segments: *const SiftSegEntry,
}
#[repr(C)]
pub struct PartitionSizeReq {
    pub size: u64,
}
#[repr(C)]
pub struct SharedInfoReq {
    pub shared: *const Bm25BuildShared,
    pub info: *mut Bm25aSharedInfo,
}
#[repr(C)]
pub struct AddCountsReq {
    pub tuples: f64,
    pub indexed: f64,
    pub shared: *mut Bm25BuildShared,
    pub count_worker: bool,
}
#[repr(C)]
pub struct RangesInfoReq {
    pub shared: *mut Bm25BuildShared,
    pub info: *mut Bm25aRangesInfo,
}
#[repr(C)]
pub struct WaitRangesReq {
    pub kind: i64,
    pub argument: i64,
    pub shared: *mut Bm25BuildShared,
}
#[repr(C)]
pub struct RangeLockReq {
    pub action: i64,
    pub argument: i64,
    pub result: i64,
    pub shared: *mut Bm25BuildShared,
}
#[repr(C)]
pub struct PublishRangeReq {
    pub ready: bool,
    pub start: i64,
    pub end: i64,
    pub shared: *mut Bm25BuildShared,
}
#[repr(C)]
pub struct RangeFieldReq {
    pub flag: bool,
    pub action: i64,
    pub index: i64,
    pub field: i64,
    pub number: i64,
    pub shared: *mut Bm25BuildShared,
    pub data: *mut u8,
    pub output: *mut u8,
    pub score: *const CSiftScoreRef,
    pub value: u64,
    pub size: u64,
}
#[repr(C)]
pub struct WorkerBeginOut {
    pub shared: *mut u8,
    pub index: *mut u8,
}
