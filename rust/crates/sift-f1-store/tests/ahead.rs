use sift_f1_store::ahead::Ahead;

const UNIT: u64 = 64 * 1024;

fn asked(kept: &[u32], from: u32, end: u32) -> Vec<u32> {
    let mut keep = vec![0u64; end.div_ceil(64) as usize];
    kept.iter().for_each(|&unit| keep[(unit / 64) as usize] |= 1 << (unit % 64));
    let mut ahead = Ahead::default();
    std::iter::from_fn(|| ahead.next(&keep, from, end, |unit| (u64::from(unit) * UNIT, UNIT))).collect()
}

#[test]
fn units_far_apart_are_asked_for_once_in_order() {
    assert_eq!(asked(&[1, 70, 71, 140, 199], 0, 200), [1, 70, 71, 140, 199]);
}

#[test]
fn a_long_dense_run_is_left_to_the_operating_system() {
    let run: Vec<u32> = (20..60).collect();
    assert_eq!(asked(&run, 0, 200), []);
    assert_eq!(asked(&[&[3], &run[..], &[120]].concat(), 0, 200), [3, 120]);
}

#[test]
fn a_short_run_is_asked_for() {
    assert_eq!(asked(&[5, 6, 7], 0, 64), [5, 6, 7]);
}

#[test]
fn only_the_range_of_the_scan_counts() {
    assert_eq!(asked(&[1, 30, 60, 90], 30, 90), [30, 60]);
    assert_eq!(asked(&[], 0, 64), []);
}

#[test]
fn a_scan_that_overtakes_its_requests_does_not_ask_for_the_past() {
    let mut ahead = Ahead::default();
    let mut next = |from| ahead.next(&[1 | 1 << 20 | 1 << 40], from, 64, |unit| (u64::from(unit) * UNIT, UNIT));
    assert_eq!((next(0), next(30), next(30)), (Some(0), Some(40), None));
}
