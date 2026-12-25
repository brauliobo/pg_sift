use super::*;
use sift_abi::ffi::CItemPointerData;

#[allow(dead_code)]
unsafe extern "C" {
    pub fn r3_a_rd_begin_try(
        rd: *const c_void,
        src: *mut c_void,
        sb_lo: u32,
        sb_hi: u32,
        prune: *const SiftSrcPruneC,
        nprune: c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_rd_filter_types_try(
        rd: *const c_void,
        src: *mut c_void,
        unit: *const SiftSrcUnitC,
        leaf: c_int,
        types: u32,
        bits: *mut u64,
        known: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    // member / elem hooks
    pub fn r3_a_list_length(l: *const c_void) -> c_int;
    pub fn r3_a_list_nth(l: *const c_void, i: c_int) -> *mut c_void;
    pub fn r3_a_list_path_prefix_eq_try(
        path: *const c_void,
        lpath: *const c_void,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_list_last_str(path: *const c_void) -> *const c_char;
    pub fn r3_a_const_val(c: *const c_void) -> usize;
    pub fn r3_a_agg_json_float_int(typid: u32, f: f64, d: *mut usize) -> c_int;
    pub fn r3_a_f8_exact_int(f: f64) -> bool;
    pub fn sift_shred_held_int(pay: *const c_char, len: u32, num: *mut i64) -> bool;
    pub fn r3_a_member_payload_try(
        doc: usize,
        path: *const c_void,
        cx: *mut HostMemCtx,
        pay: *mut *const c_char,
        plen: *mut u32,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_agg_json_exc_read_try(
        typid: u32,
        jsonb_cast: bool,
        pay: *const c_char,
        plen: u32,
        cx: *mut HostMemCtx,
        v: *mut SiftAggJsonValueC,
        out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_agg_json_exc_raise_try(
        typid: u32,
        jsonb_cast: bool,
        pay: *const c_char,
        plen: u32,
        cx: *mut HostMemCtx,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    // store_ops_par / store_ops_zone / store_ops hooks
    pub fn r3_a_f1_idx_reader_ptr() -> *const c_void;
    pub fn r3_a_f1_tbl_reader_ptr() -> *const c_void;
    pub fn r3_a_rd_open_try(
        rd: *const c_void,
        heap: *mut c_void,
        index: *mut c_void,
        snap: *mut c_void,
        cx: *mut HostMemCtx,
        view: *const c_void,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_rd_view_size(rd: *const c_void, src: *mut c_void) -> usize;
    pub fn r3_a_rd_view_export_try(
        rd: *const c_void,
        src: *mut c_void,
        buf: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_rd_close_try(
        rd: *const c_void,
        src: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_rd_has_zone(rd: *const c_void) -> bool;
    pub fn r3_a_rd_next_try(
        rd: *const c_void,
        src: *mut c_void,
        unit: *mut SiftSrcUnitC,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_rd_zone_try(
        rd: *const c_void,
        src: *mut c_void,
        unit: *const SiftSrcUnitC,
        leaf: c_int,
        z: *mut SiftSrcZoneC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_rd_layout_try(
        rd: *const c_void,
        rel: *mut c_void,
        out: *mut *const SiftSrcLayoutC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_rd_stats_try(
        rd: *const c_void,
        rel: *mut c_void,
        st: *mut SiftSrcStatsC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_rd_pruned_try(
        rd: *const c_void,
        src: *mut c_void,
        out: *mut SiftAggGranCountsC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_rd_super(rd: *const c_void, src: *mut c_void, on: bool);
    pub fn r3_a_rd_split_try(
        rd: *const c_void,
        src: *mut c_void,
        unit: *const SiftSrcUnitC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_rd_vet_needed_try(
        rd: *const c_void,
        src: *mut c_void,
        unit: *const SiftSrcUnitC,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_rd_read_try(
        rd: *const c_void,
        src: *mut c_void,
        unit: *const SiftSrcUnitC,
        leaf: c_int,
        vec: *mut SiftSrcVecC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_rd_tids_try(
        rd: *const c_void,
        src: *mut c_void,
        unit: *const SiftSrcUnitC,
        ords: *const u32,
        n: c_int,
        tids: *mut CItemPointerData,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_rd_select(rd: *const c_void, src: *mut c_void, keep: *const c_void);
    pub fn r3_a_rd_elems(rd: *const c_void, src: *mut c_void, elems: *const SiftColPruneC);

    pub fn r3_a_col_rel_first_att(index: *mut c_void, attno: i16) -> c_int;
    pub fn r3_a_par_morsel_begin_try(
        s: *mut c_void,
        view: *const u64,
        nview: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_par_morsel_try(
        s: *mut c_void,
        into: *mut c_void,
        first: u32,
        n: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_par_unmatched_try(s: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn r3_a_par_end_try(s: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;

    // zone hooks
    pub fn r3_a_zone_compile_quals_try(
        heap: *mut c_void,
        indexqual: *mut c_void,
        cx: *mut HostMemCtx,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_zone_bind_quals(q: *mut c_void, econtext: *mut c_void);
    pub fn r3_a_zone_fold_run_try(
        spec: *const c_void,
        g: *mut c_void,
        host: *mut c_void,
        is_table: bool,
        quals_list: *mut c_void,
        estate: *mut c_void,
        stats: *mut c_void,
        star: *mut c_void,
        snap: *mut c_void,
        keys: *const SiftF1ScanC,
        next_chunk: *const c_void,
        chunk_arg: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_zone_scankey_quals_try(
        index: *mut c_void,
        keys: *const c_void,
        nkeys: c_int,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_zone_table_quals(
        q: *const c_void,
        clauses_out: *mut *mut c_void,
        estate_out: *mut *mut c_void,
    );
    pub fn r3_a_zone_scan_arms_try(
        cohort: *mut c_void,
        arms: *const c_void,
        heap: *mut c_void,
        index: *mut c_void,
        keys: *const c_void,
        nkeys: c_int,
        snap: *mut c_void,
        scan: *const SiftF1ScanC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_collation_is_det_try(
        collid: u32,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_deconstruct_text_array_try(
        arg: usize,
        vals: *mut *mut usize,
        nulls: *mut *mut bool,
        n: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_text_datum_slice_try(
        d: usize,
        ptr_out: *mut *const c_char,
        len_out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_text_datum_cstring_try(
        d: usize,
        out: *mut *mut c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_jsonb_key_leaf_try(
        indexoid: u32,
        attno: i16,
        name: *mut c_char,
        out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_shape_qual_try(
        index: *mut c_void,
        lay: *const SiftSrcLayoutC,
        q: *const c_void,
        out: *mut SiftSrcPruneC,
        ok: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_star_attr_pushes_try(
        star: *const c_void,
        att: *mut c_int,
        push: *mut SiftStarPushC,
        out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    // store_ops core PG hooks
    pub fn r3_a_expr_type_try(
        e: *const c_void,
        base_out: *mut u32,
        typmod_out: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_expr_var_attno(e: *const c_void) -> i16;
    pub fn r3_a_get_base_type_try(typid: u32, out: *mut u32, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn r3_a_get_typtype_try(typid: u32, out: *mut c_char, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn r3_a_get_typlenbyval_try(
        typid: u32,
        typlen: *mut i16,
        typbyval: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_get_attname_try(
        relid: u32,
        attno: i16,
        out: *mut *mut c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_att_opfamily_try(typid: u32, out: *mut u32, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn r3_a_f1_owns_rel_try(
        relid: u32,
        is_table: bool,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_f1_rel_open_try(
        relid: u32,
        is_table: bool,
        out: *mut SiftF1RelC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_f1_rel_close_try(r: *const SiftF1RelC, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn r3_a_table_relation_size_try(
        heap: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_f1_found_leaf_try(
        rel: *mut c_void,
        lay: *const SiftSrcLayoutC,
        attno: c_int,
        out: *mut *const SiftSrcLeafC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    // store_ops execution hooks
    pub fn r3_a_delta_open_try(
        s: *mut c_void,
        range: *const SiftF1RangeC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_delta_next_try(
        s: *mut c_void,
        has_next: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_delta_changes_try(
        s: *mut c_void,
        sb: u32,
        out: *mut *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_delta_close_try(s: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn r3_a_cube_offer_try(
        cube: *const c_void,
        rd: *const c_void,
        src: *mut c_void,
        unit: *const SiftSrcUnitC,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_src_bridge_unit_try(
        s: *mut c_void,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_src_filter_key_try(
        s: *mut c_void,
        t: *const SiftF1TypeTestC,
        bits: *mut u64,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_src_filter_types_try(
        s: *mut c_void,
        l: *const SiftSrcLeafC,
        types: u32,
        bits: *mut u64,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_src_text_pass_try(
        s: *mut c_void,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_src_read_types_try(s: *mut c_void, i: c_int, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn r3_a_src_read_presence_try(s: *mut c_void, i: c_int, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub fn r3_a_src_put_num_match_try(
        s: *mut c_void,
        i: c_int,
        r: u32,
        n: c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_src_put_f8_int_try(
        s: *mut c_void,
        i: c_int,
        n: c_int,
        f: f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_numeric_datum_try(
        scale: c_int,
        val: i64,
        is_nan: bool,
        out: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_cstring_to_text_datum_try(
        p: *const c_char,
        len: u32,
        out: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_f4_datum(f: f64) -> usize;
    pub fn r3_a_f8_datum(f: f64) -> usize;
    pub fn r3_a_agg_in_vec_fill(s: *mut c_void, i: c_int, n: u16);
    pub fn r3_a_src_fill_docs_try(
        s: *mut c_void,
        out: *const SiftAggBatchC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_vexpr_filter_try(
        s: *mut c_void,
        out: *mut SiftAggBatchC,
        kept: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_src_tid_narrow_try(
        s: *mut c_void,
        out: *mut SiftAggBatchC,
        ok: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_src_fetch_row_try(
        s: *mut c_void,
        tag: u64,
        attnos: *const i16,
        n: c_int,
        values: *mut usize,
        isnull: *mut bool,
        ok: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_f1_close_pg_try(s: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn r3_a_src_open_pre_try(
        s: *mut c_void,
        bridge: *const c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_src_open_mid_try(
        s: *mut c_void,
        quals: *const c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_src_open_post_try(
        s: *mut c_void,
        scan: *const SiftF1ScanC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_open_reader_key_range_try(
        index: *mut c_void,
        bounds: *const SiftSrcBoundC,
        nbound: c_int,
        s: *const c_void,
        keys_out: *mut SiftKeyRangeC,
        has_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_a_f1_init_source_base(s: *mut c_void);
    pub fn r3_a_f1_open_estate(
        estate: *const c_void,
        cx_out: *mut *mut HostMemCtx,
        snap_out: *mut *mut c_void,
    );
    pub fn r3_a_store_ops_register();
}

/// Direct Rust calls replacing former `store_ops_pg.c` pure C bounces.
///
/// # Safety
/// Caller upholds `sift_unnest_float_int` pointer contracts.
#[inline]
pub unsafe fn r3_a_unnest_float_int(bits: c_int, f: f64, out: *mut i64) -> bool {
    // SAFETY: caller upholds `sift_unnest_float_int` contract.
    unsafe { crate::agg2_planner_ffi::unnest_core::sift_unnest_float_int(bits, f, out) }
}
/// # Safety
/// Caller upholds `sift_arr_img_open` pointer contracts.
#[inline]
pub unsafe fn r3_a_arr_img_open(a: *mut SiftArrImg, kind: u32, p: *const u8, len: u32) -> bool {
    // SAFETY: caller upholds `sift_arr_img_open` contract.
    unsafe { crate::am_table_ffi::col_api::sift_arr_img_open(a.cast(), kind, p, len) }
}
/// # Safety
/// Caller upholds `sift_arr_img_next` pointer contracts.
#[inline]
pub unsafe fn r3_a_arr_img_next(
    a: *mut SiftArrImg,
    ep: *mut *const u8,
    elen: *mut u32,
    v: *mut i64,
) -> c_int {
    // SAFETY: caller upholds `sift_arr_img_next` contract.
    unsafe { crate::am_table_ffi::col_api::sift_arr_img_next(a.cast(), ep, elen, v) as c_int }
}
/// # Safety
/// `sift_col_type_of_oid` is a pure OID classifier.
#[inline]
pub unsafe fn r3_a_col_type_of_oid(typid: u32) -> u8 {
    crate::flip7_core_root::col_types::sift_col_type_of_oid(typid)
}
