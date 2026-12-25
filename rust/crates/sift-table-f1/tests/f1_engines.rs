//! Integration tests for `sift-table-f1` safe Rust engines:
//! `vac_engine`, `gcache_engine`, `promote_gscan_engine`, `scan_engine`,
//! and `core_gscan_engine`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_table_f1::core_gscan_engine::{
    ChainEndAction, F1LoadRegistry, F1XidFinalMemo, LOCK_WAIT_ERROR, SIFT_COL_FORMAT_VERS,
    SIFT_SEG_VERS, SIFT_TBL_DEL_DELETED, SIFT_TBL_DEL_INPROGRESS, SIFT_TBL_DEL_NONE,
    SIFT_TBL_DEL_UPDATED, TM_DELETED, TombClaimAction, apply_freeze_groups, build_gscan_src_map,
    eval_chain_end_step, eval_tomb_claim, gscan_win_bounds, load_row_tid, reader_pick_min_sb_part,
};
use sift_table_f1::gcache_engine::{
    F1BulkPlan, F1FateMemo, F1GroupCache, F1VerGroup, PromoteCheckOutcome, SIFT_TBL_REC_DEAD,
    SIFT_TBL_REC_SPEC, format_key_order_first_col, promote_fate,
};
use sift_table_f1::mvcc::VerSum;
use sift_table_f1::promote_gscan_engine::{
    F1DirSegMeta, F1GScanNav, F1GScanNavHost, SIFT_TBL_SEG_WBUF, plan_bulk_copy_segments,
    plan_verify_segments,
};
use sift_table_f1::scan_engine::{
    F1IndexDelItem, key_from_tid, key_to_tid, offmask_andnot_count, offmask_popcount, offmask_set,
    offmask_test, run_get_latest_tid, run_index_delete_tuples,
};
use sift_table_f1::vac_engine::{
    F1DelLookup, F1MaintRuntime, F1VacBatch, F1VacOracle, F1ValidateTidSet, SIFT_TBL_DEL_SELF,
};

struct MockOracle {
    committed: u32,
    in_prog: u32,
}

impl F1VacOracle for MockOracle {
    fn xid_did_commit(&mut self, xid: u32) -> bool {
        xid == self.committed
    }
    fn xid_aborted(&mut self, _xid: u32) -> bool {
        false
    }
    fn xid_in_progress(&mut self, xid: u32) -> bool {
        xid == self.in_prog
    }
    fn xid_is_current(&mut self, _xid: u32) -> bool {
        false
    }
    fn del_state(&mut self, _key: u64) -> F1DelLookup {
        F1DelLookup {
            state: SIFT_TBL_DEL_NONE,
            xid: 0,
            succ: 0,
            hot: false,
        }
    }
    fn hot_member(&mut self, _key: u64) -> bool {
        false
    }
}

#[test]
fn f1_vac_batch_maint_and_validate_set() {
    let mut vb = F1VacBatch::new(100, 1 << 20);
    let mut oracle = MockOracle {
        committed: 50,
        in_prog: 120,
    };
    let (all_dead, tail) = vb.chain_dead(&mut oracle, key_from_tid(1, 1), None);
    assert!(!all_dead);
    assert_eq!(tail, key_from_tid(1, 1));

    vb.push_dead_runs(&[(key_from_tid(1, 1), key_from_tid(1, 3))], 0, 0);
    assert!(vb.has_pending());
    let (has, lo, hi) = vb.prepare_drain();
    assert!(has);
    assert_eq!((lo, hi), (0, 0));
    assert!(vb.dead_has(key_from_tid(1, 2)));
    assert!(vb.index_dead_has(key_from_tid(1, 2)));
    vb.finish_drain(3);
    assert!(!vb.has_pending());

    let _rt = F1MaintRuntime::default();

    let mut tids = F1ValidateTidSet::new(16);
    assert!(tids.push(key_from_tid(2, 5)));
    assert!(tids.contains(key_from_tid(2, 5)));
    assert!(!tids.contains(key_from_tid(2, 6)));
    let _ = SIFT_TBL_DEL_SELF;
}

#[test]
fn f1_gcache_promote_and_bulk_plan() {
    let mut gc = F1GroupCache::default();
    gc.insert_ver_group(F1VerGroup {
        gen_id: 10,
        sbs: vec![0, 1],
        sums: vec![
            VerSum {
                any: false,
                frozen_rows: false,
                xmin_lo: 0,
                xmin_hi: 0,
                cmin_hi: 0,
            },
            VerSum {
                any: true,
                frozen_rows: false,
                xmin_lo: 5,
                xmin_hi: 9,
                cmin_hi: 1,
            },
        ],
    });
    assert_eq!(gc.ver_group(10).map(|v| v.sbs.len()), Some(2));
    gc.retain_ver_groups(&[10]);
    assert!(gc.ver_group(10).is_some());
    gc.retain_ver_groups(&[]);
    assert!(gc.ver_group(10).is_none());

    let mut memo = F1FateMemo::default();
    assert_eq!(promote_fate(SIFT_TBL_REC_DEAD, 5, 10, true, false), 1);
    assert_eq!(promote_fate(SIFT_TBL_REC_SPEC, 5, 10, false, false), 0);
    let f = memo.eval(0, 5, 10, false, |_| false);
    assert_eq!(f, 0);
    assert_eq!(
        memo.check_pass1(0, 5, 10, false, false, |_| false),
        PromoteCheckOutcome::Ok
    );
    assert_eq!(
        memo.check_pass1(0, 15, 10, false, true, |_| false),
        PromoteCheckOutcome::MarkUnfrozen
    );

    let mut bp = F1BulkPlan::new(0);
    let (vb, off, sb, flush_prev) = bp.next_row();
    assert_eq!((vb, off, sb, flush_prev), (0, 1, 0, false));
    assert_eq!(format_key_order_first_col("a, b"), "a");
}

#[test]
fn f1_promote_gscan_nav_and_plans() {
    let segs = vec![
        F1DirSegMeta {
            index: 0,
            gen_id: 1,
            kind: SIFT_SEG_IMMUTABLE,
            flags: 0,
            sb_lo: 0,
            sb_hi: 0,
            format: 6,
        },
        F1DirSegMeta {
            index: 1,
            gen_id: 2,
            kind: 2,
            flags: SIFT_TBL_SEG_WBUF,
            sb_lo: 1,
            sb_hi: 1,
            format: 6,
        },
    ];
    assert_eq!(plan_bulk_copy_segments(&segs), vec![0]);
    assert_eq!(plan_verify_segments(&segs), vec![(0, 1)]);

    struct MockNav {
        sbs: Vec<u32>,
        idx: usize,
        read_idx: Vec<u32>,
    }
    impl F1GScanNavHost for MockNav {
        type Err = ();
        fn col_begin(&mut self, _src: i32, _sb_lo: u32, _sb_hi: u32) -> Result<(), ()> {
            self.idx = 0;
            Ok(())
        }
        fn col_next(&mut self, _src: i32) -> Result<Option<u32>, ()> {
            if self.idx >= self.sbs.len() {
                return Ok(None);
            }
            let sb = self.sbs[self.idx];
            self.idx += 1;
            Ok(Some(sb))
        }
        fn unit_start(&mut self, _src: i32) -> Result<u32, ()> {
            Ok(2)
        }
        fn unit_gone_err(&mut self, _ordinal: u32, _sb: u32) {}
        fn read_rowver(&mut self, idx: u32) -> Result<(), ()> {
            self.read_idx.push(idx);
            Ok(())
        }
    }
    let mut nav = F1GScanNav::new(1);
    nav.set_range(0, 10);
    let mut host = MockNav {
        sbs: vec![0],
        idx: 0,
        read_idx: Vec::new(),
    };
    assert!(nav.step_next(&mut host).unwrap());
    assert_eq!(nav.last_row_idx(), 0);
    assert!(nav.step_next(&mut host).unwrap());
    assert_eq!(nav.last_row_idx(), 1);
    assert!(!nav.step_next(&mut host).unwrap());
    assert_eq!(host.read_idx, vec![0, 1]);
}

#[test]
fn f1_scan_and_core_gscan_engines() {
    assert_eq!(key_to_tid(key_from_tid(42, 7)), (42, 7));
    let mut m = [0u64; SIFT_OFFMASK_WORDS];
    offmask_set(&mut m, 5);
    offmask_set(&mut m, 70);
    assert!(offmask_test(&m, 5));
    assert_eq!(offmask_popcount(&m), 2);
    let mut sub = [0u64; SIFT_OFFMASK_WORDS];
    offmask_set(&mut sub, 5);
    assert_eq!(offmask_andnot_count(&mut m, &sub), 1);

    let mut items = vec![
        F1IndexDelItem {
            key: key_from_tid(1, 1),
            id: 0,
            freespace: 16,
            knowndeletable: false,
        },
        F1IndexDelItem {
            key: key_from_tid(1, 2),
            id: 1,
            freespace: 16,
            knowndeletable: false,
        },
    ];
    let (final_n, horizon) = run_index_delete_tuples::<()>(false, 0, &mut items, |k, _| {
        Ok((k == key_from_tid(1, 1), 42))
    })
    .unwrap();
    assert_eq!((final_n, horizon), (1, 42));

    let latest = run_get_latest_tid::<()>(key_from_tid(3, 1), |k| {
        if k == key_from_tid(3, 1) {
            Ok(Some(key_from_tid(3, 2)))
        } else {
            Ok(None)
        }
    })
    .unwrap();
    assert_eq!(latest, key_from_tid(3, 2));

    assert_eq!(
        eval_tomb_claim(SIFT_TBL_DEL_NONE, 0, 0, 0, 0, 0, true, 0, false),
        TombClaimAction::Acquired
    );
    assert_eq!(
        eval_tomb_claim(SIFT_TBL_DEL_DELETED, 10, 0, 0, 0, 0, true, 0, false),
        TombClaimAction::ReturnTm(TM_DELETED)
    );
    assert_eq!(
        eval_tomb_claim(SIFT_TBL_DEL_UPDATED, 10, 0, 99, 0, 0, true, 0, false),
        TombClaimAction::Updated { succ: 99 }
    );
    assert_eq!(
        eval_tomb_claim(
            SIFT_TBL_DEL_INPROGRESS,
            10,
            0,
            0,
            0,
            0,
            true,
            LOCK_WAIT_ERROR,
            true
        ),
        TombClaimAction::LockNotAvailable
    );
    assert_eq!(
        eval_chain_end_step(SIFT_TBL_DEL_NONE, false, 0, 0, 0),
        ChainEndAction::Done { xmax: 0, cmax: 0 }
    );
    assert_eq!(gscan_win_bounds(10, 64, 50), (0, 50));
    assert_eq!(
        reader_pick_min_sb_part(&[false, true, true], &[1, 9, 4]),
        Some(2)
    );
    assert_eq!(
        build_gscan_src_map(2, &[1, 2, 0], &[false, false, false]),
        (vec![-1, 0, 1], 2)
    );

    let mut xmemo = F1XidFinalMemo {
        oldest: 100,
        ..F1XidFinalMemo::default()
    };
    assert!(xmemo.eval(50, |a, b| a < b, |_| true));
    let mut flags = [SIFT_SEG_VERS, SIFT_SEG_VERS];
    let mut reserved = [50u32, 60];
    apply_freeze_groups(
        &[10],
        &[10, 20],
        &[SIFT_COL_FORMAT_VERS, SIFT_COL_FORMAT_VERS],
        &mut flags,
        &mut reserved,
    );
    assert_eq!(flags[0], 0);
    assert_eq!(flags[1], SIFT_SEG_VERS);

    let mut reg = F1LoadRegistry::default();
    reg.insert(100, 0x1234, 5);
    assert_eq!(reg.find(100), Some(0x1234));
    assert_eq!(reg.snapshot_subxact(5), vec![0x1234]);
    reg.remove(100);
    assert_eq!(reg.find(100), None);
    assert_eq!(load_row_tid(256, 1, 291), (513, 1));
}
