#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Multi-threaded 3-tier SHM Row Lock Manager stress tests:
//! - ABI size/alignment checks (`RowLockEntry == 128 B`, `PartEscEntry == 64 B`)
//! - Exact PostgreSQL 4×4 `LockConflictMatrix` & `esc_modes_conflict` parity
//! - Tier 1 256-stripe multi-threaded concurrency, subtransactions, and 63-entry overflow chunks
//! - `MultiXactId` overflow past `SIFT_ROWLOCK_INLINE_MAX = 8` + `vacuum_mxid` pruning
//! - Tier 1.5 `FastIntentTable`, Tier 2A partition escalation, Tier 2B relation escalation
//! - 2PC `PREPARE TRANSACTION` / `COMMIT PREPARED` / `ROLLBACK PREPARED`.

use core::mem::size_of;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::thread;

use sift_f2_l0::{StaticXidOracle, XidOracle, XidStatus, pack_tid};
use sift_shm::RelFileLocator;
use sift_table_f2::{
    LockConflictMatrix, LockTupleMode, LockWaitPolicy, PartEscEntry, RowLockEntry, RowLockKey,
    RowLockManager, SIFT_ESC_PART_ALL, SIFT_ROWLOCK_BUCKETS, SIFT_ROWLOCK_INLINE_MAX, TmResult,
    esc_coarse_modes, esc_intent_modes, esc_modes_conflict, rowlock_stripe_of,
};

struct ConcurrentOracle {
    inner: RwLock<StaticXidOracle>,
}

impl ConcurrentOracle {
    fn new() -> Self {
        Self {
            inner: RwLock::new(StaticXidOracle::new()),
        }
    }
    fn commit(&self, xid: u32) {
        self.inner.write().unwrap().commit(xid);
    }
    fn abort(&self, xid: u32) {
        self.inner.write().unwrap().abort(xid);
    }
}

impl XidOracle for ConcurrentOracle {
    fn status(&self, xid: u32) -> XidStatus {
        self.inner.read().unwrap().status(xid)
    }
    fn full_xid(&self, xid: u32) -> u64 {
        self.inner.read().unwrap().full_xid(xid)
    }
}

#[test]
fn abi_and_conflict_matrix_exact_pg_parity() {
    assert_eq!(size_of::<RowLockEntry>(), 128);
    assert_eq!(size_of::<PartEscEntry>(), 64);

    let all = [
        LockTupleMode::KeyShare,
        LockTupleMode::Share,
        LockTupleMode::NoKeyExclusive,
        LockTupleMode::Exclusive,
    ];
    for a in all {
        for b in all {
            let expected = LockConflictMatrix::conflicts(a, b);
            // Coarse(a) vs Intent(b) must match exact heap tuple conflict matrix!
            let coarse_vs_intent = esc_modes_conflict(esc_coarse_modes(a), esc_intent_modes(b));
            let intent_vs_coarse = esc_modes_conflict(esc_intent_modes(a), esc_coarse_modes(b));
            assert_eq!(
                coarse_vs_intent, expected,
                "coarse({a:?}) vs intent({b:?}) mismatch"
            );
            assert_eq!(
                intent_vs_coarse, expected,
                "intent({a:?}) vs coarse({b:?}) mismatch"
            );
        }
    }
}

#[test]
fn tier1_overflow_chunks_multixact_and_vacuum_mxid() {
    let mgr = RowLockManager::new(10_000, 16, 16);
    let oracle = ConcurrentOracle::new();
    let loc = RelFileLocator::new(1663, 1, 700);

    // 1. Force > 64 entries into the SAME stripe to exercise multiple 63-entry overflow chunks!
    let target_stripe = 17usize;
    let mut same_stripe_tids = Vec::new();
    let mut seq = 1u64;
    while same_stripe_tids.len() < SIFT_ROWLOCK_BUCKETS + 90 {
        let tid = pack_tid((seq / 291) as u32, ((seq % 291) + 1) as u16);
        seq += 1;
        if rowlock_stripe_of(&RowLockKey::new(loc, tid)) == target_stripe {
            same_stripe_tids.push(tid);
        }
    }
    for &tid in &same_stripe_tids {
        let (res, _) = mgr.lock_row(
            loc,
            1,
            tid,
            100,
            0,
            LockTupleMode::KeyShare,
            LockWaitPolicy::Error,
            &oracle,
        );
        assert_eq!(res, TmResult::Ok);
    }
    let cnt = mgr.tier1.stripe_count(target_stripe);
    assert_eq!(cnt.in_table as usize, SIFT_ROWLOCK_BUCKETS);
    assert_eq!(cnt.in_chunks as usize, 90);
    assert!(cnt.chunks >= 2);

    // End transaction -> chunks must drain completely back to 0!
    oracle.commit(100);
    mgr.end_xact(100, true);
    let cnt_after = mgr.tier1.stripe_count(target_stripe);
    assert_eq!(cnt_after.in_table, 0);
    assert_eq!(cnt_after.in_chunks, 0);
    assert_eq!(cnt_after.chunks, 0);

    // 2. MultiXactId overflow past SIFT_ROWLOCK_INLINE_MAX = 8 (16 concurrent KeyShare lockers).
    let hot_tid = pack_tid(9, 1);
    for i in 0..(SIFT_ROWLOCK_INLINE_MAX + 8) {
        let xid = 200 + i as u32;
        let (res, _) = mgr.lock_row(
            loc,
            1,
            hot_tid,
            xid,
            0,
            LockTupleMode::KeyShare,
            LockWaitPolicy::Error,
            &oracle,
        );
        assert_eq!(res, TmResult::Ok);
    }
    // Exclusive lock must conflict with the MultiXact holders!
    let (excl_res, tmfd) = mgr.lock_row(
        loc,
        1,
        hot_tid,
        999,
        0,
        LockTupleMode::Exclusive,
        LockWaitPolicy::Block,
        &oracle,
    );
    assert_eq!(excl_res, TmResult::BeingModified);
    assert!(tmfd.xmax >= 200);

    // NoKeyExclusive is compatible with KeyShare holders!
    let (nke_res, _) = mgr.lock_row(
        loc,
        1,
        hot_tid,
        998,
        0,
        LockTupleMode::NoKeyExclusive,
        LockWaitPolicy::Error,
        &oracle,
    );
    assert_eq!(nke_res, TmResult::Ok);

    // Commit half of the overflow holders and run `vacuum_mxid` to prune ended members.
    for i in 0..8 {
        let xid = 200 + i as u32;
        oracle.commit(xid);
    }
    let min_mx = mgr.tier1.vacuum_mxid(loc, u32::MAX, &oracle);
    assert!(min_mx < u32::MAX);

    // Commit remaining holders and verify vacuum_mxid returns fallback `u32::MAX`.
    for i in 8..(SIFT_ROWLOCK_INLINE_MAX + 8) {
        let xid = 200 + i as u32;
        oracle.commit(xid);
        mgr.end_xact(xid, true);
    }
    oracle.commit(998);
    mgr.end_xact(998, true);
    assert_eq!(mgr.tier1.vacuum_mxid(loc, u32::MAX, &oracle), u32::MAX);
}

#[test]
fn tier2_partition_and_relation_escalation_plus_2pc() {
    // Low thresholds (8 rows/part, 3 parts/rel) to exercise Tier 2A -> Tier 2B deterministically.
    let mgr = RowLockManager::new(8, 3, 16);
    let oracle = ConcurrentOracle::new();
    let loc = RelFileLocator::new(1663, 1, 800);

    // Lock 8 rows in partition 1 -> escalates to Tier 2A partition 1 lock.
    for off in 1..=8u16 {
        let (res, _) = mgr.lock_row(
            loc,
            1,
            pack_tid(1, off),
            300,
            0,
            LockTupleMode::NoKeyExclusive,
            LockWaitPolicy::Error,
            &oracle,
        );
        assert_eq!(res, TmResult::Ok);
    }
    assert!(
        mgr.coarse
            .holds_coarse(loc, 1, 300, LockTupleMode::NoKeyExclusive)
    );

    // Conflicting Share lock in partition 1 by xid 301 must be blocked by Tier 2A coarse lock!
    let (res_blk, tmfd) = mgr.lock_row(
        loc,
        1,
        pack_tid(1, 200),
        301,
        0,
        LockTupleMode::Share,
        LockWaitPolicy::Block,
        &oracle,
    );
    assert_eq!(res_blk, TmResult::BeingModified);
    assert_eq!(tmfd.xmax, 300);

    // Escalate partitions 2 and 3 as well -> triggers Tier 2B relation-wide lock!
    for part_id in [2u64, 3u64] {
        for off in 1..=8u16 {
            let (res, _) = mgr.lock_row(
                loc,
                part_id,
                pack_tid(part_id as u32, off),
                300,
                0,
                LockTupleMode::NoKeyExclusive,
                LockWaitPolicy::Error,
                &oracle,
            );
            assert_eq!(res, TmResult::Ok);
        }
    }
    assert!(
        mgr.coarse
            .holds_coarse(loc, SIFT_ESC_PART_ALL, 300, LockTupleMode::NoKeyExclusive)
    );

    // Now even an untouched partition 99 is covered by Tier 2B relation lock!
    let (rel_blk, _) = mgr.lock_row(
        loc,
        99,
        pack_tid(99, 1),
        301,
        0,
        LockTupleMode::Exclusive,
        LockWaitPolicy::Skip,
        &oracle,
    );
    assert_eq!(rel_blk, TmResult::WouldBlock);

    oracle.commit(300);
    mgr.end_xact(300, true);

    // 2PC prepare -> durable lock blocks xid 401 -> COMMIT PREPARED releases it!
    let tid_2pc = pack_tid(50, 1);
    let (r, _) = mgr.lock_row(
        loc,
        5,
        tid_2pc,
        400,
        0,
        LockTupleMode::Exclusive,
        LockWaitPolicy::Error,
        &oracle,
    );
    assert_eq!(r, TmResult::Ok);
    let epoch_before = mgr.two_pc.epoch();
    mgr.prepare_xact("gid_order_400", 400);
    assert_eq!(mgr.two_pc.epoch(), epoch_before + 1);

    let (p_blk, p_tmfd) = mgr.lock_row(
        loc,
        5,
        tid_2pc,
        401,
        0,
        LockTupleMode::KeyShare,
        LockWaitPolicy::Block,
        &oracle,
    );
    assert_eq!(p_blk, TmResult::BeingModified);
    assert_eq!(p_tmfd.xmax, 400);

    oracle.commit(400);
    assert!(mgr.finish_prepared("gid_order_400", true));
    let (after_2pc, _) = mgr.lock_row(
        loc,
        5,
        tid_2pc,
        401,
        0,
        LockTupleMode::Exclusive,
        LockWaitPolicy::Error,
        &oracle,
    );
    assert_eq!(after_2pc, TmResult::Ok);
    oracle.commit(401);
    mgr.end_xact(401, true);
}

#[test]
fn multithreaded_3tier_lock_stress() {
    let mgr = Arc::new(RowLockManager::new(64, 4, 32));
    let oracle = Arc::new(ConcurrentOracle::new());
    let loc = RelFileLocator::new(1663, 1, 900);
    let granted = Arc::new(AtomicUsize::new(0));
    let conflicted = Arc::new(AtomicUsize::new(0));

    let mut handles = Vec::new();
    for tid_idx in 0..8u32 {
        let mgr = Arc::clone(&mgr);
        let oracle = Arc::clone(&oracle);
        let granted = Arc::clone(&granted);
        let conflicted = Arc::clone(&conflicted);
        handles.push(thread::spawn(move || {
            for round in 0..40u32 {
                let xid = 1000 + tid_idx * 100 + round;
                let part_id = u64::from((round % 3) + 1);
                let mode = match (tid_idx + round) % 4 {
                    0 => LockTupleMode::KeyShare,
                    1 => LockTupleMode::Share,
                    2 => LockTupleMode::NoKeyExclusive,
                    _ => LockTupleMode::Exclusive,
                };
                for row in 1..=12u16 {
                    let tid = pack_tid(part_id as u32, row);
                    let (res, _) = mgr.lock_row(
                        loc,
                        part_id,
                        tid,
                        xid,
                        1,
                        mode,
                        LockWaitPolicy::Skip,
                        oracle.as_ref(),
                    );
                    if res == TmResult::Ok {
                        granted.fetch_add(1, Ordering::Relaxed);
                    } else {
                        conflicted.fetch_add(1, Ordering::Relaxed);
                    }
                }
                if round % 5 == 0 {
                    mgr.abort_subxact(xid, 1);
                    oracle.abort(xid);
                    mgr.end_xact(xid, false);
                } else {
                    mgr.promote_subxact(xid, 1, 0);
                    oracle.commit(xid);
                    mgr.end_xact(xid, true);
                }
            }
        }));
    }

    for h in handles {
        h.join().unwrap();
    }

    assert!(granted.load(Ordering::Relaxed) > 0);
    assert!(conflicted.load(Ordering::Relaxed) > 0);

    // After all transactions end, every stripe in Tier 1 must be completely empty!
    for si in 0..256 {
        let c = mgr.tier1.stripe_count(si);
        assert_eq!(c.in_table, 0, "stripe {si} leaked table entry");
        assert_eq!(c.in_chunks, 0, "stripe {si} leaked overflow chunk entry");
        assert_eq!(c.chunks, 0, "stripe {si} leaked overflow chunk");
    }
}
