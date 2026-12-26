pub use super::hooks_direct::*;
pub use super::hooks_direct_ext::*;
use super::*;

#[inline]
pub unsafe fn sift_cache_adopt_in(cx: *mut HostMemCtx, parent: *mut HostMemCtx) {
    // SAFETY: forwarded to `sys::crt::host::cache_prog::sift_cache_adopt_in`.
    unsafe { crate::sys::crt::host::cache_prog::sift_cache_adopt_in(cx.cast(), parent.cast()) };
}

pub(crate) use crate::f1::leaf::b3_scan::{
    r3_c_bits_count, r3_c_bits_to_flags, r3_c_bits_to_idx, r3_c_bms_add_member_try,
    r3_c_cache_create_in_try, r3_c_cbatch_dead, r3_c_cchunk_decode_lane_try,
    r3_c_cchunk_decode_try, r3_c_cchunk_istr_codes_try, r3_c_cchunk_strs_try,
    r3_c_ccodes_below_try, r3_c_cdict_match_try, r3_c_cgord_free_cap, r3_c_cgord_mem_cap,
    r3_c_check_access_try, r3_c_chunk_mcxt, r3_c_close_pg_try, r3_c_collate_is_c, r3_c_cpu_active,
    r3_c_cseg_decode_unit_leaves_try, r3_c_cseg_dirty_try, r3_c_cseg_gorder_count_try,
    r3_c_cseg_gorder_each_exact_try, r3_c_cseg_gorder_strkeys_try, r3_c_cseg_gorder_tids_try,
    r3_c_cseg_keyed, r3_c_cseg_unit_of_block, r3_c_cseg_unit_sb, r3_c_ctest_run_try,
    r3_c_cunit_chunk_try, r3_c_cunit_find_rows_try, r3_c_cunit_keyed_load_try, r3_c_cunit_keys_try,
    r3_c_cunit_row_keys_try, r3_c_dir_bytes, r3_c_dir_copy_try, r3_c_dir_pin_try,
    r3_c_dir_read_segs_try, r3_c_dir_read_try, r3_c_dir_version_peek, r3_c_dvec_open_try,
    r3_c_gkept_fail_hook_try, r3_c_gkept_register, r3_c_gkept_stat_bump, r3_c_hf_deleted_pg_try,
    r3_c_hf_on_pg_try, r3_c_hf_open_pg_try, r3_c_hf_stamped_pg, r3_c_jitter, r3_c_mcxt_parent,
    r3_c_open_pg_try, r3_c_open_table_pg_try, r3_c_pred_is_bound, r3_c_read_fail_hook_try,
    r3_c_rel_locator_from_src, r3_c_seg_xstamp, r3_c_sr_ahead_attach, r3_c_test_no_roots,
    r3_c_tomb_deleted_in_try, r3_c_tomb_deleted_offsets_try, r3_c_vis_blocks_av_try,
    r3_c_vis_has_heap, r3_c_vis_range_av_try, r3_c_vis_sb_mask_try,
};
pub(crate) use crate::f1::leaf::b3_scan_scope::{
    r3_c_scope_columns_try, r3_c_scope_groups_try, r3_c_scope_key_pairs_try, r3_c_scope_members_try,
};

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
    unsafe { crate::f1::core::ctest::sift_ctest_make_strs(p.cast(), t.cast()) }
}
/// # Safety
/// Caller upholds `sift_ctest_key` pointer contracts.
#[inline]
pub unsafe fn r3_c_ctest_key(t: *const SiftCTestC, k: i64) -> bool {
    // SAFETY: caller upholds `sift_ctest_key` contract.
    unsafe { crate::f1::core::ctest::sift_ctest_key(t.cast(), k) }
}
/// # Safety
/// Caller upholds `sift_cchunk_tag_bits` pointer contracts.
#[inline]
pub unsafe fn r3_c_cchunk_tag_bits(c: *const SiftCChunkC, tag: u8, out: *mut u64) {
    // SAFETY: caller upholds `sift_cchunk_tag_bits` contract.
    unsafe { crate::f1::core::chunk::sift_cchunk_tag_bits(c.cast(), tag, out) }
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
    unsafe { crate::f1::core::unit_read::sift_cunit_page_sparse_len(v.cast(), p) }
}
/// # Safety
/// Caller upholds `sift_cseg_unit_of_sb` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_unit_of_sb(seg: *mut c_void, sb: u32) -> u32 {
    // SAFETY: caller upholds `sift_cseg_unit_of_sb` contract.
    unsafe { crate::f1::seg::seg_core::sift_cseg_unit_of_sb(seg.cast(), sb) }
}
/// # Safety
/// Caller upholds `sift_cseg_unit_lower_bound` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_unit_lower_bound(seg: *const c_void, sb: u32) -> u32 {
    // SAFETY: caller upholds `sift_cseg_unit_lower_bound` contract.
    unsafe { crate::f1::seg::seg_core::sift_cseg_unit_lower_bound(seg.cast(), sb) }
}
/// # Safety
/// Caller upholds `sift_cseg_unit_bytes` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_unit_bytes(seg: *const c_void) -> usize {
    // SAFETY: caller upholds `sift_cseg_unit_bytes` contract.
    unsafe { crate::f1::seg::unitbuf::sift_cseg_unit_bytes(seg.cast()) }
}
/// # Safety
/// Caller upholds `sift_cseg_unit_head_span` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_unit_head_span(seg: *const c_void, u: u32, off: *mut u64, len: *mut u64) {
    // SAFETY: caller upholds `sift_cseg_unit_head_span` contract.
    unsafe { crate::f1::seg::seg_core::sift_cseg_unit_head_span(seg.cast(), u, off, len) }
}

#[inline]
pub unsafe fn r3_c_rel_name(rel: *const c_void) -> *const c_char {
    unsafe { crate::r3_col_ffi::pg_prim::sift_cpg_rel_name(rel.cast_mut()) }
}

pub use crate::r3_col_ffi::pg_prim::sift_cpg_rel_nblocks as r3_c_rel_nblocks_try;
