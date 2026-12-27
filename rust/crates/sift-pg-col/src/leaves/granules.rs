use super::{ErrorBuf, Handle, Status};

unsafe extern "C" {
    pub fn sift_cm_alloc_aligned(bytes: u64, u1: u64, out: *mut Handle, eb: ErrorBuf) -> Status;
    #[link_name = "sift_pg_mcxt_chunk_ctx"]
    pub fn sift_cm_col_rel_rowcxt(r_ptr: Handle) -> Handle;
    #[cfg(feature = "testing")]
    pub fn sift_cm_filter_counts(p0: Handle, b0: bool);
    pub fn sift_cm_fold_arm(
        arms: Handle,
        i0: i64,
        common: Handle,
        open_fn: Handle,
        open_arg: Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_fold_arm_count(cohort: Handle) -> i64;
    pub fn sift_cm_fold_batch(p0: Handle, p1: Handle) -> CmFoldBatch;
    pub fn sift_cm_fold_bind(p0: Handle, out: *mut bool, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_union_rows(f: Handle, rows: u64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_refuse_nan(f: Handle, column: u64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_chunk(stats: Handle, p1: Handle);
    pub fn sift_cm_fold_close(src: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_columns(p0: Handle, p1: Handle) -> CmFoldColumns;
    pub fn sift_cm_fold_count(p0: Handle, u0: u64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_counts(
        p0: Handle,
        p1: Handle,
        has_raise: bool,
        rcol: i64,
        rtag: u64,
        p2: Handle,
        cur: Handle,
        out: *mut bool,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_fold_create(
        args: Handle,
        p1: Handle,
        p2: Handle,
        sift_rs_srcfold_state_drop: Handle,
        out_p4: *mut Handle,
        out_p5: *mut Handle,
        out_b0: *mut bool,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_fold_derive(p0: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_drain(p0: Handle, p1: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_drain_info(p0: Handle) -> CmFoldDrainInfo;
    pub fn sift_cm_fold_emit(p0: Handle, b_n: u64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_filter(p0: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_finish(p0: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_gate(p0: Handle, allowed: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_gates(fold: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_heap_quals(
        indexqual: Handle,
        host: Handle,
        out: *mut Handle,
        eb: ErrorBuf,
    ) -> Status;

    pub fn sift_cm_fold_open(
        p0: Handle,
        open_fn: Handle,
        open_arg: Handle,
        out: *mut Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_fold_prefix(p0: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_scan_end(p0: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_scan_quals(
        nkeys: i64,
        keys: Handle,
        p0: Handle,
        out: *mut Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_fold_state(p0: Handle) -> Handle;
    pub fn sift_cm_fold_uncast(p0: Handle, p1: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_fold_update_stats(p0: Handle, p1: Handle);
    pub fn sift_cm_fold_vectors(p0: Handle, old_cx: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_gp_phase_visit(i0: i64);
    pub fn sift_cm_gp_visit_read_ranges(
        rel: Handle,
        part: Handle,
        reqs: Handle,
        nreqs: u64,
        slices: Handle,
        dst_base: Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_gp_visit_tids_cb(
        visit: Handle,
        arg: Handle,
        u0: u64,
        tids: Handle,
        nrows: u64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_gpw_col_stats_finish(
        p0: Handle,
        i0: i64,
        p1: Handle,
        i1: i64,
        out_p2: *mut Handle,
        out_u0: *mut u64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_gpw_join_fill_fn() -> Handle;
    pub fn sift_cm_gpw_meta_minor(
        b0: bool,
        rel: Handle,
        out_b1: *mut bool,
        out_u0: *mut u64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_gpw_mstats_finish(
        p0: Handle,
        ng: u64,
        nrows: u64,
        out_p2: *mut Handle,
        out_u2: *mut u64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_gpw_phase_visit(i0: i64);
    pub fn sift_cm_gpw_preagg_add(
        p0: Handle,
        i0: i64,
        p1: Handle,
        i1: i64,
        p2: Handle,
        gran_len: u64,
        out: *mut bool,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_gpw_put_str_dict_chunk(
        raw: Handle,
        off: Handle,
        bytes: Handle,
        cnt: u64,
        pol: Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_gran_cc_decode_strs_dict(
        blob: Handle,
        len: u64,
        cnt: i64,
        off: Handle,
        bytes: Handle,
        ddict: Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_gran_part_buf_pad8(p0: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_gran_part_buf_zero(p0: Handle, len: u64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_gran_part_dict_load_fn() -> Handle;
    pub fn sift_cm_gran_xid_to_fxid(b0: bool, u0: u64) -> u64;

    pub fn sift_cm_part_buf_append(p0: Handle, p1: Handle, len: u64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_range_attribute(p0: Handle, i1: i64) -> CmRangeAttribute;
}

#[repr(C)]
pub struct CmFoldBatch {
    pub selection: Handle,
    pub mask: Handle,
    pub state: Handle,
    pub vectors: Handle,
    pub rows: u64,
    pub ncols: i64,
    pub count_only: bool,
    pub prefix: bool,
    pub qualified: bool,
    pub gated: bool,
}
#[repr(C)]
pub struct CmFoldColumns {
    pub columns: Handle,
    pub raises: Handle,
    pub tags: Handle,
    pub scratch: Handle,
    pub uncast: bool,
}
#[repr(C)]
pub struct CmFoldDrainInfo {
    pub no_joins: bool,
    pub state: Handle,
}
#[repr(C)]
pub struct CmRangeAttribute {
    pub is_index: bool,
    pub type_oid: u64,
}
