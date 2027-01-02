use sift_f2_part::f2_check::HeapTidTracker;

fn least_twice(cap: usize, tids: &[u64]) -> (Option<u64>, usize) {
    let mut tracker = HeapTidTracker::new(cap, 1);
    for pass in 1.. {
        tids.iter().for_each(|&tid| tracker.mark_live(tid));
        if tracker.stored_twice().is_some() || !tracker.next_pass() {
            return (tracker.stored_twice(), pass);
        }
    }
    unreachable!()
}

#[test]
fn an_address_noted_twice_is_found_however_little_fits() {
    let tid = |row: u64| (row / 200) << 16 | (row % 200 * 2 + 1);
    let mut tids: Vec<u64> = (0..4000).map(|row| tid(row * 7919 % 4000)).collect();
    for cap in [450, 1000, 10_000] {
        let (twice, passes) = least_twice(cap, &tids);
        assert_eq!((twice, passes > 1), (None, cap < 4000), "{cap}");
    }
    for row in [3999, 2100, 5] {
        tids.push(tid(row));
        for cap in [450, 1000, 10_000] {
            assert_eq!(least_twice(cap, &tids).0, Some(tid(row)), "{cap}");
        }
    }
}

#[test]
fn every_address_without_a_note_is_found_once_however_little_fits() {
    let tid = |row: u64| (row / 200) << 16 | (row % 200 * 2 + 1);
    let absent = [0, 199, 200, 1777, 3999];
    for cap in [450, 1000, 10_000] {
        let (mut tracker, mut lacking) = (HeapTidTracker::new(cap, 1), Vec::new());
        loop {
            (0..4000).filter(|row| !absent.contains(row)).for_each(|row| tracker.mark_live(tid(row)));
            lacking.extend((0..4000).filter(|&row| tracker.lacks(tid(row))));
            if !tracker.next_pass() {
                break;
            }
        }
        assert_eq!(lacking, absent, "{cap}");
    }
}

#[test]
fn rows_the_heap_lacks_are_counted_however_little_fits() {
    let tid = |row: u64| (row / 200) << 16 | (row % 200 * 2 + 1);
    let gone = [0, 2100, 3999];
    for cap in [450, 1000, 10_000] {
        let mut tracker = HeapTidTracker::new(cap, 1);
        (0..4000).for_each(|row| tracker.mark_live(tid(row)));
        (0..4000).filter(|row| !gone.contains(row)).for_each(|row| {
            tracker.check_heap_tid(tid(row));
        });
        while tracker.next_pass() {
            (0..4000).for_each(|row| tracker.mark_live(tid(row)));
        }
        assert_eq!(tracker.shown_only(), 3, "{cap}");
    }
}

#[test]
fn unsettled_aborted_rows_are_not_counted_as_shown_only() {
    let tid = |row: u64| (row / 200) << 16 | (row % 200 * 2 + 1);
    let settled_tids: Vec<u64> = (0..64).map(tid).collect();
    let aborted_tids: Vec<u64> = (64..128).map(tid).collect();
    let all_live = [u64::MAX];
    let mut tracker = HeapTidTracker::new(1024, 1);
    tracker.mark_live_batch(&settled_tids, &all_live, true);
    tracker.mark_live_batch(&aborted_tids, &all_live, false);
    for &t in &settled_tids {
        assert_eq!(tracker.check_heap_tid(t), sift_f2_part::f2_check::HeapTidAction::Present);
    }
    assert_eq!(tracker.shown_only(), 0);
}
