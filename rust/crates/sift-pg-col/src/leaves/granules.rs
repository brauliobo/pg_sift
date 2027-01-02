use super::Handle;
#[cfg(feature = "testing")]
pub use crate::gran::pg_port::sift_cm_filter_counts;
pub use crate::gran::pg_port::{
    sift_cm_gp_phase_visit, sift_cm_gp_visit_read_ranges, sift_cm_gpw_col_stats_finish, sift_cm_gpw_mstats_finish,
    sift_cm_gpw_phase_visit, sift_cm_gpw_preagg_add, sift_cm_gpw_put_str_dict_chunk, sift_cm_gran_part_buf_pad8,
    sift_cm_gran_part_buf_zero, sift_cm_gran_xid_to_fxid,
};
#[cfg(feature = "host-pg")]
pub use crate::host::agg::{
    sift_cm_fold_arm, sift_cm_fold_arm_count, sift_cm_fold_batch, sift_cm_fold_bind, sift_cm_fold_chunk,
    sift_cm_fold_close, sift_cm_fold_columns, sift_cm_fold_count, sift_cm_fold_counts, sift_cm_fold_create,
    sift_cm_fold_derive, sift_cm_fold_drain, sift_cm_fold_drain_info, sift_cm_fold_emit, sift_cm_fold_filter,
    sift_cm_fold_finish, sift_cm_fold_gate, sift_cm_fold_gates, sift_cm_fold_heap_quals, sift_cm_fold_open,
    sift_cm_fold_prefix, sift_cm_fold_refuse_nan, sift_cm_fold_scan_end, sift_cm_fold_scan_quals, sift_cm_fold_state,
    sift_cm_fold_uncast, sift_cm_fold_union_rows, sift_cm_fold_update_stats, sift_cm_fold_vectors,
};
use crate::host::types::agg::{CSiftBatchSel, CSiftVec};
use sift_abi::handles::SiftSrcFoldState;
sift_pg_base::pg_plain_fns! {
    pub sift_cm_range_attribute(p0: Handle, i1: i64) -> CmRangeAttribute => {
        let rel = p0.cast::<sift_pg_sys::pg::RelationData>();
        let is_index = (*(*rel).rd_rel).relkind == b'i' as core::ffi::c_char;
        let type_oid = if !is_index && i1 > 0 { u64::from((*sift_pg_sys::pg::TupleDescAttr((*rel).rd_att, (i1 - 1) as usize)).atttypid) } else { 0 };
        CmRangeAttribute { is_index, type_oid }
    };
}
#[repr(C)]
#[derive(Debug)]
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
#[derive(Debug)]
pub struct CmFoldColumns {
    pub columns: *const CSiftVec,
    pub raises: *const *const u64,
    pub tags: *const u64,
    pub scratch: *mut u64,
    pub uncast: bool,
}
#[repr(C)]
#[derive(Debug)]
pub struct CmFoldDrainInfo {
    pub no_joins: bool,
    pub state: *mut SiftSrcFoldState,
}
#[repr(C)]
pub struct CmRangeAttribute {
    pub is_index: bool,
    pub type_oid: u64,
}
