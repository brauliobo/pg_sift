use super::{ErrorBuf, Handle, Status};
use crate::fold_driver::SiftSrcOpen;
#[cfg(feature = "testing")]
pub use crate::gran::pg_port::sift_cm_filter_counts;
pub use crate::gran::pg_port::{
    sift_cm_gp_phase_visit, sift_cm_gp_visit_read_ranges, sift_cm_gpw_col_stats_finish, sift_cm_gpw_mstats_finish,
    sift_cm_gpw_phase_visit, sift_cm_gpw_preagg_add, sift_cm_gpw_put_str_dict_chunk, sift_cm_gran_part_buf_pad8,
    sift_cm_gran_part_buf_zero, sift_cm_gran_xid_to_fxid,
};
use crate::host::types::agg::{CSiftBatchSel, CSiftVec};
use sift_abi::handles::{
    SiftAggFuseCohort, SiftAggScanArm, SiftAggSource, SiftSrcFold, SiftSrcFoldArgs, SiftSrcFoldState, SiftSrcOpenArg,
};
sift_pg_base::pg_plain_fns! {
    pub sift_cm_range_attribute(p0: Handle, i1: i64) -> CmRangeAttribute => {
        let rel = p0.cast::<sift_pg_sys::pg::RelationData>();
        let is_index = (*(*rel).rd_rel).relkind == b'i' as core::ffi::c_char;
        let type_oid = if !is_index && i1 > 0 { u64::from((*sift_pg_sys::pg::TupleDescAttr((*rel).rd_att, (i1 - 1) as usize)).atttypid) } else { 0 };
        CmRangeAttribute { is_index, type_oid }
    };
}
sift_pg_base::pg_extern! {
    pub fn sift_cm_fold_arm(arms: *const SiftAggScanArm, i0: i64, common: *const SiftSrcFoldArgs, open_fn: SiftSrcOpen, open_arg: *mut SiftSrcOpenArg, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_arm_count(cohort: *mut SiftAggFuseCohort) -> i64;
    pub fn sift_cm_fold_batch(p0: *mut SiftSrcFold, p1: *const sift_abi::handles::SiftAggBatch) -> CmFoldBatch;
    pub fn sift_cm_fold_bind(p0: *mut SiftSrcFold, out: *mut bool, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_union_rows(f: *mut SiftSrcFold, rows: u64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_refuse_nan(f: *mut SiftSrcFold, column: u64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_chunk(stats: *mut sift_abi::handles::SiftAggScanStats, p1: *const sift_abi::handles::SiftTidBridge);
    pub fn sift_cm_fold_close(src: *mut SiftAggSource, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_columns(p0: *mut SiftSrcFold, p1: *const sift_abi::handles::SiftAggBatch) -> CmFoldColumns;
    pub fn sift_cm_fold_count(p0: *mut SiftSrcFold, u0: u64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_counts(p0: *mut SiftSrcFold, p1: *mut SiftAggSource, has_raise: bool, rcol: i64, rtag: u64, p2: *mut u64, cur: *mut u64, out: *mut bool, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_create(args: *const SiftSrcFoldArgs, p1: *mut sift_abi::HostMemCtx, p2: *mut SiftSrcFoldState, own: *mut sift_abi::handles::SiftRsOwned, out_p4: *mut *mut SiftSrcFold, out_p5: *mut *mut sift_abi::HostMemCtx, out_b0: *mut bool, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_derive(p0: *mut SiftSrcFold, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_drain(p0: *mut SiftSrcFold, p1: *mut SiftAggSource, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_drain_info(p0: *mut SiftSrcFold) -> CmFoldDrainInfo;
    pub fn sift_cm_fold_emit(p0: *mut SiftSrcFold, b_n: u64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_filter(p0: *mut SiftSrcFold, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_finish(p0: *mut SiftSrcFold, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_gate(p0: *mut SiftSrcFold, allowed: *mut u64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_gates(fold: *mut SiftSrcFold, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_heap_quals(indexqual: *const sift_abi::PgList, host: *mut sift_abi::HostRel, out: *mut *mut sift_abi::PgList, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_open(p0: *mut SiftSrcFold, open_fn: SiftSrcOpen, open_arg: *mut SiftSrcOpenArg, out: *mut *mut SiftAggSource, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_prefix(p0: *mut SiftSrcFold, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_scan_end(p0: *mut SiftSrcFold, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_scan_quals(nkeys: i64, keys: *mut sift_pg_base::sys::pg::ScanKeyData, p0: *mut sift_abi::HostRel, out: *mut *mut sift_abi::PgList, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_state(p0: *mut SiftSrcFold) -> *mut SiftSrcFoldState;
    pub fn sift_cm_fold_uncast(p0: *mut SiftSrcFold, p1: *mut CSiftBatchSel, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_update_stats(p0: *mut SiftSrcFold, p1: *const u64);
    pub fn sift_cm_fold_vectors(p0: *mut SiftSrcFold, old_cx: *mut sift_abi::HostMemCtx, eb: ErrorBuf) -> Status;
}
#[repr(C)]
pub struct CmFoldBatch {
    pub selection: *mut CSiftBatchSel,
    pub mask: *const u64,
    pub state: *mut SiftSrcFoldState,
    pub vectors: *mut CSiftVec,
    pub rows: u64,
    pub ncols: i64,
    pub count_only: bool,
    pub prefix: bool,
    pub qualified: bool,
    pub gated: bool,
}
#[repr(C)]
pub struct CmFoldColumns {
    pub columns: *const CSiftVec,
    pub raises: *const *const u64,
    pub tags: *const u64,
    pub scratch: *mut u64,
    pub uncast: bool,
}
#[repr(C)]
pub struct CmFoldDrainInfo {
    pub no_joins: bool,
    pub state: *mut SiftSrcFoldState,
}
#[repr(C)]
pub struct CmRangeAttribute {
    pub is_index: bool,
    pub type_oid: u64,
}
