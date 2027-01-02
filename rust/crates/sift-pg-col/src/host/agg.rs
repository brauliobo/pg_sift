#[cfg(feature = "host-pg")]
pub use crate::am::orchestration::{
    sift_rs_col_bpchar_pad_spaces, sift_rs_col_conn_parent_err, sift_rs_col_rekey_matches_any, sift_rs_col_track_ctid,
};
#[cfg(feature = "host-pg")]
use core::ffi::c_void;
#[cfg(feature = "host-pg")]
pub use sift_scope_plan::agg2_keys::{
    keymap_same_kind as sift_keymap_same_kind, keymap_type as sift_keymap_type, scope_word_type as sift_scope_word_type,
};
host_group! { agg: AggHost {
    #[cfg(feature = "host-pg")]
    raw_c sift_pf_batch(
        plan: *mut crate::host::types::agg::CSiftPfPlan,
        max: u32,
        pages: *mut u64
    ) -> u32;
    #[cfg(feature = "host-pg")]
    raw_c sift_pf_free(plan: *mut crate::host::types::agg::CSiftPfPlan);
    #[cfg(feature = "host-pg")]
    raw_c sift_pf_plan(
        range: unsafe extern "C" fn(*mut c_void, u32, *mut u64, *mut u32) -> bool,
        ctx: *mut c_void,
        section_off: u64,
        page_payload: u32,
        spans: *const [u32; 2],
        nspans: i32
    ) -> *mut crate::host::types::agg::CSiftPfPlan;
    #[cfg(feature = "host-pg")]
    raw_c sift_index_quarantined(index: *mut sift_abi::HostRel) -> bool;
    #[cfg(feature = "host-pg")]
    raw_c sift_quarantine_skips(index: *mut sift_abi::HostRel, kind: u32) -> bool;
    #[cfg(feature = "host-pg")]
    raw_c sift_quarantine_cost(
        index: *mut sift_abi::HostRel,
        pages: f64,
        st: *mut f64,
        tot: *mut f64,
        sel: *mut f64,
        cor: *mut f64,
        ind_pages: *mut f64
    ) -> bool;
    #[cfg(feature = "host-pg")]
    raw_c sift_member_hash(typid: u32, d: usize) -> u64;
    #[cfg(feature = "host-pg")]
    raw_c sift_srcfold_joins_none(f: *const sift_abi::handles::SiftSrcFold) -> bool;
    #[cfg(feature = "host-pg")]
    raw sift_srcfold_nsets(quals: *const sift_abi::handles::SiftAggVexpr) -> core::ffi::c_int;
    #[cfg(feature = "host-pg")]
    raw sift_srcfold_nranges(quals: *const sift_abi::handles::SiftAggVexpr, set: core::ffi::c_int) -> core::ffi::c_int;
    #[cfg(feature = "host-pg")]
    raw sift_cm_fold_arm(
        arms: *const sift_abi::handles::SiftAggScanArm,
        i0: i64,
        common: *const sift_abi::handles::SiftSrcFoldArgs,
        open_fn: crate::fold_driver::SiftSrcOpen,
        open_arg: *mut sift_abi::handles::SiftSrcOpenArg,
        eb: *mut sift_abi::SiftErrBuf
    ) -> sift_abi::SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_cm_fold_arm_count(cohort: *mut sift_abi::handles::SiftAggFuseCohort) -> i64;
    #[cfg(feature = "host-pg")]
    raw sift_cm_fold_batch(
        p0: *mut sift_abi::handles::SiftSrcFold,
        p1: *const sift_abi::handles::SiftAggBatch
    ) -> crate::leaves::granules::CmFoldBatch;
    #[cfg(feature = "host-pg")]
    raw sift_cm_fold_bind(
        p0: *mut sift_abi::handles::SiftSrcFold,
        out: *mut bool,
        eb: *mut sift_abi::SiftErrBuf
    ) -> sift_abi::SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_cm_fold_union_rows(
        f: *mut sift_abi::handles::SiftSrcFold,
        rows: u64,
        eb: *mut sift_abi::SiftErrBuf
    ) -> sift_abi::SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_cm_fold_refuse_nan(
        f: *mut sift_abi::handles::SiftSrcFold,
        column: u64,
        eb: *mut sift_abi::SiftErrBuf
    ) -> sift_abi::SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_cm_fold_chunk(
        stats: *mut sift_abi::handles::SiftAggScanStats,
        p1: *const sift_abi::handles::SiftTidBridge
    );
    #[cfg(feature = "host-pg")]
    raw sift_cm_fold_close(
        src: *mut sift_abi::handles::SiftAggSource,
        eb: *mut sift_abi::SiftErrBuf
    ) -> sift_abi::SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_cm_fold_columns(
        p0: *mut sift_abi::handles::SiftSrcFold,
        p1: *const sift_abi::handles::SiftAggBatch
    ) -> crate::leaves::granules::CmFoldColumns;
    #[cfg(feature = "host-pg")]
    raw sift_cm_fold_count(
        p0: *mut sift_abi::handles::SiftSrcFold,
        u0: u64,
        eb: *mut sift_abi::SiftErrBuf
    ) -> sift_abi::SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_cm_fold_counts(
        p0: *mut sift_abi::handles::SiftSrcFold,
        p1: *mut sift_abi::handles::SiftAggSource,
        has_raise: bool,
        rcol: i64,
        rtag: u64,
        p2: *mut u64,
        cur: *mut u64,
        out: *mut bool,
        eb: *mut sift_abi::SiftErrBuf
    ) -> sift_abi::SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_cm_fold_create(
        args: *const sift_abi::handles::SiftSrcFoldArgs,
        p1: *mut sift_abi::HostMemCtx,
        p2: *mut sift_abi::handles::SiftSrcFoldState,
        own: *mut sift_abi::handles::SiftRsOwned,
        out_p4: *mut *mut sift_abi::handles::SiftSrcFold,
        out_p5: *mut *mut sift_abi::HostMemCtx,
        out_b0: *mut bool,
        eb: *mut sift_abi::SiftErrBuf
    ) -> sift_abi::SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_cm_fold_derive(
        p0: *mut sift_abi::handles::SiftSrcFold,
        eb: *mut sift_abi::SiftErrBuf
    ) -> sift_abi::SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_cm_fold_drain(
        p0: *mut sift_abi::handles::SiftSrcFold,
        p1: *mut sift_abi::handles::SiftAggSource,
        eb: *mut sift_abi::SiftErrBuf
    ) -> sift_abi::SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_cm_fold_drain_info(
        p0: *mut sift_abi::handles::SiftSrcFold
    ) -> crate::leaves::granules::CmFoldDrainInfo;
    #[cfg(feature = "host-pg")]
    raw sift_cm_fold_emit(
        p0: *mut sift_abi::handles::SiftSrcFold,
        b_n: u64,
        eb: *mut sift_abi::SiftErrBuf
    ) -> sift_abi::SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_cm_fold_filter(
        p0: *mut sift_abi::handles::SiftSrcFold,
        eb: *mut sift_abi::SiftErrBuf
    ) -> sift_abi::SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_cm_fold_finish(
        p0: *mut sift_abi::handles::SiftSrcFold,
        eb: *mut sift_abi::SiftErrBuf
    ) -> sift_abi::SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_cm_fold_gate(
        p0: *mut sift_abi::handles::SiftSrcFold,
        allowed: *mut u64,
        eb: *mut sift_abi::SiftErrBuf
    ) -> sift_abi::SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_cm_fold_gates(
        fold: *mut sift_abi::handles::SiftSrcFold,
        eb: *mut sift_abi::SiftErrBuf
    ) -> sift_abi::SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_cm_fold_heap_quals(
        indexqual: *const sift_abi::PgList,
        host: *mut sift_abi::HostRel,
        out: *mut *mut sift_abi::PgList,
        eb: *mut sift_abi::SiftErrBuf
    ) -> sift_abi::SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_cm_fold_open(
        p0: *mut sift_abi::handles::SiftSrcFold,
        open_fn: crate::fold_driver::SiftSrcOpen,
        open_arg: *mut sift_abi::handles::SiftSrcOpenArg,
        out: *mut *mut sift_abi::handles::SiftAggSource,
        eb: *mut sift_abi::SiftErrBuf
    ) -> sift_abi::SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_cm_fold_prefix(
        p0: *mut sift_abi::handles::SiftSrcFold,
        eb: *mut sift_abi::SiftErrBuf
    ) -> sift_abi::SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_cm_fold_scan_end(
        p0: *mut sift_abi::handles::SiftSrcFold,
        eb: *mut sift_abi::SiftErrBuf
    ) -> sift_abi::SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_cm_fold_scan_quals(
        nkeys: i64,
        keys: *mut sift_pg_base::sys::pg::ScanKeyData,
        p0: *mut sift_abi::HostRel,
        out: *mut *mut sift_abi::PgList,
        eb: *mut sift_abi::SiftErrBuf
    ) -> sift_abi::SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_cm_fold_state(p0: *mut sift_abi::handles::SiftSrcFold) -> *mut sift_abi::handles::SiftSrcFoldState;
    #[cfg(feature = "host-pg")]
    raw sift_cm_fold_uncast(
        p0: *mut sift_abi::handles::SiftSrcFold,
        p1: *mut crate::host::types::agg::CSiftBatchSel,
        eb: *mut sift_abi::SiftErrBuf
    ) -> sift_abi::SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_cm_fold_update_stats(p0: *mut sift_abi::handles::SiftSrcFold, p1: *const u64);
    #[cfg(feature = "host-pg")]
    raw sift_cm_fold_vectors(
        p0: *mut sift_abi::handles::SiftSrcFold,
        old_cx: *mut sift_abi::HostMemCtx,
        eb: *mut sift_abi::SiftErrBuf
    ) -> sift_abi::SiftStatus;
} }
