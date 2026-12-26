//! Split companion module for `f1_shims_ext.rs`.

#[allow(unused_imports)]
use crate::f1::store::shims::prelude::*;
#[allow(unused_imports)]
use crate::f1::store::shims::{
    sift_f1c_apply_free_page, sift_f1c_dir_has_page_try, sift_f1c_dir_read_raw_try,
    sift_f1c_dir_reload_try, sift_f1c_dir_snap_copy_bytes_try, sift_f1c_dir_snap_info,
    sift_f1c_dir_version_pin_peek_try, sift_f1c_err_format_newer_try,
    sift_f1c_err_live_corrupt_try, sift_f1c_err_no_free_below_try, sift_f1c_extend_try,
    sift_f1c_fl_walk_try, sift_f1c_horizon_try, sift_f1c_index_known_out_try,
    sift_f1c_init_new_pages_try, sift_f1c_init_page_image, sift_f1c_live_rewrite_page_try,
    sift_f1c_lock_meta_try, sift_f1c_meta_hwm_head, sift_f1c_meta_peek_try,
    sift_f1c_meta_set_fl_hwm_try, sift_f1c_meta_upgrade_bm25_f21_try, sift_f1c_new_gen_try,
    sift_f1c_read_locked_try, sift_f1c_read_page_raw_try, sift_f1c_ref_span_try,
    sift_f1c_rekey_layout_try, sift_f1c_rel_locator, sift_f1c_rel_name, sift_f1c_rel_nblocks_try,
    sift_f1c_rel_oid_file, sift_f1c_rel_truncate_inval_try, sift_f1c_set_page_used,
    sift_f1c_take_free_try, sift_f1c_wal_conflict_try, sift_f1c_write_fl_chain_try,
    sift_f1c_write_new_pages_try, sift_f1s_check_interrupts_try, sift_f1s_dir_free,
    sift_f1s_dir_read_try, sift_f1s_dir_snap_chain_segs, sift_f1s_imm_extents_try,
    sift_f1s_lane_extents_try, sift_f1s_new_gen_try, sift_f1s_read_checked_page_try,
    sift_f1s_remap_page_try, sift_f1s_test_shrink_gate_try, sift_f1s_wt_finish_try,
    sift_f1s_wt_put_page_try, sift_f1s_wt_release_try, sift_f1s_wt_reserve_below_try,
    sift_f1s_wt_reserve_try,
};
#[cfg(feature = "testing")]
#[allow(unused_imports)]
use crate::f1::store::shims::{sift_f1c_test_is_bgworker, sift_f1c_test_sigkill};

#[allow(unused_imports)]
use crate::f1::store::shims_ext::{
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

pub(crate) fn sift_f1lt_stats_add(stats: *mut c_void, live: i64, removed: i64) {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 11;
    a.p[0] = stats;
    a.i[0] = live;
    a.i[1] = removed;
    pg_query(7, &mut a);
}

pub(crate) fn sift_f1lt_visit_journal_summary() {
    visit_phase(0);
}

pub(crate) fn sift_f1lt_visit_journal_phase(which: c_int) {
    visit_phase(match which {
        0 => 1,
        1 => 2,
        2 => 3,
        _ => 4,
    });
}

pub(crate) fn sift_f1lt_journal_test_note(pages_read: u64, records_read: u64, pages_skipped: u64) {
    f1lt_journal_test_note(pages_read, records_read, pages_skipped);
}

pub(crate) unsafe fn sift_f1lt_dir_segs(
    dir: *const c_void,
    segs_out: *mut *const CSiftSegEntry,
) -> c_int {
    unsafe {
        let s = &*(dir.cast::<CSiftDirSnapshot>());
        *segs_out = s.segs_ptr();
        s.nsegs
    }
}

pub(crate) fn sift_f1lt_srun_active(s: *const CTombSortRunSet) -> bool {
    unsafe { sift_srun_active(s.cast()) }
}

pub(crate) unsafe fn sift_f1lt_srun_add_try(
    s: *mut CTombSortRunSet,
    recs: *const c_void,
    n: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1lt_srun_add_rs(s, recs, n, err) }
}

pub(crate) unsafe fn sift_f1lt_srun_range_try(
    s: *const CTombSortRunSet,
    lo: u64,
    hi: u64,
    out: *mut *mut c_void,
    n: *mut u32,
    cap: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1lt_srun_range_rs(s, lo, hi, out, n, cap, err) }
}

pub(crate) unsafe fn sift_f1lt_srun_cur_init_try(
    c: *mut CTombSortRunCur,
    s: *const CTombSortRunSet,
    run_idx: c_int,
    recsz: u32,
    cxt: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1lt_srun_cur_init_rs(c, s, run_idx, recsz, cxt, err) }
}

pub(crate) unsafe fn sift_f1lt_srun_cur_seek_try(
    c: *mut CTombSortRunCur,
    s: *const CTombSortRunSet,
    run_idx: u32,
    lo: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1lt_srun_cur_seek_rs(c, s, run_idx, lo, err) }
}

pub(crate) unsafe fn sift_f1lt_srun_cur_peek_try(
    c: *mut CTombSortRunCur,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1lt_srun_cur_peek_rs(c, out, err) }
}

pub(crate) unsafe fn sift_f1lt_srun_cur_next_try(
    c: *mut CTombSortRunCur,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1lt_srun_cur_next_rs(c, err) }
}

pub(crate) unsafe fn sift_f1lt_srun_cur_chunk_try(
    c: *mut CTombSortRunCur,
    n_out: *mut u32,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1lt_srun_cur_chunk_rs(c, n_out, out, err) }
}

pub(crate) fn sift_f1lt_hotm_destroy(hotm: *mut c_void) {
    unsafe { hash_destroy(hotm) };
}

pub(crate) unsafe fn sift_f1lt_hotm_find(hotm: *mut c_void, key: u64, pred_out: *mut u64) -> bool {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 9;
    a.p[0] = hotm;
    a.u[0] = key;
    pg_query(7, &mut a);
    if a.b[0] {
        unsafe { *pred_out = a.u[1] };
    }
    a.b[0]
}

pub(crate) unsafe fn sift_f1lt_hotm_enter_try(
    hotm_slot: *mut *mut c_void,
    cxt: *mut c_void,
    succ: u64,
    pred: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1lt_hotm_enter_rs(hotm_slot, cxt, succ, pred, err) }
}

pub(crate) unsafe fn sift_f1lt_hotm_spill_try(
    hotm_slot: *mut *mut c_void,
    hotspilled: *mut CTombSortRunSet,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1lt_hotm_spill_rs(hotm_slot, hotspilled, err) }
}

pub(crate) unsafe fn sift_f1lt_regrow_huge_try(
    cxt: *mut c_void,
    ptr_io: *mut *mut c_void,
    bytes: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 2;
    a.p[0] = cxt;
    a.p[1] = unsafe { *ptr_io };
    a.u[0] = bytes as u64;
    let st = pg_op(10, &mut a, err);
    if st.is_ok() {
        unsafe { *ptr_io = a.p[1] };
    }
    st
}

pub(crate) unsafe fn sift_f1lt_tomb_table_count_try(
    rel: *mut c_void,
    e: *const CSiftSegEntry,
    t: *const CSiftTombLog,
    n_out: *mut u64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1lt_tomb_table_count_rs(rel, e, t, n_out, ok_out, err) }
}

pub(crate) unsafe fn sift_f1lt_read_tomb_hdr_try(
    rel: *mut c_void,
    e: *const CSiftSegEntry,
    out: *mut CTombHdrInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1lt_read_tomb_hdr_rs(rel, e, out, err) }
}

pub(crate) unsafe fn sift_f1lt_read_tomb_page_try(
    rel: *mut c_void,
    generation: u64,
    blk: u32,
    from: u32,
    published: bool,
    remaining: u64,
    read_out: *mut CSiftTombPageRead,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        f1lt_read_tomb_page_rs(
            rel, generation, blk, from, published, remaining, read_out, err,
        )
    }
}

pub(crate) unsafe fn sift_f1lt_sync_mem_params(
    cache_limit: *mut u64,
    work_mem_kb: *mut u64,
    maint_kb: *mut u64,
) {
    let mut a = SiftF1PgArgs::default();
    pg_query(3, &mut a);
    unsafe {
        *cache_limit = sift_cache_limit_bytes() as u64;
        *work_mem_kb = a.u[0];
        *maint_kb = sift_mem_maint_kb() as u64;
    }
}

pub(crate) unsafe fn sift_f1lt_sync_batch_begin_try(
    budget_bytes: u64,
    init_cap: u32,
    scope_out: *mut *mut c_void,
    buf_out: *mut *mut CSiftTomb,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *scope_out = ptr::null_mut();
        *buf_out = ptr::null_mut();
    }
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 4;
    a.u[0] = budget_bytes;
    a.n[1] = init_cap;
    let st = pg_op(10, &mut a, err);
    if st.is_ok() {
        unsafe {
            *scope_out = a.p[0];
            *buf_out = a.p[1].cast();
        }
    }
    st
}

pub(crate) unsafe fn sift_f1lt_sync_batch_grow_try(
    scope: *mut c_void,
    buf_io: *mut *mut CSiftTomb,
    new_cap: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 5;
    a.p[0] = scope;
    a.p[1] = unsafe { *buf_io }.cast();
    a.n[1] = new_cap;
    let st = pg_op(10, &mut a, err);
    if st.is_ok() {
        unsafe { *buf_io = a.p[1].cast() };
    }
    st
}

pub(crate) fn sift_f1lt_sync_batch_assert_try(
    scope: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 6;
    a.p[0] = scope;
    pg_op(10, &mut a, err)
}

pub(crate) fn sift_f1lt_sync_batch_end(scope: *mut c_void) {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 10;
    a.p[0] = scope;
    pg_query(7, &mut a);
}

pub(crate) unsafe fn sift_f1lt_clog_committed_try(
    xid: u32,
    known_out: *mut bool,
    committed_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 0;
    a.n[1] = xid;
    let st = pg_op(11, &mut a, err);
    if st.is_ok() {
        unsafe {
            *known_out = a.b[0];
            *committed_out = a.b[1];
        }
    }
    st
}

pub(crate) unsafe fn sift_f1lt_xid_in_progress_try(
    xid: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 1;
    a.n[1] = xid;
    let st = pg_op(11, &mut a, err);
    if st.is_ok() {
        unsafe { *out = a.b[0] };
    }
    st
}

pub(crate) fn sift_f1lt_xid_is_current(xid: u32) -> bool {
    unsafe { TransactionIdIsCurrentTransactionId(xid) }
}
pub(crate) fn sift_f1lt_has_top_xid() -> bool {
    unsafe { GetTopTransactionIdIfAny() != 0 }
}

pub(crate) unsafe fn sift_f1lt_snap_info(
    snap: *const c_void,
    snap_type_out: *mut c_int,
    curcid_out: *mut u32,
) {
    let mut a = SiftF1PgArgs::default();
    a.p[0] = snap.cast_mut();
    pg_query(6, &mut a);
    unsafe {
        *snap_type_out = a.i[0] as c_int;
        *curcid_out = a.n[0];
    }
}

pub(crate) fn sift_f1lt_xid_in_mvcc_snap(xid: u32, snap: *const c_void) -> bool {
    unsafe { XidInMVCCSnapshot(xid, snap) }
}

pub(crate) unsafe fn sift_f1lt_xid_did_commit_try(
    xid: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 2;
    a.n[1] = xid;
    let st = pg_op(11, &mut a, err);
    if st.is_ok() {
        unsafe { *out = a.b[0] };
    }
    st
}

pub(crate) fn sift_f1lt_snap_set_xmax(snap: *mut c_void, xid: u32) {
    let mut a = SiftF1PgArgs::default();
    a.p[0] = snap;
    a.n[0] = xid;
    a.b[0] = true;
    pg_query(6, &mut a);
}

pub(crate) unsafe fn sift_f1lt_vis_removable_try(
    snap: *const c_void,
    xid: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 3;
    a.n[1] = xid;
    a.p[0] = snap.cast_mut();
    let st = pg_op(11, &mut a, err);
    if st.is_ok() {
        unsafe { *out = a.b[0] };
    }
    st
}

pub(crate) fn sift_f1lt_ring_slot(ring: *mut u32) -> u32 {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 14;
    a.p[0] = ring.cast();
    pg_query(7, &mut a);
    a.n[1]
}

pub(crate) fn sift_f1lt_tomb_corrupt_try(
    rel: *mut c_void,
    detail: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    f1lt_tomb_corrupt_cstr(rel, detail, err)
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f1lt_jdir_read_page_try(
    rel: *mut c_void,
    generation: u64,
    blk: u32,
    from_pos: u16,
    ents_out: *mut CPairJournalPageSummaryV1,
    cap_out: u16,
    snap_out: *mut CPjdirPageSnapshot,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        f1lt_jdir_read_page_rs(
            rel, generation, blk, from_pos, ents_out, cap_out, snap_out, err,
        )
    }
}

pub(crate) fn sift_f1tw_lock_try(rel: *mut c_void, excl: bool, err: *mut SiftErrBuf) -> SiftStatus {
    lock_page(rel, SIFT_TOMB_LOCK_BLKNO, excl, err)
}

pub(crate) fn sift_f1tw_unlock(rel: *mut c_void, excl: bool) {
    unlock_page(rel, SIFT_TOMB_LOCK_BLKNO, excl);
}

pub(crate) fn sift_f1tw_tomb_corrupt_try(
    rel: *mut c_void,
    detail: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    f1lt_tomb_corrupt_cstr(rel, detail, err)
}

pub(crate) unsafe fn sift_f1tw_prepare_dv2_try(
    rel: *mut c_void,
    has_lineage: bool,
    out_dv2: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1tw_prepare_dv2_rs(rel, has_lineage, out_dv2, err) }
}

pub(crate) unsafe fn sift_f1tw_rewrite_alloc_hdr_try(
    rel: *mut c_void,
    generation: u64,
    st: *mut CRewriteState,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1tw_rewrite_alloc_hdr_rs(rel, generation, st, err) }
}

pub(crate) unsafe fn sift_f1tw_rewrite_keep_try(
    keep: TombKeepFn,
    keep_dv: Option<TombKeepDvFn>,
    ent: *mut CSiftTomb,
    nrec: u32,
    arg: *mut c_void,
    out_keep: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1tw_rewrite_keep_rs(keep, keep_dv, ent, nrec, arg, out_keep, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f1tw_rewrite_flush_page_try(
    rel: *mut c_void,
    generation: u64,
    has_lineage: bool,
    dv2: bool,
    ents: *const CSiftTomb,
    nent: u32,
    st: *mut CRewriteState,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1tw_rewrite_flush_page_rs(rel, generation, has_lineage, dv2, ents, nent, st, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f1tw_rewrite_finish_hdr_try(
    rel: *mut c_void,
    t: *const CSiftTombLog,
    old: *const CSiftSegEntry,
    generation: u64,
    kept: u64,
    st: *mut CRewriteState,
    fresh_out: *mut CSiftSegEntry,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1tw_rewrite_finish_hdr_rs(rel, t, old, generation, kept, st, fresh_out, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f1tw_rewrite_drain_and_publish_try(
    rel: *mut c_void,
    t: *mut CSiftTombLog,
    old: *const CSiftSegEntry,
    fresh: *const CSiftSegEntry,
    built: *const CSiftExtent,
    nbuilt: c_int,
    kept_before: u64,
    kept_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        f1tw_rewrite_drain_and_publish_rs(
            rel,
            t,
            old,
            fresh,
            built,
            nbuilt,
            kept_before,
            kept_out,
            err,
        )
    }
}

pub(crate) fn sift_cut_say_truncated(
    rel: *mut c_void,
    what: *const c_char,
    elevel: i32,
    freed: u32,
    online: bool,
) {
    cut_say_truncated_rs(rel, what, elevel, freed, online);
}

pub(crate) fn sift_cut_say_relocated(rel: *mut c_void, elevel: i32, bytes: u64) {
    cut_say_relocated_rs(rel, elevel, bytes);
}

pub(crate) fn sift_store_space_exclusive(rel: *mut c_void, on: bool) {
    unsafe { crate::f1::store::store_ops::sift_store_space_exclusive(rel, on) };
}
