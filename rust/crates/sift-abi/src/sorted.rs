//! Sorted sets of `i64` keys.

/// Sorts `keys`, moves the distinct ones to the front and returns their number.
pub fn sort_dedup<T: Copy + Ord>(keys: &mut [T]) -> usize {
    keys.sort_unstable();
    let mut distinct = 0;
    for i in 0..keys.len() {
        if distinct == 0 || keys[distinct - 1] != keys[i] {
            keys[distinct] = keys[i];
            distinct += 1;
        }
    }
    distinct
}

/// Whether a key of the sorted `set` lies in `lo..=hi`.
#[inline]
pub fn set_meets_i64(set: &[i64], lo: i64, hi: i64) -> bool {
    set.get(set.partition_point(|&key| key < lo)).is_some_and(|&key| key <= hi)
}
