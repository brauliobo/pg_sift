//! Synthetic regression and microbenchmark tests for Track 9C:
//! - Materialized group-run probing in `sift_pg_w5b_probe_via` eliminating
//!   `O(|K_g| * |M_g|)` spool re-seeking while preserving exact pair equivalence
//!   and falling back cleanly above `VIA_GRP_ENTS_CAP`.

use sift_f2_cube::pcontrib_order::{VIA_GRP_ENTS_CAP, ViaGroupRun};
use std::time::Instant;

/// Minimal synthetic spool mirroring `ScopeSpool` cursor + seek semantics
/// (`sift_scope_spool_next` / `sift_scope_spool_seek`).
struct MockSpool {
    rows: Vec<(i64, i64)>,
    pos: usize,
    seeks: usize,
    reads: usize,
}

impl MockSpool {
    fn new(mut rows: Vec<(i64, i64)>) -> Self {
        rows.sort_unstable();
        Self {
            rows,
            pos: 0,
            seeks: 0,
            reads: 0,
        }
    }

    fn next(&mut self) -> Option<(i64, i64)> {
        if self.pos < self.rows.len() {
            let r = self.rows[self.pos];
            self.pos += 1;
            self.reads += 1;
            Some(r)
        } else {
            None
        }
    }

    fn seek(&mut self, pos: usize) {
        self.pos = pos;
        self.seeks += 1;
    }
}

fn probe_via_seek_baseline(
    spool: &mut MockSpool,
    keys_for_grp: impl Fn(i64) -> Vec<i64>,
    reverse: bool,
) -> Vec<(i64, i64)> {
    let mut pairs = Vec::new();
    let mut cur = spool.next();
    let mut end = 0usize;
    while let Some((g, _)) = cur {
        let start = end;
        while let Some((cg, _)) = cur {
            if cg != g {
                break;
            }
            end += 1;
            cur = spool.next();
        }
        let has_more = cur.is_some();
        for code in keys_for_grp(g) {
            spool.seek(start);
            let mut prev = 0i64;
            for i in start..end {
                let (_, sk) = spool.next().expect("short scope group run");
                if i == start || sk != prev {
                    let pair = if reverse { (sk, code) } else { (code, sk) };
                    pairs.push(pair);
                }
                prev = sk;
            }
            if has_more {
                spool.seek(end + 1);
            }
        }
    }
    pairs
}

fn probe_via_materialized(
    spool: &mut MockSpool,
    keys_for_grp: impl Fn(i64) -> Vec<i64>,
    reverse: bool,
    cap: usize,
) -> Vec<(i64, i64)> {
    let mut pairs = Vec::new();
    let mut grp_run = ViaGroupRun::with_cap(cap);
    let mut cur = spool.next();
    let mut end = 0usize;
    while let Some((g, _)) = cur {
        let start = end;
        grp_run.reset();
        while let Some((cg, ck)) = cur {
            if cg != g {
                break;
            }
            grp_run.push_sorted(ck);
            end += 1;
            cur = spool.next();
        }
        let has_more = cur.is_some();
        for code in keys_for_grp(g) {
            if let Some(ents) = grp_run.materialized_ents() {
                for &sk in ents {
                    let pair = if reverse { (sk, code) } else { (code, sk) };
                    pairs.push(pair);
                }
                continue;
            }
            spool.seek(start);
            let mut prev = 0i64;
            for i in start..end {
                let (_, sk) = spool.next().expect("short scope group run");
                if i == start || sk != prev {
                    let pair = if reverse { (sk, code) } else { (code, sk) };
                    pairs.push(pair);
                }
                prev = sk;
            }
            if has_more {
                spool.seek(end + 1);
            }
        }
    }
    pairs
}

#[test]
fn via_group_run_matches_seek_replay_with_duplicates_and_benchmarks_speedup() {
    // M_g = 1,000 rows per group (with ~30% duplicate ent_ids), K_g = 200 keys per group,
    // across 3 groups to also exercise cursor continuity across group boundaries.
    const M_G: i64 = 1_000;
    const K_G: i64 = 200;
    const N_GROUPS: i64 = 3;

    let mut rows = Vec::with_capacity((M_G * N_GROUPS) as usize);
    for g in 1..=N_GROUPS {
        for m in 0..M_G {
            // Introduce deterministic duplicates (~30% duplicate ent_ids).
            let ent_id = (m * 7) / 10 + g * 10_000;
            rows.push((g, ent_id));
        }
    }

    let keys_for_grp = |g: i64| -> Vec<i64> { (0..K_G).map(|k| g * 1_000 + k).collect() };

    for reverse in [false, true] {
        let mut sp_base = MockSpool::new(rows.clone());
        let t_base = Instant::now();
        let base_pairs = probe_via_seek_baseline(&mut sp_base, keys_for_grp, reverse);
        let base_us = t_base.elapsed().as_micros();

        let mut sp_opt = MockSpool::new(rows.clone());
        let t_opt = Instant::now();
        let opt_pairs =
            probe_via_materialized(&mut sp_opt, keys_for_grp, reverse, VIA_GRP_ENTS_CAP);
        let opt_us = t_opt.elapsed().as_micros();

        assert_eq!(
            opt_pairs, base_pairs,
            "materialized probe_via must emit identical pairs (reverse={reverse})"
        );
        assert_eq!(
            sp_opt.seeks, 0,
            "materialized path must perform zero spool seeks"
        );
        assert_eq!(
            sp_opt.reads,
            rows.len(),
            "materialized path must read each spool row exactly once"
        );
        assert!(
            sp_base.seeks >= (K_G * N_GROUPS) as usize,
            "baseline must re-seek per key"
        );
        if !reverse {
            eprintln!(
                "[bench] probe_via G={N_GROUPS} M_g={M_G} K_g={K_G}: seek_replay={base_us}us (seeks={}, reads={}) vs materialized={opt_us}us (seeks={}, reads={})",
                sp_base.seeks, sp_base.reads, sp_opt.seeks, sp_opt.reads
            );
        }
    }
}

#[test]
fn via_group_run_falls_back_above_cap_with_exact_equivalence() {
    // Use a small cap (16) with 40 distinct ent_ids + duplicates to verify fallback.
    let mut rows = Vec::new();
    for g in 1i64..=2 {
        for m in 0i64..60 {
            rows.push((g, (m * 2) / 3));
        }
    }
    let keys_for_grp = |g: i64| -> Vec<i64> { vec![g * 100 + 1, g * 100 + 2, g * 100 + 3] };

    let mut sp_base = MockSpool::new(rows.clone());
    let base_pairs = probe_via_seek_baseline(&mut sp_base, keys_for_grp, false);

    let mut sp_fallback = MockSpool::new(rows);
    let fb_pairs = probe_via_materialized(&mut sp_fallback, keys_for_grp, false, 16);

    assert_eq!(fb_pairs, base_pairs);
    assert!(
        sp_fallback.seeks > 0,
        "groups exceeding cap must fall back to spool-seek replay"
    );
}
