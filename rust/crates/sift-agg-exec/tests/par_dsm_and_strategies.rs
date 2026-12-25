//! Multi-threaded tests for `par/` DSM state machines (`TwoStage`, `TwoStage`
//! escalation to `RadixGrouped`, `RadixGrouped` with spill, `RadixUngroupedDist`,
//! `Rows` parallel Top-N with shared `MorselQueue` theta, `ParStarPub`, and
//! `ParWinPartitioner`).

use std::collections::HashMap;
use std::sync::Arc;

use sift_agg_exec::{
    ParCoordinator, ParPlanInput, ParShape, ParStarPub, ParStrategy, ParWinPartitioner,
    SiftTournSpec, StarDimTable, StdParSync, TopNWinRow, TournKeyOrder, TupleBatch,
    choose_strategy, compute_dsm_layout, two_stage_cap,
};
use sift_agg_group::{AggCallSpec, GroupRow, GroupSpec, GroupVal, KeySpec, SortKeySpec};
use sift_host::{MemHost, SiftError};
use sift_vec::VecTag;

fn make_granule_batch(part: u32, gran: u32, groups_mod: i32) -> Result<TupleBatch, SiftError> {
    let tags = [VecTag::I32, VecTag::I64];
    let mut rows = Vec::with_capacity(64);
    let base = i64::from(part) * 1000 + i64::from(gran) * 64;
    for i in 0..64i64 {
        let g = ((base + i) % i64::from(groups_mod)) as i32;
        rows.push(vec![GroupVal::I32(g), GroupVal::I64((i % 10) + 1)]);
    }
    TupleBatch::from_rows(&tags, &rows)
}

#[test]
fn dsm_layout_and_strategy_selection() {
    let shape = ParShape::new(ParStrategy::RadixGrouped, 4, 8, 3);
    let layout = compute_dsm_layout(&shape);
    assert_eq!(layout.parts_off % 64, 0);
    assert_eq!(layout.morsel_off % 128, 0);
    assert!(layout.total_bytes >= layout.lookup_off);
    assert_eq!(two_stage_cap(4), 65_536);

    let (strat_two, w_two, _) = choose_strategy(&ParPlanInput {
        parallel_scan: true,
        has_rls: false,
        has_distinct: false,
        max_workers: 4,
        nkeys: 1,
        est_rows: 1_000_000.0,
        est_groups: 500.0,
        granules: 16,
        is_rows_topn: false,
    });
    assert_eq!(strat_two, ParStrategy::TwoStage);
    assert_eq!(w_two, 4);

    let (strat_rad, _, _) = choose_strategy(&ParPlanInput {
        parallel_scan: true,
        has_rls: false,
        has_distinct: false,
        max_workers: 4,
        nkeys: 1,
        est_rows: 100_000.0,
        est_groups: 50_000.0,
        granules: 16,
        is_rows_topn: false,
    });
    assert_eq!(strat_rad, ParStrategy::RadixGrouped);

    let (strat_dist, _, _) = choose_strategy(&ParPlanInput {
        parallel_scan: true,
        has_rls: false,
        has_distinct: true,
        max_workers: 4,
        nkeys: 0,
        est_rows: 100_000.0,
        est_groups: 1.0,
        granules: 16,
        is_rows_topn: false,
    });
    assert_eq!(strat_dist, ParStrategy::RadixUngroupedDist);
}

#[test]
fn parallel_two_stage_and_dynamic_escalation_to_radix() -> Result<(), SiftError> {
    let nworkers = 4usize;
    let granules = [8u32, 8u32, 8u32, 8u32]; // 32 granules * 64 rows = 2048 rows

    let mut spec = GroupSpec::new(
        vec![KeySpec::i32_col(0)],
        vec![AggCallSpec::count_star(), AggCallSpec::sum(1, VecTag::I64)],
    );
    spec.order_by = vec![SortKeySpec::asc_key(0)];

    // Expected exact sums over 16 groups.
    let mut expected_cnt: HashMap<i32, i64> = HashMap::new();
    let mut expected_sum: HashMap<i32, i64> = HashMap::new();
    for (p, &ng) in granules.iter().enumerate() {
        for g in 0..ng {
            let base = (p as i64) * 1000 + i64::from(g) * 64;
            for i in 0..64i64 {
                let k = ((base + i) % 16) as i32;
                *expected_cnt.entry(k).or_insert(0) += 1;
                *expected_sum.entry(k).or_insert(0) += (i % 10) + 1;
            }
        }
    }

    // Run 1: Normal TwoStage (cap = 1000 > 16 groups -> no escalation).
    let coord = Arc::new(ParCoordinator::new(
        ParShape::new(ParStrategy::TwoStage, nworkers, 4, 2),
        &granules,
    )?);
    let sync = StdParSync::new(nworkers);
    let mut collected: Vec<GroupRow> = Vec::new();
    let mut emitters = 0usize;

    std::thread::scope(|s| -> Result<(), SiftError> {
        let mut handles = Vec::new();
        for _ in 0..nworkers {
            let c = Arc::clone(&coord);
            let sy = sync.clone_handle();
            let sp = spec.clone();
            handles.push(s.spawn(move || {
                let host = MemHost::new();
                c.run_two_stage_worker(&host, &sy, &sp, Some(1000), |m| {
                    let mut out = Vec::new();
                    for g in m.first..(m.first + m.n) {
                        out.push(make_granule_batch(m.part, g, 16)?);
                    }
                    Ok(out)
                })
            }));
        }
        for h in handles {
            let rows = h.join().map_err(|_| SiftError::Panic {
                msg: "worker thread panicked".to_owned(),
            })??;
            if !rows.is_empty() {
                emitters += 1;
                collected.extend(rows);
            }
        }
        Ok(())
    })?;

    assert!(!coord.hdr.is_escalated());
    assert_eq!(emitters, 1); // Only the keeper emits in TwoStage.
    assert_eq!(collected.len(), 16);
    for r in &collected {
        let GroupVal::I32(k) = r.keys[0] else {
            return Err(SiftError::Invariant {
                msg: "expected I32 key".to_owned(),
            });
        };
        assert_eq!(r.aggs[0], GroupVal::I64(expected_cnt[&k]));
        assert_eq!(r.aggs[1], GroupVal::I64(expected_sum[&k]));
    }

    // Run 2: Tight escalate_cap = 4 -> triggers seamless escalation to RadixGrouped!
    let coord2 = Arc::new(ParCoordinator::new(
        ParShape::new(ParStrategy::TwoStage, nworkers, 4, 2),
        &granules,
    )?);
    let sync2 = StdParSync::new(nworkers);
    let mut collected2: Vec<GroupRow> = Vec::new();

    std::thread::scope(|s| -> Result<(), SiftError> {
        let mut handles = Vec::new();
        for _ in 0..nworkers {
            let c = Arc::clone(&coord2);
            let sy = sync2.clone_handle();
            let sp = spec.clone();
            handles.push(s.spawn(move || {
                let host = MemHost::new();
                c.run_two_stage_worker(&host, &sy, &sp, Some(4), |m| {
                    let mut out = Vec::new();
                    for g in m.first..(m.first + m.n) {
                        out.push(make_granule_batch(m.part, g, 16)?);
                    }
                    Ok(out)
                })
            }));
        }
        for h in handles {
            let rows = h.join().map_err(|_| SiftError::Panic {
                msg: "worker thread panicked".to_owned(),
            })??;
            collected2.extend(rows);
        }
        Ok(())
    })?;

    assert!(coord2.hdr.is_escalated());
    assert_eq!(collected2.len(), 16);
    for r in &collected2 {
        let GroupVal::I32(k) = r.keys[0] else {
            return Err(SiftError::Invariant {
                msg: "expected I32 key".to_owned(),
            });
        };
        assert_eq!(r.aggs[0], GroupVal::I64(expected_cnt[&k]));
        assert_eq!(r.aggs[1], GroupVal::I64(expected_sum[&k]));
    }
    Ok(())
}

#[test]
fn parallel_radix_grouped_distinct_rows_and_star_win_helpers() -> Result<(), SiftError> {
    let nworkers = 4usize;
    let granules = [6u32, 6u32, 6u32, 6u32];

    // 1. RadixGrouped with tight memory budget to force partition spill & zero-duplicate emit.
    let mut shape = ParShape::new(ParStrategy::RadixGrouped, nworkers, 4, 2);
    shape.mem_budget = 64 * 1024;
    let coord = Arc::new(ParCoordinator::new(shape, &granules)?);

    // Publish shared star dimension table across all workers.
    let mut star_dim = StarDimTable::new(vec![VecTag::I32], vec![0], vec![false]);
    let dim_b = TupleBatch::from_rows(&[VecTag::I32], &[vec![GroupVal::I32(1)]])?;
    star_dim.insert_batch(&dim_b)?;
    coord.publish_star(ParStarPub::publish(vec![star_dim]))?;

    let spec = GroupSpec::new(vec![KeySpec::i32_col(0)], vec![AggCallSpec::count_star()]);
    let sync = StdParSync::new(nworkers);
    let mut all_rows = Vec::new();
    std::thread::scope(|s| -> Result<(), SiftError> {
        let mut handles = Vec::new();
        for _ in 0..nworkers {
            let c = Arc::clone(&coord);
            let sy = sync.clone_handle();
            let sp = spec.clone();
            handles.push(s.spawn(move || {
                let host = MemHost::new();
                assert_eq!(c.star().map(|p| p.len()), Some(1));
                c.run_radix_grouped_worker(&host, &sy, &sp, |m| {
                    let mut out = Vec::new();
                    for g in m.first..(m.first + m.n) {
                        out.push(make_granule_batch(m.part, g, 128)?);
                    }
                    Ok(out)
                })
            }));
        }
        for h in handles {
            all_rows.extend(h.join().map_err(|_| SiftError::Panic {
                msg: "radix worker panicked".to_owned(),
            })??);
        }
        Ok(())
    })?;
    assert_eq!(all_rows.len(), 128);
    let total_rows: i64 = all_rows.iter().filter_map(|r| r.aggs[0].as_i64()).sum();
    assert_eq!(total_rows, 24 * 64);
    assert_eq!(coord.aggregate_stats().grans_scanned, 24);

    // 2. RadixUngroupedDist: exact distinct count & sum across 4 threads.
    let mut dshape = ParShape::new(ParStrategy::RadixUngroupedDist, nworkers, 4, 1);
    dshape.n_dist = 1;
    let dcoord = Arc::new(ParCoordinator::new(dshape, &granules)?);
    let dsync = StdParSync::new(nworkers);
    let mut dist_results = Vec::new();
    std::thread::scope(|s| -> Result<(), SiftError> {
        let mut handles = Vec::new();
        for _ in 0..nworkers {
            let c = Arc::clone(&dcoord);
            let sy = dsync.clone_handle();
            handles.push(s.spawn(move || {
                let host = MemHost::new();
                c.run_radix_ungrouped_dist_worker(&host, &sy, 0, |m| {
                    let mut out = Vec::new();
                    for g in m.first..(m.first + m.n) {
                        out.push(make_granule_batch(m.part, g, 50)?);
                    }
                    Ok(out)
                })
            }));
        }
        for h in handles {
            if let Some(res) = h.join().map_err(|_| SiftError::Panic {
                msg: "dist worker panicked".to_owned(),
            })?? {
                dist_results.push(res);
            }
        }
        Ok(())
    })?;
    assert_eq!(dist_results.len(), 1);
    // Distinct values 0..50 -> count = 50, sum = 49 * 50 / 2 = 1225.
    assert_eq!(dist_results[0], (50, 1225));

    // 3. Rows strategy: parallel bounded Top-N with shared theta.
    let rcoord = Arc::new(ParCoordinator::new(
        ParShape::new(ParStrategy::Rows, nworkers, 4, 0),
        &granules,
    )?);
    let rsync = StdParSync::new(nworkers);
    let tspec = SiftTournSpec::new(&[TournKeyOrder::desc()], 0, 5, false);
    let mut top_winners = Vec::new();
    std::thread::scope(|s| -> Result<(), SiftError> {
        let mut handles = Vec::new();
        for _ in 0..nworkers {
            let c = Arc::clone(&rcoord);
            let sy = rsync.clone_handle();
            handles.push(s.spawn(move || {
                let host = MemHost::new();
                c.run_rows_topn_worker(&host, &sy, tspec, |m| {
                    let mut rows = Vec::new();
                    for g in m.first..(m.first + m.n) {
                        let score = i64::from(m.part) * 100 + i64::from(g);
                        rows.push(TopNWinRow::new(&[Some(score)], score as u64));
                    }
                    Ok(rows)
                })
            }));
        }
        for h in handles {
            if let Some(w) = h.join().map_err(|_| SiftError::Panic {
                msg: "rows worker panicked".to_owned(),
            })?? {
                top_winners = w;
            }
        }
        Ok(())
    })?;
    let scores: Vec<i64> = top_winners.iter().map(|w| w.key[0]).collect();
    assert_eq!(scores, vec![305, 304, 303, 302, 301]);
    assert!(rcoord.queue.theta_load() > 0);

    // 4. Parallel window partitioner: scatter & disjoint bucket claiming.
    let pwin = ParWinPartitioner::new(8);
    for i in 0..40i32 {
        pwin.scatter_row(
            vec![GroupVal::I32(i % 4), GroupVal::I64(i64::from(i))],
            &[0],
        )?;
    }
    let mut claimed_rows = 0usize;
    while let Some(bucket) = pwin.claim_bucket()? {
        claimed_rows += bucket.len();
    }
    assert_eq!(claimed_rows, 40);
    Ok(())
}
