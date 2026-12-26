//! Split companion module for `f1_shims.rs`.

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

pub(crate) unsafe fn sift_f1s_free_stats_try(
    rel: *mut c_void,
    out: *mut CFreeStats,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut fs = CFreeStats::default();
    let st = store_free_stats_rs(rel, &mut fs, err);
    if st.is_ok() {
        unsafe { *out = fs };
    }
    st
}

pub(crate) unsafe fn sift_f1s_free_below_try(
    rel: *mut c_void,
    limit: u32,
    min_run: u32,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut v = 0i64;
    let st = store_free_below_rs(rel, limit, min_run, &mut v, err);
    if st.is_ok() {
        unsafe { *out = v };
    }
    st
}

pub(crate) unsafe fn sift_f1s_free_profile_try(
    rel: *mut c_void,
    min_run: u32,
    fp_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut fp = ptr::null_mut();
    let st = store_free_profile_rs(rel, min_run, &mut fp, err);
    if st.is_ok() {
        unsafe { *fp_out = fp };
    }
    st
}

pub(crate) unsafe fn sift_f1s_rel_nblocks_try(
    rel: *mut c_void,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_f1c_rel_nblocks_try(rel, n_out, err) }
}

pub(crate) fn sift_f1s_rel_is_index(rel: *mut c_void) -> bool {
    rel_info(rel).is_index
}

pub(crate) fn sift_f1s_rel_file_is_new(rel: *mut c_void) -> bool {
    rel_info(rel).file_is_new
}

pub(crate) fn sift_f1s_online_fallback_possible(rel: *mut c_void) -> bool {
    f1s_online_fallback_possible(rel)
}

pub(crate) fn sift_f1s_standby_streams() -> bool {
    unsafe { sift_maint_standby_info(ptr::null_mut(), ptr::null_mut()) }
}

pub(crate) fn sift_f1s_say_skipped(
    rel: *mut c_void,
    what: *const c_char,
    elevel: i32,
    why: i32,
    blocks: i64,
    waited: i32,
    more: i64,
) -> u16 {
    cut_say_skipped_rs(rel, what, elevel, why, blocks, waited, more)
}

pub(crate) fn sift_f1s_skip_level(elevel: i32) -> i32 {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 5;
    a.i[0] = i64::from(elevel);
    pg_query(7, &mut a);
    a.i[0] as i32
}

pub(crate) fn sift_f1s_note_shrink_try(
    rel: *mut c_void,
    why: u16,
    shrunk: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    f1s_note_shrink_rs(rel, why, shrunk, err)
}

pub(crate) unsafe fn sift_f1s_lock_for_cut_try(
    rel: *mut c_void,
    nowait: bool,
    mode_out: *mut i32,
    waited_out: *mut i32,
    standby_blocked_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1s_lock_for_cut_rs(rel, nowait, mode_out, waited_out, standby_blocked_out, err) }
}

pub(crate) unsafe fn sift_f1s_cut_lock_try(
    rel: *mut c_void,
    mode: i32,
    nowait: bool,
    got_out: *mut bool,
    waited_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1s_cut_lock_rs(rel, mode, nowait, got_out, waited_out, err) }
}

pub(crate) fn sift_f1s_unlock_rel(rel: *mut c_void, mode: i32) {
    unsafe { UnlockRelation(rel, mode) };
}

pub(crate) unsafe fn sift_f1s_store_tail_blocks_try(
    rel: *mut c_void,
    tail_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_f1_store_tail_blocks(rel, tail_out, err) }
}

pub(crate) unsafe fn sift_f1s_store_truncate_try(
    rel: *mut c_void,
    freed_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_f1_store_truncate(rel, freed_out, err) }
}

pub(crate) unsafe fn sift_f1s_recycle_try(rel: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut r = 0;
    unsafe { sift_rs_f1_recycle(rel, &mut r, err) }
}

pub(crate) fn sift_f1s_space_test_point(phase: i32) {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 6;
    a.i[0] = i64::from(phase);
    pg_query(7, &mut a);
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f1s_run_move_step_try(
    rel: *mut c_void,
    entry: *const CSiftSegEntry,
    release: *mut CSiftExtent,
    nrelease: i32,
    limit: u32,
    budget: u64,
    relocate_page: *const c_void,
    done_out: *mut bool,
    written_out: *mut u64,
    header_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        f1s_run_move_step_rs(
            rel,
            entry,
            release,
            nrelease,
            limit,
            budget,
            relocate_page,
            done_out,
            written_out,
            header_out,
            err,
        )
    }
}

pub(crate) unsafe fn sift_f1s_run_shift_step_try(
    rel: *mut c_void,
    entry: *const CSiftSegEntry,
    budget: u64,
    done_out: *mut bool,
    written_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1s_run_shift_step_rs(rel, entry, budget, done_out, written_out, err) }
}

pub(crate) unsafe fn sift_f1s_run_shrink_step_try(
    rel: *mut c_void,
    entry: *const CSiftSegEntry,
    keep: u32,
    budget: u64,
    done_out: *mut bool,
    written_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1s_run_shrink_step_rs(rel, entry, keep, budget, done_out, written_out, err) }
}

pub(crate) unsafe fn sift_f1s_run_chain_step_try(
    rel: *mut c_void,
    keep: u32,
    done_out: *mut bool,
    deferred_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1s_run_chain_step_rs(rel, keep, done_out, deferred_out, err) }
}

pub(crate) fn sift_f1s_test_space_error_try(
    old_hdr: u32,
    new_hdr: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    f1s_test_space_error_rs(old_hdr, new_hdr, err)
}

pub(crate) unsafe fn sift_f1s_orphan_sweep_try(
    index: *mut c_void,
    freed_out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1s_orphan_sweep_rs(index, freed_out, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f1i_verify_run_try(
    ck: *mut c_void,
    index: *mut c_void,
    heapallindexed: bool,
    ops: *const c_void,
    ctx: *mut c_void,
    snap_p: *mut *mut c_void,
    seg_p: *mut *const CSiftSegEntry,
    cxt_out: *mut *mut c_void,
    snap_out: *mut *mut c_void,
    errctx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        f1i_verify_run_rs(
            ck,
            index,
            heapallindexed,
            ops,
            ctx,
            snap_p,
            seg_p,
            cxt_out,
            snap_out,
            errctx,
            err,
        )
    }
}

/* ---- Lane & Tomb (`sift_f1lt_*`, `sift_f1tw_*`) ---- */

pub(crate) fn sift_f1lt_set_page_used(page: *mut u8, used: u32) {
    page_set_used(page, used);
}

pub(crate) unsafe fn sift_f1lt_rel_nblocks_try(
    index: *mut c_void,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_f1c_rel_nblocks_try(index, n_out, err) }
}

pub(crate) fn sift_f1lt_check_interrupts_try(err: *mut SiftErrBuf) -> SiftStatus {
    check_interrupts(err)
}

pub(crate) unsafe fn sift_f1lt_read_wbuf_hdr_try(
    index: *mut c_void,
    e: *const CSiftSegEntry,
    hdr_out: *mut CSiftWbufHeaderData,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { lane_read_header_rs(index, &*e, &mut *hdr_out, err) }
}

pub(crate) unsafe fn sift_f1lt_read_next_blk_try(
    index: *mut c_void,
    blk: u32,
    generation: u64,
    next_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    f1lt_read_next_blk_rs(index, blk, generation, unsafe { &mut *next_out }, err)
}

pub(crate) fn sift_f1lt_copy_data_page_try(
    index: *mut c_void,
    blk: u32,
    generation: u64,
    hdrsize: usize,
    dst: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    lane_copy_page_rs(index, generation, blk, dst, hdrsize, err)
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f1lt_lane_iter_copy_try(
    index: *mut c_void,
    entry: *const CSiftSegEntry,
    blk: u32,
    hdrsize: usize,
    dst: *mut u8,
    skip: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool>,
    skip_arg: *mut c_void,
    skipped_out: *mut bool,
    next_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        f1lt_lane_iter_copy_rs(
            index,
            entry,
            blk,
            hdrsize,
            dst,
            skip,
            skip_arg,
            skipped_out,
            next_out,
            err,
        )
    }
}

pub(crate) unsafe fn sift_f1lt_lane_blocks_try(
    index: *mut c_void,
    entry: *const CSiftSegEntry,
    n_out: *mut c_int,
    blks_out: *mut *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1lt_lane_blocks_rs(index, entry, n_out, blks_out, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f1lt_lane_bulkdelete_page_try(
    index: *mut c_void,
    blk: u32,
    scratch: *mut u8,
    collect: unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        *mut usize,
        *mut CItemPointerData,
    ) -> c_int,
    flag: unsafe extern "C" fn(*mut c_void, usize),
    arg: *mut c_void,
    cb: unsafe extern "C" fn(*mut CItemPointerData, *mut c_void) -> bool,
    cbstate: *mut c_void,
    offs: *mut usize,
    tids: *mut CItemPointerData,
    live_added: *mut i64,
    removed_out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        f1lt_lane_bulkdelete_page_rs(
            index,
            blk,
            scratch,
            collect,
            flag,
            arg,
            cb,
            cbstate,
            offs,
            tids,
            live_added,
            removed_out,
            err,
        )
    }
}

pub(crate) unsafe fn sift_f1lt_lane_verify_cb_try(
    check: *const c_void,
    arg: *mut c_void,
    page: *mut u8,
    blk: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f1lt_lane_verify_cb_rs(check, arg, page, blk, err) }
}

pub(crate) unsafe fn sift_f1lt_flag_chains_try(
    index: *mut c_void,
    entry: *const CSiftSegEntry,
    whole: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    f1lt_flag_chains_rs(index, unsafe { &*entry }, whole, err)
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f1lt_seal_open_try(
    index: *mut c_void,
    rotate: bool,
    force: bool,
    hdrsize: usize,
    format: u16,
    flags: u16,
    limit: u32,
    has_records: *const c_void,
    sealed_out: *mut CSiftSegEntry,
    gen_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        f1lt_seal_open_rs(
            index,
            rotate,
            force,
            hdrsize,
            format,
            flags,
            limit,
            has_records,
            sealed_out,
            gen_out,
            err,
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f1lt_lane_refresh_try(
    index: *mut c_void,
    hash: u32,
    what: *const c_char,
    hdrsize: usize,
    format: u16,
    flags: u16,
    make_room: *const c_void,
    gen_out: *mut u64,
    hdr_blk_out: *mut u32,
    seg_format_out: *mut u16,
    tail_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        f1lt_lane_refresh_rs(
            index,
            hash,
            what,
            hdrsize,
            format,
            flags,
            make_room,
            gen_out,
            hdr_blk_out,
            seg_format_out,
            tail_out,
            err,
        )
    }
}
