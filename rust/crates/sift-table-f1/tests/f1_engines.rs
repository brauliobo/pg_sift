//! Integration tests for `sift-table-f1` safe Rust engines:
//! `vac_engine`, `gcache_engine`, `promote_gscan_engine`, `scan_engine`,
//! and `core_gscan_engine`.

use sift_abi::engine::CSiftSegEntry;
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_table_f1::promote_gscan_engine::{F1GScanNav, F1GScanNavHost, plan_bulk_copy_segments};
use sift_table_f1::relcache::PageVersions;

#[test]
fn f1_promote_gscan_nav_and_plans() {
    let seg = |generation, kind, sb_lo| CSiftSegEntry { generation, kind, sb_lo, ..CSiftSegEntry::default() };
    let segs = [seg(1, SIFT_SEG_IMMUTABLE, 4), seg(2, 2, 1), seg(3, SIFT_SEG_IMMUTABLE, 0)];
    let order: Vec<u64> = plan_bulk_copy_segments(&segs).iter().map(|s| s.generation).collect();
    assert_eq!(order, [3, 1]);

    struct MockNav {
        sbs: Vec<u32>,
        idx: usize,
        read_idx: Vec<u32>,
    }
    impl F1GScanNavHost for MockNav {
        type Err = ();
        type Row = u32;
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
        fn read_row(&mut self, idx: u32) -> Result<u32, ()> {
            self.read_idx.push(idx);
            Ok(idx)
        }
    }
    let mut nav = F1GScanNav::new(1);
    nav.set_range(0, 10);
    let mut host = MockNav { sbs: vec![0], idx: 0, read_idx: Vec::new() };
    assert_eq!(nav.step_next(&mut host), Ok(Some(0)));
    assert_eq!(nav.last_row_idx(), 0);
    assert_eq!(nav.step_next(&mut host), Ok(Some(1)));
    assert_eq!(nav.last_row_idx(), 1);
    assert_eq!(nav.step_next(&mut host), Ok(None));
    assert_eq!(host.read_idx, vec![0, 1]);
}

#[test]
fn page_versions_name_the_insert_of_each_row() {
    let (xmin, cmin) = ([100, 200, 300], [1, 2, 3]);
    let mut offmask = [0u64; 8];
    offmask[0] = 1 | (1 << 4) | (1 << 10);
    let versions = PageVersions { xmin: &xmin, cmin: &cmin, first: 0, offmask };
    assert_eq!([1, 2, 5, 11, 12].map(|off| versions.of(off)), [(100, 1), (0, 0), (200, 2), (300, 3), (0, 0)]);
    assert_eq!(PageVersions::default().of(1), (0, 0));
}

#[test]
fn loads_leave_the_registry_once_and_only_for_their_subtransaction() {
    use sift_table_f1::core_gscan_engine::F1LoadRegistry;
    let mut loads = F1LoadRegistry::default();
    loads.insert(11, String::from("first"), 1);
    loads.insert(22, String::from("second"), 2);
    assert_eq!(loads.relids(Some(2)), [22]);
    assert_eq!(loads.take(22).as_deref(), Some("second"));
    assert!(loads.take(22).is_none());
    assert_eq!(loads.relids(None), [11]);
    assert_eq!(loads.find(11).map(String::as_str), Some("first"));
}

#[test]
fn retired_fetch_entries_are_swept_only_when_the_predicate_allows_it() {
    use sift_table_f1::gcache_engine::F1GroupCache;
    use std::rc::Rc;

    let mut cache = F1GroupCache::<(), Rc<String>>::default();
    cache.fetch_install_slot(0, Rc::new(String::from("row")), 42, 1, 2);
    let slot = cache.fetch_find_sb(42).unwrap();
    let retired = cache.fetch_take_slot(0).unwrap();
    cache.push_dropped_scan(retired);
    assert!(cache.fetch_find_sb(42).is_none());
    assert!(cache.sweep_dropped_scans(|scan| Rc::strong_count(scan) == 1).is_empty());
    assert_eq!(*slot, "row");
    drop(slot);
    assert_eq!(cache.sweep_dropped_scans(|scan| Rc::strong_count(scan) == 1).len(), 1);
}

#[test]
fn freeze_checks_commit_once_per_run_of_old_transactions() {
    use sift_table_f1::core_gscan_engine::F1XidFinalMemo;

    let mut memo = F1XidFinalMemo { oldest: 10, ..Default::default() };
    let mut lookups = Vec::new();
    for (xid, expected) in [(8, true), (8, true), (9, false), (9, false), (10, false), (11, false), (8, true)] {
        let result = memo.eval(
            xid,
            |a, b| a < b,
            |id| {
                lookups.push(id);
                Ok(id == 8)
            },
        );
        assert_eq!(result.unwrap(), expected);
    }
    assert_eq!(lookups, [8, 9, 8]);
}
