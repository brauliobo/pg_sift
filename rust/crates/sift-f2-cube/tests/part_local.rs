use sift_f2_cube::part_local::{
    PartLocalRootInput, PartLocalRootMeta, compute_part_local, fold_part_local_roots,
    merge_sorted_sources, merge_sorted_sources_grouped, should_refresh_old, should_slice_rebuild,
};
use sift_f2_cube::pcontrib_order::{PcontribFinishPlan, PcontribOrderState, PcontribPushAction};
use std::time::Instant;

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
    assert_eq!(
        fold_part_local_roots([], true),
        Some(PartLocalRootMeta::default())
    );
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
    let mut read_counts: Vec<Vec<usize>> =
        sources.iter().map(|s| vec![0usize; s.len() + 1]).collect();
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

#[derive(Clone, Debug)]
struct SynthKeyContrib {
    key: i64,
    // Empty means single-part key in this source (requires L2 encode if emitted);
    // non-empty means pre-existing sorted (part_id, payload) pcontrib entries.
    single_part_id: u64,
    entries: Vec<(u64, u64)>,
}

#[test]
fn pcontrib_grouped_merge_zero_copy_parity_and_bench() {
    const NKEYS: usize = 50_000;
    const NSRC: usize = 8;
    let mut sources: Vec<Vec<SynthKeyContrib>> = vec![Vec::new(); NSRC];

    for k in 0..NKEYS {
        let key = (k as i64) * 3 + 7;
        let bucket = k % 10;
        if bucket < 6 {
            // 60%: single-source single-part
            let s = k % NSRC;
            let pid = 100 + (k % 16) as u64;
            sources[s].push(SynthKeyContrib {
                key,
                single_part_id: pid,
                entries: Vec::new(),
            });
        } else if bucket < 8 {
            // 20%: multi-source same-part (two sources share the same part_id)
            let s0 = k % NSRC;
            let s1 = (k + 3) % NSRC;
            let pid = 200 + (k % 8) as u64;
            let (lo_s, hi_s) = if s0 < s1 { (s0, s1) } else { (s1, s0) };
            sources[lo_s].push(SynthKeyContrib {
                key,
                single_part_id: pid,
                entries: Vec::new(),
            });
            sources[hi_s].push(SynthKeyContrib {
                key,
                single_part_id: pid,
                entries: Vec::new(),
            });
        } else {
            // 20%: multi-source out-of-order part_ids across sources
            let s0 = k % (NSRC - 2);
            let s1 = s0 + 1;
            let s2 = s0 + 2;
            let base_pid = 300 + (k % 10) as u64 * 10;
            // Source s0 has highest part_id, s1 has lowest, s2 has middle.
            sources[s0].push(SynthKeyContrib {
                key,
                single_part_id: 0,
                entries: vec![(base_pid + 30, (key as u64) ^ 0xA1)],
            });
            sources[s1].push(SynthKeyContrib {
                key,
                single_part_id: 0,
                entries: vec![(base_pid + 10, (key as u64) ^ 0xB2)],
            });
            sources[s2].push(SynthKeyContrib {
                key,
                single_part_id: 0,
                entries: vec![(base_pid + 20, (key as u64) ^ 0xC3)],
            });
        }
    }

    // BEFORE: ungrouped merge_sorted_sources with skip_single_part=false and no per-key sort.
    let t_before = Instant::now();
    let mut ost_before = PcontribOrderState::default();
    let mut prev_before: Option<(u32, u64)> = None;
    let mut spills_before = 0usize;
    let mut single_encodes_before = 0usize;
    let mut raw_before: Vec<(u32, u64, u64)> = Vec::new();
    let ndst_before = merge_sorted_sources(
        NSRC,
        |s, ord| -> Result<Option<(i64, usize)>, ()> {
            Ok(sources[s].get(ord as usize).map(|c| (c.key, ord as usize)))
        },
        |dst_ord, s, _src_ord, &idx| {
            let c = &sources[s][idx];
            if c.entries.is_empty() {
                single_encodes_before += 1;
                let act = ost_before.observe_push(prev_before, dst_ord, c.single_part_id);
                if act == PcontribPushAction::SpillToSort {
                    spills_before += 1;
                }
                prev_before = Some((dst_ord, c.single_part_id));
                raw_before.push((dst_ord, c.single_part_id, (c.key as u64) ^ c.single_part_id));
            } else {
                for &(pid, pay) in &c.entries {
                    let act = ost_before.observe_push(prev_before, dst_ord, pid);
                    if act == PcontribPushAction::SpillToSort {
                        spills_before += 1;
                    }
                    prev_before = Some((dst_ord, pid));
                    raw_before.push((dst_ord, pid, pay));
                }
            }
            Ok(())
        },
    )
    .unwrap();
    let plan_before = ost_before.finish_plan(raw_before.len() as u32, true);
    // Reference finish: sort by (dst_ord, part_id) and drop single-part keys.
    raw_before.sort_by_key(|&(o, pid, _)| (o, pid));
    let mut expected_out: Vec<(u32, u64, u64)> = Vec::new();
    let mut i = 0usize;
    while i < raw_before.len() {
        let ord = raw_before[i].0;
        let first_pid = raw_before[i].1;
        let mut j = i + 1;
        let mut multi = false;
        while j < raw_before.len() && raw_before[j].0 == ord {
            if raw_before[j].1 != first_pid {
                multi = true;
            }
            j += 1;
        }
        if multi {
            expected_out.extend_from_slice(&raw_before[i..j]);
        }
        i = j;
    }
    let dt_before = t_before.elapsed();
    assert_eq!(plan_before, PcontribFinishPlan::ExternalSort);
    assert!(spills_before > 0);
    assert!(single_encodes_before > 0);

    // AFTER: merge_sorted_sources_grouped + skip_single_part=true + per-key part_id sort.
    let t_after = Instant::now();
    let mut ost_after = PcontribOrderState::default();
    let mut prev_after: Option<(u32, u64)> = None;
    let mut spills_after = 0usize;
    let mut single_encodes_after = 0usize;
    let mut got_after: Vec<(u32, u64, u64)> = Vec::new();
    let mut key_buf: Vec<(u64, Option<u64>, i64)> = Vec::with_capacity(16);
    let ndst_after = merge_sorted_sources_grouped(
        NSRC,
        |s, ord| -> Result<Option<(i64, usize)>, ()> {
            Ok(sources[s].get(ord as usize).map(|c| (c.key, ord as usize)))
        },
        |dst_ord, group| {
            if group.len() == 1 {
                let (s, _src_ord, idx) = group[0];
                let c = &sources[s][idx];
                // skip_single_part = true: empty entries => skip without encoding!
                for &(pid, pay) in &c.entries {
                    let act = ost_after.observe_push(prev_after, dst_ord, pid);
                    if act == PcontribPushAction::SpillToSort {
                        spills_after += 1;
                    }
                    prev_after = Some((dst_ord, pid));
                    got_after.push((dst_ord, pid, pay));
                }
                return Ok(());
            }
            key_buf.clear();
            for &(s, _src_ord, idx) in group {
                let c = &sources[s][idx];
                if c.entries.is_empty() {
                    key_buf.push((c.single_part_id, None, c.key));
                } else {
                    for &(pid, pay) in &c.entries {
                        key_buf.push((pid, Some(pay), c.key));
                    }
                }
            }
            if key_buf.len() <= 1 {
                return Ok(());
            }
            key_buf.sort_unstable_by_key(|&(pid, _, _)| pid);
            if key_buf[0].0 == key_buf[key_buf.len() - 1].0 {
                // Multi-source same-part: skip without encoding or pushing.
                return Ok(());
            }
            for &(pid, opt_pay, key) in &key_buf {
                let pay = match opt_pay {
                    Some(p) => p,
                    None => {
                        single_encodes_after += 1;
                        (key as u64) ^ pid
                    }
                };
                let act = ost_after.observe_push(prev_after, dst_ord, pid);
                if act == PcontribPushAction::SpillToSort {
                    spills_after += 1;
                }
                prev_after = Some((dst_ord, pid));
                got_after.push((dst_ord, pid, pay));
            }
            Ok(())
        },
    )
    .unwrap();
    let plan_after = ost_after.finish_plan(got_after.len() as u32, true);
    let dt_after = t_after.elapsed();

    assert_eq!(ndst_after, ndst_before);
    assert_eq!(ndst_after as usize, NKEYS);
    assert_eq!(plan_after, PcontribFinishPlan::ZeroCopyInPlace);
    assert_eq!(spills_after, 0);
    assert_eq!(single_encodes_after, 0);
    assert_eq!(got_after, expected_out);

    eprintln!(
        "[pcontrib_grouped_merge 50k keys x 8 src] BEFORE: {:?} (plan={:?}, spills={}, single_encodes={}) | AFTER: {:?} (plan={:?}, spills={}, single_encodes={})",
        dt_before,
        plan_before,
        spills_before,
        single_encodes_before,
        dt_after,
        plan_after,
        spills_after,
        single_encodes_after
    );
}

#[test]
fn streaming_crc32c_matches_oneshot_across_arbitrary_splits() {
    let splits = [1usize, 3, 17, 64, 4093, 65_536];
    let lengths = [0usize, 1, 7, 16, 63, 64, 65, 1000, 131_077];

    for &len in &lengths {
        let data: Vec<u8> = (0..len)
            .map(|i| ((i.wrapping_mul(131) ^ (i >> 5) ^ 0x5A) & 0xFF) as u8)
            .collect();
        let expected = sift_f2_wire::page::crc32c(&data);
        for &win in &splits {
            let mut state = !0u32;
            for chunk in data.chunks(win) {
                state = sift_simd::agg::crc32c_update(state, chunk);
            }
            assert_eq!(
                !state, expected,
                "streaming crc32c mismatch for len={len}, split={win}"
            );
        }
    }

    // Benchmark 4 MiB payload across 64 KiB windows: full_raw buffer copy vs streaming update.
    let total = 4 * 1024 * 1024usize;
    let payload: Vec<u8> = (0..total)
        .map(|i| (i.wrapping_mul(37) & 0xFF) as u8)
        .collect();
    let win = 64 * 1024usize;

    let t_buf = Instant::now();
    let mut full_raw = Vec::with_capacity(total);
    for chunk in payload.chunks(win) {
        full_raw.extend_from_slice(chunk);
    }
    let crc_buf = sift_f2_wire::page::crc32c(&full_raw);
    let dt_buf = t_buf.elapsed();

    let t_stream = Instant::now();
    let mut state = !0u32;
    for chunk in payload.chunks(win) {
        state = sift_simd::agg::crc32c_update(state, chunk);
    }
    let crc_stream = !state;
    let dt_stream = t_stream.elapsed();

    assert_eq!(crc_stream, crc_buf);
    eprintln!(
        "[streaming_crc32c 4 MiB / 64 KiB windows] BEFORE (full_raw + crc32c): {:?} (+4 MiB RAM) | AFTER (streaming crc32c_update): {:?} (+0 B RAM)",
        dt_buf, dt_stream
    );
}
