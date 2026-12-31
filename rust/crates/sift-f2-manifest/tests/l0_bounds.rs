//! What a partition says of the rows in its slab, which is what readers skip the slab by.

use sift_f2_manifest::part_tail::{l0_bounds_contains, l0_bounds_widen};
use sift_f2_manifest::wire::{SIFT_L0B_HAS_KEYS, SIFT_L0B_HAS_TIME0, SIFT_L0B_NONEMPTY, SiftL0Bounds};

const KEYS: u8 = 4;

fn of_row(key: u8, flags: u32) -> SiftL0Bounds {
    let mut bounds = SiftL0Bounds { flags: flags | SIFT_L0B_NONEMPTY, ..SiftL0Bounds::ZERO };
    if (flags & SIFT_L0B_HAS_KEYS) != 0 {
        (bounds.key_lo[0], bounds.key_hi[0], bounds.key_sig) = (key, key, 7);
    }
    if (flags & SIFT_L0B_HAS_TIME0) != 0 {
        (bounds.time_min[0], bounds.time_max[0]) = (i64::from(key), i64::from(key));
    }
    bounds
}

fn of_no_rows() -> SiftL0Bounds {
    let flags = SIFT_L0B_HAS_KEYS | SIFT_L0B_HAS_TIME0;
    let (time_min, time_max) = ([i64::MAX, 0], [i64::MIN, 0]);
    SiftL0Bounds { flags, key_sig: 7, time_min, time_max, ..SiftL0Bounds::ZERO }
}

fn finds(bounds: &SiftL0Bounds, key: u8) -> bool {
    let within_keys = bounds.key_lo[0] <= key && key <= bounds.key_hi[0];
    let within_time = bounds.time_min[0] <= i64::from(key) && i64::from(key) <= bounds.time_max[0];
    bounds.flags == 0
        || (bounds.flags & SIFT_L0B_NONEMPTY) != 0
            && ((bounds.flags & SIFT_L0B_HAS_KEYS) == 0 || within_keys)
            && ((bounds.flags & SIFT_L0B_HAS_TIME0) == 0 || within_time)
}

/// Bounds, each with the rows they stand for.
fn all() -> Vec<(SiftL0Bounds, Vec<u8>)> {
    let mut all = vec![(SiftL0Bounds::ZERO, (0..KEYS).collect()), (of_no_rows(), Vec::new())];
    for flags in [0, SIFT_L0B_HAS_KEYS, SIFT_L0B_HAS_TIME0, SIFT_L0B_HAS_KEYS | SIFT_L0B_HAS_TIME0] {
        all.extend((0..KEYS).map(|key| (of_row(key, flags), vec![key])));
    }
    all
}

#[test]
fn readers_find_the_rows_of_both_sides_of_widened_bounds() {
    for (cur, had) in all() {
        for (add, new) in all() {
            let widened = l0_bounds_widen(true, &cur, &add);
            assert!(had.iter().chain(&new).all(|&key| finds(&widened, key)), "{cur:?} with {add:?}: {widened:?}");
            assert!(l0_bounds_contains(&widened, &add) && l0_bounds_contains(&widened, &cur));
        }
    }
}

#[test]
fn bounds_that_contain_others_find_their_rows() {
    for (cur, _) in all() {
        for (add, new) in all() {
            if l0_bounds_contains(&cur, &add) {
                assert!(new.iter().all(|&key| finds(&cur, key)), "{cur:?} does not find the rows of {add:?}");
            }
        }
    }
}

#[test]
fn the_first_rows_of_a_slab_bring_their_own_bounds() {
    let row = of_row(2, SIFT_L0B_HAS_KEYS);
    assert_eq!(l0_bounds_widen(false, &of_row(1, SIFT_L0B_HAS_KEYS), &row), row);
    assert_eq!(l0_bounds_widen(true, &of_no_rows(), &row), row);
}
