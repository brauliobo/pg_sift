pub use super::hooks_direct::*;
pub use super::hooks_direct_ext::*;
use super::*;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::ffi::CSiftScopePair;

#[allow(dead_code)]
unsafe extern "C" {
    // view / memload / hfblocks / dvec
    pub fn r3_c_dir_copy_try(
        dir: *const c_void,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_c_dir_read_try(
        index: *mut c_void,
        scope: bool,
        keys: *const SiftKeyRangeC,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_c_dir_bytes(dir: *const c_void) -> usize;
    pub fn r3_c_tomb_deleted_offsets_try(
        index: *mut c_void,
        log: *mut c_void,
        snap: *mut c_void,
        blk: u32,
        max: c_int,
        gone: *mut u64,
        memo: *mut c_void,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_c_dvec_open_try(src: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;

    // point / scope
    pub fn r3_c_cseg_unit_of_block(seg: *mut c_void, blk: u32) -> u32;
    pub fn r3_c_cseg_dirty_try(
        seg: *mut c_void,
        u: u32,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_c_cunit_find_rows_try(
        v: *const SiftCUnitViewC,
        sb: u32,
        tids: *const u64,
        n: u32,
        rows: *mut u32,
        out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_c_scope_columns_try(
        index: *mut c_void,
        key_name: *const c_char,
        kept: *mut c_int,
        all: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_c_scope_groups_try(
        heap: *mut c_void,
        index: *mut c_void,
        ord: c_int,
        km: *mut c_void,
        snap: *mut c_void,
        keys: *const i64,
        nkeys: u32,
        n: *mut u32,
        out: *mut *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_c_scope_members_try(
        heap: *mut c_void,
        index: *mut c_void,
        key_name: *const c_char,
        km: *mut c_void,
        snap: *mut c_void,
        keys: *const i64,
        nkeys: c_int,
        n: *mut u32,
        out: *mut *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_c_scope_key_pairs_try(
        heap: *mut c_void,
        index: *mut c_void,
        key_name: *const c_char,
        km: *mut c_void,
        snap: *mut c_void,
        keys: *const i64,
        nkeys: c_int,
        n: *mut u32,
        out: *mut *mut CSiftScopePair,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    // prune / prune_point
    pub fn r3_c_cseg_unit_sb(seg: *const c_void, u: u32) -> u32;
    pub fn r3_c_cseg_keyed(entry: *const SiftSegEntryC) -> bool;
    pub fn r3_c_cseg_gorder_tids_try(
        seg: *mut c_void,
        col: c_int,
        lo: i64,
        hi: i64,
        limit: u32,
        tids: *mut *mut u64,
        n: *mut u32,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_c_cseg_gorder_count_try(
        seg: *mut c_void,
        col: c_int,
        is_str: bool,
        lo: i64,
        hi: i64,
        out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    // unit / read / filter / scan
    pub fn r3_c_cunit_chunk_try(
        v: *const SiftCUnitViewC,
        col: c_int,
        c: *mut SiftCChunkC,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_c_cchunk_istr_codes_try(
        c: *const SiftCChunkC,
        arena: *mut HostMemCtx,
        idx: *const u32,
        m: u32,
        dict: *mut *mut SiftCDictC,
        out_chunk: *mut SiftCChunkC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_c_dir_version_peek(dirbuf: c_int) -> u32;
    pub fn r3_c_dir_read_segs_try(
        index: *mut c_void,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_c_dir_pin_try(
        index: *mut c_void,
        out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_c_hf_open_pg_try(src: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn r3_c_hf_deleted_pg_try(
        src: *mut c_void,
        first: u32,
        nblocks: u32,
        mask: *mut u64,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_c_hf_on_pg_try(src: *mut c_void, out: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn r3_c_hf_stamped_pg(src: *const c_void, stamp: u32) -> bool;
    pub fn r3_c_seg_xstamp(entry: *const SiftSegEntryC, stamp: *mut u32) -> bool;
    pub fn r3_c_vis_sb_mask_try(
        vis: *const SiftColVisibilityC,
        sb: u32,
        mask: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_c_tomb_deleted_in_try(
        src: *mut c_void,
        first: u32,
        nblocks: u32,
        lacking: *const u64,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_c_vis_range_av_try(
        src: *mut c_void,
        lo: u32,
        hi: u32,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_c_vis_blocks_av_try(
        src: *mut c_void,
        blocks: *const u32,
        n: u32,
        bits: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_c_vis_has_heap(src: *const c_void) -> bool;
    pub fn r3_c_cunit_keyed_load_try(v: *const SiftCUnitViewC, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn r3_c_cseg_gorder_strkeys_try(
        seg: *mut c_void,
        col: c_int,
        r: *const SiftColRangeC,
        lo: *mut i64,
        hi: *mut i64,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_c_cseg_gorder_each_exact_try(
        seg: *mut c_void,
        col: c_int,
        is_str: bool,
        lo: i64,
        hi: i64,
        exact: *const bool,
        n_out: *mut u64,
        ok_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_c_bms_add_member_try(
        cx: *mut HostMemCtx,
        bms: *mut *mut c_void,
        m: c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_c_jitter();

    // read.c hooks
    pub fn r3_c_read_fail_hook_try(col: c_int, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn r3_c_cchunk_strs_try(
        c: *const SiftCChunkC,
        cx: *mut HostMemCtx,
        off: *mut *mut u32,
        bytes: *mut *mut c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_c_cchunk_decode_try(
        c: *const SiftCChunkC,
        idx: *const u32,
        m: u32,
        dst: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_c_cchunk_decode_lane_try(
        c: *const SiftCChunkC,
        lane: c_int,
        ndict: u32,
        dst: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_c_ccodes_below_try(
        codes: *const u32,
        m: u32,
        limit: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_c_cdict_match_try(
        d: *mut SiftCDictC,
        op: c_int,
        c: *const SiftColValueC,
        lut: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_c_bits_to_flags(nulls: *const u64, n: u32, dst: *mut u8);
    pub fn r3_c_cunit_keys_try(
        v: *const SiftCUnitViewC,
        sb: u32,
        keys: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_c_cunit_row_keys_try(
        v: *const SiftCUnitViewC,
        sb: u32,
        ords: *const u32,
        n: u32,
        keys: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    // filter.c hooks
    pub fn r3_c_ctest_run_try(
        t: *const SiftCTestC,
        c: *const SiftCChunkC,
        bits: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_c_pred_is_bound(p: *const SiftColPredC) -> bool;

    // scan.c hooks
    pub fn r3_c_check_access_try(heap: *mut c_void, flags: u32, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub fn r3_c_open_table_pg_try(
        rel: *mut c_void,
        schema: *const SiftColSchema,
        dir: *mut c_void,
        layouts: *const *const SiftColSchema,
        vis: *const SiftColVisibilityC,
        heap_sbs: u32,
        mcxt: *mut HostMemCtx,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_c_open_pg_try(
        heap: *mut c_void,
        index: *mut c_void,
        snapshot: *mut c_void,
        mcxt: *mut HostMemCtx,
        flags: u32,
        view: *const c_void,
        keys: *const SiftKeyRangeC,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_c_close_pg_try(src: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn r3_c_cpu_active() -> c_int;
    pub fn r3_c_test_no_roots() -> bool;
    pub fn r3_c_sr_ahead_attach(seg: *mut c_void, c: *mut ColCursorC);
    pub fn r3_c_bits_count(bits: *const u64, nw: u32) -> u32;
    pub fn r3_c_bits_to_idx(bits: *const u64, nw: u32, base: u32, idx: *mut u32) -> u32;
    pub fn r3_c_chunk_mcxt(ptr: *const c_void) -> *mut HostMemCtx;

    // gorder / gmem / ggroups / gfree hooks
    pub fn r3_c_collate_is_c(collid: u32) -> bool;
    pub fn r3_c_cgord_free_cap(is_str: bool) -> u64;
    pub fn r3_c_cgord_mem_cap(non_c_str: bool, rows: u64) -> u64;
    pub fn r3_c_cseg_decode_unit_leaves_try(
        seg: *mut c_void,
        u: u32,
        want: *const bool,
        b: *mut SiftColBatchC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_c_cbatch_dead(b: *const SiftColBatchC, r: u32) -> bool;
    pub fn r3_c_gkept_register();
    pub fn r3_c_cache_create_in_try(
        parent: *mut HostMemCtx,
        name: *const c_char,
        out: *mut *mut HostMemCtx,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cache_adopt_in(cx: *mut HostMemCtx, parent: *mut HostMemCtx);
    pub fn r3_c_mcxt_parent(cx: *mut HostMemCtx) -> *mut HostMemCtx;
    pub fn r3_c_gkept_fail_hook_try(err: *mut SiftErrBuf) -> SiftStatus;
    pub fn r3_c_gkept_stat_bump(idx: usize);
    pub fn r3_c_rel_locator_from_src(src: *const c_void, loc: *mut CRelFileLocator);
}

/// Direct Rust calls replacing former `src/col/f1/scan/pg.c` pure C bounces.
///
/// # Safety
/// Callers uphold the underlying `sift-ffi` function pointer contracts.
#[inline]
pub unsafe fn r3_c_col_marks_note(index: *mut c_void, hfgen: u64, cost: u64) {
    // SAFETY: caller upholds `sift_col_marks_note` contract.
    unsafe { crate::r3_core_ffi::reads::sift_col_marks_note(index, hfgen, cost) }
}
/// # Safety
/// Caller upholds `sift_key_range_equal` pointer contracts.
#[inline]
pub unsafe fn r3_c_key_range_equal(a: *const SiftKeyRangeC, b: *const SiftKeyRangeC) -> bool {
    // SAFETY: caller upholds `sift_key_range_equal` contract.
    unsafe { crate::flip7_core_root::range::sift_key_range_equal(a.cast(), b.cast()) }
}
/// # Safety
/// Caller upholds `sift_ctest_make_strs` pointer contracts.
#[inline]
pub unsafe fn r3_c_ctest_make_strs(p: *const SiftColPredC, t: *mut SiftCTestC) {
    // SAFETY: caller upholds `sift_ctest_make_strs` contract.
    unsafe { crate::flip2_f1::ctest::sift_ctest_make_strs(p.cast(), t.cast()) }
}
/// # Safety
/// Caller upholds `sift_ctest_key` pointer contracts.
#[inline]
pub unsafe fn r3_c_ctest_key(t: *const SiftCTestC, k: i64) -> bool {
    // SAFETY: caller upholds `sift_ctest_key` contract.
    unsafe { crate::flip2_f1::ctest::sift_ctest_key(t.cast(), k) }
}
/// # Safety
/// Caller upholds `sift_cchunk_tag_bits` pointer contracts.
#[inline]
pub unsafe fn r3_c_cchunk_tag_bits(c: *const SiftCChunkC, tag: u8, out: *mut u64) {
    // SAFETY: caller upholds `sift_cchunk_tag_bits` contract.
    unsafe { crate::flip2_f1::chunk::sift_cchunk_tag_bits(c.cast(), tag, out) }
}
/// # Safety
/// Caller upholds `sift_tidbridge_probe_sb` pointer contracts.
#[inline]
pub unsafe fn r3_c_tidbridge_probe_sb(bridge: *const c_void, sb: u32) -> bool {
    // SAFETY: caller upholds `sift_tidbridge_probe_sb` contract.
    !unsafe { crate::flip7_core_root::tidbridge_probe::sift_tidbridge_probe_sb(bridge.cast(), sb) }
        .is_null()
}
/// # Safety
/// Caller upholds `sift_cdict_str` pointer contracts.
#[inline]
pub unsafe fn r3_c_cdict_str(d: *const SiftCDictC, code: u32, len: *mut u32) -> *const c_char {
    // SAFETY: caller upholds `sift_cdict_str` contract.
    unsafe { crate::am_table_ffi::f1_dict_order::sift_cdict_str(d.cast(), code, len) }
}
/// # Safety
/// Caller upholds `sift_cdict_find` pointer contracts.
#[inline]
pub unsafe fn r3_c_cdict_find(d: *mut SiftCDictC, s: *const c_char, len: u32) -> i64 {
    // SAFETY: caller upholds `sift_cdict_find` contract.
    unsafe { crate::am_table_ffi::f1_dict::sift_cdict_find(d.cast(), s, len) }
}
/// # Safety
/// Caller upholds `sift_cdict_view` pointer contracts.
#[inline]
pub unsafe fn r3_c_cdict_view(d: *mut SiftCDictC, id: u64, out: *mut SiftColDictC) {
    // SAFETY: caller upholds `sift_cdict_view` contract.
    unsafe { crate::am_table_ffi::f1_dict::sift_cdict_view(d.cast(), id, out.cast()) }
}
/// # Safety
/// Caller upholds `sift_cgord_str_order` pointer contracts.
#[inline]
pub unsafe fn r3_c_cgord_str_order(
    a: *const c_char,
    alen: u32,
    b: *const c_char,
    blen: u32,
    collid: u32,
) -> c_int {
    // SAFETY: caller upholds `sift_cgord_str_order` contract.
    unsafe { crate::am_table_ffi::f1_gorder_meta::sift_cgord_str_order(a, alen, b, blen, collid) }
}
/// # Safety
/// Caller upholds `sift_cunit_page_sparse_len` pointer contracts.
#[inline]
pub unsafe fn r3_c_cunit_page_sparse_len(v: *const SiftCUnitViewC, p: u32) -> u32 {
    // SAFETY: caller upholds `sift_cunit_page_sparse_len` contract.
    unsafe { crate::flip2_f1::unit_read::sift_cunit_page_sparse_len(v.cast(), p) }
}
/// # Safety
/// Caller upholds `sift_cseg_unit_of_sb` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_unit_of_sb(seg: *mut c_void, sb: u32) -> u32 {
    // SAFETY: caller upholds `sift_cseg_unit_of_sb` contract.
    unsafe { crate::r3_f1_bm_ffi::seg::seg_core::sift_cseg_unit_of_sb(seg.cast(), sb) }
}
/// # Safety
/// Caller upholds `sift_cseg_unit_lower_bound` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_unit_lower_bound(seg: *const c_void, sb: u32) -> u32 {
    // SAFETY: caller upholds `sift_cseg_unit_lower_bound` contract.
    unsafe { crate::r3_f1_bm_ffi::seg::seg_core::sift_cseg_unit_lower_bound(seg.cast(), sb) }
}
/// # Safety
/// Caller upholds `sift_cseg_unit_bytes` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_unit_bytes(seg: *const c_void) -> usize {
    // SAFETY: caller upholds `sift_cseg_unit_bytes` contract.
    unsafe { crate::r3_f1_bm_ffi::seg::unitbuf::sift_cseg_unit_bytes(seg.cast()) }
}
/// # Safety
/// Caller upholds `sift_cseg_unit_head_span` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_unit_head_span(seg: *const c_void, u: u32, off: *mut u64, len: *mut u64) {
    // SAFETY: caller upholds `sift_cseg_unit_head_span` contract.
    unsafe { crate::r3_f1_bm_ffi::seg::seg_core::sift_cseg_unit_head_span(seg.cast(), u, off, len) }
}

#[inline]
pub unsafe fn r3_c_rel_name(rel: *const c_void) -> *const c_char {
    unsafe { crate::r3_col_ffi::pg_prim::sift_cpg_rel_name(rel.cast_mut()) }
}

pub use crate::r3_col_ffi::pg_prim::sift_cpg_rel_nblocks as r3_c_rel_nblocks_try;
