use super::*;
fn host() -> &'static GranHost {
    &super::host().gran
}
sift_pg_base::host_table! {
GranHost;
rs_unsafe fn sift_f2d_gran_bss_decode_f8(planes: *const u8, cnt: u32, lo: u32, n: u32, out: *mut f64);
rs_unsafe fn sift_f2d_gran_bss_encode_f8(vals: *const f64, cnt: u32, planes: *mut u8);
rs_unsafe fn sift_f2d_gran_cc_decode_range_try(
    cc: *const c_void,
    from: u32,
    cnt: u32,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_f2d_gran_cc_decode_sel_try(
    cc: *const c_void,
    idx: *const u32,
    m: u32,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_f2d_gran_cc_decode_strs_dict_try(
    blob: *const u8,
    len: u32,
    cnt: c_int,
    off: *mut *mut u32,
    bytes: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_f2d_gran_cc_decode_strs_into_try(
    blob: *const u8,
    len: u32,
    cnt: c_int,
    off: *mut u32,
    dst: *mut c_char,
    cap: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_f2d_gran_cc_decode_try(cc: *const c_void, out: *mut i64, err: *mut SiftErrBuf) -> SiftStatus;
rs_unsafe fn sift_f2d_gran_cc_decode_u32_try(cc: *const c_void, out: *mut u32, err: *mut SiftErrBuf) -> SiftStatus;
rs_unsafe fn sift_f2d_gran_cc_min_max(cc: *const c_void, min_out: *mut i64, max_out: *mut i64);
rs_unsafe fn sift_f2d_gran_cc_strs_bytes_try(
    blob: *const u8,
    len: u32,
    cnt: c_int,
    out_bytes: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_f2d_gran_cfilt_blocks_skipped();
rs_unsafe fn sift_f2d_gran_cfilt_framed_begin();
rs_unsafe fn sift_f2d_gran_cfilt_framed_end();
rs_unsafe fn sift_f2d_gran_chunk_put_tids_try(
    body: *mut sift_abi::ffi::CStringInfoData,
    tids: *const u64,
    n: c_int,
    ref_: *mut sift_pg_base::abi::sift_types::SiftChunkRef,
    opt: *const crate::f2::storage::abi::granule::CChunkOpts,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_f2d_gran_chunk_tids_head_try(
    ck: *const crate::f2::storage::abi::granule::CChunk,
    nrows: c_int,
    w: c_int,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_f2d_gran_col_range_span(image: *const u64, lo: *mut i64, hi: *mut i64) -> bool;
rs_unsafe fn sift_f2d_gran_dict_stat_code_u32();
rs_unsafe fn sift_f2d_gran_double_shortest(v: f64, out: *mut c_char) -> c_int;
rs_unsafe fn sift_f2d_gran_part_buf_pad8(
    b: *mut crate::f2::storage::abi::base::CPartBuf,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_f2d_gran_part_buf_reset(b: *mut crate::f2::storage::abi::base::CPartBuf);
rs_unsafe fn sift_f2d_gran_part_buf_zero(
    b: *mut crate::f2::storage::abi::base::CPartBuf,
    n: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_f2d_gran_part_desc_crc(rec: *const u8, hdrlen: usize) -> u32;
rs_unsafe fn sift_f2d_gran_part_dict_load_fn() -> crate::f2::storage::abi::granule::CLoadDictFn;
rs_unsafe fn sift_f2d_gran_part_dicts_of(
    part: *const c_void,
) -> *const crate::f2::storage::granule::part::CPartDicts;
rs_unsafe fn sift_f2d_gran_prefix_get_head_try(
    b: *const c_char,
    end: *const c_char,
    px: *mut crate::f2::storage::abi::granule::CPromoPrefix,
    consumed: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_f2d_gran_prefix_put_head_try(
    s: *mut sift_abi::ffi::CStringInfoData,
    px: *const crate::f2::storage::abi::granule::CPromoPrefix,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_f2d_gran_range_zone_types(rel: *mut c_void, rows: *const c_void) -> *mut u32;
rs_unsafe fn sift_f2d_gran_sb_append(
    s: *mut sift_abi::ffi::CStringInfoData,
    data: *const u8,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_f2d_gran_sb_init(s: *mut sift_abi::ffi::CStringInfoData, err: *mut SiftErrBuf) -> SiftStatus;
rs_unsafe fn sift_f2d_gran_sb_pad8(s: *mut sift_abi::ffi::CStringInfoData, err: *mut SiftErrBuf) -> SiftStatus;
rs_unsafe fn sift_f2d_gran_sb_spaces(
    s: *mut sift_abi::ffi::CStringInfoData,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_f2d_gran_xid_to_fxid(xid: u32) -> u64;
c_unsafe fn sift_f2d_scope_alloc(bytes: usize, zero: bool, err: *mut SiftErrBuf) -> *mut c_void;
c_unsafe fn sift_f2d_scope_alloc_huge(bytes: usize, err: *mut SiftErrBuf) -> *mut c_void;
c_unsafe fn sift_f2d_scope_free(ptr: *mut c_void);
rs_unsafe fn sift_r3_alloc_aligned(bytes: usize, align: usize, err: *mut SiftErrBuf) -> *mut c_void;
rs_unsafe fn sift_r3_alp_put_try(
    s: *mut sift_abi::ffi::CStringInfoData,
    blob: *const sift_abi::ffi::CStringInfoData,
    vals: *const f64,
    keys: *const i64,
    nn: c_int,
    npatch: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_arena_enter(
    sc: *mut crate::f2::storage::abi::granule_gp::CArenaScope,
    a: *mut crate::f2::storage::abi::granule_gp::CArena,
    err: *mut crate::f2::storage::abi::granule_gp::CArenaErr,
);
rs_unsafe fn sift_r3_arena_fill_err(
    err: *mut crate::f2::storage::abi::granule_gp::CArenaErr,
    st: SiftStatus,
    eb: *const SiftErrBuf,
);
rs_unsafe fn sift_r3_arena_leave(sc: *mut crate::f2::storage::abi::granule_gp::CArenaScope);
rs_unsafe fn sift_r3_arena_scoped() -> bool;
rs_unsafe fn sift_r3_bytes_to_bits(flags: *const u8, n: u32, invert: bool, out: *mut u8);
rs_unsafe fn sift_r3_cc_decode_strs_dict_try(
    blob: *const u8,
    len: usize,
    n: u32,
    ddict: *const c_void,
    off: *mut *mut u32,
    bytes: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_cc_open_rows_try(
    blob: *const u8,
    len: usize,
    nrows: u32,
    out_cc: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_cfilt_shm_ensure();
rs_unsafe fn sift_r3_cfilt_stat_add(id: c_int, delta: u64);
rs_unsafe fn sift_r3_count_nonzero_u8(flags: *const u8, n: u32) -> u32;
rs_unsafe fn sift_r3_ctest_make_try(
    def: *const crate::f2::storage::abi::granule_gp::CR3ColDef,
    p: *const crate::f2::storage::abi::base::CColPred,
    out: *mut crate::f2::storage::abi::granule_gp::CCTest,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_ctype_is_c(collid: u32, out: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
rs_unsafe fn sift_r3_f2_icontains_utf8_try(
    collid: u32,
    nd: *const sift_pg_core::shred::SiftLikeNeedle,
    s: *const c_char,
    len: u32,
    out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_f2_iin_dict_try(
    p: *const crate::f2::storage::abi::base::CColPred,
    n: u32,
    off: *const u32,
    bytes: *const u8,
    bits: *mut u64,
    maybe_bits: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_f2_str_pred_try(
    p: *const crate::f2::storage::abi::base::CColPred,
    s: *const c_char,
    len: u32,
    out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_f2_str_verdict_try(
    p: *const crate::f2::storage::abi::base::CColPred,
    s: *const c_char,
    len: u32,
    out: *mut c_int,
    _err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_fsst_put_table_try(
    s: *mut sift_abi::ffi::CStringInfoData,
    t: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_granule_part_dict_try(
    v: *const crate::f2::storage::abi::granule::CGranuleView,
    col: c_int,
    kind: c_int,
    out_pd: *mut *const crate::f2::storage::abi::granule::CGranulePartDict,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_mask_to_sel16(out: *mut u16, words: *const u64, n: u16) -> u16;
rs_unsafe fn sift_r3_memo_owns(m: *const crate::f2::storage::abi::granule_gp::CStrMemo, p: *const c_void) -> bool;
rs_unsafe fn sift_r3_part_buf_append(
    b: *mut crate::f2::storage::abi::base::CPartBuf,
    data: *const c_void,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_sb_char(
    s: *mut sift_abi::ffi::CStringInfoData,
    ch: c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gp_cache_stats_dict(hit: bool);
rs_unsafe fn sift_r3_gp_chunk_context(ptr: *const c_void) -> *mut c_void;
rs_unsafe fn sift_r3_gp_count_gdir_load();
rs_unsafe fn sift_r3_gp_fsst_read_table(
    cx: *mut c_void,
    src: *const u8,
    len: u32,
    out_fsst: *mut *mut c_void,
    out_nsym: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gp_phase_visit(which: c_int);
rs_unsafe fn sift_r3_gp_visit_read_ranges_try(
    rel: *mut c_void,
    part: *const c_void,
    ranges: *const sift_abi::ffi::CByteRange,
    n: c_int,
    dst_base: *mut c_char,
    mode: c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gp_visit_tids_cb_try(
    visit: unsafe extern "C" fn(*mut c_void, u32, *const u64, u16),
    arg: *mut c_void,
    g: u32,
    tids: *const u64,
    nrows: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gp_zstd_create_ddict_try(
    cx: *mut c_void,
    bytes: *const c_char,
    len: u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_aux_kll_explicit_k(
    aux: *const crate::f2::storage::granule::part::write_abi::CAuxBudget,
    k: u16,
) -> u16;
rs_unsafe fn sift_r3_gpw_buf_append_try(
    b: *mut crate::f2::storage::abi::base::CPartBuf,
    data: *const c_void,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_buf_pad8_try(
    b: *mut crate::f2::storage::abi::base::CPartBuf,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_buf_reserve_try(
    b: *mut crate::f2::storage::abi::base::CPartBuf,
    cap: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_buf_reset(b: *mut crate::f2::storage::abi::base::CPartBuf);
rs_unsafe fn sift_r3_gpw_buf_zero_try(
    b: *mut crate::f2::storage::abi::base::CPartBuf,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_col_stats_begin_try(nc: u16, out: *mut *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_col_stats_finish_try(
    cs: *mut c_void,
    nc: c_int,
    dicts: *const *mut c_void,
    ng: c_int,
    len_out: *mut u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_col_stats_granule_try(
    cs: *mut c_void,
    col_idx: c_int,
    col: *const crate::f2::storage::abi::base::CColIn,
    nv: c_int,
    nnull: u32,
    cref: *const c_void,
    dict: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_f2_granule_rows() -> c_int;
rs_unsafe fn sift_r3_gpw_fsst_nsym(fsst: *const c_void) -> u32;
rs_unsafe fn sift_r3_gpw_granule_tid_end(rec: *const c_char) -> u32;
rs_unsafe fn sift_r3_gpw_indexed_table(rel: *mut c_void, ncol_ids: c_int) -> bool;
rs_unsafe fn sift_r3_gpw_join_fill_fn() -> unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_char);
rs_unsafe fn sift_r3_gpw_part_zones_time_bounds(
    zones: *const crate::f2::storage::abi::granule::CZone,
    ng: c_int,
    stride: c_int,
    step: c_int,
    time_cols: *const c_int,
    tmin: *mut i64,
    tmax: *mut i64,
) -> u32;
rs_unsafe fn sift_r3_gpw_phase_visit(which: c_int);
rs_unsafe fn sift_r3_gpw_promo_infer_try(
    col: *const crate::f2::storage::abi::base::CColIn,
    nrows: c_int,
    dict: *const c_void,
    out: *mut crate::f2::storage::abi::base::CColPromo,
    matched: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_promo_zone_try(
    promo: *const crate::f2::storage::abi::base::CColPromo,
    col: *const crate::f2::storage::abi::base::CColIn,
    cnt: c_int,
    z: *mut crate::f2::storage::abi::granule::CZone,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_put_str_dict_chunk_try(
    sec: *mut crate::f2::storage::abi::base::CPartBuf,
    d: *const c_void,
    from: u32,
    cnt: u32,
    pol: *const crate::f2::storage::granule::part::write_abi::CCcPolicy,
    eb: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_tstride_check(pts: *const c_char, len: u64, ng: u32) -> *const c_char;
rs_unsafe fn sift_r3_gpw_xid_to_fxid(xid: u32) -> u64;
rs_unsafe fn sift_r3_gpw_agg_totals_add_try(
    at: *mut c_void,
    g: u32,
    cnt: c_int,
    nc: c_int,
    gcols: *const crate::f2::storage::abi::base::CColIn,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_agg_totals_begin_try(
    nc: c_int,
    cols: *const crate::f2::storage::abi::base::CColIn,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_agg_totals_finish_try(
    at: *mut c_void,
    ng: u32,
    len_out: *mut u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_allow_compact_vers_try(
    rel: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_daymask_add_sec_try(
    dm: *mut *mut c_void,
    secs: *mut crate::f2::storage::granule::part::write_abi::CSecInput,
    nsec: *mut c_int,
    _err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_daymask_add_try(
    dm: *mut c_void,
    col: *const crate::f2::storage::abi::base::CColIn,
    cnt: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_daymask_begin_try(
    rel: *mut c_void,
    tcol0: c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_derived_add_try(
    dl: *mut c_void,
    g: c_int,
    gcols: *const crate::f2::storage::abi::base::CColIn,
    cnt: c_int,
    dicts: *const *const c_void,
    gran_len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_derived_begin_try(
    rel: *mut c_void,
    nc: c_int,
    rows: *const c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_derived_finish_try(
    dl: *mut c_void,
    ng: c_int,
    len_out: *mut u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_encode_schema_init_try(
    sb: *mut sift_abi::ffi::CStringInfoData,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_key_marks_add_try(
    m: *mut c_void,
    gcols: *const crate::f2::storage::abi::base::CColIn,
    cnt: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_key_marks_begin_try(
    cols: *const crate::f2::storage::abi::base::CColIn,
    sc: *const u16,
    sf: *const u8,
    ns: c_int,
    rel: *mut c_void,
    in_mem: bool,
    tcol0: c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_key_marks_finish_try(
    m: *mut c_void,
    cap_bytes: u64,
    ng: c_int,
    len_out: *mut u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_kll_build_sec_try(
    cx: *mut c_void,
    rows: *const c_void,
    seed: u64,
    aux: *mut crate::f2::storage::granule::part::write_abi::CAuxBudget,
    secs: *mut crate::f2::storage::granule::part::write_abi::CSecInput,
    nsec: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_meta_minor_try(rel: *mut c_void, out: *mut u16, err: *mut SiftErrBuf) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_mstats_begin_try(nc: u16, out: *mut *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_mstats_finish_try(
    ms: *mut c_void,
    dicts: *const *mut c_void,
    nc: c_int,
    ng: u32,
    nrows: u64,
    len_out: *mut u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_mstats_granule_try(
    ms: *mut c_void,
    gcols: *const crate::f2::storage::abi::base::CColIn,
    nc: c_int,
    cnt: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_point_dir_build_try(
    rows: *const c_void,
    gstart: *const c_int,
    ng: c_int,
    gdata_len: u64,
    data_out: *mut *const c_void,
    len_out: *mut u64,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_preagg_add_try(
    pa: *mut c_void,
    g: c_int,
    gcols: *const crate::f2::storage::abi::base::CColIn,
    cnt: c_int,
    dicts: *const *const c_void,
    gran_len: u64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_preagg_begin_for_rows_try(
    rel: *mut c_void,
    rows: *const c_void,
    dicts: *const *const c_void,
    gstart: *const c_int,
    ng: c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_preagg_finish_try(
    pa: *mut c_void,
    len_out: *mut u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_range_zone_types_try(
    rel: *mut c_void,
    rows: *const c_void,
    out: *mut *const u32,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_row_pack_build_try(
    rows: *const c_void,
    gdata_len: u64,
    data_out: *mut *const c_void,
    len_out: *mut u64,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_skip_join_try(
    rel: *mut c_void,
    src: *const *mut c_void,
    n: c_int,
    aux: *mut crate::f2::storage::granule::part::write_abi::CAuxBudget,
    out_buf: *mut crate::f2::storage::abi::base::CPartBuf,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_tid_hash_add_try(
    b: *mut crate::f2::storage::part::tid::CTidHashBuild,
    tids: *const u64,
    nrows: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_tid_hash_begin_try(
    b: *mut crate::f2::storage::part::tid::CTidHashBuild,
    nrows: u64,
    ng: u32,
    len_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_tid_hash_build_try(
    rows: *const c_void,
    level: u16,
    gstart: *const c_int,
    ng: c_int,
    has_rpack: bool,
    len_out: *mut u64,
    out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_tid_hash_end_try(
    b: *mut crate::f2::storage::part::tid::CTidHashBuild,
    dir: *const crate::f2::storage::abi::base::CGranuleDesc,
    ng: u32,
    out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_uniq_filter_sec_try(
    rel: *mut c_void,
    rows: *const c_void,
    cx: *mut c_void,
    secs: *mut crate::f2::storage::granule::part::write_abi::CSecInput,
    nsec: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_gpw_vers_maybe_compact_try(
    allow: bool,
    vers: *mut crate::f2::storage::abi::base::CPartBuf,
    fmt21_flags: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus;
c_unsafe fn sift_cfilt_compile(cp: *mut c_void, def: *const c_void, p: *const c_void) -> bool;
c_unsafe fn sift_dict_pred_prepare(p: *const c_void, n: u32, off: *const u32, b: *const c_char) -> *mut c_void;
rs_unsafe fn sift_exc_reader_open(
    v: *const crate::f2::storage::abi::granule::CGranuleView,
    c: c_int,
    er: *mut crate::f2::storage::abi::granule::CExcReader,
);
rs_unsafe fn sift_fsst_pred_prepare(fsst: *const c_void, p: *const c_void) -> *mut c_void;
c_unsafe fn sift_granule_exc_payload(
    v: *const crate::f2::storage::abi::granule::CGranuleView,
    c: c_int,
    i: c_int,
    l: *mut u32,
) -> *const c_char;
c_unsafe fn sift_granule_filter_compressed_live_ex(
    v: *const c_void,
    cp: *const c_void,
    l: *const u64,
    om: *mut u64,
    rm: *mut u64,
    hr: *mut bool,
) -> c_int;
c_unsafe fn sift_granule_tids_head(v: *const crate::f2::storage::abi::granule::CGranuleView, w: c_int, o: *mut u64);
c_unsafe fn sift_lazy_granule_load(r: *mut c_void, lg: *mut c_void, ch: *const c_int, n: c_int) -> u64;
c_unsafe fn sift_lazy_granule_open_desc(
    r: *mut c_void,
    p: *const c_void,
    g: u32,
    gd: *const crate::f2::storage::abi::base::CGranuleDesc,
    lg: *mut c_void,
);
rs_unsafe fn sift_part_read_gdesc(
    r: *mut c_void,
    p: *const c_void,
    g: u32,
) -> crate::f2::storage::abi::base::CGranuleDesc;
c_unsafe fn sift_put_cc_ints(s: *mut c_void, v: *const i64, n: c_int, opt: *const c_void) -> c_int;
rs_unsafe fn sift_cc_blob_ints(p: *const c_char, av: u32, nv: u32, k0: c_int, k1: c_int, o: *mut i64);
c_unsafe fn sift_cfstr_memo_strs_in(
    m: *const c_void,
    v: *const c_void,
    c: c_int,
    r: *const u16,
    nr: u16,
    o: *mut c_void,
) -> bool;
c_unsafe fn sift_chunk_open(v: *const c_void, idx: c_int, c: *mut c_void);
rs_unsafe fn sift_chunk_strs_own(
    c: *const c_void,
    k0: c_int,
    k1: c_int,
    p: *mut *const c_char,
    l: *mut u32,
    own: *mut c_void,
);
c_unsafe fn sift_chunk_validity_len(r: *const c_void, nr: c_int) -> u32;
c_unsafe fn sift_dict_code(d: *const c_void, s: *const c_char, l: u32) -> u32;
c_unsafe fn sift_granule_chunk_len(v: *const c_void, c: c_int) -> c_int;
c_unsafe fn sift_granule_encode_buf(
    o: *mut c_void,
    inp: *const c_void,
) -> crate::f2::storage::abi::base::CGranuleDesc;
rs_unsafe fn sift_granule_exc_payload_in(
    v: *const c_void,
    c: c_int,
    i: c_int,
    er: *mut c_void,
    l: *mut u32,
) -> *const c_char;
c_unsafe fn sift_granule_f8(v: *const c_void, c: c_int, o: *mut f64, nl: *mut bool);
c_unsafe fn sift_granule_ints(v: *const c_void, c: c_int, o: *mut i64, nl: *mut bool);
c_unsafe fn sift_granule_open(
    rel: *mut c_void,
    rec: *const c_char,
    l: u32,
    d: *const c_void,
) -> crate::f2::storage::abi::granule::CGranuleView;
c_unsafe fn sift_granule_open_part(
    rel: *mut c_void,
    p: *const c_void,
    rec: *const c_char,
    l: u32,
    d: *const c_void,
) -> crate::f2::storage::abi::granule::CGranuleView;
c_unsafe fn sift_granule_point_f8(v: *const c_void, c: c_int, r: *const u16, nr: u16, o: *mut f64, nl: *mut bool);
c_unsafe fn sift_granule_point_ints(v: *const c_void, c: c_int, r: *const u16, nr: u16, o: *mut i64, nl: *mut bool);
c_unsafe fn sift_granule_point_str_codes(
    v: *const c_void,
    c: c_int,
    r: *const u16,
    nr: u16,
    co: *mut u32,
    nl: *mut bool,
    d: *mut c_void,
) -> bool;
c_unsafe fn sift_granule_point_strs(v: *const c_void, c: c_int, r: *const u16, nr: u16, o: *mut c_void);
c_unsafe fn sift_granule_str_codes(v: *const c_void, c: c_int, co: *mut u32, nl: *mut bool, d: *mut c_void) -> bool;
rs_unsafe fn sift_granule_str_codes_cap(
    v: *const c_void,
    c: c_int,
    co: *mut u32,
    cap: u32,
    nl: *mut bool,
    d: *mut c_void,
) -> bool;
c_unsafe fn sift_granule_strs(v: *const c_void, c: c_int, o: *mut c_void);
c_unsafe fn sift_granule_tags(v: *const c_void, c: c_int, t: *mut u8) -> c_int;
c_unsafe fn sift_part_add_tstride_section(
    secs: *mut c_void,
    nsec: *mut c_int,
    ng: u32,
    tstride_off: *mut u32,
    tstride: *const c_void,
);
rs_unsafe fn sift_part_codec_dicts(r: *mut c_void, p: *const c_void) -> *const c_void;
c_unsafe fn sift_part_dict_load(r: *mut c_void, p: *const c_void, c: c_int, k: c_int) -> *const c_void;
rs_unsafe fn sift_part_dicts(r: *mut c_void, p: *const c_void) -> *const c_void;
c_unsafe fn sift_part_granule_dir(r: *mut c_void, p: *const c_void) -> *mut c_void;
c_unsafe fn sift_part_read_granule(r: *mut c_void, p: *const c_void, g: u32, d: *mut c_void) -> *mut c_char;
c_unsafe fn sift_part_read_granule_cols(
    r: *mut c_void,
    p: *const c_void,
    g: u32,
    w: *const bool,
    d: *mut c_void,
) -> *mut c_char;
c_unsafe fn sift_part_read_granule_into(
    r: *mut c_void,
    p: *const c_void,
    g: u32,
    w: *const bool,
    d: *const c_void,
    rec: *mut c_char,
);
c_unsafe fn sift_part_read_nonnull_rows(
    r: *mut c_void,
    p: *const c_void,
    gd: *const c_void,
    c: c_int,
    o: *mut u16,
    cap: u16,
) -> u16;
c_unsafe fn sift_part_read_tids(r: *mut c_void, p: *const c_void, d: *const c_void, g: u32) -> *mut u64;
c_unsafe fn sift_part_read_tstride(r: *mut c_void, p: *const c_void, g: u32, n: *mut c_int) -> *mut c_void;
c_unsafe fn sift_part_read_vers(r: *mut c_void, p: *const c_void, d: *const c_void, g: u32) -> *mut c_void;
c_unsafe fn sift_part_write_rows(
    rel: *mut c_void,
    part_id: u32,
    part_gen: u64,
    level: u16,
    tier: c_int,
    rows: *const c_void,
) -> crate::f2::storage::abi::base::CPartDesc;
c_unsafe fn sift_promo_literal(zf: u32, s: *const c_char, l: u32, v: *mut i64) -> bool;
c_unsafe fn sift_range_zone_build(o: *mut c_void, g: u32, nr: c_int, c: *const c_void, nc: c_int, t: *const u32);
c_unsafe fn sift_range_zone_read(rel: *mut c_void, p: *const c_void, n: *mut c_int) -> *const c_void;
rs_unsafe fn sift_rows_granule_len(rows: *const c_void, from: c_int) -> c_int;
c_unsafe fn sift_vec_cursor_key_present(cur: *mut c_void, ro: u16, nr: u16, om: *mut u64) -> c_int;
c_unsafe fn sift_vec_cursor_open_key_present(v: *const c_void, c: c_int, cur: *mut c_void);
}
