use sift_host::SiftError;
use sift_table_f1::vac_engine::{
    F1CopyCounter, F1DelLookup, F1TombView, F1VacBatch, F1VacOracle, SIFT_TBL_DEL_UPDATED,
    TombKeepAction,
};

const TOMB_UPDATE: u16 = 2;
const TOMB_HOT: u16 = 1;
const OLDEST: u32 = 100;

/// A HOT chain 1 -> 2 -> 3 of committed updates, whose lookups fail from `broken` on.
struct Chain {
    broken: u64,
}

impl Chain {
    fn check(&self, key: u64) -> Result<(), SiftError> {
        if key >= self.broken {
            Err(SiftError::corrupt_other_data("unreadable tombstones"))
        } else {
            Ok(())
        }
    }
}

impl F1VacOracle for Chain {
    fn xid_did_commit(&mut self, _xid: u32) -> bool {
        true
    }
    fn xid_aborted(&mut self, _xid: u32) -> bool {
        false
    }
    fn xid_in_progress(&mut self, _xid: u32) -> bool {
        false
    }
    fn xid_is_current(&mut self, _xid: u32) -> bool {
        false
    }
    fn del_state(&mut self, key: u64) -> Result<F1DelLookup, SiftError> {
        self.check(key)?;
        let updated = F1DelLookup {
            state: SIFT_TBL_DEL_UPDATED,
            xid: 50,
            hot: true,
            succ: key + 1,
        };
        Ok(if key < 3 {
            updated
        } else {
            F1DelLookup::default()
        })
    }
    fn hot_member(&mut self, key: u64) -> Result<bool, SiftError> {
        self.check(key)?;
        Ok(key > 1)
    }
}

fn root_entry() -> F1TombView {
    F1TombView {
        key: 1,
        xid: 50,
        cid: 0,
        succ: 2,
        kind: TOMB_UPDATE,
        flags: TOMB_HOT,
    }
}

#[test]
fn hot_chain_keeps_its_root_pointing_at_the_live_row() {
    let (mut batch, mut chain) = (F1VacBatch::new(OLDEST, 1 << 20), Chain { broken: u64::MAX });
    batch.note_passed_entry(&mut chain, &root_entry()).unwrap();
    assert_eq!(batch.passed, [2]);
    let kept = batch.eval_tomb_keep(&mut chain, &root_entry()).unwrap();
    assert_eq!(kept, TombKeepAction::KeepRewrite { new_succ: 3 });
    batch
        .eval_group_dead_entry(&mut chain, &root_entry(), &[])
        .unwrap();
    assert_eq!((batch.dead_tids, batch.redirects), (vec![1], vec![1]));
}

#[test]
fn unreadable_tombstones_stop_the_vacuum_instead_of_deciding_a_row() {
    for broken in [1, 2, 3] {
        let (mut batch, mut chain) = (F1VacBatch::new(OLDEST, 1 << 20), Chain { broken });
        assert!(
            batch.note_passed_entry(&mut chain, &root_entry()).is_err(),
            "passed {broken}"
        );
        assert!(
            batch.eval_tomb_keep(&mut chain, &root_entry()).is_err(),
            "keep {broken}"
        );
        assert!(
            batch.eval_wbuf_record(&mut chain, 0, 1, 0, 50).is_err(),
            "record {broken}"
        );
        let mut counter = F1CopyCounter::new(OLDEST);
        assert!(
            counter.classify(&mut chain, broken, 0, 50).is_err(),
            "copy {broken}"
        );
    }
}
