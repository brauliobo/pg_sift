//! Split companion module for `f1_shims_ext.rs`.

use crate::store::host::{
    InspectLimits, InspectRuntime, InspectSnapshot, StoreTomb, StoreTransaction,
};
use crate::store::shims::prelude::*;
use sift_pg_base::pg_leaf;

pub(crate) fn sift_f1lt_stats_add(stats: *mut c_void, live: i64, removed: i64) {
    let mut a = pg_leaf!(InspectRuntime; n0: 11, p0: stats, i0: live, i1: removed);
    unsafe { a.read() };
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

pub(crate) use crate::store::shims::prelude::f1lt_journal_test_note as sift_f1lt_journal_test_note;

pub(crate) unsafe fn sift_f1lt_dir_segs(
    dir: *const c_void,
    segs_out: &mut *const CSiftSegEntry,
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

pub(crate) use crate::store::shims::prelude::f1lt_srun_add_rs as sift_f1lt_srun_add_try;

pub(crate) use crate::store::shims::prelude::f1lt_srun_range_rs as sift_f1lt_srun_range_try;

pub(crate) use crate::store::shims::prelude::f1lt_srun_cur_init_rs as sift_f1lt_srun_cur_init_try;

pub(crate) use crate::store::shims::prelude::f1lt_srun_cur_seek_rs as sift_f1lt_srun_cur_seek_try;

pub(crate) use crate::store::shims::prelude::f1lt_srun_cur_peek_rs as sift_f1lt_srun_cur_peek_try;

pub(crate) use crate::store::shims::prelude::f1lt_srun_cur_next_rs as sift_f1lt_srun_cur_next_try;

pub(crate) use crate::store::shims::prelude::f1lt_srun_cur_chunk_rs as sift_f1lt_srun_cur_chunk_try;

pub(crate) fn sift_f1lt_hotm_destroy(hotm: *mut c_void) {
    unsafe { hash_destroy(hotm) };
}

pub(crate) unsafe fn sift_f1lt_hotm_find(hotm: *mut c_void, key: u64, pred_out: *mut u64) -> bool {
    let mut a = pg_leaf!(InspectRuntime; n0: 9, p0: hotm, u0: key);
    unsafe { a.read() };
    if a.b0 {
        unsafe { *pred_out = a.u1 };
    }
    a.b0
}

pub(crate) use crate::store::shims::prelude::f1lt_hotm_enter_rs as sift_f1lt_hotm_enter_try;

pub(crate) use crate::store::shims::prelude::f1lt_hotm_spill_rs as sift_f1lt_hotm_spill_try;

pub(crate) unsafe fn sift_f1lt_regrow_huge_try(
    cxt: *mut sift_abi::HostMemCtx,
    ptr_io: &mut *mut c_void,
    bytes: usize,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(StoreTomb; n0: 2, p0: cxt);
    a.p1 = *ptr_io;
    a.u0 = bytes as u64;
    let st = unsafe { a.try_call() };
    if st.is_ok() {
        *ptr_io = a.p1;
    }
    st
}

pub(crate) use crate::store::shims::prelude::f1lt_tomb_table_count_rs as sift_f1lt_tomb_table_count_try;

pub(crate) use crate::store::shims::prelude::f1lt_read_tomb_hdr_rs as sift_f1lt_read_tomb_hdr_try;

pub(crate) use crate::store::shims::prelude::f1lt_read_tomb_page_rs as sift_f1lt_read_tomb_page_try;

pub(crate) fn sift_f1lt_sync_mem_params(
    cache_limit: &mut u64,
    work_mem_kb: &mut u64,
    maint_kb: &mut u64,
) {
    let mut a = InspectLimits::default();
    unsafe { a.read() };
    *cache_limit = sift_cache_limit_bytes() as u64;
    *work_mem_kb = a.u0;
    *maint_kb = sift_mem_maint_kb() as u64;
}

pub(crate) unsafe fn sift_f1lt_sync_batch_begin_try(
    budget_bytes: u64,
    init_cap: u32,
    scope_out: &mut *mut c_void,
    buf_out: *mut *mut CSiftTomb,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *scope_out = ptr::null_mut();
        *buf_out = ptr::null_mut();

        let mut a = pg_leaf!(StoreTomb; n0: 4, u0: budget_bytes, n1: init_cap);
        let st = a.try_call();
        if st.is_ok() {
            *scope_out = a.p0;
            *buf_out = a.p1.cast();
        }
        st
    }
}

pub(crate) unsafe fn sift_f1lt_sync_batch_grow_try(
    scope: *mut c_void,
    buf_io: &mut *mut CSiftTomb,
    new_cap: u32,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(StoreTomb; n0: 5, p0: scope);
    a.p1 = (*buf_io).cast();
    a.n1 = new_cap;
    let st = unsafe { a.try_call() };
    if st.is_ok() {
        *buf_io = a.p1.cast();
    }
    st
}

pub(crate) fn sift_f1lt_sync_batch_assert_try(
    scope: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(StoreTomb; n0: 6, p0: scope);
    unsafe { a.try_call() }
}

pub(crate) fn sift_f1lt_sync_batch_end(scope: *mut c_void) {
    let mut a = pg_leaf!(InspectRuntime; n0: 10, p0: scope);
    unsafe { a.read() };
}

pub(crate) fn sift_f1lt_clog_committed_try(
    xid: u32,
    known_out: &mut bool,
    committed_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(StoreTransaction; n0: 0, n1: xid);
    let st = unsafe { a.try_call() };
    if st.is_ok() {
        *known_out = a.b0;
        *committed_out = a.b1;
    }
    st
}

pub(crate) unsafe fn sift_f1lt_xid_in_progress_try(
    xid: u32,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(StoreTransaction; n0: 1, n1: xid);
    let st = unsafe { a.try_call() };
    if st.is_ok() {
        unsafe { *out = a.b0 };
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
    snap: *const sift_abi::HostSnap,
    snap_type_out: &mut c_int,
    curcid_out: &mut u32,
) {
    let mut a = pg_leaf!(InspectSnapshot; p0: snap.cast_mut());
    unsafe { a.read() };
    *snap_type_out = a.i0 as c_int;
    *curcid_out = a.n0;
}

pub(crate) fn sift_f1lt_xid_in_mvcc_snap(xid: u32, snap: *const sift_abi::HostSnap) -> bool {
    unsafe { xid_in_mvcc_snapshot(xid, snap) }
}

pub(crate) unsafe fn sift_f1lt_xid_did_commit_try(
    xid: u32,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(StoreTransaction; n0: 2, n1: xid);
    let st = unsafe { a.try_call() };
    if st.is_ok() {
        unsafe { *out = a.b0 };
    }
    st
}

pub(crate) fn sift_f1lt_snap_set_xmax(snap: *mut sift_abi::HostSnap, xid: u32) {
    let mut a = pg_leaf!(InspectSnapshot; p0: snap, n0: xid, b0: true);
    unsafe { a.read() };
}

pub(crate) unsafe fn sift_f1lt_vis_removable_try(
    snap: *const sift_abi::HostSnap,
    xid: u32,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(StoreTransaction; n0: 3, n1: xid, p0: snap.cast_mut());
    let st = unsafe { a.try_call() };
    if st.is_ok() {
        unsafe { *out = a.b0 };
    }
    st
}

pub(crate) fn sift_f1lt_ring_slot(ring: *mut u32) -> u32 {
    let mut a = pg_leaf!(InspectRuntime; n0: 14, p0: ring);
    unsafe { a.read() };
    a.n1
}

pub(crate) use crate::store::shims::prelude::f1lt_tomb_corrupt_cstr as sift_f1lt_tomb_corrupt_try;

pub(crate) use crate::store::shims::prelude::f1lt_jdir_read_page_rs as sift_f1lt_jdir_read_page_try;

pub(crate) fn sift_f1tw_lock_try(
    rel: *mut sift_abi::HostRel,
    excl: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    lock_page(rel, SIFT_TOMB_LOCK_BLKNO, excl, err)
}

pub(crate) fn sift_f1tw_unlock(rel: *mut sift_abi::HostRel, excl: bool) {
    unlock_page(rel, SIFT_TOMB_LOCK_BLKNO, excl);
}

pub(crate) use crate::store::shims::prelude::f1lt_tomb_corrupt_cstr as sift_f1tw_tomb_corrupt_try;

pub(crate) use crate::store::shims::prelude::f1tw_prepare_dv2_rs as sift_f1tw_prepare_dv2_try;

pub(crate) use crate::store::shims::prelude::f1tw_rewrite_alloc_hdr_rs as sift_f1tw_rewrite_alloc_hdr_try;

pub(crate) use crate::store::shims::prelude::f1tw_rewrite_keep_rs as sift_f1tw_rewrite_keep_try;

pub(crate) use crate::store::shims::prelude::f1tw_rewrite_flush_page_rs as sift_f1tw_rewrite_flush_page_try;

pub(crate) use crate::store::shims::prelude::f1tw_rewrite_finish_hdr_rs as sift_f1tw_rewrite_finish_hdr_try;

pub(crate) use crate::store::shims::prelude::f1tw_rewrite_drain_and_publish_rs as sift_f1tw_rewrite_drain_and_publish_try;

pub(crate) fn sift_cut_say_truncated(
    rel: *mut sift_abi::HostRel,
    what: *const c_char,
    elevel: i32,
    freed: u32,
    online: bool,
) {
    cut_say_truncated_rs(rel, what, elevel, freed, online);
}

pub(crate) fn sift_cut_say_relocated(rel: *mut sift_abi::HostRel, elevel: i32, bytes: u64) {
    cut_say_relocated_rs(rel, elevel, bytes);
}

pub(crate) fn sift_store_space_exclusive(rel: *mut sift_abi::HostRel, on: bool) {
    unsafe { crate::store::store_ops::sift_store_space_exclusive(rel, on) };
}
