pub use super::hooks_a_direct::*;
use super::*;

pub use crate::flip5_agg_exec::sift_host_current_mcxt;
pub use crate::r3_aex_ffi::{sift_r3_mcxt_delete, sift_r3_mcxt_reset, sift_r3_mcxt_switch};

#[allow(dead_code)]
unsafe extern "C" {
    pub fn r3_a_allocset_create(
        parent: *mut HostMemCtx,
        name: *const c_char,
        out: *mut *mut HostMemCtx,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_rel_tuples(rel: *const c_void) -> f64;
    pub fn r3_a_dict_full_cb()
    -> unsafe extern "C" fn(gctx: *const c_void, self_ptr: *mut SiftSrcDictC);
    pub fn r3_a_srcdict_get_try(
        dict: *const SiftSrcDictC,
        code: u32,
        len: *mut u32,
        buf: *mut c_char,
        out: *mut *const c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    // src_wide hooks
    pub fn r3_a_w128_to_decimal(hi: i64, lo: i64, scale: c_int, out: *mut c_char);
    pub fn r3_a_text_numeric_try(
        txt: *const c_char,
        out: *mut u8,
        len_out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_lanes_interval_try(
        l0: i64,
        l1: i64,
        l2: i64,
        out: *mut u8,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    // src_sel / col scan hooks

    // widescan hooks
    pub fn r3_a_ctest_make_try(
        def: *const SiftColDef,
        dict: *mut c_void,
        p: *const SiftColPredC,
        t: *mut SiftCTestC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_cseg_meta(
        seg: *const c_void,
        schema_out: *mut *const SiftColSchema,
        nsb_out: *mut u32,
    );
    pub fn r3_a_colw_alts_try(
        t: *const SiftColWTestC,
        alt: *mut *const SiftColPredC,
        npred: *mut c_int,
        out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_num_class_try(d: usize, out: *mut c_int, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn r3_a_numeric_wide_key_try(
        scale: c_int,
        d: usize,
        round: c_int,
        hi: *mut i64,
        lo: *mut i64,
        out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_datum_values_try(
        def: *const SiftColDef,
        d: usize,
        lanes: *mut SiftColValueC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_interval_lanes_try(
        d: usize,
        l0: *mut i64,
        l1: *mut i64,
        l2: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_numeric_image_try(
        d: usize,
        len: *mut u32,
        dscale: *mut i32,
        out: *mut *const u8,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_shape_test_try(
        def: *const SiftColDef,
        typid: u32,
        op: c_int,
        d: usize,
        mcxt: *mut HostMemCtx,
        t: *mut SiftColWTestC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_shape_apply_try(
        unit: *const SiftColUnitC,
        t: *const SiftColWTestC,
        sel: *mut SiftColSelC,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_def_is_wide(def: *const SiftColDef) -> bool;
    pub fn r3_a_def_is_image(def: *const SiftColDef) -> bool;
    pub fn r3_a_def_value_lanes(def: *const SiftColDef) -> c_int;
    pub fn r3_a_def_arrlen_head(def: *const SiftColDef) -> bool;
    pub fn r3_a_def_arrlen_lane(def: *const SiftColDef) -> bool;
    pub fn r3_a_def_shape(def: *const SiftColDef) -> c_int;
    pub fn r3_a_def_lane_tested(def: *const SiftColDef) -> bool;

    // reader_unit hooks
    pub fn r3_a_unit_exact_try(
        unit: *const SiftColUnitC,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_unit_net_rows_try(
        unit: *mut SiftColUnitC,
        out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_crun_head_info(r: *const SiftCRunC, nlo: *mut u32, nhi: *mut u32) -> bool;

    // reader_meta hooks
    pub fn r3_a_tupdesc_attname(desc: *const c_void, attno: c_int) -> *const c_char;
    pub fn r3_a_def_typid_try(
        desc: *const c_void,
        def: *const SiftColDef,
        out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_list_append_str_try(
        list: *mut c_void,
        s: *const c_char,
        len: usize,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_list_append_ptr_try(
        list: *mut c_void,
        p: *mut c_void,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_index_meta_copy_try(
        index: *mut c_void,
        heapoid: *mut u32,
        natts: *mut c_int,
        ncols: *mut c_int,
        cols: *mut *const SiftColDef,
        tupdesc: *mut *const c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_col_att_expr_try(
        index: *mut c_void,
        attno: c_int,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_col_plan_memo(plan_out: *mut u64) -> *mut HostMemCtx;
    pub fn r3_a_inval_counter() -> u64;
    pub fn r3_a_col_index_meta_try(
        index: *mut c_void,
        memo: *mut SiftColLeafMemoC,
        ncols_out: *mut c_int,
        cols_out: *mut *const SiftColDef,
        stats_out: *mut [u8; 80],
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_scope_time_leaf(cols: *const SiftColDef, ncols: c_int) -> c_int;

    // reader.c hooks
    pub fn r3_a_col_scan_note_try(
        index: *mut c_void,
        cs: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_col_view_export_try(
        cs: *const c_void,
        buf: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_col_maint_tick_try(
        indexoid: u32,
        dirty_rows: i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_srczone_preds_try(
        zones: *mut SiftSrcZoneTestsC,
        mcxt: *mut HostMemCtx,
        prune: *const SiftSrcPruneC,
        nprune: c_int,
        preds: *mut SiftColPredC,
        out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_col_unit_split_try(
        cs: *mut c_void,
        unit: *const SiftColUnitC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_col_unit_bridge_may_try(
        unit: *const SiftColUnitC,
        bridge: *const c_void,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    // store_prune / store_ops_* hooks
    pub fn r3_a_srcfold_bounds_try(
        quals: *const c_void,
        bound: *mut SiftSrcBoundC,
        out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_srcfold_nsets(quals: *const c_void) -> c_int;
    pub fn sift_srcfold_nranges(quals: *const c_void, set: c_int) -> c_int;
    pub fn r3_a_srcfold_range_try(
        quals: *const c_void,
        set: c_int,
        idx: c_int,
        bd: *mut SiftSrcBoundC,
        out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_rd_nsb_try(
        rd: *const c_void,
        src: *mut c_void,
        out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

#[inline]
pub unsafe fn r3_a_rel_oid(rel: *const c_void) -> u32 {
    unsafe { crate::r3_col_ffi::pg_prim::sift_cpg_rel_oid(rel.cast_mut()) }
}
