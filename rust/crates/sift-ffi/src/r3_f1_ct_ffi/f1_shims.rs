//! Drop-in `pub(crate)` Rust shims replacing the ~120 deleted `sift_f1*_try`
//! C host hooks in `core_f1_{lane_tomb,space,store}*.c`.

pub(super) mod prelude {
    #![allow(unused_imports)]
    pub(crate) use core::ffi::{CStr, c_char, c_int, c_void};
    pub(crate) use core::ptr;

    pub(crate) use sift_abi::ffi::{CItemPointerData, CRelFileLocator};
    pub(crate) use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
    pub(crate) use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

    pub(crate) use crate::c_host::sift_host_alloc;
    pub(crate) use crate::r3_ajsp_ffi::quar_orch::sift_index_known_out;
    pub(crate) use crate::r3_core_ffi::verify::sift_rs_r3_store_immutable_extents;
    pub(crate) use crate::r3_f1_ct_ffi::core_f1_lane_ops::{
        f1lt_flag_chains_rs, f1lt_lane_blocks_rs, f1lt_lane_bulkdelete_page_rs,
        f1lt_lane_iter_copy_rs, f1lt_lane_refresh_rs, f1lt_lane_verify_cb_rs,
        f1lt_read_next_blk_rs, f1lt_seal_open_rs, lane_copy_page_rs, lane_read_header_rs,
    };
    pub(crate) use crate::r3_f1_ct_ffi::core_f1_space_ops::{
        cut_say_relocated_rs, cut_say_skipped_rs, cut_say_truncated_rs, f1i_verify_run_rs,
        f1s_cut_lock_rs, f1s_lock_for_cut_rs, f1s_note_shrink_rs, f1s_online_fallback_possible,
        f1s_orphan_sweep_rs, f1s_read_checked_page_rs, f1s_remap_page_rs, f1s_run_chain_step_rs,
        f1s_run_move_step_rs, f1s_run_shift_step_rs, f1s_run_shrink_step_rs,
        f1s_test_space_error_rs,
    };
    pub(crate) use crate::r3_f1_ct_ffi::core_f1_store_ops::{
        CSiftDirSnapshot, dir_read_rs, dir_reload_rs, f1c_apply_free_page, f1c_dir_has_page_rs,
        f1c_err_format_newer_rs, f1c_err_live_corrupt_rs, f1c_err_no_free_below_rs, f1c_extend_rs,
        f1c_fl_walk_rs, f1c_init_new_pages_rs, f1c_live_rewrite_page_rs, f1c_lock_meta_rs,
        f1c_meta_hwm_head, f1c_meta_peek_rs, f1c_meta_set_fl_hwm_rs, f1c_meta_upgrade_bm25_f21_rs,
        f1c_new_gen_rs, f1c_ref_span_rs, f1c_rekey_layout_rs, f1c_take_free_rs,
        f1c_write_fl_chain_rs, f1c_write_new_pages_rs, sift_dir_free, sift_dir_version_peek,
        store_free_below_rs, store_free_profile_rs, store_free_stats_rs,
    };
    pub(crate) use crate::r3_f1_ct_ffi::core_f1_tomb_ops::{
        f1lt_hotm_enter_rs, f1lt_hotm_spill_rs, f1lt_jdir_read_page_rs, f1lt_journal_test_note,
        f1lt_read_tomb_hdr_rs, f1lt_read_tomb_page_rs, f1lt_srun_add_rs, f1lt_srun_cur_chunk_rs,
        f1lt_srun_cur_init_rs, f1lt_srun_cur_next_rs, f1lt_srun_cur_peek_rs, f1lt_srun_cur_seek_rs,
        f1lt_srun_range_rs, f1lt_tomb_corrupt_cstr, f1lt_tomb_table_count_rs, f1tw_prepare_dv2_rs,
        f1tw_rewrite_alloc_hdr_rs, f1tw_rewrite_drain_and_publish_rs, f1tw_rewrite_finish_hdr_rs,
        f1tw_rewrite_flush_page_rs, f1tw_rewrite_keep_rs,
    };
    pub(crate) use crate::r3_f1_ct_ffi::core_freelist::CFreePageView;
    pub(crate) use crate::r3_f1_ct_ffi::core_freelist_ops::{
        sift_rs_f1_recycle, sift_rs_f1_store_tail_blocks, sift_rs_f1_store_truncate,
    };
    pub(crate) use crate::r3_f1_ct_ffi::core_lane::{
        CSiftWbufHeaderData, sift_rs_f1_blocks_to_extents, sift_rs_f1_lane_blocks,
    };
    pub(crate) use crate::r3_f1_ct_ffi::core_space::CFreeStats;
    pub(crate) use crate::r3_f1_ct_ffi::core_tomb::CSiftTomb;
    pub(crate) use crate::r3_f1_ct_ffi::core_tomb_abi::{
        CSiftTombLog, CSiftTombPageRead, CTombHdrInfo, CTombSortRunCur, CTombSortRunSet,
    };
    pub(crate) use crate::r3_f1_ct_ffi::core_tomb_journal::CPjdirPageSnapshot;
    pub(crate) use crate::r3_f1_ct_ffi::core_tomb_write::{
        CPairJournalPageSummaryV1, CRewriteState, TombKeepDvFn, TombKeepFn,
    };
    pub(crate) use crate::r3_f1_ct_ffi::f1_host::{
        GetTopTransactionIdIfAny, PG_BUF_SHARE, ReleaseBuffer, SIFT_DIRECTORY_BLKNO,
        SIFT_TOMB_LOCK_BLKNO, SiftF1PgArgs, TransactionIdIsCurrentTransactionId, UnlockRelation,
        UnlockReleaseBuffer, XidInMVCCSnapshot, check_interrupts, hash_destroy, lock_page,
        page_init_img, page_set_used, pg_op, pg_query, read_buf_op, rel_info, rel_locator,
        rel_name_into, rel_nblocks, sift_cache_limit_bytes, sift_maint_standby_info,
        sift_mem_maint_kb, sift_srun_active, unlock_page, visit_phase,
    };
    pub(crate) use crate::r3_f1_ct_ffi::f1_host::{
        sift_f1c_buf_copy_page, sift_f1c_buf_page_info, sift_f1c_dir_memo_cache_register,
        sift_f1c_dirchain_cache_register, sift_f1c_limit_max_segments,
        sift_f1c_recovery_in_progress, sift_f1c_unlock_buf, sift_f1c_unlock_release_buf,
    };
    pub(crate) use crate::r3_f1_ct_ffi::{
        CSiftChainRef, CSiftExtent, CSiftFreeExtent, CSiftSegEntry, SIFT_BLCKSZ,
    };
}
#[allow(unused_imports)]
pub(crate) use self::prelude::*;
#[allow(unused_imports)]
pub(crate) use super::f1_shims_tomb::{
    sift_cut_say_relocated, sift_cut_say_truncated, sift_f1lt_clog_committed_try,
    sift_f1lt_dir_segs, sift_f1lt_has_top_xid, sift_f1lt_hotm_destroy, sift_f1lt_hotm_enter_try,
    sift_f1lt_hotm_find, sift_f1lt_hotm_spill_try, sift_f1lt_jdir_read_page_try,
    sift_f1lt_journal_test_note, sift_f1lt_read_tomb_hdr_try, sift_f1lt_read_tomb_page_try,
    sift_f1lt_regrow_huge_try, sift_f1lt_ring_slot, sift_f1lt_snap_info, sift_f1lt_snap_set_xmax,
    sift_f1lt_srun_active, sift_f1lt_srun_add_try, sift_f1lt_srun_cur_chunk_try,
    sift_f1lt_srun_cur_init_try, sift_f1lt_srun_cur_next_try, sift_f1lt_srun_cur_peek_try,
    sift_f1lt_srun_cur_seek_try, sift_f1lt_srun_range_try, sift_f1lt_stats_add,
    sift_f1lt_sync_batch_assert_try, sift_f1lt_sync_batch_begin_try, sift_f1lt_sync_batch_end,
    sift_f1lt_sync_batch_grow_try, sift_f1lt_sync_mem_params, sift_f1lt_tomb_corrupt_try,
    sift_f1lt_tomb_table_count_try, sift_f1lt_vis_removable_try, sift_f1lt_visit_journal_phase,
    sift_f1lt_visit_journal_summary, sift_f1lt_xid_did_commit_try, sift_f1lt_xid_in_mvcc_snap,
    sift_f1lt_xid_in_progress_try, sift_f1lt_xid_is_current, sift_f1tw_lock_try,
    sift_f1tw_prepare_dv2_try, sift_f1tw_rewrite_alloc_hdr_try,
    sift_f1tw_rewrite_drain_and_publish_try, sift_f1tw_rewrite_finish_hdr_try,
    sift_f1tw_rewrite_flush_page_try, sift_f1tw_rewrite_keep_try, sift_f1tw_tomb_corrupt_try,
    sift_f1tw_unlock, sift_store_space_exclusive,
};

#[allow(unused_imports)]
pub(crate) use super::f1_shims_ext::{
    sift_f1i_verify_run_try, sift_f1lt_check_interrupts_try, sift_f1lt_copy_data_page_try,
    sift_f1lt_flag_chains_try, sift_f1lt_lane_blocks_try, sift_f1lt_lane_bulkdelete_page_try,
    sift_f1lt_lane_iter_copy_try, sift_f1lt_lane_refresh_try, sift_f1lt_lane_verify_cb_try,
    sift_f1lt_read_next_blk_try, sift_f1lt_read_wbuf_hdr_try, sift_f1lt_rel_nblocks_try,
    sift_f1lt_seal_open_try, sift_f1lt_set_page_used, sift_f1s_cut_lock_try,
    sift_f1s_free_below_try, sift_f1s_free_profile_try, sift_f1s_free_stats_try,
    sift_f1s_lock_for_cut_try, sift_f1s_note_shrink_try, sift_f1s_online_fallback_possible,
    sift_f1s_orphan_sweep_try, sift_f1s_recycle_try, sift_f1s_rel_file_is_new,
    sift_f1s_rel_is_index, sift_f1s_rel_nblocks_try, sift_f1s_run_chain_step_try,
    sift_f1s_run_move_step_try, sift_f1s_run_shift_step_try, sift_f1s_run_shrink_step_try,
    sift_f1s_say_skipped, sift_f1s_skip_level, sift_f1s_space_test_point, sift_f1s_standby_streams,
    sift_f1s_store_tail_blocks_try, sift_f1s_store_truncate_try, sift_f1s_test_space_error_try,
    sift_f1s_unlock_rel,
};

/* ---- Store / Dirchain / Freelist (`sift_f1c_*`) ---- */

pub(crate) fn sift_f1c_rel_name(index: *mut c_void, buf: *mut u8, cap: usize) {
    rel_name_into(index, buf, cap);
}

pub(crate) unsafe fn sift_f1c_rel_locator(index: *mut c_void, out: *mut CRelFileLocator) {
    unsafe { *out = rel_locator(index) };
}

pub(crate) unsafe fn sift_f1c_rel_oid_file(
    index: *mut c_void,
    oid_out: *mut u32,
    file_out: *mut u32,
) {
    let ri = rel_info(index);
    unsafe {
        *oid_out = ri.oid;
        *file_out = ri.rel_file;
    }
}

pub(crate) fn sift_f1c_init_page_image(page: *mut u8, ptype: u16, generation: u64) {
    page_init_img(page, ptype, generation);
}

pub(crate) fn sift_f1c_set_page_used(page: *mut u8, used: u32) {
    page_set_used(page, used);
}

pub(crate) unsafe fn sift_f1c_meta_hwm_head(
    metabuf: i32,
    hwm_out: *mut u32,
    fl_head_out: *mut u32,
) {
    unsafe { f1c_meta_hwm_head(metabuf, hwm_out, fl_head_out) };
}

pub(crate) unsafe fn sift_f1c_apply_free_page(
    meta: *mut c_void,
    flpage: *mut c_void,
    ext: *const CSiftFreeExtent,
    n: i32,
    newhead: u32,
) {
    unsafe { f1c_apply_free_page(meta, flpage, ext, n, newhead) };
}

pub(crate) unsafe fn sift_f1c_dir_snap_info(
    snap: *const c_void,
    ndocs_out: *mut u64,
    sum_dl_out: *mut u64,
    nsegs_out: *mut i32,
    segs_out: *mut *const CSiftSegEntry,
) {
    unsafe {
        let s = &*(snap.cast::<CSiftDirSnapshot>());
        *ndocs_out = s.meta_u64(32);
        *sum_dl_out = s.meta_u64(40);
        *nsegs_out = s.nsegs;
        *segs_out = s.segs_ptr();
    }
}

pub(crate) unsafe fn sift_f1c_lock_meta_try(
    index: *mut c_void,
    mode: i32,
    buf_out: *mut i32,
    hwm_out: *mut u32,
    fl_head_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1c_lock_meta_rs(index, mode, buf_out, hwm_out, fl_head_out, err) }
}

pub(crate) unsafe fn sift_f1c_rel_nblocks_try(
    index: *mut c_void,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut n = 0u32;
    let st = rel_nblocks(index, &mut n, err);
    if st.is_ok() {
        unsafe { *n_out = n };
    }
    st
}

pub(crate) unsafe fn sift_f1c_horizon_try(
    index: *mut c_void,
    horizon_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 12;
    a.p[0] = index;
    let st = pg_op(5, &mut a, err);
    if st.is_ok() {
        unsafe { *horizon_out = a.u[0] };
    }
    st
}

pub(crate) fn sift_f1c_wal_conflict_try(
    index: *mut c_void,
    blk: u32,
    safexid: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 13;
    a.p[0] = index;
    a.n[1] = blk;
    a.u[0] = safexid;
    pg_op(5, &mut a, err)
}

pub(crate) unsafe fn sift_f1c_take_free_try(
    index: *mut c_void,
    blk: u32,
    idx: i32,
    n: u32,
    start_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1c_take_free_rs(index, blk, idx, n, start_out, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f1c_extend_try(
    index: *mut c_void,
    metabuf: i32,
    n: u32,
    ptype: u16,
    generation: u64,
    first_out: *mut u32,
    buf_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        f1c_extend_rs(
            index, metabuf, n, ptype, generation, first_out, buf_out, err,
        )
    }
}

pub(crate) unsafe fn sift_f1c_init_new_pages_try(
    index: *mut c_void,
    first: u32,
    n: u32,
    ptype: u16,
    generation: u64,
    bufs: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1c_init_new_pages_rs(index, first, n, ptype, generation, bufs, err) }
}

pub(crate) unsafe fn sift_f1c_write_fl_chain_try(
    index: *mut c_void,
    blks: *const u32,
    k: i32,
    ext: *const CSiftFreeExtent,
    n: i32,
    tail: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1c_write_fl_chain_rs(index, blks, k, ext, n, tail, err) }
}

pub(crate) unsafe fn sift_f1c_read_locked_try(
    index: *mut c_void,
    blk: u32,
    mode: i32,
    buf_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut b = INVALID_BUFFER;
    let mut _p = ptr::null_mut();
    let mut cond = false;
    let st = read_buf_op(
        index,
        blk,
        1,
        INVALID_BUFFER,
        mode as u32,
        &mut b,
        &mut _p,
        &mut cond,
        err,
    );
    if st.is_ok() {
        unsafe { *buf_out = b };
    }
    st
}

pub(crate) unsafe fn sift_f1c_fl_walk_try(
    index: *mut c_void,
    metabuf: i32,
    cb: extern "C" fn(*const CFreePageView, *mut c_void) -> bool,
    ctx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1c_fl_walk_rs(index, metabuf, cb, ctx, err) }
}

pub(crate) unsafe fn sift_f1c_meta_set_fl_hwm_try(
    index: *mut c_void,
    metabuf: i32,
    new_head: u32,
    set_hwm: bool,
    new_hwm: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1c_meta_set_fl_hwm_rs(index, metabuf, new_head, set_hwm, new_hwm, err) }
}

pub(crate) fn sift_f1c_rel_truncate_inval_try(
    index: *mut c_void,
    newhwm: u32,
    test_point: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    a.p[0] = index;
    a.n[0] = 7;
    a.n[1] = newhwm;
    a.b[0] = test_point;
    a.b[1] = false;
    pg_op(4, &mut a, err)
}

pub(crate) unsafe fn sift_f1c_read_page_raw_try(
    index: *mut c_void,
    blk: u32,
    page_out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match crate::r3_f1_ct_ffi::f1_host::read_buf_mode(index, blk, 0, PG_BUF_SHARE, err) {
        Ok((b, p)) => {
            unsafe {
                ptr::copy_nonoverlapping(p, page_out, SIFT_BLCKSZ);
                UnlockReleaseBuffer(b);
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f1c_live_rewrite_page_try(
    index: *mut c_void,
    blk: u32,
    generation: u64,
    nbytes: u32,
    head_slice: *const u8,
    head_len: usize,
    written_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        f1c_live_rewrite_page_rs(
            index,
            blk,
            generation,
            nbytes,
            head_slice,
            head_len,
            written_out,
            err,
        )
    }
}

pub(crate) unsafe fn sift_f1c_ref_span_try(
    index: *mut c_void,
    refs: *const CSiftChainRef,
    n: u32,
    keys: *const c_void,
    from_out: *mut u32,
    to_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1c_ref_span_rs(index, refs, n, keys, from_out, to_out, err) }
}

pub(crate) unsafe fn sift_f1c_write_new_pages_try(
    index: *mut c_void,
    blks: *const u32,
    images: *const u8,
    n: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1c_write_new_pages_rs(index, blks, images, n, err) }
}

pub(crate) fn sift_f1c_err_no_free_below_try(
    index: *mut c_void,
    below: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    f1c_err_no_free_below_rs(index, below, err)
}

pub(crate) unsafe fn sift_f1c_err_live_corrupt_try(
    index: *mut c_void,
    detail: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let d = if detail.is_null() {
        ""
    } else {
        unsafe { CStr::from_ptr(detail) }.to_str().unwrap_or("")
    };
    f1c_err_live_corrupt_rs(index, d, err)
}

pub(crate) fn sift_f1c_err_format_newer_try(
    index: *mut c_void,
    major: u16,
    minor: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    f1c_err_format_newer_rs(index, major, minor, err)
}

pub(crate) unsafe fn sift_f1c_index_known_out_try(
    index: *mut c_void,
    out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = sift_index_known_out(index) };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f1c_dir_version_pin_peek_try(
    index: *mut c_void,
    ver_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut b = INVALID_BUFFER;
    let mut _p = ptr::null_mut();
    let mut cond = false;
    let st = read_buf_op(
        index,
        SIFT_DIRECTORY_BLKNO,
        3,
        INVALID_BUFFER,
        0,
        &mut b,
        &mut _p,
        &mut cond,
        err,
    );
    if st.is_ok() {
        unsafe {
            *ver_out = sift_dir_version_peek(b);
            ReleaseBuffer(b);
        }
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f1c_dir_read_raw_try(
    index: *mut c_void,
    with_meta: bool,
    keys: *const c_void,
    snap_out: *mut *mut c_void,
    bytes_out: *mut usize,
    ver_out: *mut u32,
    cacheable_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut s = ptr::null_mut();
    let st = dir_read_rs(index, with_meta, keys, &mut s, err);
    if st.is_ok() {
        unsafe {
            let sr = &*s;
            *snap_out = s.cast();
            *bytes_out = sr.total_bytes();
            *ver_out = sr.version;
            *cacheable_out = sr.nchain == 0 && !sr.partial;
        }
    }
    st
}

pub(crate) unsafe fn sift_f1c_dir_snap_copy_bytes_try(
    raw: *const u8,
    len: usize,
    snap_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), len, 8, false, err) };
    if p.is_null() {
        return SiftStatus::ErrOom;
    }
    unsafe {
        ptr::copy_nonoverlapping(raw, p.cast(), len);
        let c = &mut *(p.cast::<CSiftDirSnapshot>());
        c.chain = ptr::null_mut();
        c.nchain = 0;
        *snap_out = p;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f1c_dir_has_page_try(
    index: *mut c_void,
    generation: u64,
    ptype: u16,
    blk: u32,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1c_dir_has_page_rs(index, generation, ptype, blk, found_out, err) }
}

pub(crate) unsafe fn sift_f1c_dir_reload_try(
    index: *mut c_void,
    slot: *mut *mut c_void,
    cxt: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    dir_reload_rs(index, slot, cxt.cast(), err)
}

pub(crate) unsafe fn sift_f1c_meta_peek_try(
    index: *mut c_void,
    hash_out: *mut u32,
    flags_out: *mut u32,
    written_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1c_meta_peek_rs(index, hash_out, flags_out, written_out, err) }
}

pub(crate) unsafe fn sift_f1c_meta_upgrade_bm25_f21_try(
    index: *mut c_void,
    flag: u32,
    minor: u16,
    changed_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1c_meta_upgrade_bm25_f21_rs(index, flag, minor, changed_out, err) }
}

pub(crate) fn sift_f1c_rekey_layout_try(
    index: *mut c_void,
    hash: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    f1c_rekey_layout_rs(index, hash, err)
}

pub(crate) unsafe fn sift_f1c_new_gen_try(
    index: *mut c_void,
    gen_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1c_new_gen_rs(index, gen_out, err) }
}

#[cfg(feature = "testing")]
pub(crate) fn sift_f1c_test_is_bgworker() -> bool {
    let mut a = SiftF1PgArgs::default();
    pg_query(3, &mut a);
    a.b[2]
}

#[cfg(feature = "testing")]
pub(crate) fn sift_f1c_test_sigkill(kind: i32, msg_kind: i32, arg0: i32, arg1: i32) {
    crate::r3_f1_ct_ffi::core_f1_store_ops::f1c_test_sigkill_rs(kind, msg_kind, arg0, arg1);
}

/* ---- Space / Relocate / Inspect (`sift_f1s_*`, `sift_f1i_*`) ---- */

pub(crate) fn sift_f1s_check_interrupts_try(err: *mut SiftErrBuf) -> SiftStatus {
    check_interrupts(err)
}

pub(crate) unsafe fn sift_f1s_new_gen_try(
    rel: *mut c_void,
    gen_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::r3_f1_ct_ffi::core_store::sift_rs_f1_store_new_gen(rel, gen_out, err) }
}

pub(crate) unsafe fn sift_f1s_wt_reserve_try(
    wt: *mut c_void,
    nblocks: u32,
    blk_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 5;
    a.p[0] = wt;
    a.n[2] = nblocks;
    let st = pg_op(5, &mut a, err);
    if st.is_ok() {
        unsafe { *blk_out = a.n[1] };
    }
    st
}

pub(crate) unsafe fn sift_f1s_wt_reserve_below_try(
    wt: *mut c_void,
    want: u32,
    min_blocks: u32,
    limit: u32,
    got_out: *mut u32,
    blk_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 6;
    a.p[0] = wt;
    a.n[2] = want;
    a.n[3] = min_blocks;
    a.u[0] = u64::from(limit);
    let st = pg_op(5, &mut a, err);
    if st.is_ok() {
        unsafe {
            *got_out = a.n[0];
            *blk_out = a.n[1];
        }
    }
    st
}

pub(crate) fn sift_f1s_wt_release_try(
    wt: *mut c_void,
    blk: u32,
    nblocks: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 7;
    a.p[0] = wt;
    a.n[1] = blk;
    a.n[2] = nblocks;
    pg_op(5, &mut a, err)
}

pub(crate) fn sift_f1s_wt_put_page_try(
    wt: *mut c_void,
    blk: u32,
    page: *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 8;
    a.p[0] = wt;
    a.n[1] = blk;
    a.p[1] = page.cast_mut().cast();
    pg_op(5, &mut a, err)
}

pub(crate) fn sift_f1s_wt_finish_try(wt: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 9;
    a.p[0] = wt;
    pg_op(5, &mut a, err)
}

pub(crate) unsafe fn sift_f1s_read_checked_page_try(
    rel: *mut c_void,
    blk: u32,
    ptype: u16,
    generation: u64,
    page_out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1s_read_checked_page_rs(rel, blk, ptype, generation, page_out, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f1s_remap_page_try(
    page: *mut u8,
    ptype: u16,
    generation: u64,
    data_ext: *const CSiftExtent,
    ndata: i32,
    map: *const c_void,
    relocate_page: *const c_void,
    call_reloc_cb: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        f1s_remap_page_rs(
            page,
            ptype,
            generation,
            data_ext,
            ndata,
            map,
            relocate_page,
            call_reloc_cb,
            err,
        )
    }
}

pub(crate) fn sift_f1s_test_shrink_gate_try(err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 0;
    pg_op(16, &mut a, err)
}

pub(crate) unsafe fn sift_f1s_imm_extents_try(
    rel: *mut c_void,
    e: *const CSiftSegEntry,
    ext_out: *mut *mut CSiftExtent,
    n_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut raw = ptr::null_mut();
    let st = unsafe { sift_rs_r3_store_immutable_extents(rel, e.cast(), n_out, &mut raw, err) };
    if st.is_ok() {
        unsafe { *ext_out = raw.cast() };
    }
    st
}

pub(crate) unsafe fn sift_f1s_lane_extents_try(
    rel: *mut c_void,
    e: *const CSiftSegEntry,
    ext_out: *mut *mut CSiftExtent,
    n_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut nb = 0;
    let mut blks = ptr::null_mut();
    let hdr = unsafe { (*e).header_blk };
    crate::r3_core_ffi::st_try!(unsafe { sift_rs_f1_lane_blocks(rel, e, &mut nb, &mut blks, err) });
    unsafe { sift_rs_f1_blocks_to_extents(blks, nb, hdr, n_out, ext_out, err) }
}

pub(crate) unsafe fn sift_f1s_dir_snap_chain_segs(
    snap: *const c_void,
    segs_out: *mut *const CSiftSegEntry,
    nsegs_out: *mut i32,
    chain_out: *mut *const u32,
    nchain_out: *mut i32,
) {
    unsafe {
        let s = &*(snap.cast::<CSiftDirSnapshot>());
        *segs_out = s.segs_ptr();
        *nsegs_out = s.nsegs;
        *chain_out = s.chain;
        *nchain_out = s.nchain;
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f1s_dir_read_try(
    rel: *mut c_void,
    snap_out: *mut *mut c_void,
    hwm_out: *mut u32,
    in_backoff_out: *mut bool,
    segs_out: *mut *const CSiftSegEntry,
    nsegs_out: *mut i32,
    chain_out: *mut *const u32,
    nchain_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut s = ptr::null_mut();
    let st = dir_read_rs(rel, true, ptr::null(), &mut s, err);
    if st.is_ok() {
        let mut ba = SiftF1PgArgs::default();
        ba.n[0] = 13;
        ba.p[0] = unsafe { (*s).meta.as_ptr().cast_mut().cast() };
        pg_query(7, &mut ba);
        unsafe {
            let sr = &*s;
            *snap_out = s.cast();
            *hwm_out = sr.meta_u32(52);
            *in_backoff_out = ba.b[0];
            *segs_out = sr.segs_ptr();
            *nsegs_out = sr.nsegs;
            *chain_out = sr.chain;
            *nchain_out = sr.nchain;
        }
    }
    st
}

pub(crate) unsafe fn sift_f1s_dir_free(snap: *mut c_void) {
    unsafe { sift_dir_free(snap.cast()) };
}
