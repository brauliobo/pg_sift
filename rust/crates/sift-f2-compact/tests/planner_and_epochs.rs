#![forbid(unsafe_code)]

//! Behavioral and edge-case tests for the LSM compaction planner, N-epoch
//! `time_slice` mapping, ClickHouse-style tiered selector, Fenwick-tree stray
//! host matching, `DictMerge`, and `CorrRowBuf` / `TRMC` wire codec.

use sift_f2_compact::epoch::{
    CompactCut, EpochKind, EpochRows, EpochTable, PartTimes, SIFT_EPOCH_NEG_INF, SIFT_EPOCH_NULL, SIFT_EPOCH_POS_INF,
    bounds_hold, epoch_of, epoch_of_granule, epoch_of_part, parse_epoch_spec, part_aged, part_flag, split_rows,
};
use sift_f2_compact::{HybClassItem, hyb_class_close};
use sift_f2_manifest::{
    SIFT_CDLA_DIRTY_TIME0, SIFT_CDLA_DIRTY_TIME1, SIFT_PART_FLAG_HAS_TIME0, SIFT_PART_FLAG_HAS_TIME1,
    SIFT_PART_FLAG_TIME_HOT, SiftPartDesc,
};
use sift_f2_wire::tags::SIFT_PART_FLAG_TIME_COLD;

const DAY: i64 = 86_400_000_000;

fn make_key(v: u64) -> [u8; 40] {
    let mut b = [0u8; 40];
    b[0] = 1;
    b[1..9].copy_from_slice(&v.to_be_bytes());
    b
}

#[test]
fn hybrid_class_closure_handles_overlap_mix_and_small_neighbours() {
    let mut items = vec![
        // Part 0: g0 [10..20] clean, g1 [30..40] clean, g2 [50..60] small neighbour of g3
        HybClassItem { part_idx: 0, granule: 0, lo: make_key(10), hi: make_key(20), ..HybClassItem::default() },
        HybClassItem { part_idx: 0, granule: 1, lo: make_key(30), hi: make_key(40), ..HybClassItem::default() },
        HybClassItem {
            part_idx: 0,
            granule: 2,
            small: true,
            lo: make_key(50),
            hi: make_key(60),
            ..HybClassItem::default()
        },
        HybClassItem {
            part_idx: 0,
            granule: 3,
            rewrite: true,
            lo: make_key(70),
            hi: make_key(80),
            ..HybClassItem::default()
        },
        // Part 1: overlaps Part 0 g1 [35..45] -> triggers cross-part mix rewrite!
        HybClassItem { part_idx: 1, granule: 0, lo: make_key(35), hi: make_key(45), ..HybClassItem::default() },
    ];
    hyb_class_close(&mut items, 9);
    assert!(!items[0].rewrite, "disjoint g0 must stay pass-through");
    assert!(items[1].rewrite, "g1 overlapped by part 1 must rewrite");
    assert!(items[4].rewrite, "part 1 overlapping g1 must rewrite");
    assert!(items[2].rewrite, "small neighbour g2 of rewritten g3 must rewrite");
    assert!(items[3].rewrite, "explicitly dirty g3 must rewrite");
}

#[test]
fn epoch_table_keeps_one_value_for_each_epoch_in_order_of_appearance() {
    let mut table = EpochTable::<u32>::default();
    assert!(table.is_empty());
    for epoch in (0..100).chain(0..100).chain([i64::MIN, 99, i64::MIN]) {
        *table.ensure(epoch) += 1;
    }
    assert_eq!(table.len(), 101);
    let seen: Vec<(i64, u32)> = table.iter_mut().map(|(e, n)| (e, *n)).collect();
    assert_eq!(seen[..2], [(0, 2), (1, 2)]);
    assert_eq!(seen[99..], [(99, 3), (i64::MIN, 2)]);
    assert_eq!(table.values().sum::<u32>(), 203);
}

fn by(epoch_kind: EpochKind, time_unit: i64) -> CompactCut {
    CompactCut { epoch_kind, time_unit, ..CompactCut::none() }
}

/// Months of a date column, cold before 2026-04-05, which is day 9591.
fn tiered() -> CompactCut {
    CompactCut { at: 9591, tier: true, ..by(EpochKind::Month, DAY) }
}

fn part(slot: usize, flags: u32, min: i64, max: i64) -> SiftPartDesc {
    let has = if slot == 0 { SIFT_PART_FLAG_HAS_TIME0 } else { SIFT_PART_FLAG_HAS_TIME1 };
    let mut d = SiftPartDesc { flags: (has | flags) as u16, ..SiftPartDesc::default() };
    (d.time_min[slot], d.time_max[slot]) = (min, max);
    d
}

#[test]
fn time_slices_are_parsed() {
    for (spec, want) in [
        ("", (EpochKind::None, 1)),
        ("off", (EpochKind::None, 1)),
        ("  OFF ", (EpochKind::None, 1)),
        ("day", (EpochKind::Day, 1)),
        ("3 days", (EpochKind::Day, 3)),
        ("2 weeks", (EpochKind::Week, 2)),
        ("month", (EpochKind::Month, 1)),
        ("6 MONTHS", (EpochKind::Month, 6)),
        ("quarter", (EpochKind::Quarter, 1)),
        ("2 quarters", (EpochKind::Quarter, 2)),
        ("year", (EpochKind::Year, 1)),
        ("10 years", (EpochKind::Year, 10)),
    ] {
        assert_eq!(parse_epoch_spec(spec).unwrap(), want, "{spec:?}");
    }
    for spec in ["0 days", "10001 days", "1month", "century"] {
        assert!(parse_epoch_spec(spec).is_err(), "{spec:?}");
    }
}

#[test]
fn days_and_timestamps_fall_into_calendar_epochs() {
    let (month, ts_month) = (by(EpochKind::Month, DAY), by(EpochKind::Month, 1));
    assert_eq!([-1, 0, 30, 31].map(|d| epoch_of(&month, d)), [-1, 0, 0, 1]);
    // 2024-02-29 is day 8825.
    assert_eq!(epoch_of(&ts_month, 8825 * DAY + DAY - 1), epoch_of(&month, 8825));
    assert_eq!(epoch_of(&ts_month, 8826 * DAY), epoch_of(&month, 8825) + 1);
    assert_eq!([-1, 0, 91].map(|d| epoch_of(&by(EpochKind::Quarter, DAY), d)), [-1, 0, 1]);
    assert_eq!([-1, 0, 366].map(|d| epoch_of(&by(EpochKind::Year, DAY), d)), [-1, 0, 1]);
    // 2000-01-03 is a Monday.
    let week = [0, 1, 2].map(|d| epoch_of(&by(EpochKind::Week, DAY), d));
    assert_eq!((week[1], week[2]), (week[0], week[0] + 1));
    assert_eq!(epoch_of(&month, i64::from(i32::MIN)), SIFT_EPOCH_NEG_INF);
    assert_eq!(epoch_of(&month, i64::from(i32::MAX)), SIFT_EPOCH_POS_INF);
    assert_eq!(epoch_of(&ts_month, i64::MIN), SIFT_EPOCH_NEG_INF);
    assert_eq!(epoch_of(&ts_month, i64::MAX), SIFT_EPOCH_POS_INF);
}

#[test]
fn a_part_ages_once_its_whole_epoch_is_cold() {
    let cut = tiered();
    let flat = CompactCut { epoch_kind: EpochKind::None, ..cut };
    let untiered = by(EpochKind::Month, DAY);
    let (hot, cold) = (SIFT_PART_FLAG_TIME_HOT as u16, SIFT_PART_FLAG_TIME_COLD as u16);
    let of = |d: &SiftPartDesc, cut: &CompactCut| epoch_of_part(PartTimes::from(d), cut, true);
    let april = epoch_of(&cut, 9591);

    // The month of the cut stays hot, also for its days before the cut.
    let this_month = part(0, SIFT_PART_FLAG_TIME_HOT, 9587, 9589);
    assert_eq!(of(&this_month, &cut), Some(april));
    assert!(!part_aged(&this_month, &cut, true));
    assert_eq!((part_flag(&cut, april), part_flag(&untiered, april)), (hot, 0));

    let last_month = part(0, SIFT_PART_FLAG_TIME_HOT, 9560, 9586);
    assert_eq!(of(&last_month, &cut), Some(april - 1));
    assert!(part_aged(&last_month, &cut, true) && !part_aged(&last_month, &cut, false));
    assert_eq!(part_flag(&cut, april - 1), cold);
    assert!(part_aged(&part(0, SIFT_PART_FLAG_TIME_HOT, 9560, 9590), &flat, true));

    assert_eq!(of(&part(0, 0, 9560, 9588), &cut), None);
    assert_eq!(epoch_of_part(&this_month, &cut, false), None);

    // Rows without a time are of the cold NULL epoch. Without epochs they stay hot, or they would be rewritten forever.
    let no_time = part(0, SIFT_PART_FLAG_TIME_HOT, i64::MAX, i64::MIN);
    assert_eq!(of(&no_time, &cut), Some(SIFT_EPOCH_NULL));
    assert!(part_aged(&no_time, &cut, true) && !part_aged(&no_time, &flat, true));
    assert_eq!(part_flag(&cut, SIFT_EPOCH_NULL), cold);
    assert_eq!(of(&no_time, &flat).map(|epoch| part_flag(&flat, epoch)), Some(hot));
}

#[test]
fn a_cut_reads_the_bounds_of_its_own_time_column() {
    let (first, second) = (tiered(), CompactCut { slot: 1, ..tiered() });
    let old = part(1, SIFT_PART_FLAG_TIME_HOT, 9560, 9586);
    assert!(part_aged(&old, &second, true) && !part_aged(&old, &first, true));
    let holds = |cut| [SIFT_CDLA_DIRTY_TIME0, SIFT_CDLA_DIRTY_TIME1].map(|dirty| bounds_hold(cut, dirty));
    assert_eq!(holds(Some(&first)), [false, true]);
    assert_eq!(holds(Some(&second)), [true, false]);
    assert_eq!(holds(None), [true, true]);
}

#[test]
fn a_granule_has_an_epoch_when_all_its_rows_share_it() {
    let cut = tiered();
    let flat = CompactCut { epoch_kind: EpochKind::None, ..cut };
    let april = epoch_of(&cut, 9587);
    for (cut, bounds, nnull, want) in [
        (&cut, Some((9587, 9589)), 0, Some(april)),
        (&cut, Some((9587, 9589)), 1, None),
        (&cut, Some((9586, 9589)), 0, None),
        (&cut, None, 100, Some(SIFT_EPOCH_NULL)),
        (&cut, None, 99, None),
        (&flat, Some((9591, 9600)), 1, Some(0)),
        (&flat, Some((9560, 9590)), 0, Some(1)),
        (&flat, Some((9560, 9590)), 1, None),
        (&flat, Some((9560, 9591)), 0, None),
        (&flat, None, 100, Some(0)),
        (&CompactCut::none(), Some((1, 2)), 1, Some(0)),
    ] {
        assert_eq!(epoch_of_granule(cut, bounds, nnull, 100), want, "{bounds:?} {nnull}");
    }
}

#[test]
fn rows_are_split_by_epoch_only_when_they_have_several() {
    assert!(matches!(split_rows(3, |_| 7), EpochRows::One(7)));
    let epochs = [5, 5, i64::MIN, 5, 3, i64::MIN];
    let EpochRows::Many(mut table) = split_rows(epochs.len(), |r| epochs[r]) else { panic!("three epochs") };
    let split: Vec<(i64, Vec<i32>)> = table.iter_mut().map(|(epoch, rows)| (epoch, rows.clone())).collect();
    assert_eq!(split, [(5, vec![0, 1, 3]), (i64::MIN, vec![2, 5]), (3, vec![4])]);
}
