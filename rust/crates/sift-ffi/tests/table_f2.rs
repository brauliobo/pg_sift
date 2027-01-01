#![cfg(feature = "host-pg")]

#[path = "../../sift-pg-base/tests/common/no_server.rs"]
mod no_server;

use core::ffi::{c_char, c_void};
use core::ptr;
use core::sync::atomic::AtomicU32;
use std::alloc::{Layout, alloc, alloc_zeroed};
use std::sync::{Mutex, MutexGuard, PoisonError};

use sift_abi::agg::SIFT_CELL_INT;
use sift_abi::{HostMemCtx, HostMemTracker, SiftErrBuf};
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
use sift_pg_f2_storage::manifest::col_delta::{CSiftCdPartBytes, sift_col_delta_encode};
use sift_pg_f2_storage::manifest::col_delta_coalesce::sift_col_delta_stage_coalesce;
use sift_pg_f2_storage::manifest::fm_entry::sift_col_delta_stage_book;
use sift_pg_table::am::col_opts::{
    CSiftKeyOrderItem, sift_col_paths_auto, sift_rs_col_key_cut_strip, sift_rs_col_paths_strip,
    sift_rs_col_sketch_validate, sift_rs_col_sql_requires_maintain, sift_rs_key_order_parse, sift_skip_index_syntax,
};
use sift_pg_table::am::utility::{ValidationBuilds, ValidationKey};
use sift_pg_table::am::vac::sift_rs_tbl_f2_fetch_cost;
use sift_pg_table::am::vm_clear_orphan::{
    COrphanCount, sift_rs_vm_clear_batch_hit, sift_rs_vm_clear_batch_invalidate, sift_rs_vm_clear_batch_mark,
};
use sift_pg_table::am::vm_recycle::{
    CSiftVblkRelPool, CSiftVblkResv, CSiftVblkRun, CSiftVmClearRange, SIFT_VBLK_MAX_RESV, SIFT_VBLK_RUNS_PER_REL,
};
use sift_pg_table::am::wal::{
    sift_rs_tbl_wal_action, sift_rs_tbl_wal_desc, sift_rs_tbl_wal_identify, sift_rs_tbl_wal_info_byte,
    sift_rs_tbl_wal_validate,
};
use sift_pg_table::cd::dir_cov::{
    sift_cddir_cov_extract_records, sift_cddir_cov_for_gen, sift_cddir_cov_granule_dirty, sift_cddir_cov_sort_merge,
};
use sift_pg_table::cd::epq::{
    CSiftColDeltaLast, sift_epq_ack_drop, sift_epq_ack_drop_unscoped, sift_epq_ack_matches, sift_epq_ack_scope_id,
    sift_rs_epq_ack_record, sift_rs_epq_reset_xact, sift_rs_epq_scope_alloc, sift_rs_epq_scope_enter,
    sift_rs_epq_scope_leave,
};
use sift_pg_table::cd::fold_idx::{
    CSiftColDeltaPatch, SiftRsFoldIdx, sift_col_delta_fold_idx_has_part, sift_col_delta_patch_bits,
    sift_rs_fold_idx_add,
};
use sift_pg_table::cd::foreign::{
    CSiftColDeltaEntryHdr, SiftRsForeignPrepareArgs, sift_col_delta_foreign_forget, sift_rs_foreign_begin_follow,
    sift_rs_foreign_finish, sift_rs_foreign_keep, sift_rs_foreign_prepare, sift_rs_foreign_scan_writers,
};
use sift_pg_table::cd::watch::watch_matches;
use sift_pg_table::col_delta_abi::{CSiftCdCoverage, CSiftColDeltaWatch};
use sift_pg_table::common::{CSiftHoldOutside, CSiftMxMembers, CSiftXidAsk};
use sift_pg_table::lock::mxid::{
    sift_mx_has, sift_rs_ask_running, sift_rs_hold_add, sift_rs_hold_conflict, sift_rs_hold_held_mode,
    sift_rs_lock_2pc_mode, sift_rs_mx_status_of,
};
use sift_pg_table::lock::spec::{
    SIFT_SPEC_ACTIVE, SIFT_SPEC_ENDED, SIFT_SPEC_NONE, row_lock_peek, sift_rowlock_range_bounds, sift_spec_probe,
};
use sift_pg_table::lock::spill::{sift_rowlock_spill_can_write, sift_rowlock_spill_has_runs};
use sift_pg_table::lock::touched::{
    sift_rs_touched_add_by, sift_touched_at, sift_touched_count, sift_touched_forget, sift_touched_promote,
    sift_touched_remove, sift_touched_reset, sift_touched_staged_count, sift_touched_sub_close, sift_touched_sub_first,
    sift_touched_sub_of,
};
use sift_pg_table::types::{CSiftColDeltaCol, CSiftColDeltaStage, CSiftColDeltaTarget, CSiftStageColDelta};
use sift_shm::RelFileLocator;
use sift_table_f2::col_delta::dir_cov::cov_mark_pages;
use sift_table_f2::col_delta::watch::WatchFields;
use sift_table_f2::lock::{
    RowLockEntry, RowLockKey, rowlock_dirty_probe_entry, rowlock_stage_range, spec_aborted, spec_end, spec_flushed,
    spec_stage, spec_succeeded,
};

mod common;
#[path = "common/frame.rs"]
mod frame;
#[path = "common/try_call.rs"]
mod try_call;

// Linked by the coalesce and fold code, reached only on paths these tests do not take.
#[unsafe(no_mangle)]
static mut CurrentMemoryContext: *mut c_void = ptr::null_mut();
#[unsafe(no_mangle)]
static mut TopTransactionContext: *mut c_void = ptr::null_mut();
#[unsafe(no_mangle)]
extern "C" fn MemoryContextAllocExtended(_cx: *mut c_void, bytes: usize, _flags: i32) -> *mut c_void {
    // SAFETY: a non-zero size and a valid alignment; the test process ends before anything is freed.
    unsafe { alloc_zeroed(Layout::from_size_align_unchecked(bytes.max(1), 8)).cast() }
}
#[unsafe(no_mangle)]
extern "C" fn pfree(_ptr: *mut c_void) {}
#[unsafe(no_mangle)]
static mut MyProcPid: i32 = 1;
#[unsafe(no_mangle)]
extern "C" fn sift_host_interrupt_pending() -> bool {
    false
}
#[unsafe(no_mangle)]
extern "C" fn sift_host_check_interrupts() -> u32 {
    0
}
#[unsafe(no_mangle)]
extern "C" fn sift_ffi_frame_push() {}
#[unsafe(no_mangle)]
extern "C" fn sift_ffi_frame_pop() {}

std::thread_local! {
    static OUT_OF_MEMORY: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}

/// # Safety
/// Test stub allocator.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_alloc(
    _cx: *mut HostMemCtx,
    _tracker: *mut HostMemTracker,
    bytes: usize,
    align: usize,
    zero: bool,
    _err: *mut SiftErrBuf,
) -> *mut c_void {
    if OUT_OF_MEMORY.get() {
        return ptr::null_mut();
    }
    let Ok(layout) = Layout::from_size_align(bytes.max(1), align.max(8)) else {
        return ptr::null_mut();
    };
    // SAFETY: `layout` has non-zero size and power-of-two alignment.
    let p = unsafe { if zero { alloc_zeroed(layout) } else { alloc(layout) } };
    p.cast::<c_void>()
}

/// # Safety
/// Test stub free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_free(_ptr: *mut c_void) {}

#[unsafe(no_mangle)]
extern "C" fn sift_r3_f1_limit_get(_name: *const c_char, def: i64) -> i64 {
    def
}

#[unsafe(no_mangle)]
extern "C" fn sift_host_limit_get(_name: *const c_char, def: i64) -> i64 {
    def
}

/// # Safety
/// Test stub hash helper; `data` must be valid for `len` bytes when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hash_bytes_extended(data: *const u8, len: i32, seed: u64) -> u64 {
    if data.is_null() || len == 0 {
        return seed;
    }
    // SAFETY: test passes valid slice pointer and length.
    let bytes = unsafe { core::slice::from_raw_parts(data, len as usize) };
    let mut h = seed ^ 0x9E37_79B9_7F4A_7C15;
    for &b in bytes {
        h = h.wrapping_mul(0x100000001b3) ^ (b as u64);
    }
    h
}

unsafe extern "C" fn cur_xid_is_100(xid: u32) -> bool {
    xid == 100
}

/// The state of a backend belongs to one thread; the harness runs the tests on several.
fn backend() -> MutexGuard<'static, ()> {
    static BACKEND: Mutex<()> = Mutex::new(());
    BACKEND.lock().unwrap_or_else(PoisonError::into_inner)
}

#[test]
fn lock_spec_touched_spill_and_mxid() {
    let _backend = backend();
    let loc = RelFileLocator::new(1663, 10, 42);
    let key = RowLockKey::new(loc, (3u64 << 16) | 7);
    let mut entry = RowLockEntry::for_key(key);

    // Speculative/staged insert lifecycle
    spec_stage(&mut entry, 100, 77);
    let mut xmin = 0u32;
    let mut tok = 0u32;
    assert_eq!(sift_spec_probe(&mut entry, true, &mut xmin, &mut tok), SIFT_SPEC_ACTIVE);
    assert_eq!((xmin, tok), (100, 77));
    assert!(spec_succeeded(&mut entry));
    spec_flushed(&mut entry);
    assert_eq!(sift_spec_probe(&mut entry, false, &mut xmin, &mut tok), SIFT_SPEC_NONE);
    spec_stage(&mut entry, 100, 99);
    assert_eq!(sift_spec_probe(&mut entry, false, &mut xmin, &mut tok), SIFT_SPEC_ENDED);
    spec_end(&mut entry, 100);
    spec_aborted(&mut entry);

    let b1 = sift_rowlock_range_bounds(1, 5);
    assert!(rowlock_stage_range(&mut entry, 100, b1));
    spec_stage(&mut entry, 100, 0);
    assert!(rowlock_stage_range(&mut entry, 100, sift_rowlock_range_bounds(6, 10)));
    assert_eq!(entry.updated_tid, sift_rowlock_range_bounds(1, 10));
    assert_eq!(rowlock_dirty_probe_entry(&entry), (0, 0));
    let peek = row_lock_peek(&entry);
    assert_eq!((peek.locker, peek.delta_xid), (0, 0));

    // Touched-row table + subtransaction promotion
    sift_touched_reset();

    let key2 = RowLockKey::new(loc, (3u64 << 16) | 8);
    {
        for (row, part, sub, expected) in [(&key, 1, 1, true), (&key, 1, 1, false), (&key2, 0, 2, true)] {
            let added = sift_rs_touched_add_by(row, part, 100, sub, None).unwrap();
            assert_eq!(added, expected);
        }
        assert_eq!(sift_touched_count(), 2);
        assert_eq!(sift_touched_staged_count(), 1);
        assert_eq!(sift_touched_sub_first(2), 1);

        assert_eq!(sift_touched_sub_of(loc, 0, 2), [1]);

        sift_touched_promote(2, 1, |_, _| {});
        assert_eq!(sift_touched_at(1).subxid, 1);
        sift_touched_forget(&key2, 100);
        assert_eq!(sift_touched_count(), 1);
        assert_eq!(sift_touched_remove(0), -1);
        sift_touched_sub_close(1);
        sift_touched_reset();
    }

    // Spill & MXID/2PC
    assert!(sift_rowlock_spill_can_write());
    assert!(!sift_rowlock_spill_has_runs());
    assert_eq!(sift_rs_lock_2pc_mode(0), 1);
    assert_eq!(sift_rs_lock_2pc_mode(3), 8);
    assert_eq!(sift_rs_mx_status_of(2), 2);

    let mut e2 = RowLockEntry::for_key(key);
    let mut out = CSiftHoldOutside {
        ask: CSiftXidAsk { rel: ptr::null_mut(), answers: Default::default() },
        seen: CSiftMxMembers { mx: 0, members: ptr::null_mut(), running: ptr::null_mut(), n: 0 },
        grown: 0,
        grown_from: 0,
        grown_first: 0,
        read: 0,
        grow: false,
        answer: false,
        base: 0,
        first: 0,
        first_mode: 0,
    };
    // SAFETY: all pointers are valid stack locals.
    unsafe {
        assert!(!sift_mx_has(&out.seen, 5));
        assert!(sift_rs_hold_add(&mut e2, 1, 100, 1, &mut out, cur_xid_is_100));
        assert_eq!(sift_rs_hold_held_mode(&e2, cur_xid_is_100), 1);
        assert_eq!(sift_rs_hold_conflict(&mut e2, 3, &out.seen, &mut out.ask, cur_xid_is_100), 0);
        assert!(sift_rs_ask_running(&mut out.ask, 200, cur_xid_is_100));
        assert!(out.ask.answers.must_ask());
        assert!(!out.ask.answers.committed(200));
        assert!(!out.ask.answers.ask_gone(500));
    }
}

#[test]
fn prepare_without_a_prior_fold_needs_no_window_context() {
    let mut idx = SiftRsFoldIdx::new(&[10], 4);
    sift_rs_fold_idx_add(Some(&mut idx), 0, 1, 3, 10, 5, 2);
    unsafe { idx.reset() };
    assert!(matches!(idx.probe(0, 5, false), sift_table_f2::col_delta::FoldWinProbe::Miss { win_hi: 6 }));
}

#[test]
fn col_delta_epq_watch_cov_fold_and_foreign() {
    let _backend = backend();
    let loc = RelFileLocator::new(1663, 10, 99);
    sift_rs_epq_reset_xact();
    let seen = CSiftColDeltaLast { found: true, xid: 55, cid: 3 };
    assert!(sift_rs_epq_ack_record(loc, 10, 1, seen));
    assert!(sift_epq_ack_matches(&loc, 10, 1, &seen));
    let sc = sift_rs_epq_scope_alloc();
    let prev = sift_rs_epq_scope_enter(sc);
    assert_eq!(sift_epq_ack_scope_id(), sc);
    assert!(!sift_epq_ack_matches(&loc, 10, 1, &seen));
    let _ = sift_rs_epq_ack_record(loc, 10, 1, seen);
    assert!(sift_epq_ack_matches(&loc, 10, 1, &seen));
    sift_epq_ack_drop(loc, 10, 1);
    assert!(!sift_epq_ack_matches(&loc, 10, 1, &seen));
    sift_rs_epq_scope_leave(sc, prev);
    sift_epq_ack_drop_unscoped(&loc, 10, 1);
    assert!(!sift_epq_ack_matches(&loc, 10, 1, &seen));

    // Watch & CDDIR coverage
    let w = CSiftColDeltaWatch::default();
    assert!(!watch_matches(
        &w,
        WatchFields { npages: 1, manifest_blk: 1, manifest_gen: 2, tail_blk: 3, delta_head_blkno: 4 }
    ));
    let mut cov = [
        CSiftCdCoverage { part_gen: 7, word_no: 0, page_ordinal: 1, flags: 0, granules: 1u64 << 2 },
        CSiftCdCoverage { part_gen: 7, word_no: 0, page_ordinal: 1, flags: 0, granules: 1u64 << 5 },
    ];
    let merged = sift_cddir_cov_sort_merge(&mut cov);
    assert_eq!(merged, 1);
    let cov_merged = &cov[..merged as usize];
    assert_eq!(sift_cddir_cov_for_gen(cov_merged, 7).len(), 1);
    assert!(sift_cddir_cov_granule_dirty(cov_merged, 7, 5));
    assert!(!sift_cddir_cov_granule_dirty(cov_merged, 7, 3));
    let mut wanted = [0u8; 4];
    assert_eq!(cov_mark_pages(cov_merged, 7, true, 4, 6, &mut wanted), 1);
    assert_eq!(wanted, [0, 1, 0, 0]);
    let mut empty_out = [CSiftCdCoverage::default(); 4];
    assert_eq!(sift_cddir_cov_extract_records(&[], 0, &mut empty_out), 0);

    // FoldIdx
    let gens = [10u64, 20u64];
    // SAFETY: valid pointers; dropped cleanly at end.
    unsafe {
        let mut idx = SiftRsFoldIdx::new(&gens, 4);
        assert!(!sift_col_delta_fold_idx_has_part(Some(&idx), 0));
        sift_rs_fold_idx_add(Some(&mut idx), 0, 1, 3, 10, 5, 2);
        assert!(sift_col_delta_fold_idx_has_part(Some(&idx), 0));
        assert!(matches!(idx.probe(0, 5, false), sift_table_f2::col_delta::FoldWinProbe::Miss { win_hi: 6 }));
        let patch = CSiftColDeltaPatch { row_ordinal: 0, attnum: 1, flags: 0, tag: 0, vlen: 0, val_bits: 12345 };
        assert_eq!(sift_col_delta_patch_bits(&patch), 12345);
    }

    // Foreign log coalescing & newest-first scan
    let mut fw = CSiftColDeltaWatch::default();
    let mut need = false;
    let mut sorted = 0;
    sift_rs_foreign_prepare(SiftRsForeignPrepareArgs {
        loc: &loc,
        part_id: 1,
        part_gen: 10,
        granule: 0,
        tx_xmin: 50,
        primary: true,
        appends: 1,
        tick: 100,
        watch_out: Some(&mut fw),
        need_follow_out: &mut need,
        sorted_out: &mut sorted,
    });
    sift_rs_foreign_begin_follow();
    let h1 = CSiftColDeltaEntryHdr {
        part_gen: 10,
        granule_id: 0,
        tid_blk: 1,
        tid_off: 1,
        row_ordinal: 0,
        rec_bytes: 32,
        ncols: 1,
        flags: 0,
        xmin: 60,
        cid: 1,
    };
    let h2 = CSiftColDeltaEntryHdr { tid_off: 2, row_ordinal: 1, ..h1 };
    sift_rs_foreign_keep(&h1);
    sift_rs_foreign_keep(&h2);
    sift_rs_foreign_finish(true, sorted, Some(&fw), 1, true, 101);

    let mut seen_count = 0u32;
    sift_rs_foreign_scan_writers((1u64 << 16) | 2, |_hdr| {
        seen_count += 1;
        false
    });
    assert_eq!(seen_count, 1);
    sift_col_delta_foreign_forget(loc);
}

/// Compaction freezes the xmin of a settled record. The log of foreign writers drops it like any record older than every snapshot.
#[test]
fn foreign_log_drops_frozen_records_at_any_transaction_age() {
    let _backend = backend();
    let loc = RelFileLocator::new(1663, 10, 78);
    let frozen = CSiftColDeltaEntryHdr {
        part_gen: 10,
        granule_id: 0,
        tid_blk: 1,
        tid_off: 1,
        row_ordinal: 0,
        rec_bytes: 32,
        ncols: 1,
        flags: 0,
        xmin: 2,
        cid: 0,
    };
    for tx_xmin in [1_000, (1 << 31) - 1, (1 << 31) + 1_000, u32::MAX - 1_000] {
        let runs = |tx_xmin| {
            let (mut watch, mut need, mut runs) = (CSiftColDeltaWatch::default(), false, 0);
            sift_rs_foreign_prepare(SiftRsForeignPrepareArgs {
                loc: &loc,
                part_id: 1,
                part_gen: 10,
                granule: 0,
                tx_xmin,
                primary: true,
                appends: 1,
                tick: 100,
                watch_out: Some(&mut watch),
                need_follow_out: &mut need,
                sorted_out: &mut runs,
            });
            runs
        };
        assert_eq!(runs(tx_xmin), 0);
        sift_rs_foreign_begin_follow();
        sift_rs_foreign_keep(&frozen);
        sift_rs_foreign_finish(true, 0, Some(&CSiftColDeltaWatch::default()), 1, true, 101);
        assert_eq!(runs(tx_xmin + 1), 0, "oldest running transaction {tx_xmin}");
        sift_col_delta_foreign_forget(loc);
    }
}

#[test]
fn vm_vac_col_am_wal_and_utility() {
    let _backend = backend();
    let loc = RelFileLocator::new(1663, 10, 77);
    // VM recycle pool
    let mut pool = CSiftVblkRelPool {
        pop_gen: 0,
        next_token: 0,
        nruns: 0,
        nresv: 0,
        pad: 0,
        runs: [CSiftVblkRun::default(); SIFT_VBLK_RUNS_PER_REL],
        resv: [CSiftVblkResv::default(); SIFT_VBLK_MAX_RESV],
    };
    let gaps = [CSiftVmClearRange { lo: 10, hi: 15 }, CSiftVmClearRange { lo: 2, hi: 5 }];
    pool.push_batch(0, &gaps);
    assert_eq!(pool.nruns, 2);
    let (out_blk, take, tok) = pool.pop_lowest(2, 1);
    assert_eq!((out_blk, take), (2, 2));
    assert_eq!(pool.clamp_resv_floor(100), 2);
    pool.confirm_resv(tok);
    assert_eq!(pool.nresv, 0);
    let mut ranges = [CSiftVmClearRange { lo: 5, hi: 8 }, CSiftVmClearRange { lo: 1, hi: 4 }];
    assert_eq!(sift_table_f2::vm::state::vm_merge_ranges(&mut ranges), 1);
    assert_eq!(ranges[0], CSiftVmClearRange { lo: 1, hi: 8 });
    assert!(!sift_rs_vm_clear_batch_hit(loc, 10, 33));
    sift_rs_vm_clear_batch_mark(33);
    assert!(sift_rs_vm_clear_batch_hit(loc, 10, 33));
    sift_rs_vm_clear_batch_invalidate();
    assert!(!sift_rs_vm_clear_batch_hit(loc, 10, 33));
    let cnt = COrphanCount { orphans: AtomicU32::new(0), swept: AtomicU32::new(0), made: 42 };
    cnt.add();
    let seen = cnt.snapshot();
    assert_eq!((seen.orphans, seen.swept, seen.made), (1, false, 42));
    cnt.add();
    assert!(!cnt.clear(seen));
    assert_eq!(cnt.snapshot().orphans, 2);
    assert!(cnt.clear(cnt.snapshot()));
    assert!(sift_rs_tbl_f2_fetch_cost(true, 100.0, 4, false) == 0.0);
    assert!(sift_rs_tbl_f2_fetch_cost(false, 100.0, 4, true) > 0.0);

    // col_am options & sql ACL
    let mut items = [CSiftKeyOrderItem { name: ptr::null_mut(), flags: 0 }; 8];
    assert_eq!(sift_rs_key_order_parse(c"a DESC NULLS LAST, b ASC", &mut items, true).unwrap(), Ok(2));
    assert_eq!(items[0].flags, 1);
    assert_eq!(items[1].flags, 0);
    assert!(sift_rs_key_order_parse(c"a", &mut [], true).is_err());
    assert!(sift_rs_key_order_parse(c"a FIRST", &mut items, true).unwrap().is_err());
    assert!(sift_skip_index_syntax(c"a: bloom, b: trigram").is_none());
    assert!(sift_skip_index_syntax(c"a: bad").is_some());
    assert!(sift_col_paths_auto(c"auto: a"));
    assert_eq!(sift_rs_col_paths_strip(c"auto: x.y"), c"x.y");
    assert_eq!(sift_rs_col_key_cut_strip(c"auto: k1"), c" k1");
    assert!(sift_rs_col_sketch_validate(&[true, false], &[200, 0]).is_ok());
    assert!(sift_rs_col_sketch_validate(&[true], &[]).is_err());
    assert!(sift_rs_col_sql_requires_maintain(8));
    assert!(!sift_rs_col_sql_requires_maintain(0));

    // WAL RMGR 152
    assert_eq!(sift_rs_tbl_wal_info_byte(0), 0x00);
    assert_eq!(sift_rs_tbl_wal_info_byte(1), 0x10);
    assert_eq!(sift_rs_tbl_wal_info_byte(2), 0x20);
    assert_eq!(sift_rs_tbl_wal_action(0x10), 1);
    let mut hdr_bytes = [0u8; 24];
    hdr_bytes[0..4].copy_from_slice(&1663u32.to_le_bytes());
    hdr_bytes[4..8].copy_from_slice(&10u32.to_le_bytes());
    hdr_bytes[8..12].copy_from_slice(&42u32.to_le_bytes());
    hdr_bytes[12..16].copy_from_slice(&4u32.to_le_bytes());
    hdr_bytes[16..20].copy_from_slice(&0u32.to_le_bytes());
    assert!(sift_rs_tbl_wal_validate(0x00, &hdr_bytes));
    assert!(!sift_rs_tbl_wal_validate(0x00, &hdr_bytes[..23]));
    assert_eq!(sift_rs_tbl_wal_desc(0x00, &hdr_bytes), "rel 1663/10/42 new 4 old 0 bytes");
    assert_eq!(sift_rs_tbl_wal_desc(0x00, &hdr_bytes[..23]), "invalid: 23 bytes");
    assert_eq!(sift_rs_tbl_wal_identify(0x10), Some(c"UPDATE"));
    assert_eq!(sift_rs_tbl_wal_identify(0xf0), None);

    let portal = ptr::NonNull::from(&loc).cast();
    let key = ValidationKey { portal, heap: 1, index: 2, heap_file: loc, index_file: loc };
    let mut builds = ValidationBuilds::default();
    builds.remember(key, 1);
    builds.remember(key, 2);
    assert_eq!(builds.find(ValidationKey { index: 3, ..key }), None);
    assert_eq!(builds.find(key), Some(&2));
    assert_eq!(builds.take(key), Some(2));
    assert_eq!(builds.find(key), Some(&1));
    builds.forget(|&h| h == 1);
    assert_eq!(builds.find(key), None);
}

#[test]
fn row_pack_offsets_stay_in_the_data_region() {
    use sift_pg_table::row::pack::{SiftRowPackBlkC, SiftRowPackColC};
    use sift_pg_table::row::pack_read::{RowPackBlock, row_pack_holds};
    let header = size_of::<SiftRowPackBlkC>();
    let rows = header + size_of::<SiftRowPackColC>();
    let mut bytes = vec![0; rows + 16];
    bytes[..4].copy_from_slice(&1u32.to_ne_bytes());
    bytes[4..8].copy_from_slice(&16u32.to_ne_bytes());
    bytes[8..10].copy_from_slice(&1u16.to_ne_bytes());
    bytes[rows..rows + 4].copy_from_slice(&8u32.to_le_bytes());
    bytes[rows + 4..rows + 8].copy_from_slice(&16u32.to_le_bytes());
    bytes[rows + 8..].copy_from_slice(&42u64.to_le_bytes());
    for end in 0..bytes.len() {
        assert!(RowPackBlock::read(&bytes[..end]).is_err());
    }
    let block = RowPackBlock::read(&bytes).unwrap();
    assert!(row_pack_holds(block, 0, 42).unwrap());
    assert!(!row_pack_holds(block, 0, 41).unwrap());
    assert!(!row_pack_holds(block, 1, 42).unwrap());
    for (start, end) in [(0u32, 16u32), (8, 17), (9, 16), (16, 8)] {
        bytes[rows..rows + 4].copy_from_slice(&start.to_le_bytes());
        bytes[rows + 4..rows + 8].copy_from_slice(&end.to_le_bytes());
        assert!(row_pack_holds(RowPackBlock::read(&bytes).unwrap(), 0, 42).is_err());
    }
}

#[test]
fn a_merged_record_that_cannot_be_allocated_fails_the_coalesce() {
    let target = CSiftColDeltaTarget { part_gen: 7, granule_id: 0, row_ordinal: 3, tid: 9 };
    let mut records: Vec<Vec<u64>> = (1..=2)
        .map(|attnum| {
            let mut col = CSiftColDeltaCol { attnum, kind: SIFT_CELL_INT, ..Default::default() };
            col.cell.isnull = true;
            let mut rec = vec![0u64; 64];
            let len = unsafe {
                sift_col_delta_encode(rec.as_mut_ptr().cast(), 512, &raw const target, 100, 1, 0, &raw const col, 1)
            };
            assert!(len > 0);
            rec
        })
        .collect();
    let mut items: Vec<CSiftStageColDelta> = records
        .iter_mut()
        .map(|rec| {
            let mut item: CSiftStageColDelta = unsafe { common::zeroed() };
            item.rec = rec.as_mut_ptr().cast();
            item
        })
        .collect();
    let mut stage: CSiftColDeltaStage = unsafe { common::zeroed() };
    (stage.items, stage.n) = (items.as_mut_ptr(), 2);
    let mut parts: [CSiftCdPartBytes; 2] = unsafe { common::zeroed() };
    stage.part_bytes_tab = parts.as_mut_ptr().cast();
    stage.part_bytes_cap = parts.len() as u32;
    for item in &items {
        let bytes = unsafe { item.rec.cast::<SiftColDeltaEntryHdr>().read_unaligned() }.rec_bytes;
        unsafe { sift_col_delta_stage_book(&raw mut stage, item, bytes.into(), 0) };
    }

    OUT_OF_MEMORY.set(true);
    let failed = unsafe { sift_col_delta_stage_coalesce(&raw mut stage) };
    OUT_OF_MEMORY.set(false);
    assert!(failed.is_err());
    assert_eq!(stage.n, 2);
    assert_eq!(unsafe { sift_col_delta_stage_coalesce(&raw mut stage) }.unwrap(), 1);
    assert_eq!(stage.n, 1);
}
