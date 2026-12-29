use sift_f2_cube::em_memo::{EmDayPresenceMemo, EmDayPresenceScope, EmDayPresenceVal};
use sift_f2_cube::run_merge::RunMergeHeap;
use std::hint::black_box;
use std::time::Instant;

struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

fn base_scope() -> EmDayPresenceScope {
    EmDayPresenceScope {
        meta_ptr: 0x1000_0000,
        meta_epoch: 7,
        max_part_gen: 42,
        em_ptr: 0x2000_0000,
        em_arg: 0x3000_0000,
        em_off: 4096,
        em_len: 1_048_576,
        delta_overlay: 0,
        delta_base_gen: 0,
        w_dlo: 9000,
        w_dhi: 9020,
        ue: false,
        meas_mask: [0x1, 0],
    }
}

#[derive(Copy, Clone)]
struct EmRow {
    ent_id: i64,
    val: EmDayPresenceVal,
}

fn build_synthetic_em_table(n_entities: usize) -> Vec<EmRow> {
    let mut rng = SplitMix64(0xCAFE_BABE_1234_5678);
    let mut rows = Vec::with_capacity(n_entities);
    for i in 0..n_entities {
        let r = rng.next_u64();
        rows.push(EmRow {
            ent_id: (i as i64) * 3 + 100,
            val: EmDayPresenceVal {
                any_row: (r & 7) != 0,
                unknown: false,
                present: [r & 0xFF, (r >> 8) & 0xFF],
                skip: [0, 0],
            },
        });
    }
    rows
}

fn lookup_em_unmemoized(table: &[EmRow], ent_id: i64) -> EmDayPresenceVal {
    match table.binary_search_by_key(&ent_id, |r| r.ent_id) {
        Ok(idx) => table[idx].val,
        Err(_) => EmDayPresenceVal::default(),
    }
}

#[test]
fn em_day_presence_memo_parity_invalidation_and_bounds() {
    let table = build_synthetic_em_table(400);
    let mut rng = SplitMix64(0xA1B2_C3D4_E5F6_0708);

    // 200 keys x 120 entities drawn from 400 shared entities => 24,000 probes (60x fanout).
    let mut key_cands: Vec<Vec<i64>> = Vec::with_capacity(200);
    for _ in 0..200 {
        let mut cands = Vec::with_capacity(120);
        for _ in 0..120 {
            let idx = (rng.next_u64() as usize) % table.len();
            cands.push(table[idx].ent_id);
        }
        key_cands.push(cands);
    }

    let scope = base_scope();
    let mut memo = EmDayPresenceMemo::new();
    assert!(!memo.ensure_scope(scope));

    for (k_idx, cands) in key_cands.iter().enumerate() {
        let same_scope = memo.ensure_scope(scope);
        assert!(same_scope, "scope should match for key {k_idx}");
        for &ent_id in cands {
            let expected = lookup_em_unmemoized(&table, ent_id);
            let actual = match memo.get(ent_id) {
                Some(v) => v,
                None => {
                    let v = lookup_em_unmemoized(&table, ent_id);
                    memo.insert(ent_id, v);
                    v
                }
            };
            assert_eq!(actual, expected, "parity mismatch for ent_id={ent_id}");
        }
    }

    let total_probes = memo.hits() + memo.misses();
    assert_eq!(total_probes, 200 * 120);
    assert!(memo.len() <= 400);
    let hit_rate = (memo.hits() as f64) / (total_probes as f64);
    assert!(
        hit_rate > 0.98,
        "expected >98% hit rate on 60x fanout, got {:.4}",
        hit_rate
    );

    // Every single field of EmDayPresenceScope must invalidate the memo.
    let mut mutated_scopes = Vec::new();
    let mut s = scope;
    s.meta_ptr += 8;
    mutated_scopes.push(("meta_ptr", s));
    s = scope;
    s.meta_epoch += 1;
    mutated_scopes.push(("meta_epoch", s));
    s = scope;
    s.max_part_gen += 1;
    mutated_scopes.push(("max_part_gen", s));
    s = scope;
    s.em_ptr += 16;
    mutated_scopes.push(("em_ptr", s));
    s = scope;
    s.em_arg += 16;
    mutated_scopes.push(("em_arg", s));
    s = scope;
    s.em_off += 64;
    mutated_scopes.push(("em_off", s));
    s = scope;
    s.em_len += 64;
    mutated_scopes.push(("em_len", s));
    s = scope;
    s.delta_overlay = 0x4000_0000;
    mutated_scopes.push(("delta_overlay", s));
    s = scope;
    s.delta_base_gen += 1;
    mutated_scopes.push(("delta_base_gen", s));
    s = scope;
    s.w_dlo += 1;
    mutated_scopes.push(("w_dlo", s));
    s = scope;
    s.w_dhi -= 1;
    mutated_scopes.push(("w_dhi", s));
    s = scope;
    s.ue = !s.ue;
    mutated_scopes.push(("ue", s));
    s = scope;
    s.meas_mask[0] |= 0x2;
    mutated_scopes.push(("meas_mask", s));

    for (name, next_scope) in mutated_scopes {
        memo.ensure_scope(scope);
        memo.insert(table[0].ent_id, table[0].val);
        assert!(memo.get(table[0].ent_id).is_some());
        assert!(
            !memo.ensure_scope(next_scope),
            "mutating {name} must reset scope"
        );
        assert_eq!(memo.len(), 0, "mutating {name} must clear len");
        assert!(
            memo.get(table[0].ent_id).is_none(),
            "mutating {name} must invalidate cached entry"
        );
    }

    // Bounded capacity check: inserting > MAX_ENTRIES caps at MAX_ENTRIES without error.
    memo.ensure_scope(scope);
    let cap = EmDayPresenceMemo::MAX_ENTRIES;
    for i in 0..(cap + 1_500) {
        let v = EmDayPresenceVal {
            any_row: (i & 1) == 0,
            unknown: false,
            present: [i as u64, 0],
            skip: [0, 0],
        };
        let stored = memo.insert(i as i64, v);
        assert_eq!(stored, i < cap);
    }
    assert_eq!(memo.len(), cap);
    for i in 0..cap {
        let got = memo.get(i as i64).expect("entry within cap must exist");
        assert_eq!(got.present[0], i as u64);
    }
    for i in cap..(cap + 1_500) {
        assert!(memo.get(i as i64).is_none());
    }
}

#[test]
fn bench_em_day_presence_memo_60x_fanout() {
    // 200 keys x 120 entities drawn from 400 shared entities (60x fanout).
    let table = build_synthetic_em_table(400);
    let mut rng = SplitMix64(0x1122_3344_5566_7788);
    let mut key_cands: Vec<Vec<i64>> = Vec::with_capacity(200);
    for _ in 0..200 {
        let mut cands = Vec::with_capacity(120);
        for _ in 0..120 {
            let idx = (rng.next_u64() as usize) % table.len();
            cands.push(table[idx].ent_id);
        }
        key_cands.push(cands);
    }

    let iters = 200usize;
    let t0 = Instant::now();
    let mut sum_before = 0u64;
    for _ in 0..iters {
        for cands in &key_cands {
            for &ent_id in cands {
                let v = lookup_em_unmemoized(black_box(&table), black_box(ent_id));
                sum_before = sum_before.wrapping_add(u64::from(v.any_row) + v.present[0]);
            }
        }
    }
    let dt_before = t0.elapsed();

    let scope = base_scope();
    let mut memo = EmDayPresenceMemo::new();
    let t1 = Instant::now();
    let mut sum_after = 0u64;
    for iter in 0..iters {
        let mut sc = scope;
        sc.meta_epoch = iter as u64;
        for cands in &key_cands {
            memo.ensure_scope(sc);
            for &ent_id in cands {
                let v = match memo.get(black_box(ent_id)) {
                    Some(v) => v,
                    None => {
                        let v = lookup_em_unmemoized(black_box(&table), black_box(ent_id));
                        memo.insert(ent_id, v);
                        v
                    }
                };
                sum_after = sum_after.wrapping_add(u64::from(v.any_row) + v.present[0]);
            }
        }
    }
    let dt_after = t1.elapsed();

    assert_eq!(sum_before, sum_after);
    let hit_rate = (memo.hits() as f64) / ((memo.hits() + memo.misses()) as f64);
    eprintln!(
        "[bench em_day_presence_memo] 200x120 probes (400 entities, 60x fanout) x {iters}: \
         before={:?}, after={:?}, speedup={:.2}x, hit_rate={:.2}%",
        dt_before,
        dt_after,
        dt_before.as_secs_f64() / dt_after.as_secs_f64().max(1e-9),
        hit_rate * 100.0
    );
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct Rec {
    ord: u32,
    val: u64,
}

/// Reference linear-scan k-way merge mirroring `runs_merge_level` (including `cnt == 1` fast path
/// and multiple consecutive records with the same `ord` within a single run).
fn merge_runs_linear(runs: &[Vec<Rec>]) -> Vec<(u32, bool, Vec<u64>)> {
    let n = runs.len();
    let mut pos = vec![0usize; n];
    let mut head = vec![u32::MAX; n];
    for i in 0..n {
        if let Some(r) = runs[i].first() {
            head[i] = r.ord;
        }
    }
    let mut out = Vec::new();
    loop {
        let mut min_i = None;
        let mut min_ord = u32::MAX;
        for (i, &h) in head.iter().enumerate() {
            if h < min_ord {
                min_ord = h;
                min_i = Some(i);
            }
        }
        let Some(i) = min_i else { break };
        let ord = head[i];
        let cnt = head[i..].iter().filter(|&&h| h == ord).count();
        if cnt == 1 {
            let v = runs[i][pos[i]].val;
            pos[i] += 1;
            head[i] = runs[i].get(pos[i]).map_or(u32::MAX, |r| r.ord);
            out.push((ord, true, vec![v]));
        } else {
            let mut vals = Vec::new();
            for j in i..n {
                while head[j] == ord {
                    vals.push(runs[j][pos[j]].val);
                    pos[j] += 1;
                    head[j] = runs[j].get(pos[j]).map_or(u32::MAX, |r| r.ord);
                }
            }
            out.push((ord, false, vals));
        }
    }
    out
}

/// Heap-backed k-way merge mirroring the optimized `runs_merge_level`.
fn merge_runs_heap(runs: &[Vec<Rec>]) -> Vec<(u32, bool, Vec<u64>)> {
    let n = runs.len();
    let mut pos = vec![0usize; n];
    let mut head = vec![u32::MAX; n];
    let mut heap = RunMergeHeap::with_capacity(n);
    for i in 0..n {
        if let Some(r) = runs[i].first() {
            head[i] = r.ord;
            heap.push(r.ord, i);
        }
    }
    let mut out = Vec::new();
    while let Some((ord, first_i)) = heap.peek_min() {
        if !heap.has_tie_at_root() {
            let v = runs[first_i][pos[first_i]].val;
            pos[first_i] += 1;
            let next_ord = runs[first_i].get(pos[first_i]).map_or(u32::MAX, |r| r.ord);
            head[first_i] = next_ord;
            heap.replace_root(next_ord, first_i);
            out.push((ord, true, vec![v]));
        } else {
            let mut vals = Vec::new();
            while let Some((top_ord, j)) = heap.peek_min() {
                if top_ord != ord {
                    break;
                }
                while head[j] == ord {
                    vals.push(runs[j][pos[j]].val);
                    pos[j] += 1;
                    head[j] = runs[j].get(pos[j]).map_or(u32::MAX, |r| r.ord);
                }
                heap.replace_root(head[j], j);
            }
            out.push((ord, false, vals));
        }
    }
    out
}

#[test]
fn run_merge_heap_parity_with_linear_scan() {
    // Edge case 1: empty runs.
    let empty: Vec<Vec<Rec>> = vec![vec![], vec![], vec![]];
    assert_eq!(merge_runs_linear(&empty), merge_runs_heap(&empty));

    // Edge case 2: single run with consecutive duplicate ords.
    let single = vec![vec![
        Rec { ord: 1, val: 10 },
        Rec { ord: 1, val: 11 },
        Rec { ord: 5, val: 50 },
    ]];
    assert_eq!(merge_runs_linear(&single), merge_runs_heap(&single));

    // Edge case 3: multi-run with both cross-run ties and intra-run consecutive duplicates.
    let multi = vec![
        vec![
            Rec { ord: 2, val: 1 },
            Rec { ord: 2, val: 2 },
            Rec { ord: 7, val: 3 },
        ],
        vec![],
        vec![
            Rec { ord: 0, val: 4 },
            Rec { ord: 2, val: 5 },
            Rec { ord: 7, val: 6 },
            Rec { ord: 7, val: 7 },
        ],
        vec![Rec { ord: 2, val: 8 }, Rec { ord: 9, val: 9 }],
    ];
    assert_eq!(merge_runs_linear(&multi), merge_runs_heap(&multi));

    // Randomized parity across varying fan-ins and overlap densities.
    let mut rng = SplitMix64(0xDEAD_BEEF_9988_7766);
    for nruns in [1usize, 2, 7, 16, 64] {
        let mut runs = Vec::with_capacity(nruns);
        for r in 0..nruns {
            let mut run = Vec::with_capacity(64);
            let mut ord = (rng.next_u64() % 5) as u32;
            for step in 0..64u64 {
                run.push(Rec {
                    ord,
                    val: ((r as u64) << 16) | step,
                });
                ord = ord.saturating_add((rng.next_u64() % 4) as u32);
            }
            runs.push(run);
        }
        assert_eq!(
            merge_runs_linear(&runs),
            merge_runs_heap(&runs),
            "parity mismatch for nruns={nruns}"
        );
    }
}

#[test]
fn bench_run_merge_heap_vs_linear_64_runs() {
    fn make_runs(nruns: usize, keys_per_run: usize, step_mask: u64, seed: u64) -> Vec<Vec<Rec>> {
        let mut rng = SplitMix64(seed);
        let mut runs: Vec<Vec<Rec>> = Vec::with_capacity(nruns);
        for r in 0..nruns {
            let mut run = Vec::with_capacity(keys_per_run);
            let mut ord = (rng.next_u64() & step_mask) as u32;
            for k in 0..keys_per_run {
                run.push(Rec {
                    ord,
                    val: ((r as u64) << 20) | (k as u64),
                });
                ord += 1 + ((rng.next_u64() & step_mask) as u32);
            }
            runs.push(run);
        }
        runs
    }

    fn merge_checksum_linear(runs: &[Vec<Rec>]) -> (u64, u64, u64) {
        let n = runs.len();
        let mut pos = vec![0usize; n];
        let mut head = vec![u32::MAX; n];
        for i in 0..n {
            if let Some(r) = runs[i].first() {
                head[i] = r.ord;
            }
        }
        let (mut hash, mut single_cnt, mut multi_cnt) = (0u64, 0u64, 0u64);
        loop {
            let mut min_i = None;
            let mut min_ord = u32::MAX;
            for (i, &h) in head.iter().enumerate() {
                if h < min_ord {
                    min_ord = h;
                    min_i = Some(i);
                }
            }
            let Some(i) = min_i else { break };
            let ord = head[i];
            let cnt = head[i..].iter().filter(|&&h| h == ord).count();
            if cnt == 1 {
                let v = runs[i][pos[i]].val;
                pos[i] += 1;
                head[i] = runs[i].get(pos[i]).map_or(u32::MAX, |r| r.ord);
                hash = hash.wrapping_mul(31).wrapping_add(u64::from(ord) ^ v);
                single_cnt += 1;
            } else {
                for j in i..n {
                    while head[j] == ord {
                        let v = runs[j][pos[j]].val;
                        pos[j] += 1;
                        head[j] = runs[j].get(pos[j]).map_or(u32::MAX, |r| r.ord);
                        hash = hash.wrapping_mul(31).wrapping_add(u64::from(ord) ^ v);
                    }
                }
                multi_cnt += 1;
            }
        }
        (hash, single_cnt, multi_cnt)
    }

    fn merge_checksum_heap(runs: &[Vec<Rec>]) -> (u64, u64, u64) {
        let n = runs.len();
        let mut pos = vec![0usize; n];
        let mut head = vec![u32::MAX; n];
        let mut heap = RunMergeHeap::with_capacity(n);
        for i in 0..n {
            if let Some(r) = runs[i].first() {
                head[i] = r.ord;
                heap.push(r.ord, i);
            }
        }
        let (mut hash, mut single_cnt, mut multi_cnt) = (0u64, 0u64, 0u64);
        while let Some((ord, first_i)) = heap.peek_min() {
            if !heap.has_tie_at_root() {
                let v = runs[first_i][pos[first_i]].val;
                pos[first_i] += 1;
                let next_ord = runs[first_i].get(pos[first_i]).map_or(u32::MAX, |r| r.ord);
                head[first_i] = next_ord;
                heap.replace_root(next_ord, first_i);
                hash = hash.wrapping_mul(31).wrapping_add(u64::from(ord) ^ v);
                single_cnt += 1;
            } else {
                while let Some((top_ord, j)) = heap.peek_min() {
                    if top_ord != ord {
                        break;
                    }
                    while head[j] == ord {
                        let v = runs[j][pos[j]].val;
                        pos[j] += 1;
                        head[j] = runs[j].get(pos[j]).map_or(u32::MAX, |r| r.ord);
                        hash = hash.wrapping_mul(31).wrapping_add(u64::from(ord) ^ v);
                    }
                    heap.replace_root(head[j], j);
                }
                multi_cnt += 1;
            }
        }
        (hash, single_cnt, multi_cnt)
    }

    // R = 64 sorted runs x K = 10,000 keys (sparse wide-scope + dense overlap).
    let nruns = 64usize;
    let keys_per_run = 10_000usize;
    for (label, step_mask, seed) in [
        ("wide_sparse", 255u64, 0x55AA_33CC_77EE_1122),
        ("mixed_overlap", 63u64, 0x1357_9BDF_2468_ACE0),
    ] {
        let runs = make_runs(nruns, keys_per_run, step_mask, seed);
        let t0 = Instant::now();
        let res_linear = merge_checksum_linear(black_box(&runs));
        let dt_linear = t0.elapsed();

        let t1 = Instant::now();
        let res_heap = merge_checksum_heap(black_box(&runs));
        let dt_heap = t1.elapsed();

        assert_eq!(res_linear, res_heap, "checksum mismatch for {label}");
        eprintln!(
            "[bench run_merge_heap:{label}] R={nruns} runs x K={keys_per_run} keys \
             (single={}, multi={}): linear={:?}, heap={:?}, speedup={:.2}x",
            res_heap.1,
            res_heap.2,
            dt_linear,
            dt_heap,
            dt_linear.as_secs_f64() / dt_heap.as_secs_f64().max(1e-9)
        );
    }
}
