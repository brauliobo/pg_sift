//! Integration tests for `sift-maint` live C-ABI FFI exports.

use core::ffi::CStr;
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64};
use std::ffi::CString;

use sift_maint::types::{MAINT_SLOTS, MAX_WORKERS, MaintKind, PacerTier, SkipReason, SlotState};
use sift_pg_runtime::runtime::maint::pick::{CAdmission, sift_maint_runnable, sift_rs_maint_pick};
use sift_pg_runtime::runtime::maint::pick_admit::{
    sift_rs_maint_admission, sift_rs_maint_admission_blocker, sift_rs_maint_due_soon_idx,
    sift_rs_maint_has_due_p0, sift_rs_maint_needs_worker,
};
use sift_pg_runtime::runtime::maint::policy::{
    CCrashReapEvent, CHorizonSample, CStandbyHorizon, CStandbyResult, CWalSenderSample,
    SiftRsCrashBeginArgs, SiftRsCrashReapLeftoversArgs, SiftRsCrashWalkRelArgs,
    sift_f2_pace_deadline_us, sift_horizon_ring_init, sift_horizon_ring_record,
    sift_rs_crash_begin, sift_rs_crash_count_delete, sift_rs_crash_end,
    sift_rs_crash_reap_leftovers, sift_rs_crash_walk_rel, sift_rs_f2_pace_units,
    sift_rs_f2_step_budget, sift_rs_horizon_ring_lagged, sift_rs_horizon_wraparound_urgent,
    sift_rs_standby_evaluate, sift_rs_vacuum_parallel_defer, sift_rs_vacuum_rewrite_budget,
    sift_rs_vacuum_rewrite_cap, sift_rs_wal_reserve,
};
use sift_pg_runtime::runtime::maint::reap::{
    CReapClaimOut, CReapOwners, CWorkerTicket, SiftRsMaintCollectOwnerPidsArgs,
    SiftRsMaintReapDeadArgs, SiftRsMaintWorkerStartedArgs, sift_rs_maint_collect_owner_pids,
    sift_rs_maint_heat, sift_rs_maint_heat_decay_due, sift_rs_maint_heat_note,
    sift_rs_maint_kind_backoff_us, sift_rs_maint_reap_dead, sift_rs_maint_worker_started,
};
use sift_pg_runtime::runtime::maint::sched::{
    CMaintCleanStamp, CMaintDbDir, CMaintDbState, CMaintLive, CMaintPartKey, CMaintRelHold,
    CMaintShmemView, CMaintSlot, CMaintTailSlot, CMaintWorkerSlot, CTailCursor,
    SIFT_MAINT_DB_DIR_CAP, SIFT_MAINT_DB_DIR_HASH, SIFT_MAINT_DB_DIR_WORDS, SIFT_MAINT_DBSTATE,
    SIFT_MAINT_DBSTATE_HASH, SIFT_MAINT_REL_BUCKETS, SIFT_MAINT_REL_HOLDS,
    SIFT_REFRESH_BUILDING_FAST, sift_maint_rel_bucket,
    sift_rs_maint_clean_get, sift_rs_maint_clean_set, sift_rs_maint_evict_victim,
    sift_rs_maint_idx_init, sift_rs_maint_idx_insert, sift_rs_maint_idx_remove,
    sift_rs_maint_tail_get, sift_rs_maint_tail_set,
};
use sift_pg_runtime::runtime::pacer::{
    CPaceLoad, sift_pacer_decide, sift_pacer_delay_ms, sift_rs_pacer_cold_turn,
    sift_rs_pacer_cpu_slots, sift_rs_pacer_feed_fg, sift_rs_pacer_rel_wal_boost_pct,
    sift_rs_pacer_should_yield, sift_rs_pacer_wal_rate_kbps, sift_rs_pacer_worker_budget_bytes,
};

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_mem_note_rust_delta(_delta: i64) {}

#[test]
fn maint_pacer_horizon_standby_vacuum_crash_and_scheduler() {
    // 1. Pacer decision & delay & WAL rate
    let load = CPaceLoad {
        active_oltp: 8,
        cpu_slots: 8,
        lat_ewma_us: 1000,
        lat_base_us: 1000,
        lock_yields: 0,
    };
    // SAFETY: valid stack `CPaceLoad` and `CPaceDecision`.
    let dec = unsafe { sift_pacer_decide(&load) };
    assert_eq!(dec.mode, 2); // THROTTLED
    // SAFETY: valid stack `CPaceDecision`.
    let p2_delay = unsafe { sift_pacer_delay_ms(&dec, PacerTier::P2 as u32, 0) };
    assert_eq!(p2_delay, -1);
    // SAFETY: valid stack `CPaceDecision`.
    let p1_delay = unsafe { sift_pacer_delay_ms(&dec, PacerTier::P1 as u32, 5) };
    assert!(p1_delay >= 20);
    assert_eq!(sift_rs_pacer_cpu_slots(8), 7);
    assert_eq!(sift_rs_pacer_rel_wal_boost_pct(1_000_000, 100_000), 200);
    assert_eq!(sift_rs_pacer_wal_rate_kbps(0, 0, false, 100, true, 0), 4096);
    assert_eq!(
        sift_rs_pacer_worker_budget_bytes(64 << 20, 4, 2, 1, 1 << 20),
        8 << 20
    );

    let mut ewma = 0u64;
    let mut base = 0u64;
    let mut ts = 0u64;
    let mut since = 0u64;
    let mut until = 0u64;
    let mut pass = 0u64;
    let starved = [1_000_000u64, 0, 0, 0];
    // SAFETY: valid stack variables.
    unsafe {
        sift_rs_pacer_feed_fg(&mut ewma, &mut base, &mut ts, 5000, 100);
        assert_eq!(ewma, 5000);
        assert_eq!(base, 5000);
        assert!(sift_rs_pacer_should_yield(
            starved.as_ptr(),
            PacerTier::P2 as u32,
            1000,
            1_500_000
        ));
        assert_eq!(
            sift_rs_pacer_cold_turn(&mut since, &mut until, false, true, 10_000, &mut pass),
            2
        );
        assert_eq!(
            sift_rs_pacer_cold_turn(&mut since, &mut until, false, true, until as i64, &mut pass),
            1
        );
    }

    // 2. Horizon ring, WAL reserve, standby, vacuum policy
    let mut ring = CStandbyHorizon {
        version: AtomicU32::new(0),
        head: AtomicU32::new(0),
        slot: core::array::from_fn(|_| CHorizonSample {
            ts: core::sync::atomic::AtomicI64::new(0),
            horizon: AtomicU64::new(0),
        }),
    };
    let mut acc = 0u64;
    let mut bucket = 0u64;
    // SAFETY: valid stack ring, acc, bucket.
    unsafe {
        sift_horizon_ring_init(&mut ring);
        assert!(sift_horizon_ring_record(&mut ring, 100_000_000, 500));
        assert!(!sift_horizon_ring_record(&mut ring, 105_000_000, 600));
        assert!(sift_horizon_ring_record(&mut ring, 120_000_000, 700));
        assert_eq!(sift_rs_horizon_ring_lagged(&ring, 165_000_000, 900), 500);
        assert_eq!(sift_rs_f2_pace_units(&mut acc, 35), 2);
        assert_eq!(acc, 3);
        let due = sift_rs_wal_reserve(&mut bucket, 1_000_000, 1024 * 1024, 1024);
        assert!(due > 1_000_000);
    }
    assert!(sift_rs_horizon_wraparound_urgent(
        200_000_000,
        10,
        200_000_000
    ));
    assert_eq!(sift_f2_pace_deadline_us(1000, 5000, 2, 10), 21_000);
    assert_eq!(sift_rs_f2_step_budget(true), 32 << 20);
    assert_eq!(sift_rs_vacuum_rewrite_cap(64), 64 << 20);
    assert_eq!(sift_rs_vacuum_rewrite_budget(64, false, true), 64 << 20);
    assert_eq!(sift_rs_vacuum_rewrite_budget(64, true, true), u64::MAX);
    assert!(sift_rs_vacuum_parallel_defer(true, false));

    let senders = [CWalSenderSample {
        pid: 123,
        is_physical: true,
        is_catchup_or_streaming: true,
        sync_priority: 1,
        apply_lsn: 100,
        write_lsn: 200,
        flush_lsn: 200,
    }];
    let mut sres = CStandbyResult::default();
    sift_rs_standby_evaluate(100 + (70 << 20), &senders, false, true, &mut sres);
    assert!(sres.found && sres.blocks_tail);

    // 3. Crash marker & 3-crash quarantine escalation
    let tmp = std::env::temp_dir().join(format!("sift-w5b2-crash-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let Ok(cdir) = CString::new(tmp.to_string_lossy().as_ref()) else {
        panic!("cstring");
    };
    let mut err_buf = [0i8; 256];
    let mut reason_buf = [0i8; 256];
    let mut evs = [CCrashReapEvent::default(); 8];
    let mut nev = 0u32;
    // SAFETY: valid stack buffers and NUL-terminated path.
    unsafe {
        for attempt in 1..=3u32 {
            assert_eq!(
                sift_rs_crash_begin(SiftRsCrashBeginArgs {
                    data_dir: cdir.as_ptr(),
                    worker: 0,
                    db: 5,
                    rel: 99,
                    kind: MaintKind::SlabFlush as u8,
                    pid: 4242,
                    err_buf: err_buf.as_mut_ptr(),
                    err_cap: err_buf.len()
                }),
                0
            );
            assert_eq!(
                sift_rs_crash_reap_leftovers(SiftRsCrashReapLeftoversArgs {
                    data_dir: cdir.as_ptr(),
                    pid: 4242,
                    naptime_ms: 1000,
                    events_out: evs.as_mut_ptr(),
                    max_events: 8,
                    count_out: &mut nev,
                    err_buf: err_buf.as_mut_ptr(),
                    err_cap: err_buf.len()
                }),
                0
            );
            assert_eq!(nev, 1);
            assert_eq!(evs[0].crashes, attempt);
            assert_eq!(evs[0].escalate, attempt >= 3);
        }
        assert_eq!(
            sift_rs_crash_walk_rel(SiftRsCrashWalkRelArgs {
                data_dir: cdir.as_ptr(),
                db: 5,
                rel: 99,
                clear: false,
                reason_buf: reason_buf.as_mut_ptr(),
                reason_cap: reason_buf.len(),
                err_buf: err_buf.as_mut_ptr(),
                err_cap: err_buf.len()
            }),
            1
        );
        let reason = CStr::from_ptr(reason_buf.as_ptr()).to_str().unwrap_or("");
        assert!(reason.contains("3 times"));
        assert_eq!(
            sift_rs_crash_walk_rel(SiftRsCrashWalkRelArgs {
                data_dir: cdir.as_ptr(),
                db: 5,
                rel: 99,
                clear: true,
                reason_buf: ptr::null_mut(),
                reason_cap: 0,
                err_buf: err_buf.as_mut_ptr(),
                err_cap: err_buf.len()
            }),
            0
        );
        assert_eq!(
            sift_rs_crash_end(cdir.as_ptr(), 0, err_buf.as_mut_ptr(), err_buf.len()),
            0
        );
        assert_eq!(
            sift_rs_crash_count_delete(
                cdir.as_ptr(),
                5,
                99,
                MaintKind::SlabFlush as u8,
                err_buf.as_mut_ptr(),
                err_buf.len()
            ),
            0
        );
    }
    let _ = std::fs::remove_dir_all(&tmp);

    // 4. 4-heap scheduler index, picker, admission, reaper, tail/clean
    let mut slots = vec![
        CMaintSlot {
            db: 0,
            rel: 0,
            kind: 0,
            tier: 0,
            state: 0,
            rerun: 0,
            score: 0,
            part_id: 0,
            enqueued_at: 0,
            not_before: 0,
            claimed_at: 0,
            pid: 0,
            generation: 0,
            failures: 0,
            crashes: 0,
            phase: 0,
            quanta: 0,
            active_pos: 0,
            last_sqlstate: 0,
            done: 0,
            total: 0,
            bytes_written: 0,
            inherited_failures: 0,
            rel_prev: -1,
            rel_next: -1,
            db_prev: -1,
            db_next: -1,
            evict_pos: 0,
            ready_pos: 0,
            age_pos: 0,
            db_dir_idx: u16::MAX,
            heap_flags: 0,
            last_skip: 0,
            backoff_hits: 0,
            backed_off: false,
        };
        MAINT_SLOTS
    ];
    let mut queued = vec![0u16; MAINT_SLOTS];
    let mut claimed = vec![0u16; MAINT_SLOTS];
    let mut live = vec![CMaintLive::default(); MAX_WORKERS];
    let mut worker = vec![CMaintWorkerSlot::default(); MAX_WORKERS];
    let mut dbstate = vec![CMaintDbState::default(); SIFT_MAINT_DBSTATE];
    let mut db_dir = vec![CMaintDbDir::default(); SIFT_MAINT_DB_DIR_CAP];
    let mut rel_holds = vec![CMaintRelHold::default(); SIFT_MAINT_REL_HOLDS];
    let mut rel_head = vec![-1i32; SIFT_MAINT_REL_BUCKETS];
    let mut db_dir_hash = vec![-1i16; SIFT_MAINT_DB_DIR_HASH];
    let mut db_dir_free = vec![u64::MAX; SIFT_MAINT_DB_DIR_WORDS];
    let mut dbstate_hash = vec![-1i16; SIFT_MAINT_DBSTATE_HASH];
    let mut evict_heap = vec![0u16; MAINT_SLOTS];
    let mut ready_max_hot = vec![0u16; MAINT_SLOTS];
    let mut ready_max_cold = vec![0u16; MAINT_SLOTS];
    let mut ready_age_hot = vec![0u16; MAINT_SLOTS];
    let mut ready_age_cold = vec![0u16; MAINT_SLOTS];
    let mut delay_heap = vec![0u16; MAINT_SLOTS];
    let mut first_due = vec![0i64; MAINT_SLOTS];
    let part_key = vec![CMaintPartKey { raw: [0u8; 40] }; MAINT_SLOTS];
    let mut queued_tier = [0u32; 4];
    let mut nevict = 0u32;
    let mut ndelay = 0u32;
    let mut nready_max = [0u32; 2];
    let mut nready_age = [0u32; 2];
    let mut db_dir_overflow = 0u32;
    let mut dbstate_active = 0u32;
    let mut nqueued = 0u32;
    let mut nclaimed = 0u32;
    let nqueued_building_fast = 0u32;
    let mut rel_holds_active = 0u32;

    let view = CMaintShmemView {
        slot: slots.as_mut_ptr(),
        queued: queued.as_mut_ptr(),
        claimed: claimed.as_mut_ptr(),
        live: live.as_mut_ptr(),
        worker: worker.as_mut_ptr(),
        dbstate: dbstate.as_mut_ptr(),
        db_dir: db_dir.as_mut_ptr(),
        rel_holds: rel_holds.as_mut_ptr(),
        rel_head: rel_head.as_mut_ptr(),
        db_dir_hash: db_dir_hash.as_mut_ptr(),
        db_dir_free: db_dir_free.as_mut_ptr(),
        dbstate_hash: dbstate_hash.as_mut_ptr(),
        evict_heap: evict_heap.as_mut_ptr(),
        ready_max_hot: ready_max_hot.as_mut_ptr(),
        ready_max_cold: ready_max_cold.as_mut_ptr(),
        ready_age_hot: ready_age_hot.as_mut_ptr(),
        ready_age_cold: ready_age_cold.as_mut_ptr(),
        delay_heap: delay_heap.as_mut_ptr(),
        first_due: first_due.as_mut_ptr(),
        part_key: part_key.as_ptr(),
        queued_tier: queued_tier.as_mut_ptr(),
        nevict: &mut nevict,
        ndelay: &mut ndelay,
        nready_max: nready_max.as_mut_ptr(),
        nready_age: nready_age.as_mut_ptr(),
        db_dir_overflow: &mut db_dir_overflow,
        dbstate_active: &mut dbstate_active,
        nqueued: &mut nqueued,
        nclaimed: &mut nclaimed,
        nqueued_building_fast: &nqueued_building_fast,
        rel_holds_active: &mut rel_holds_active,
        naptime_ms: 1000,
        max_workers: 4,
        max_derived_workers: 1,
    };

    // SAFETY: all vectors own the backing storage for the test duration.
    unsafe {
        sift_rs_maint_idx_init(&view);
        assert!(sift_maint_rel_bucket(5, 100) < SIFT_MAINT_REL_BUCKETS as u32);
        slots[0].db = 5;
        slots[0].rel = 100;
        slots[0].kind = MaintKind::SlabFlush as u8;
        slots[0].tier = PacerTier::P0 as u8;
        slots[0].state = SlotState::Queued as u8;
        slots[0].score = 10_500;
        slots[0].enqueued_at = 1000;
        queued[0] = 0;
        *view.nqueued = 1;
        *view.queued_tier = 1;
        sift_rs_maint_idx_insert(&view, 0, -1);

        assert!(sift_maint_runnable(&slots[0], 5, true, 2000));
        assert!(sift_rs_maint_has_due_p0(&view, 5, 2000));
        assert!(sift_rs_maint_due_soon_idx(&view, 5, 2000));
        assert!(sift_rs_maint_needs_worker(&view, 5, true, 2000));
        assert_eq!(
            sift_rs_maint_pick(&view, 5, true, false, 2000, 0, ptr::null()),
            0
        );
        assert_eq!(sift_rs_maint_evict_victim(&view, 20_000), 0);

        let mut adm = CAdmission {
            claims: [0; 4 * MAX_WORKERS],
            mask: 0,
            derived_avail: 0,
            now: 0,
        };
        sift_rs_maint_admission(&view, 2000, &mut adm);
        assert_eq!(
            sift_rs_maint_admission_blocker(&view, &adm, 0),
            SkipReason::None as u32
        );
        assert_eq!(sift_rs_maint_idx_remove(&view, 0), -1);

        // Worker start + reap + heat
        let mut active_w = 0u32;
        let mut lease_lapsed = 0u64;
        let t = CWorkerTicket {
            worker: 0,
            generation: 1,
            pool: 0,
            session_launched: 0,
        };
        worker[0].generation = 1;
        assert!(sift_rs_maint_worker_started(SiftRsMaintWorkerStartedArgs {
            workers: &mut worker[0],
            active_workers: &mut active_w,
            incompatible: false,
            maxw: 4,
            t,
            db: 5,
            pid: 9001,
            procno: 1
        }));
        assert_eq!(active_w, 1);
        let mut owners = CReapOwners {
            gen_seen: 0,
            lapsed: false,
            _pad: [0; 3],
            worker_gen: [-1; MAX_WORKERS],
        };
        let mut pids = [0i32; 16];
        assert_eq!(
            sift_rs_maint_collect_owner_pids(SiftRsMaintCollectOwnerPidsArgs {
                workers: worker.as_ptr(),
                slots: slots.as_ptr(),
                claimed: claimed.as_ptr(),
                nclaimed: 0,
                rel_holds: rel_holds.as_ptr(),
                rel_holds_active: 0,
                next_gen: 1,
                now: 5000,
                owners_out: &mut owners,
                pids_out: pids.as_mut_ptr(),
                pids_cap: 16
            }),
            1
        );
        assert_eq!(pids[0], 9001);
        let dead = [9001i32];
        let mut rout_claims = [CReapClaimOut {
            slot_idx: 0,
            backoff_us: 0,
        }; 4];
        let _ = sift_rs_maint_reap_dead(SiftRsMaintReapDeadArgs {
            workers: worker.as_mut_ptr(),
            active_workers: &mut active_w,
            lease_lapsed_stat: &mut lease_lapsed,
            rel_holds: rel_holds.as_mut_ptr(),
            rel_holds_active: &mut rel_holds_active,
            slots: slots.as_mut_ptr(),
            claimed: claimed.as_ptr(),
            nclaimed: 0,
            naptime_ms: 1000,
            now: 5000,
            dead_pids: dead.as_ptr(),
            ndead: 1,
            owners: &owners,
            reap_claims_out: rout_claims.as_mut_ptr(),
            reap_claims_cap: 4,
        });
        assert_eq!(active_w, 0);
        assert_eq!(
            sift_rs_maint_kind_backoff_us(MaintKind::SlabFlush as u8, 1, 1000),
            2_000_000
        );

        let mut heat = [0u32; 1024];
        let mut decayed = 0u64;
        for _ in 0..128 {
            sift_rs_maint_heat_note(heat.as_mut_ptr(), 42);
        }
        assert!(sift_rs_maint_heat(heat.as_ptr(), 42) >= 1);
        sift_rs_maint_heat_decay_due(heat.as_mut_ptr(), &mut decayed, 1000, 5_000_000);

        // Tail cursor + clean stamp
        let mut tslots = [CMaintTailSlot::default(); 64];
        let mut tnext = 0u32;
        let mut tc = CTailCursor {
            progress: true,
            cycle_hw: 88,
            ..CTailCursor::default()
        };
        let mut tc_out = CTailCursor::default();
        sift_rs_maint_tail_set(tslots.as_mut_ptr(), &mut tnext, 5, 100, &tc);
        sift_rs_maint_tail_get(tslots.as_ptr(), 5, 100, &mut tc_out);
        assert_eq!(tc_out.cycle_hw, 88);
        tc.progress = false;
        sift_rs_maint_tail_set(tslots.as_mut_ptr(), &mut tnext, 5, 100, &tc);

        let st = CMaintCleanStamp {
            db: 5,
            spc: 1663,
            relnum: 777,
            high_water: 12,
            ..CMaintCleanStamp::default()
        };
        let mut st_out = CMaintCleanStamp::default();
        sift_rs_maint_clean_set(ptr::null_mut(), ptr::null_mut(), &st);
        assert!(sift_rs_maint_clean_get(
            ptr::null(),
            5,
            1663,
            777,
            &mut st_out
        ));
        assert_eq!(st_out.high_water, 12);
    }
}

#[test]
fn maint_derived_building_fast_no_starvation() {
    let mut slots = vec![
        CMaintSlot {
            db: 0,
            rel: 0,
            kind: 0,
            tier: 0,
            state: 0,
            rerun: 0,
            score: 0,
            part_id: 0,
            enqueued_at: 0,
            not_before: 0,
            claimed_at: 0,
            pid: 0,
            generation: 0,
            failures: 0,
            crashes: 0,
            phase: 0,
            quanta: 0,
            active_pos: 0,
            last_sqlstate: 0,
            done: 0,
            total: 0,
            bytes_written: 0,
            inherited_failures: 0,
            rel_prev: -1,
            rel_next: -1,
            db_prev: -1,
            db_next: -1,
            evict_pos: 0,
            ready_pos: 0,
            age_pos: 0,
            db_dir_idx: u16::MAX,
            heap_flags: 0,
            last_skip: 0,
            backoff_hits: 0,
            backed_off: false,
        };
        MAINT_SLOTS
    ];
    let mut queued = vec![0u16; MAINT_SLOTS];
    let mut claimed = vec![0u16; MAINT_SLOTS];
    let mut live = vec![CMaintLive::default(); MAX_WORKERS];
    let mut worker = vec![CMaintWorkerSlot::default(); MAX_WORKERS];
    let mut dbstate = vec![CMaintDbState::default(); SIFT_MAINT_DBSTATE];
    let mut db_dir = vec![CMaintDbDir::default(); SIFT_MAINT_DB_DIR_CAP];
    let mut rel_holds = vec![CMaintRelHold::default(); SIFT_MAINT_REL_HOLDS];
    let mut rel_head = vec![-1i32; SIFT_MAINT_REL_BUCKETS];
    let mut db_dir_hash = vec![-1i16; SIFT_MAINT_DB_DIR_HASH];
    let mut db_dir_free = vec![u64::MAX; SIFT_MAINT_DB_DIR_WORDS];
    let mut dbstate_hash = vec![-1i16; SIFT_MAINT_DBSTATE_HASH];
    let mut evict_heap = vec![0u16; MAINT_SLOTS];
    let mut ready_max_hot = vec![0u16; MAINT_SLOTS];
    let mut ready_max_cold = vec![0u16; MAINT_SLOTS];
    let mut ready_age_hot = vec![0u16; MAINT_SLOTS];
    let mut ready_age_cold = vec![0u16; MAINT_SLOTS];
    let mut delay_heap = vec![0u16; MAINT_SLOTS];
    let mut first_due = vec![0i64; MAINT_SLOTS];
    let mut part_key = vec![CMaintPartKey { raw: [0u8; 40] }; MAINT_SLOTS];
    let mut queued_tier = [0u32; 4];
    let mut nevict = 0u32;
    let mut ndelay = 0u32;
    let mut nready_max = [0u32; 2];
    let mut nready_age = [0u32; 2];
    let mut db_dir_overflow = 0u32;
    let mut dbstate_active = 0u32;
    let mut nqueued = 0u32;
    let mut nclaimed = 0u32;
    let nqueued_building_fast = 1u32;
    let mut rel_holds_active = 0u32;

    part_key[0].raw[24] = SIFT_REFRESH_BUILDING_FAST;
    part_key[1].raw[24] = 0;

    let view = CMaintShmemView {
        slot: slots.as_mut_ptr(),
        queued: queued.as_mut_ptr(),
        claimed: claimed.as_mut_ptr(),
        live: live.as_mut_ptr(),
        worker: worker.as_mut_ptr(),
        dbstate: dbstate.as_mut_ptr(),
        db_dir: db_dir.as_mut_ptr(),
        rel_holds: rel_holds.as_mut_ptr(),
        rel_head: rel_head.as_mut_ptr(),
        db_dir_hash: db_dir_hash.as_mut_ptr(),
        db_dir_free: db_dir_free.as_mut_ptr(),
        dbstate_hash: dbstate_hash.as_mut_ptr(),
        evict_heap: evict_heap.as_mut_ptr(),
        ready_max_hot: ready_max_hot.as_mut_ptr(),
        ready_max_cold: ready_max_cold.as_mut_ptr(),
        ready_age_hot: ready_age_hot.as_mut_ptr(),
        ready_age_cold: ready_age_cold.as_mut_ptr(),
        delay_heap: delay_heap.as_mut_ptr(),
        first_due: first_due.as_mut_ptr(),
        part_key: part_key.as_ptr(),
        queued_tier: queued_tier.as_mut_ptr(),
        nevict: &mut nevict,
        ndelay: &mut ndelay,
        nready_max: nready_max.as_mut_ptr(),
        nready_age: nready_age.as_mut_ptr(),
        db_dir_overflow: &mut db_dir_overflow,
        dbstate_active: &mut dbstate_active,
        nqueued: &mut nqueued,
        nclaimed: &mut nclaimed,
        nqueued_building_fast: &nqueued_building_fast,
        rel_holds_active: &mut rel_holds_active,
        naptime_ms: 1000,
        max_workers: 4,
        max_derived_workers: 1,
    };

    // SAFETY: all vectors own the backing storage for the test duration.
    unsafe {
        sift_rs_maint_idx_init(&view);

        // Slot 0: idx_a, building-fast with quanta = 1 (already served once), newer.
        slots[0].db = 5;
        slots[0].rel = 101;
        slots[0].kind = MaintKind::DerivedRefresh as u8;
        slots[0].tier = PacerTier::P2 as u8;
        slots[0].state = SlotState::Queued as u8;
        slots[0].quanta = 1;
        slots[0].enqueued_at = 2000;

        // Slot 1: idx_b, normal derived refresh with quanta = 0, older.
        slots[1].db = 5;
        slots[1].rel = 102;
        slots[1].kind = MaintKind::DerivedRefresh as u8;
        slots[1].tier = PacerTier::P2 as u8;
        slots[1].state = SlotState::Queued as u8;
        slots[1].quanta = 0;
        slots[1].enqueued_at = 1000;

        queued[0] = 0;
        queued[1] = 1;
        *view.nqueued = 2;
        *view.queued_tier.add(PacerTier::P2 as usize) = 2;
        sift_rs_maint_idx_insert(&view, 0, -1);
        sift_rs_maint_idx_insert(&view, 1, -1);

        // PICK_BEST (0): slot 0 already had a quantum, so older slot 1 must not starve.
        assert_eq!(
            sift_rs_maint_pick(&view, 5, true, false, 3000, 0, ptr::null()),
            1
        );
        // Also verify heap-backed bucket_oldest path (db == 0).
        assert_eq!(
            sift_rs_maint_pick(&view, 0, true, false, 3000, 0, ptr::null()),
            1
        );

        // When slot 0 has quanta == 0, it retains initial-admission priority.
        slots[0].quanta = 0;
        assert_eq!(
            sift_rs_maint_pick(&view, 5, true, false, 3000, 0, ptr::null()),
            0
        );
        assert_eq!(
            sift_rs_maint_pick(&view, 0, true, false, 3000, 0, ptr::null()),
            0
        );
    }
}
