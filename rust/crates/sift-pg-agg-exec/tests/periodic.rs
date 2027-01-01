#![cfg(feature = "host-pg")]

use sift_host::SiftError;
use sift_pg_agg_exec::periodic::sift_rs_periodic_windows_ranges;

#[test]
fn transition_splits_windows_and_keeps_fringe_bounds() -> Result<(), SiftError> {
    let mut resets = 0;
    let (kept, ranges) = sift_rs_periodic_windows_ranges(
        |v| Ok((v % 16).cmp(&3) as i32),
        |v, next| Ok(v - v % 32 + if next { 32 } else { 0 }),
        || {
            resets += 1;
            Ok(())
        },
        1,
        7,
        0,
        31,
        &[16],
    )?;
    assert!(kept);
    assert_eq!((resets, ranges.len()), (2, 4));
    let bounds: Vec<_> = ranges
        .iter()
        .map(|r| {
            let b = r.bound[0];
            (b.slot, b.has_lo.then_some(b.lo), b.has_hi.then_some(b.hi))
        })
        .collect();
    assert_eq!(bounds, [(7, Some(3), Some(3)), (7, Some(19), Some(19)), (7, None, Some(-1)), (7, Some(32), None)]);
    Ok(())
}
#[test]
fn broad_match_rejects_without_fringe_ranges() -> Result<(), SiftError> {
    let (kept, ranges) = sift_rs_periodic_windows_ranges(
        |_| Ok(0),
        |_, _| Err(SiftError::invariant("unexpected calendar step")),
        || Ok(()),
        0,
        0,
        1,
        100,
        &[],
    )?;
    assert!(!kept);
    assert_eq!(ranges.len(), 1);
    Ok(())
}
