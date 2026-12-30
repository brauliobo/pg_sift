#![cfg(feature = "host-pg")]

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::AtomicU32;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
use std::alloc::{Layout, alloc, alloc_zeroed, dealloc};

use sift_abi::{HostMemCtx, HostMemTracker, SiftErrBuf, SiftStatus};
use sift_pg_table::am::col_opts::{
    CSiftKeyOrderItem, sift_col_paths_auto, sift_rs_col_key_cut_strip, sift_rs_col_paths_strip,
    sift_rs_col_sketch_validate, sift_rs_col_sql_requires_maintain, sift_rs_key_order_parse, sift_skip_index_syntax,
};
use sift_pg_table::am::utility::{
    sift_rs_util_defer_add, sift_rs_util_defer_begin, sift_rs_util_defer_count, sift_rs_util_defer_end,
    sift_rs_util_reindex_begin, sift_rs_util_reindex_count, sift_rs_util_reindex_end, sift_rs_util_reindex_remove,
    sift_rs_util_reindex_snapshot, sift_rs_util_reindex_track, sift_rs_util_val_find, sift_rs_util_val_forget,
    sift_rs_util_val_remember,
};
use sift_pg_table::am::vac::sift_rs_tbl_f2_fetch_cost;
use sift_pg_table::am::vac::sift_rs_tbl_vacuum_tid_limit;
use sift_pg_table::am::vm_clear_orphan::{
    COrphanCount, CSiftVmOrphanSeen, sift_rs_vm_clear_batch_hit, sift_rs_vm_clear_batch_invalidate,
    sift_rs_vm_clear_batch_mark, sift_rs_vm_clear_release, sift_rs_vm_counts_stored, sift_rs_vm_merge_ranges,
    sift_rs_vm_orphan_add_val, sift_rs_vm_orphan_clear_val, sift_rs_vm_orphan_hash, sift_rs_vm_orphan_read_val,
    sift_rs_vm_record_locked,
};
use sift_pg_table::am::vm_recycle::{
    CSiftVblkRelPool, CSiftVblkResv, CSiftVblkRun, CSiftVmClearRange, SIFT_VBLK_MAX_RESV, SIFT_VBLK_RUNS_PER_REL,
    sift_rs_vm_recycle_compute_gaps, sift_rs_vm_recycle_hash64, sift_rs_vm_recycle_pool_confirm,
    sift_rs_vm_recycle_pool_pop, sift_rs_vm_recycle_pool_push_batch, sift_rs_vm_recycle_resv_floor_snap,
    sift_rs_vm_resv_clear, sift_rs_vm_resv_set, sift_rs_vm_resv_take_exit,
};
use sift_pg_table::am::wal::{
    sift_rs_tbl_wal_action, sift_rs_tbl_wal_check_size, sift_rs_tbl_wal_desc, sift_rs_tbl_wal_identify,
    sift_rs_tbl_wal_info_byte, sift_rs_tbl_wal_validate,
};
use sift_pg_table::cd::dir_cov::{
    sift_cddir_cov_extract_records, sift_cddir_cov_for_gen, sift_cddir_cov_granule_dirty, sift_cddir_cov_mark_pages,
    sift_cddir_cov_sort_merge,
};
use sift_pg_table::cd::epq::{
    CSiftColDeltaLast, sift_epq_ack_drop, sift_epq_ack_drop_unscoped, sift_epq_ack_matches, sift_epq_ack_scope_id,
    sift_rs_epq_ack_record, sift_rs_epq_reset_xact, sift_rs_epq_scope_alloc, sift_rs_epq_scope_enter,
    sift_rs_epq_scope_leave,
};
use sift_pg_table::cd::fold_idx::{
    CSiftColDeltaPatch, sift_col_delta_fold_idx_has_part, sift_col_delta_patch_bits, sift_rs_fold_idx_add,
    sift_rs_fold_idx_drop, sift_rs_fold_idx_new, sift_rs_fold_idx_win_probe,
};
use sift_pg_table::cd::foreign::{
    CSiftColDeltaEntryHdr, SiftRsForeignPrepareArgs, sift_col_delta_foreign_forget, sift_rs_foreign_begin_follow,
    sift_rs_foreign_finish, sift_rs_foreign_keep, sift_rs_foreign_prepare, sift_rs_foreign_scan_writers,
};
use sift_pg_table::cd::watch::sift_rs_col_delta_watch_matches_fields;
use sift_pg_table::col_delta_abi::{CSiftCdCoverage, CSiftColDeltaWatch};
use sift_pg_table::common::{CSiftHoldOutside, CSiftMxMembers, CSiftTouched, CSiftXidAsk};
use sift_pg_table::lock::mxid::{
    sift_ask_committed, sift_ask_gone, sift_ask_must, sift_mx_has, sift_rs_ask_running, sift_rs_hold_add,
    sift_rs_hold_conflict, sift_rs_hold_held_mode, sift_rs_lock_2pc_mode, sift_rs_mx_status_of,
};
use sift_pg_table::lock::spec::{
    SIFT_SPEC_ACTIVE, SIFT_SPEC_ENDED, SIFT_SPEC_NONE, sift_rowlock_range_bounds, sift_rowlock_stage_range,
    sift_rs_rowlock_dirty_probe_entry, sift_rs_rowlock_peek_entry, sift_spec_aborted, sift_spec_end, sift_spec_flushed,
    sift_spec_probe, sift_spec_stage, sift_spec_succeeded,
};
use sift_pg_table::lock::spill::{sift_rowlock_spill_can_write, sift_rowlock_spill_has_runs, sift_rs_esc_eff_caps};
use sift_pg_table::lock::touched::{
    sift_rs_touched_add_by, sift_touched_at, sift_touched_count, sift_touched_forget, sift_touched_promote,
    sift_touched_remove, sift_touched_reset, sift_touched_staged_count, sift_touched_sub_close, sift_touched_sub_first,
    sift_touched_sub_of,
};
use sift_shm::RelFileLocator;
use sift_table_f2::lock::{RowLockEntry, RowLockKey};

/// # Safety
/// Test stub Rust memory tracker delta callback.
#[unsafe(no_mangle)]
pub extern "C" fn sift_host_mem_note_rust_delta(_delta: i64) {}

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
pub unsafe extern "C" fn sift_host_hash_bytes_ext(data: *const u8, len: usize, seed: u64) -> u64 {
    if data.is_null() || len == 0 {
        return seed;
    }
    // SAFETY: test passes valid slice pointer and length.
    let bytes = unsafe { core::slice::from_raw_parts(data, len) };
    let mut h = seed ^ 0x9E37_79B9_7F4A_7C15;
    for &b in bytes {
        h = h.wrapping_mul(0x100000001b3) ^ (b as u64);
    }
    h
}

/// # Safety
/// Test stub StringInfo append.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_stringinfo_append(
    _si: *mut c_void,
    _data: *const u8,
    _len: usize,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    SiftStatus::Ok
}

/// # Safety
/// Test stub StringInfo length.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_stringinfo_len(_si: *const c_void) -> c_int {
    0
}

unsafe extern "C" fn cur_xid_is_100(xid: u32) -> bool {
    xid == 100
}

#[test]
fn lock_spec_touched_spill_and_mxid() {
    let loc = RelFileLocator::new(1663, 10, 42);
    let key = RowLockKey::new(loc, (3u64 << 16) | 7);
    let mut entry = RowLockEntry::for_key(key);

    // Speculative/staged insert lifecycle
    // SAFETY: `&mut entry` is a valid aligned `RowLockEntry`.
    unsafe {
        sift_spec_stage(&mut entry, 100, 77);
        let mut xmin = 0u32;
        let mut tok = 0u32;
        assert_eq!(sift_spec_probe(&mut entry, true, &mut xmin, &mut tok), SIFT_SPEC_ACTIVE);
        assert_eq!((xmin, tok), (100, 77));
        assert!(sift_spec_succeeded(&mut entry));
        sift_spec_flushed(&mut entry);
        assert_eq!(sift_spec_probe(&mut entry, false, &mut xmin, &mut tok), SIFT_SPEC_NONE);
        sift_spec_stage(&mut entry, 100, 99);
        assert_eq!(sift_spec_probe(&mut entry, false, &mut xmin, &mut tok), SIFT_SPEC_ENDED);
        sift_spec_end(&mut entry, 100);
        sift_spec_aborted(&mut entry);

        let b1 = sift_rowlock_range_bounds(1, 5);
        assert!(sift_rowlock_stage_range(&mut entry, 100, b1));
        sift_spec_stage(&mut entry, 100, 0);
        assert!(sift_rowlock_stage_range(&mut entry, 100, sift_rowlock_range_bounds(6, 10)));
        assert_eq!(entry.updated_tid, sift_rowlock_range_bounds(1, 10));
        let mut stok = 0u32;
        let mut upd = 0u32;
        sift_rs_rowlock_dirty_probe_entry(&entry, &mut stok, &mut upd);
        assert_eq!((stok, upd), (0, 0));
        let peek = sift_rs_rowlock_peek_entry(&entry);
        assert_eq!((peek.locker, peek.delta_xid), (0, 0));
    }

    // Touched-row table + subtransaction promotion
    sift_touched_reset();
    let mut added = false;
    let key2 = RowLockKey::new(loc, (3u64 << 16) | 8);
    // SAFETY: pointers are valid.
    unsafe {
        for (row, part, sub, expected) in [(&key, 1, 1, true), (&key, 1, 1, false), (&key2, 0, 2, true)] {
            assert!(sift_rs_touched_add_by(row, part, 100, sub, false, None, &mut added).is_ok());
            assert_eq!(added, expected);
        }
        assert_eq!(sift_touched_count(), 2);
        assert_eq!(sift_touched_staged_count(), 1);
        assert_eq!(sift_touched_sub_first(2), 1);

        let mut nsub = 0u32;
        let arr = sift_touched_sub_of(&loc, 0, 2, &mut nsub);
        assert_eq!(nsub, 1);
        assert!(!arr.is_null());
        assert_eq!(*arr, 1);
        let Ok(layout) = Layout::from_size_align(4, 8) else {
            panic!("invalid layout");
        };
        dealloc(arr.cast::<u8>(), layout);

        fn retag_noop(_t: *const CSiftTouched, _parent: u32) {}
        sift_touched_promote(2, 1, Some(retag_noop));
        assert_eq!(sift_touched_at(1).subxid, 1);
        sift_touched_forget(&key2, 100);
        assert_eq!(sift_touched_count(), 1);
        assert_eq!(sift_touched_remove(0), -1);
        sift_touched_sub_close(1);
        sift_touched_reset();
    }

    // Spill caps & MXID/2PC
    let mut pcap = 0u32;
    let mut rcap = 0u32;
    // SAFETY: output pointers are valid.
    {
        sift_rs_esc_eff_caps(32768, 2, 16384, -1, &mut pcap, &mut rcap);
        assert_eq!((pcap, rcap), (524_288, 524_288));
        sift_rs_esc_eff_caps(32768, 3, 16384, -1, &mut pcap, &mut rcap);
        assert_eq!((pcap, rcap), (32768, 32768));
    }
    assert!(sift_rowlock_spill_can_write());
    assert!(!sift_rowlock_spill_has_runs());
    assert_eq!(sift_rs_lock_2pc_mode(0), 1);
    assert_eq!(sift_rs_lock_2pc_mode(3), 8);
    assert_eq!(sift_rs_mx_status_of(2), 2);

    let mut e2 = RowLockEntry::for_key(key);
    let mut out = CSiftHoldOutside {
        ask: CSiftXidAsk {
            rel: ptr::null_mut(),
            n: 0,
            nq: 0,
            rounds: 0,
            xid: [0; 32],
            state: [0; 32],
            q: [0; 32],
            gone_q: 0,
            gone_fxid: 0,
            gone: false,
        },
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
        grow_lock: ptr::null_mut(),
    };
    // SAFETY: all pointers are valid stack locals.
    unsafe {
        assert!(!sift_mx_has(&out.seen, 5));
        assert!(sift_rs_hold_add(&mut e2, 1, 100, 1, &mut out, cur_xid_is_100));
        assert_eq!(sift_rs_hold_held_mode(&e2, cur_xid_is_100), 1);
        assert_eq!(sift_rs_hold_conflict(&mut e2, 3, &out.seen, &mut out.ask, cur_xid_is_100), 0);
        assert!(sift_rs_ask_running(&mut out.ask, 200, cur_xid_is_100));
        assert!(sift_ask_must(&out.ask));
        assert!(!sift_ask_committed(&out.ask, 200));
        assert!(!sift_ask_gone(&mut out.ask, 500));
    }
}

#[test]
fn col_delta_epq_watch_cov_fold_and_foreign() {
    let loc = RelFileLocator::new(1663, 10, 99);
    sift_rs_epq_reset_xact();
    let seen = CSiftColDeltaLast { found: true, xid: 55, cid: 3 };
    // SAFETY: valid pointers.
    unsafe {
        assert!(sift_rs_epq_ack_record(&loc, 10, 1, &seen));
        assert!(sift_epq_ack_matches(&loc, 10, 1, &seen));
        let sc = sift_rs_epq_scope_alloc();
        let prev = sift_rs_epq_scope_enter(sc);
        assert_eq!(sift_epq_ack_scope_id(), sc);
        assert!(!sift_epq_ack_matches(&loc, 10, 1, &seen));
        let _ = sift_rs_epq_ack_record(&loc, 10, 1, &seen);
        assert!(sift_epq_ack_matches(&loc, 10, 1, &seen));
        sift_epq_ack_drop(&loc, 10, 1);
        assert!(!sift_epq_ack_matches(&loc, 10, 1, &seen));
        sift_rs_epq_scope_leave(sc, prev);
        sift_epq_ack_drop_unscoped(&loc, 10, 1);
        assert!(!sift_epq_ack_matches(&loc, 10, 1, &seen));
    }

    // Watch & CDDIR coverage
    let w = CSiftColDeltaWatch::default();
    // SAFETY: `&w` is valid.
    unsafe {
        assert!(!sift_rs_col_delta_watch_matches_fields(&w, 1, 2, 3, 4, 1));
    }
    let mut cov = [
        CSiftCdCoverage { part_gen: 7, word_no: 0, page_ordinal: 1, flags: 0, granules: 1u64 << 2 },
        CSiftCdCoverage { part_gen: 7, word_no: 0, page_ordinal: 1, flags: 0, granules: 1u64 << 5 },
    ];
    let merged = sift_cddir_cov_sort_merge(&mut cov);
    assert_eq!(merged, 1);
    // SAFETY: `cov` and `wanted` are valid slices.
    unsafe {
        let mut cnt = 0u32;
        assert!(!sift_cddir_cov_for_gen(cov.as_ptr(), merged, 7, &mut cnt).is_null());
        assert_eq!(cnt, 1);
        assert!(sift_cddir_cov_granule_dirty(opt_slice(cov.as_ptr(), merged as usize), 7, 5));
        assert!(!sift_cddir_cov_granule_dirty(opt_slice(cov.as_ptr(), merged as usize), 7, 3));
        let mut wanted = [0u8; 4];
        assert_eq!(
            sift_cddir_cov_mark_pages(
                opt_slice(cov.as_ptr(), merged as usize),
                7,
                true,
                4,
                6,
                opt_slice_mut(wanted.as_mut_ptr(), 4),
                4
            ),
            1
        );
        assert_eq!(wanted, [0, 1, 0, 0]);
        let mut empty_out = [CSiftCdCoverage::default(); 4];
        assert_eq!(sift_cddir_cov_extract_records(&[], 0, opt_slice_mut(empty_out.as_mut_ptr(), 4),), 0);
    }

    // FoldIdx
    let gens = [10u64, 20u64];
    // SAFETY: valid pointers; dropped cleanly at end.
    unsafe {
        let idx = sift_rs_fold_idx_new(opt_slice(gens.as_ptr(), 2), 2, 4, ptr::null_mut());
        assert!(!sift_col_delta_fold_idx_has_part(idx, 0));
        sift_rs_fold_idx_add(idx, 0, 1, 3, 10, 5, 2);
        assert!(sift_col_delta_fold_idx_has_part(idx, 0));
        let mut win_hi = 0u32;
        let mut win_map: *mut c_void = ptr::null_mut();
        assert_eq!(sift_rs_fold_idx_win_probe(idx, 0, 5, false, &mut win_hi, &mut win_map), 0);
        assert_eq!(win_hi, 6);
        let patch = CSiftColDeltaPatch { row_ordinal: 0, attnum: 1, flags: 0, tag: 0, vlen: 0, val_bits: 12345 };
        assert_eq!(sift_col_delta_patch_bits(&patch), 12345);
        sift_rs_fold_idx_drop(idx.cast::<c_void>());
    }

    // Foreign log coalescing & newest-first scan
    let mut fw = CSiftColDeltaWatch::default();
    let mut need = false;
    let mut sorted = 0;
    // SAFETY: valid pointers.
    unsafe {
        sift_rs_foreign_prepare(SiftRsForeignPrepareArgs {
            loc: &loc,
            part_id: 1,
            part_gen: 10,
            granule: 0,
            tx_xmin: 50,
            primary: true,
            appends: 1,
            tick: 100,
            watch_out: &mut fw,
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
        sift_rs_foreign_finish(true, sorted, &fw, 1, true, 101);

        let mut seen_count = 0u32;
        extern "C" fn count_cb(ctx: *mut c_void, _hdr: *const CSiftColDeltaEntryHdr) -> bool {
            // SAFETY: `ctx` points to `seen_count`.
            unsafe { *ctx.cast::<u32>() += 1 };
            false
        }
        sift_rs_foreign_scan_writers((1u64 << 16) | 2, count_cb, (&mut seen_count as *mut u32).cast::<c_void>());
        assert_eq!(seen_count, 1);
        sift_col_delta_foreign_forget(&loc);
    }
}

/// Compaction freezes the xmin of a settled record. The log of foreign writers drops it like any record older than every snapshot.
#[test]
fn foreign_log_drops_frozen_records_at_any_transaction_age() {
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
            // SAFETY: every pointer addresses a live local.
            unsafe {
                sift_rs_foreign_prepare(SiftRsForeignPrepareArgs {
                    loc: &loc,
                    part_id: 1,
                    part_gen: 10,
                    granule: 0,
                    tx_xmin,
                    primary: true,
                    appends: 1,
                    tick: 100,
                    watch_out: &mut watch,
                    need_follow_out: &mut need,
                    sorted_out: &mut runs,
                });
            }
            runs
        };
        assert_eq!(runs(tx_xmin), 0);
        sift_rs_foreign_begin_follow();
        // SAFETY: `frozen` and the watch are live.
        unsafe {
            sift_rs_foreign_keep(&frozen);
            sift_rs_foreign_finish(true, 0, &CSiftColDeltaWatch::default(), 1, true, 101);
        }
        assert_eq!(runs(tx_xmin + 1), 0, "oldest running transaction {tx_xmin}");
        // SAFETY: `loc` is live.
        unsafe { sift_col_delta_foreign_forget(&loc) };
    }
}

#[test]
fn vm_vac_col_am_wal_and_utility() {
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
    // SAFETY: valid pointers.
    unsafe {
        assert_ne!(sift_rs_vm_recycle_hash64(&loc), 0);
        sift_rs_vm_recycle_pool_push_batch(&mut pool, 0, opt_slice(gaps.as_ptr(), 2), 2);
        assert_eq!(pool.nruns, 2);
        let mut out_blk = 0u32;
        let mut take = 0u32;
        let mut tok = 0u64;
        sift_rs_vm_recycle_pool_pop(&mut pool, 2, 1, &mut out_blk, &mut take, &mut tok);
        assert_eq!((out_blk, take), (2, 2));
        let mut floor = 100u64;
        sift_rs_vm_recycle_resv_floor_snap(&pool, &mut floor);
        assert_eq!(floor, 2);
        sift_rs_vm_recycle_pool_confirm(&mut pool, tok);
        assert_eq!(pool.nresv, 0);

        sift_rs_vm_resv_set(&loc, 99);
        let mut out_loc = RelFileLocator::default();
        let mut out_tok = 0u64;
        assert!(sift_rs_vm_resv_take_exit(&mut out_loc, &mut out_tok));
        assert_eq!(out_tok, 99);
        sift_rs_vm_resv_clear(&loc, 99);

        let occ = [CSiftVmClearRange { lo: 3, hi: 5 }];
        let mut total_gaps = 0i32;
        fn gap_cb(ctx: *mut c_void, _g: *mut CSiftVmClearRange, n: c_int) {
            // SAFETY: `ctx` points to `total_gaps`.
            unsafe { *ctx.cast::<i32>() += n };
        }
        sift_rs_vm_recycle_compute_gaps(
            10,
            opt_slice(occ.as_ptr(), 1),
            ptr::null(),
            (&mut total_gaps as *mut i32).cast::<c_void>(),
            gap_cb,
        );
        assert_eq!(total_gaps, 2);
    }

    // VM clear, orphan, counts, vacuum, cost
    let mut ranges = [CSiftVmClearRange { lo: 5, hi: 8 }, CSiftVmClearRange { lo: 1, hi: 4 }];
    // SAFETY: valid pointers.
    unsafe {
        assert_eq!(sift_rs_vm_merge_ranges(opt_slice_mut(ranges.as_mut_ptr(), 2), 2), 1);
        assert_eq!(ranges[0], CSiftVmClearRange { lo: 1, hi: 8 });
        assert!(sift_rs_vm_record_locked(&loc, 3));
        assert!(!sift_rs_vm_record_locked(&loc, 3));
        assert!(!sift_rs_vm_clear_batch_hit(&loc, 10, 33));
        sift_rs_vm_clear_batch_mark(33);
        assert!(sift_rs_vm_clear_batch_hit(&loc, 10, 33));
        sift_rs_vm_clear_batch_invalidate();
        assert!(!sift_rs_vm_clear_batch_hit(&loc, 10, 33));
        fn notify_noop(_loc: *const RelFileLocator, _stripe: u32) {}
        sift_rs_vm_clear_release(true, notify_noop);

        assert_ne!(sift_rs_vm_orphan_hash(10, 77), 0);
        let cnt = COrphanCount { orphans: AtomicU32::new(0), swept: AtomicU32::new(0), made: 42 };
        sift_rs_vm_orphan_add_val(&cnt);
        let mut seen = CSiftVmOrphanSeen::default();
        sift_rs_vm_orphan_read_val(&cnt, &mut seen);
        assert_eq!((seen.orphans, seen.swept, seen.made), (1, false, 42));
        assert!(sift_rs_vm_orphan_clear_val(&cnt, &seen));
    }
    assert!(sift_rs_vm_counts_stored(1, 1, 3, 10, 5, 20, true, true, 10, 5, 20, 1, 4));
    assert_eq!(sift_rs_tbl_vacuum_tid_limit(false, false, 0, 1000, 1), u64::MAX);
    assert!(sift_rs_tbl_f2_fetch_cost(true, 100.0, 4, false) == 0.0);
    assert!(sift_rs_tbl_f2_fetch_cost(false, 100.0, 4, true) > 0.0);

    // col_am options & sql ACL
    let mut items = [CSiftKeyOrderItem { name: ptr::null_mut(), flags: 0 }; 8];
    let mut nitems = 0;
    let mut syn_err: *const c_char = ptr::null();
    let mut eb = SiftErrBuf::default();
    // SAFETY: valid C strings and output buffers.
    unsafe {
        assert!(
            sift_rs_key_order_parse(
                c"a DESC NULLS LAST, b ASC".as_ptr(),
                items.as_mut_ptr(),
                &mut nitems,
                true,
                &mut syn_err
            )
            .is_ok()
        );
        assert!(syn_err.is_null());
        assert_eq!(nitems, 2);
        assert_eq!(items[0].flags, 1);
        assert_eq!(items[1].flags, 0);
        assert!(sift_skip_index_syntax(c"a: bloom, b: trigram".as_ptr()).is_null());
        assert!(!sift_skip_index_syntax(c"a: bad".as_ptr()).is_null());
        assert!(sift_col_paths_auto(c"auto: a".as_ptr()));
        assert_eq!(CStr::from_ptr(sift_rs_col_paths_strip(c"auto: x.y".as_ptr())), c"x.y");
        assert_eq!(CStr::from_ptr(sift_rs_col_key_cut_strip(c"auto: k1".as_ptr())), c" k1");
        let flags = [true, false];
        let ks = [200u16, 0u16];
        assert!(sift_rs_col_sketch_validate(2, flags.as_ptr(), ks.as_ptr()).is_ok());
    }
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
    let mut desc_buf: [c_char; 128] = [0; 128];
    // SAFETY: valid buffers.
    unsafe {
        assert_eq!(CStr::from_ptr(sift_rs_tbl_wal_identify(0x10)), c"UPDATE");
        assert!(sift_rs_tbl_wal_validate(0x00, hdr_bytes.as_ptr(), 24));
        let dlen =
            sift_rs_tbl_wal_desc(0x00, opt_slice(hdr_bytes.as_ptr(), 24), 24, desc_buf.as_mut_ptr(), desc_buf.len());
        assert!(dlen > 0);
        assert_eq!(CStr::from_ptr(desc_buf.as_ptr()), c"rel 1663/10/42 new 4 old 0 bytes");
        assert_eq!(sift_rs_tbl_wal_check_size(c"t".as_ptr(), 100, 50, &mut eb), SiftStatus::Ok);
    }

    // Utility state machines
    assert!(sift_rs_util_reindex_begin());
    sift_rs_util_reindex_track(123, true);
    assert_eq!(sift_rs_util_reindex_count(), 1);
    let mut oids = [0u32; 4];
    // SAFETY: valid buffer.
    unsafe {
        assert_eq!(sift_rs_util_reindex_snapshot(oids.as_mut_ptr(), 4), 1);
    }
    assert_eq!(oids[0], 123);
    sift_rs_util_reindex_remove(123);
    sift_rs_util_reindex_end();

    assert!(sift_rs_util_defer_begin());
    assert!(sift_rs_util_defer_add(456));
    assert_eq!(sift_rs_util_defer_count(), 1);
    // SAFETY: valid buffer.
    unsafe {
        assert_eq!(sift_rs_util_defer_end(oids.as_mut_ptr(), 4), 1);
    }
    assert_eq!(oids[0], 456);

    let fake_h = 0x1000usize as *mut c_void;
    let fake_p = 0x2000usize as *mut c_void;
    // SAFETY: valid locator pointers.
    unsafe {
        sift_rs_util_val_remember(fake_h, fake_p, 1, 2, &loc, &loc);
        assert_eq!(sift_rs_util_val_find(fake_p, 1, 2, &loc, &loc), fake_h);
        sift_rs_util_val_forget(fake_h);
        assert!(sift_rs_util_val_find(fake_p, 1, 2, &loc, &loc).is_null());
    }
}
