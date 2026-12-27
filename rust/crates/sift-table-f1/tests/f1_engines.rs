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
    SIFT_TBL_REC_SPEC, promote_fate,
};
use sift_table_f1::mvcc::VerSum;
use sift_table_f1::promote_gscan_engine::{
    F1DirSegMeta, F1GScanNav, F1GScanNavHost, SIFT_TBL_SEG_WBUF, plan_bulk_copy_segments,
    plan_verify_segments,
};
use sift_table_f1::scan_engine::{
    F1IndexDelItem, key_from_tid, offmask_set, offmask_test, run_get_latest_tid,
    run_index_delete_tuples,
};
use sift_table_f1::vac_engine::{
    F1DelLookup, F1MaintRuntime, F1VacBatch, F1VacOracle, F1ValidateTidSet,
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
