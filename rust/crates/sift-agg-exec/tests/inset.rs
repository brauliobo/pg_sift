use sift_abi::hash::splitmix64;
use sift_agg_exec::inset::{INSET_PLAIN_LIMIT, inset_filter_bitmap, inset_populate, inset_table_dims};

const BATCH: usize = 2048;
const WORDS: usize = BATCH / 64;

fn ascending(n: usize, step: i64) -> Vec<i64> {
    (0..n).map(|i| (i as i64) * step - 1000).collect()
}

fn member_sum(vals: &[i64], bloom: Option<&[u64]>, table: Option<&[i64]>, has_empty: bool, probe: &[i64]) -> u64 {
    let mut out = [u64::MAX; WORDS];
    let left = inset_filter_bitmap(
        vals[0],
        vals[vals.len() - 1],
        has_empty,
        vals,
        bloom,
        table,
        None,
        None,
        Some(probe),
        &mut out,
        BATCH as u16,
    );
    out.iter().fold(0u64, |acc, &w| acc.wrapping_mul(31).wrapping_add(w)).wrapping_mul(31).wrapping_add(u64::from(left))
}

#[test]
fn inset_small_set_stays_below_plain_limit() {
    let vals = ascending(10, 7);
    assert!(vals.len() <= INSET_PLAIN_LIMIT as usize);
    assert_eq!((vals[0], vals[9]), (-1000, -937));
}

#[test]
fn inset_hashed_and_binary_search_match_on_large_sets() {
    let step = 3i64;
    let vals = ascending(300_000, step);
    let probe: Vec<i64> = (0..BATCH)
        .map(|i| {
            let base = (splitmix64(i as u64) % 400_000) as i64 * step;
            if i % 2 == 0 { base - 1000 } else { base - 999 }
        })
        .collect();
    let (words, cap) = inset_table_dims(vals.len() as u32);
    let mut bloom = vec![0u64; words as usize];
    let mut table = vec![0i64; cap as usize];
    let has_empty = inset_populate(&vals, &mut bloom, &mut table);

    let hashed = member_sum(&vals, Some(&bloom), Some(&table), has_empty, &probe);
    let searched = member_sum(&vals, None, None, false, &probe);
    assert_eq!(hashed, searched);
}
