use sift_abi::format::MAX_DIRECTORY_SEGMENTS;
use sift_abi::pg::{DATEOID, FLOAT8OID, INT4OID, INT8OID, TEXTOID};
use sift_f1_col::build_choose::{
    COLB_BTREE, COLB_HEAP, COLB_OLD, PickSim, choose_source, clamp_us, heap_floor_us, key_type_ordered, old_us,
    price_files,
};
use sift_f1_col::key_ranges::{cut_ranges, isolate_ranges, range_of_key};
use sift_f1_col::maint_pick::{SettledCut, SettledState};
use sift_f1_col::scan_cost::{combine_scan_cost, range_meets_i64};
use sift_f1_col::unnest::{apply_need, need_met};

#[test]
fn unnest_need_met_and_apply_need() {
    assert!(need_met(0, true, false, false));
    assert!(need_met(1, true, true, false));
    assert!(!need_met(1, false, false, true));
    assert!(need_met(2, true, false, true));
    assert!(!need_met(2, true, false, false));
    assert!(need_met(2, false, false, false));

    let held = [0b1111u64];
    let yes = [0b0101u64];
    let known = [0b0011u64];

    let mut mask = [0b11111u64];
    apply_need(1, false, 1, &held, &yes, &known, &mut mask);
    assert_eq!(mask[0], 0b10101u64);

    let mut mask_neg = [0b11111u64];
    apply_need(2, true, 1, &held, &yes, &known, &mut mask_neg);
    assert_eq!(mask_neg[0], 0b10010u64);
}

#[test]
fn pick_sim_and_source_selection() {
    let mut sim = PickSim::new(4);
    for blk in [10, 10, 11, 12, 100, 10, 200, 300, 400, 10] {
        sim.entry(blk);
    }
    assert_eq!(sim.entries(), 10);
    assert!(sim.mem_bytes() > 0);
    let summary = sim.finish(2, 2.0, 1.0, 10.0);
    assert_eq!(summary.entries, 10);
    assert_eq!(summary.blocks, 9);
    assert!(summary.reads > 0.0);
    assert!(summary.btree_us > 0.0);

    let (spool_mb, spool_us, break_even) = price_files(1024, 64.0, 10.0, 5.0, 20.0, 1.0, 1.5);
    assert!(spool_mb > 0.0 && spool_us > 0.0 && break_even <= 1e6);
    assert_eq!(clamp_us(0.01), 0.5);
    assert_eq!(clamp_us(99_999.0), 20_000.0);
    assert!(key_type_ordered(INT4OID));
    assert!(key_type_ordered(INT8OID));
    assert!(key_type_ordered(DATEOID));
    assert!(key_type_ordered(FLOAT8OID));
    assert!(!key_type_ordered(TEXTOID));
    assert_eq!(choose_source(true, 10.0, true, 20.0, 30.0, false, false, false, 0), COLB_OLD);
    assert_eq!(choose_source(false, 10.0, true, 20.0, 30.0, false, false, false, 0), COLB_BTREE);
    assert_eq!(choose_source(false, 10.0, true, 50.0, 30.0, false, false, false, 0), COLB_HEAP);
    assert_eq!(choose_source(false, 10.0, true, 50.0, 30.0, true, false, false, 0), COLB_BTREE);
    assert!(old_us(10, 1.0, 100) < heap_floor_us(10, 1.0, 100));
}

#[test]
fn key_ranges_cut_and_isolate() {
    let sample: Vec<i64> = (1..=100).collect();
    let bounds = cut_ranges(4, &sample);
    assert_eq!(bounds, vec![25, 50, 75]);
    assert_eq!(range_of_key(&bounds, 1), 0);
    assert_eq!(range_of_key(&bounds, 25), 0);
    assert_eq!(range_of_key(&bounds, 26), 1);
    assert_eq!(range_of_key(&bounds, 100), 3);

    // Duplicate-heavy sample isolates key 42 into a singleton range.
    let mut ksample = vec![1, 2, 3, 4, 5];
    ksample.extend(std::iter::repeat_n(42, 20));
    ksample.extend([100, 101, 102, 103, 104]);
    let iso = isolate_ranges(4, 30_000, &ksample, ksample.len() as u32, 10_000, 2);
    assert_eq!(iso.nsingle, 1);
    assert!(iso.bounds.contains(&42));
    let pos = iso.bounds.iter().position(|&b| b == 42).unwrap();
    assert!(iso.single[pos]);
}

#[test]
fn scan_cost_and_range_meets() {
    let (startup, total) = combine_scan_cost(
        10.0, 0.5, 0, 0.0, 0.0, 100.0, 1000.0, 50.0, 1.0, 1.0, 1.0, 0.01, 1.0, 1.0, 0.01, 0.005, true, false, 2, 0, 0.0,
    );
    assert!(startup > 0.0);
    assert!(total >= startup);

    assert!(range_meets_i64(10, 20, None, 15, 25));
    assert!(!range_meets_i64(10, 20, None, 21, 30));
    assert!(!range_meets_i64(10, 20, None, 30, 10));
    let set = [5, 12, 18, 30];
    assert!(range_meets_i64(0, 100, Some(&set), 11, 15));
    assert!(!range_meets_i64(0, 100, Some(&set), 13, 17));
    assert!(!range_meets_i64(0, 100, Some(&[]), 0, 100));
}

#[test]
fn settled_ring_holds_two_full_directories() {
    let (index, cut, kept) = (7, SettledCut::default(), 2 * MAX_DIRECTORY_SEGMENTS as u64);
    let mut settled = SettledState::new();
    settled.settle(index, cut, 0..kept);
    assert!(settled.is_settled(index, cut, 0..kept));
    settled.settle(index, cut, kept..=kept);
    assert!(!settled.is_settled(index, cut, 0..1));
    assert!(settled.is_settled(index, cut, 1..=kept));
}
