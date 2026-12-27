//! Drop-in `pub(crate)` Rust shims replacing the ~120 deleted `sift_f1*_try`
//! C host hooks in `core_f1_{lane_tomb,space,store}*.c`.

pub(crate) mod prelude {
    #![allow(unused_imports)]
    pub(crate) use core::ffi::{CStr, c_char, c_int, c_void};
    pub(crate) use core::ptr;

    pub(crate) use sift_abi::ffi::{CItemPointerData, CRelFileLocator};
    pub(crate) use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
    pub(crate) use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

    pub(crate) use crate::c::sift_host_alloc;
    pub(crate) use crate::consts::SIFT_BLCKSZ;
    pub(crate) use crate::host::sift_rs_r3_store_immutable_extents;
    pub(crate) use crate::lane::lane::{
        CSiftWbufHeaderData, sift_rs_f1_blocks_to_extents, sift_rs_f1_lane_blocks,
    };
    pub(crate) use crate::lane::ops::{
        f1lt_flag_chains_rs, f1lt_lane_blocks_rs, f1lt_lane_bulkdelete_page_rs,
        f1lt_lane_iter_copy_rs, f1lt_lane_refresh_rs, f1lt_lane_verify_cb_rs,
        f1lt_read_next_blk_rs, f1lt_seal_open_rs, lane_copy_page_rs, lane_read_header_rs,
    };
    pub(crate) use crate::store::freelist::CFreePageView;
    pub(crate) use crate::store::freelist_ops::{
        sift_rs_f1_recycle, sift_rs_f1_store_tail_blocks, sift_rs_f1_store_truncate,
    };
    pub(crate) use crate::store::host::{
        GetTopTransactionIdIfAny, PG_BUF_SHARE, ReleaseBuffer, SIFT_DIRECTORY_BLKNO,
        SIFT_TOMB_LOCK_BLKNO, TransactionIdIsCurrentTransactionId, UnlockRelation,
        UnlockReleaseBuffer, check_interrupts, hash_destroy, lock_page, page_init_img,
        page_set_used, read_buf_op, rel_info, rel_locator, rel_name_into, rel_nblocks,
        sift_cache_limit_bytes, sift_maint_standby_info, sift_mem_maint_kb, sift_srun_active,
        unlock_page, visit_phase, xid_in_mvcc_snapshot,
    };
    pub(crate) use crate::store::host::{
        sift_f1c_buf_copy_page, sift_f1c_buf_page_info, sift_f1c_dir_memo_cache_register,
        sift_f1c_dirchain_cache_register, sift_f1c_limit_max_segments,
        sift_f1c_recovery_in_progress, sift_f1c_unlock_release_buf, with_buffer_unlocked,
    };
    pub(crate) use crate::store::ops::CSiftDirSnapshot;
    pub(crate) use crate::store::ops::dir_read_rs;
    pub(crate) use crate::store::ops::dir_reload_rs;
    pub(crate) use crate::store::ops::f1c_apply_free_page;
    pub(crate) use crate::store::ops::f1c_dir_has_page_rs;
    pub(crate) use crate::store::ops::f1c_err_format_newer_rs;
    pub(crate) use crate::store::ops::f1c_err_live_corrupt_rs;
    pub(crate) use crate::store::ops::f1c_err_no_free_below_rs;
    pub(crate) use crate::store::ops::f1c_extend_rs;
    pub(crate) use crate::store::ops::f1c_fl_walk_rs;
    pub(crate) use crate::store::ops::f1c_init_new_pages_rs;
    pub(crate) use crate::store::ops::f1c_live_rewrite_page_rs;
    pub(crate) use crate::store::ops::f1c_lock_meta_rs;
    pub(crate) use crate::store::ops::f1c_meta_hwm_head;
    pub(crate) use crate::store::ops::f1c_meta_peek_rs;
    pub(crate) use crate::store::ops::f1c_meta_set_fl_hwm_rs;
    pub(crate) use crate::store::ops::f1c_meta_upgrade_bm25_f21_rs;
    pub(crate) use crate::store::ops::f1c_new_gen_rs;
    pub(crate) use crate::store::ops::f1c_ref_span_rs;
    pub(crate) use crate::store::ops::f1c_rekey_layout_rs;
    pub(crate) use crate::store::ops::f1c_take_free_rs;
    pub(crate) use crate::store::ops::f1c_write_fl_chain_rs;
    pub(crate) use crate::store::ops::f1c_write_new_pages_rs;
    pub(crate) use crate::store::ops::sift_dir_free;
    pub(crate) use crate::store::ops::sift_dir_version_peek;
    pub(crate) use crate::store::ops::store_free_below_rs;
    pub(crate) use crate::store::ops::store_free_profile_rs;
    pub(crate) use crate::store::ops::store_free_stats_rs;
    pub(crate) use crate::store::space::CFreeStats;
    pub(crate) use crate::store::space_relocation::{
        cut_say_relocated_rs, cut_say_skipped_rs, cut_say_truncated_rs, f1i_verify_run_rs,
        f1s_cut_lock_rs, f1s_lock_for_cut_rs, f1s_note_shrink_rs, f1s_online_fallback_possible,
        f1s_orphan_sweep_rs, f1s_read_checked_page_rs, f1s_remap_page_rs, f1s_run_chain_step_rs,
        f1s_run_move_step_rs, f1s_run_shift_step_rs, f1s_run_shrink_step_rs,
        f1s_test_space_error_rs,
    };
    pub(crate) use crate::store::types::{
        CSiftChainRef, CSiftExtent, CSiftFreeExtent, CSiftSegEntry,
    };
    pub(crate) use crate::tomb::abi::{
        CSiftTombLog, CSiftTombPageRead, CTombHdrInfo, CTombSortRunCur, CTombSortRunSet,
    };
    pub(crate) use crate::tomb::journal::CPjdirPageSnapshot;
    pub(crate) use crate::tomb::ops::{
        f1lt_hotm_enter_rs, f1lt_hotm_spill_rs, f1lt_jdir_read_page_rs, f1lt_journal_test_note,
        f1lt_read_tomb_hdr_rs, f1lt_read_tomb_page_rs, f1lt_srun_add_rs, f1lt_srun_cur_chunk_rs,
        f1lt_srun_cur_init_rs, f1lt_srun_cur_next_rs, f1lt_srun_cur_peek_rs, f1lt_srun_cur_seek_rs,
        f1lt_srun_range_rs, f1lt_tomb_corrupt_cstr, f1lt_tomb_table_count_rs, f1tw_prepare_dv2_rs,
        f1tw_rewrite_alloc_hdr_rs, f1tw_rewrite_drain_and_publish_rs, f1tw_rewrite_finish_hdr_rs,
        f1tw_rewrite_flush_page_rs, f1tw_rewrite_keep_rs,
    };
    pub(crate) use crate::tomb::tomb::CSiftTomb;
    pub(crate) use crate::tomb::write::{
        CPairJournalPageSummaryV1, CRewriteState, TombKeepDvFn, TombKeepFn,
    };
}
pub(crate) use self::prelude::*;
#[cfg(feature = "testing")]
use crate::store::host::InspectLimits;
use crate::store::host::{InspectRuntime, StoreGate, StoreLock, StoreWal};
pub(crate) use crate::tomb::shims::{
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
use sift_pg_base::pg_leaf;

pub(crate) use crate::store::relation_hooks::{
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

pub(crate) use crate::store::shims::prelude::rel_name_into as sift_f1c_rel_name;

pub(crate) unsafe fn sift_f1c_rel_locator(
    index: *mut sift_abi::HostRel,
    out: &mut CRelFileLocator,
) {
    *out = rel_locator(index);
}

pub(crate) unsafe fn sift_f1c_rel_oid_file(
    index: *mut sift_abi::HostRel,
    oid_out: &mut u32,
    file_out: &mut u32,
) {
    let ri = rel_info(index);
    *oid_out = ri.oid;
    *file_out = ri.rel_file;
}

pub(crate) use crate::store::shims::prelude::page_init_img as sift_f1c_init_page_image;

pub(crate) use crate::store::shims::prelude::page_set_used as sift_f1c_set_page_used;

pub(crate) fn sift_f1c_meta_hwm_head(metabuf: i32, hwm_out: &mut u32, fl_head_out: &mut u32) {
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
    ndocs_out: &mut u64,
    sum_dl_out: &mut u64,
    nsegs_out: &mut i32,
    segs_out: &mut *const CSiftSegEntry,
) {
    unsafe {
        let s = &*(snap.cast::<CSiftDirSnapshot>());
        *ndocs_out = s.meta_u64(32);
        *sum_dl_out = s.meta_u64(40);
        *nsegs_out = s.nsegs;
        *segs_out = s.segs_ptr();
    }
}

pub(crate) use crate::store::shims::prelude::f1c_lock_meta_rs as sift_f1c_lock_meta_try;

pub(crate) unsafe fn sift_f1c_rel_nblocks_try(
    index: *mut sift_abi::HostRel,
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
    index: *mut sift_abi::HostRel,
    horizon_out: *mut u64,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(StoreLock; n0: 12, p0: index);
    let st = unsafe { a.try_call() };
    if st.is_ok() {
        unsafe { *horizon_out = a.u0 };
    }
    st
}

pub(crate) fn sift_f1c_wal_conflict_try(
    index: *mut sift_abi::HostRel,
    blk: u32,
    safexid: u64,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(StoreLock; n0: 13, p0: index, n1: blk, u0: safexid);
    unsafe { a.try_call() }
}

pub(crate) use crate::store::shims::prelude::f1c_take_free_rs as sift_f1c_take_free_try;

pub(crate) use crate::store::shims::prelude::f1c_extend_rs as sift_f1c_extend_try;

pub(crate) use crate::store::shims::prelude::f1c_init_new_pages_rs as sift_f1c_init_new_pages_try;

pub(crate) use crate::store::shims::prelude::f1c_write_fl_chain_rs as sift_f1c_write_fl_chain_try;

pub(crate) unsafe fn sift_f1c_read_locked_try(
    index: *mut sift_abi::HostRel,
    blk: u32,
    mode: i32,
    buf_out: &mut i32,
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
        *buf_out = b;
    }
    st
}

pub(crate) use crate::store::shims::prelude::f1c_fl_walk_rs as sift_f1c_fl_walk_try;

pub(crate) use crate::store::shims::prelude::f1c_meta_set_fl_hwm_rs as sift_f1c_meta_set_fl_hwm_try;

pub(crate) fn sift_f1c_rel_truncate_inval_try(
    index: *mut sift_abi::HostRel,
    newhwm: u32,
    test_point: bool,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(StoreWal; p0: index, n0: 7, n1: newhwm, b0: test_point, b1: false);
    unsafe { a.try_call() }
}

pub(crate) unsafe fn sift_f1c_read_page_raw_try(
    index: *mut sift_abi::HostRel,
    blk: u32,
    page_out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match crate::store::host::read_buf_mode(index, blk, 0, PG_BUF_SHARE, err) {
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

pub(crate) use crate::store::shims::prelude::f1c_live_rewrite_page_rs as sift_f1c_live_rewrite_page_try;

pub(crate) use crate::store::shims::prelude::f1c_ref_span_rs as sift_f1c_ref_span_try;

pub(crate) use crate::store::shims::prelude::f1c_write_new_pages_rs as sift_f1c_write_new_pages_try;

pub(crate) use crate::store::shims::prelude::f1c_err_no_free_below_rs as sift_f1c_err_no_free_below_try;

pub(crate) unsafe fn sift_f1c_err_live_corrupt_try(
    index: *mut sift_abi::HostRel,
    detail: *const c_char,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let d = if detail.is_null() {
        ""
    } else {
        unsafe { CStr::from_ptr(detail) }.to_str().unwrap_or("")
    };
    f1c_err_live_corrupt_rs(index, d, err)
}

pub(crate) use crate::store::shims::prelude::f1c_err_format_newer_rs as sift_f1c_err_format_newer_try;

pub(crate) unsafe fn sift_f1c_dir_version_pin_peek_try(
    index: *mut sift_abi::HostRel,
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
    index: *mut sift_abi::HostRel,
    with_meta: bool,
    keys: *const c_void,
    snap_out: &mut *mut c_void,
    bytes_out: &mut usize,
    ver_out: &mut u32,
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

pub(crate) use crate::store::shims::prelude::f1c_dir_has_page_rs as sift_f1c_dir_has_page_try;

pub(crate) unsafe fn sift_f1c_dir_reload_try(
    index: *mut sift_abi::HostRel,
    slot: *mut *mut c_void,
    cxt: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    dir_reload_rs(index, slot, cxt, err)
}

pub(crate) use crate::store::shims::prelude::f1c_meta_peek_rs as sift_f1c_meta_peek_try;

pub(crate) use crate::store::shims::prelude::f1c_meta_upgrade_bm25_f21_rs as sift_f1c_meta_upgrade_bm25_f21_try;

pub(crate) use crate::store::shims::prelude::f1c_rekey_layout_rs as sift_f1c_rekey_layout_try;

pub(crate) use crate::store::shims::prelude::f1c_new_gen_rs as sift_f1c_new_gen_try;

#[cfg(feature = "testing")]
pub(crate) fn sift_f1c_test_is_bgworker() -> bool {
    let mut a = InspectLimits::default();
    unsafe { a.read() };
    a.b2
}

#[cfg(feature = "testing")]
pub(crate) fn sift_f1c_test_sigkill(kind: i32, msg_kind: i32, arg0: i32, arg1: i32) {
    crate::store::ops::f1c_test_sigkill_rs(kind, msg_kind, arg0, arg1);
}

/* ---- Space / Relocate / Inspect (`sift_f1s_*`, `sift_f1i_*`) ---- */

pub(crate) use crate::store::shims::prelude::check_interrupts as sift_f1s_check_interrupts_try;

pub(crate) use crate::store::store::sift_rs_f1_store_new_gen as sift_f1s_new_gen_try;

pub(crate) unsafe fn sift_f1s_wt_reserve_try(
    wt: *mut c_void,
    nblocks: u32,
    blk_out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(StoreLock; n0: 5, p0: wt, n2: nblocks);
    let st = unsafe { a.try_call() };
    if st.is_ok() {
        unsafe { *blk_out = a.n1 };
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
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(StoreLock; n0: 6, p0: wt, n2: want, n3: min_blocks, u0: u64::from(limit));
    let st = unsafe { a.try_call() };
    if st.is_ok() {
        unsafe {
            *got_out = a.n0;
            *blk_out = a.n1;
        }
    }
    st
}

pub(crate) fn sift_f1s_wt_release_try(
    wt: *mut c_void,
    blk: u32,
    nblocks: u32,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(StoreLock; n0: 7, p0: wt, n1: blk, n2: nblocks);
    unsafe { a.try_call() }
}

pub(crate) fn sift_f1s_wt_put_page_try(
    wt: *mut c_void,
    blk: u32,
    page: *const u8,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(StoreLock; n0: 8, p0: wt, n1: blk, p1: page.cast_mut());
    unsafe { a.try_call() }
}

pub(crate) fn sift_f1s_wt_finish_try(wt: *mut c_void) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(StoreLock; n0: 9, p0: wt);
    unsafe { a.try_call() }
}

pub(crate) use crate::store::shims::prelude::f1s_read_checked_page_rs as sift_f1s_read_checked_page_try;

pub(crate) use crate::store::shims::prelude::f1s_remap_page_rs as sift_f1s_remap_page_try;

pub(crate) fn sift_f1s_test_shrink_gate_try() -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(StoreGate; n0: 0);
    unsafe { a.try_call() }
}

pub unsafe fn sift_f1s_imm_extents_try(
    rel: *mut sift_abi::HostRel,
    e: *const CSiftSegEntry,
    ext_out: &mut *mut CSiftExtent,
    n_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut raw = ptr::null_mut();
    let st = unsafe { sift_rs_r3_store_immutable_extents(rel, e.cast(), n_out, &mut raw, err) };
    if st.is_ok() {
        *ext_out = raw;
    }
    st
}

pub(crate) unsafe fn sift_f1s_lane_extents_try(
    rel: *mut sift_abi::HostRel,
    e: *const CSiftSegEntry,
    ext_out: &mut *mut CSiftExtent,
    n_out: &mut i32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut nb = 0;
    let mut blks = ptr::null_mut();
    let hdr = unsafe { (*e).header_blk };
    crate::try_status!(unsafe { sift_rs_f1_lane_blocks(rel, e, &mut nb, &mut blks, err) });
    unsafe {
        crate::guard::run_ffi(err, || {
            sift_rs_f1_blocks_to_extents(blks, nb, hdr, n_out, ext_out)
        })
    }
}

pub(crate) unsafe fn sift_f1s_dir_snap_chain_segs(
    snap: *const c_void,
    segs_out: &mut *const CSiftSegEntry,
    nsegs_out: &mut i32,
    chain_out: &mut *const u32,
    nchain_out: &mut i32,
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
    rel: *mut sift_abi::HostRel,
    snap_out: &mut *mut c_void,
    hwm_out: &mut u32,
    in_backoff_out: &mut bool,
    segs_out: &mut *const CSiftSegEntry,
    nsegs_out: &mut i32,
    chain_out: &mut *const u32,
    nchain_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut s = ptr::null_mut();
    let st = dir_read_rs(rel, true, ptr::null(), &mut s, err);
    if st.is_ok() {
        let mut ba = pg_leaf!(InspectRuntime; n0: 13);
        ba.p0 = unsafe { (*s).meta.as_ptr().cast_mut().cast() };
        unsafe {
            ba.read();
            let sr = &*s;
            *snap_out = s.cast();
            *hwm_out = sr.meta_u32(52);
            *in_backoff_out = ba.b0;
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
