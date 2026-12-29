use sift_f2_cube::part_local::{
    PartLocalRootInput, PartLocalRootMeta, compute_part_local, fold_part_local_roots,
    merge_sorted_sources, should_refresh_old, should_slice_rebuild,
};

fn root(
    row_count: u64,
    time_min: i64,
    time_max: i64,
    nmonths: u16,
    null_time_known: bool,
    has_null_time: bool,
    has_monthmap: bool,
) -> PartLocalRootInput {
    PartLocalRootInput {
        row_count,
        time_min,
        time_max,
        nmonths,
        null_time_known,
        has_null_time,
        has_monthmap,
    }
}

fn meta(
    row_count: u64,
    has_time: bool,
    time_min: i64,
    time_max: i64,
    has_null_time: bool,
) -> Option<PartLocalRootMeta> {
    Some(PartLocalRootMeta {
        row_count,
        has_time,
        time_min,
        time_max,
        has_null_time,
    })
}

#[test]
fn part_local_gated_by_allow_flag() {
    assert!(!compute_part_local(false, true, false, true, [10, 20]));
    assert!(compute_part_local(true, true, false, true, [10, 20]));
    assert!(!compute_part_local(true, true, false, true, [10, 10]));
    assert!(!compute_part_local(true, true, false, true, [0, 10]));
    assert!(!compute_part_local(true, false, false, true, [10, 20]));
    assert!(!compute_part_local(true, true, true, true, [10, 20]));
    assert!(!compute_part_local(true, true, false, false, [10, 20]));
}

#[test]
fn fold_part_local_roots_matches_full_merge() {
    assert_eq!(fold_part_local_roots([], true), Some(PartLocalRootMeta::default()));
    assert_eq!(
        fold_part_local_roots([PartLocalRootInput::default()], true),
        Some(PartLocalRootMeta::default())
    );

    let all_null = root(5, 0, 0, 0, true, true, false);
    let non_null = root(3, 100, 250, 2, true, false, true);
    let epoch_zero = root(4, 0, 0, 1, true, false, false);
    let mixed_zero = root(2, 0, 0, 0, true, true, true);
    let unknown = root(2, 10, 20, 1, false, false, false);

    assert_eq!(
        fold_part_local_roots([all_null, non_null], true),
        meta(8, true, 100, 250, true)
    );
    assert_eq!(
        fold_part_local_roots([all_null], true),
        meta(5, false, 0, 0, true)
    );
    assert_eq!(
        fold_part_local_roots([epoch_zero, non_null], true),
        meta(7, true, 0, 250, false)
    );
    assert_eq!(
        fold_part_local_roots([mixed_zero, non_null], true),
        meta(5, true, 0, 250, true)
    );
    assert_eq!(
        fold_part_local_roots([all_null, non_null], false),
        meta(8, false, 0, 0, false)
    );
    assert_eq!(fold_part_local_roots([unknown, non_null], true), None);
}

#[test]
fn merge_sorted_sources_heap_and_cache_equivalence() {
    let sources: Vec<Vec<(i64, u32)>> = vec![
        vec![(-10, 100), (1, 101), (5, 102), (20, 103)],
        vec![],
        vec![(1, 200), (3, 201), (20, 202)],
        vec![(-10, 300), (2, 301), (5, 302)],
        vec![(0, 400), (5, 401), (9, 402)],
        vec![(1, 500), (20, 501), (25, 502)],
        vec![(-10, 600)],
        vec![(3, 700), (9, 701), (25, 702)],
    ];
    let mut read_counts: Vec<Vec<usize>> = sources
        .iter()
        .map(|s| vec![0usize; s.len() + 1])
        .collect();
    let mut got: Vec<(u32, usize, u32, i64, u32)> = Vec::new();
    let ndst = merge_sorted_sources(
        sources.len(),
        |s, ord| -> Result<Option<(i64, (i64, u32))>, ()> {
            read_counts[s][ord as usize] += 1;
            Ok(sources[s].get(ord as usize).map(|&(k, v)| (k, (k, v))))
        },
        |dst_ord, s, src_ord, &(k, v)| {
            got.push((dst_ord, s, src_ord, k, v));
            Ok(())
        },
    )
    .unwrap();

    let expected_keys = [-10i64, 0, 1, 2, 3, 5, 9, 20, 25];
    assert_eq!(ndst as usize, expected_keys.len());

    let mut expected: Vec<(u32, usize, u32, i64, u32)> = Vec::new();
    for (dst_ord, &k) in expected_keys.iter().enumerate() {
        for (s, src) in sources.iter().enumerate() {
            if let Some((ord, &(_, v))) = src.iter().enumerate().find(|&(_, &(sk, _))| sk == k) {
                expected.push((dst_ord as u32, s, ord as u32, k, v));
            }
        }
    }
    assert_eq!(got, expected);

    for (s, src) in sources.iter().enumerate() {
        for ord in 0..src.len() {
            assert_eq!(read_counts[s][ord], 1, "src {s} ord {ord} read count");
        }
    }
}

#[test]
fn merge_sorted_sources_small_linear_path() {
    let sources: Vec<Vec<(i64, u32)>> = vec![
        vec![(1, 10), (4, 11)],
        vec![(2, 20), (4, 21)],
        vec![(1, 30), (3, 31)],
    ];
    let mut reads = vec![0usize; 3];
    let mut got = Vec::new();
    let ndst = merge_sorted_sources(
        sources.len(),
        |s, ord| -> Result<Option<(i64, u32)>, ()> {
            if let Some(&(k, v)) = sources[s].get(ord as usize) {
                reads[s] += 1;
                Ok(Some((k, v)))
            } else {
                Ok(None)
            }
        },
        |dst_ord, s, src_ord, &v| {
            got.push((dst_ord, s, src_ord, v));
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(ndst, 4);
    assert_eq!(
        got,
        vec![
            (0, 0, 0, 10),
            (0, 2, 0, 30),
            (1, 1, 0, 20),
            (2, 2, 1, 31),
            (3, 0, 1, 11),
            (3, 1, 1, 21),
        ]
    );
    assert_eq!(reads, vec![2, 2, 2]);
}

#[test]
fn building_progress_preserved_with_workers_under_step_cap() {
    assert!(should_refresh_old(true, true, 1024, 4));
    assert!(should_slice_rebuild(1024, true, false, true, 4));
    assert!(!should_refresh_old(true, true, 0, 4));
    assert!(!should_slice_rebuild(0, true, false, true, 4));
    assert!(should_refresh_old(true, false, 1024, 4));
    assert!(should_slice_rebuild(1024, true, true, false, 4));
}
