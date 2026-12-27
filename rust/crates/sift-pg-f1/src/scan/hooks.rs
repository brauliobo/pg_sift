pub use super::hooks_direct::*;
pub use super::segment_access::*;
use super::*;

#[inline]
pub unsafe fn sift_cache_adopt_in(cx: *mut HostMemCtx, parent: *mut HostMemCtx) {
    // SAFETY: forwarded to `sys::crt::host::cache_prog::sift_cache_adopt_in`.
    unsafe { crate::host::sift_cache_adopt_in(cx.cast(), parent.cast()) };
}

pub(crate) use crate::leaf::scan_visibility::{
    bits_count, bits_to_flags, bits_to_idx, bms_add_member_try, cache_create_in_try, cbatch_dead,
    cchunk_decode_lane_try, cchunk_decode_try, cchunk_istr_codes_try, ccodes_below_try,
    cdict_match_try, cgord_free_cap, cgord_mem_cap, check_access_try, chunk_mcxt, close_pg_try,
    collate_is_c, cpu_active, cseg_decode_unit_leaves_try, cseg_gorder_count_try,
    cseg_gorder_each_exact_try, cseg_gorder_strkeys_try, cseg_gorder_tids_try, cseg_keyed,
    cseg_unit_of_block, cseg_unit_sb, cunit_find_rows_try, cunit_keyed_load_try, cunit_keys_try,
    cunit_row_keys_try, dir_bytes, dir_copy_try, dir_read_segs_try, dir_read_try, dvec_open_try,
    gkept_fail_hook_try, gkept_register, gkept_stat_bump, hf_deleted_pg_try, hf_on_pg_try,
    hf_open_pg_try, hf_stamped_pg, jitter, mcxt_parent, open_pg_try, open_table_pg_try,
    pred_is_bound, read_fail_hook_try, rel_locator_from_src, seg_xstamp, sr_ahead_attach,
    test_no_roots, tomb_deleted_in_try, tomb_deleted_offsets_try, vis_blocks_av_try, vis_has_heap,
    vis_range_av_try, vis_sb_mask_try,
};
pub(crate) use crate::leaf::scope_pairs::{
    scope_columns_try, scope_groups_try, scope_key_pairs_try, scope_members_try,
};

pub(crate) use crate::host::sift_col_marks_note;

/// # Safety
/// Caller upholds `sift_tidbridge_probe_sb` pointer contracts.
#[inline]
pub unsafe fn tidbridge_probe_sb(bridge: *const c_void, sb: u32) -> bool {
    // SAFETY: caller upholds `sift_tidbridge_probe_sb` contract.
    !unsafe { sift_pg_core::sys::root::tidbridge_probe::sift_tidbridge_probe_sb(bridge.cast(), sb) }
        .is_null()
}

pub use crate::col::pg_prim::sift_cpg_rel_nblocks;
