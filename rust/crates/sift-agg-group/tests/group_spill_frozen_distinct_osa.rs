//! Tests for safe `FrozenRowSpill` with `BatchCol::ElidedByZoneProof` columns,
//! RAII `GroupFilterProofGuard`, `COUNT`/`SUM`/`AVG(DISTINCT)` fast+spilled
//! phase machine, and ordered-set / T-Digest (`OSA`) aggregates.

use std::collections::{HashMap, HashSet};

use sift_agg_group::{
    AggCallSpec, AggGroup, AggKind, GroupSpec, GroupVal, KeySpec, SortKeySpec, TDigest,
};
use sift_host::{MemHost, SiftError};
use sift_vec::{
    BatchCol, BatchSel, ColData, ColVec, FilterClause, FilterPred, FilterProofMask, PredOp,
    ScanBatch, VecTag,
};

#[test]
fn frozen_row_spill_materializes_zone_elided_filter_column_and_guard_resets()
-> Result<(), SiftError> {
    let host = MemHost::new();

    // Query: SELECT k, SUM(v) FILTER (WHERE flag = 1) FROM t GROUP BY k
    // Column 0: k (i32)
    // Column 1: v (i64)
    // Column 2: flag (i32) -- elided by granule zone proof during active batch!
    let mut spec = GroupSpec::new(
        vec![KeySpec::i32_col(0)],
        vec![AggCallSpec::sum(1, VecTag::I64).with_filter(0)],
    );
    spec.filters = vec![FilterClause::new(vec![FilterPred::cmp_i64(
        2,
        PredOp::Eq,
        1,
    )])];
    spec.enable_compact = false;
    spec.order_by = vec![SortKeySpec::asc_key(0)];

    let mut grp = AggGroup::new(spec)?;

    // Verify RAII GroupFilterProofGuard restores filter_all_true to NONE on drop!
    {
        let guard = grp.enter_filter_proof(FilterProofMask::NONE.with_clause(0));
        assert!(guard.active_proof().contains_clause(0));
    }
    assert_eq!(grp.filter_all_true(), FilterProofMask::NONE);

    // Batch 1 (not frozen): seed group k=1 with flag=1 proven all-true by zone map!
    // Column 2 is `ElidedByZoneProof` and MUST NOT be loaded when table is not frozen.
    let k1 = [1i32, 1];
    let v1 = [10i64, 20];
    let mut b1 = ScanBatch::new(
        BatchSel::all(2),
        vec![
            BatchCol::ready(ColVec::all_valid(ColData::I32(&k1), 2)),
            BatchCol::ready(ColVec::all_valid(ColData::I64(&v1), 2)),
            BatchCol::elided(FilterProofMask::NONE.with_clause(0), 2, VecTag::I32),
        ],
    );
    let mut loader_calls_b1 = 0u32;
    {
        let mut g = b1.enter_filter_proof(FilterProofMask::NONE.with_clause(0));
        grp.update(&host, g.batch_mut(), |col_id, _tag| {
            loader_calls_b1 += 1;
            Err(SiftError::Invariant {
                msg: format!("elided col {col_id} should not be loaded while zone proof holds and not diverted"),
            })
        })?;
    }
    assert_eq!(loader_calls_b1, 0);
    assert_eq!(b1.filter_all_true(), FilterProofMask::NONE);

    // Freeze table (only k=1 is resident; k=2 and k=3 will divert to FrozenRowSpill!).
    grp.freeze(vec![VecTag::I32, VecTag::I64, VecTag::I32], vec![0, 0, 0]);

    // Batch 2: k=1 (resident) + k=2, k=3 (diverted).
    // Column 2 is STILL `ElidedByZoneProof` when entering `update`!
    // `FrozenRowSpill::divert_rows` MUST materialize column 2 via `loader` before serializing,
    // so replay (which runs with `FilterProofMask::NONE`) evaluates `flag = 1` cleanly!
    let k2 = [1i32, 2, 2, 3];
    let v2 = [5i64, 100, 200, 77];
    let actual_flag = [1i32, 1, 0, 1]; // Notice row 2 (k=2, v=200) has flag=0 when materialized!
    let mut b2 = ScanBatch::new(
        BatchSel::all(4),
        vec![
            BatchCol::ready(ColVec::all_valid(ColData::I32(&k2), 4)),
            BatchCol::ready(ColVec::all_valid(ColData::I64(&v2), 4)),
            BatchCol::elided(FilterProofMask::NONE.with_clause(0), 2, VecTag::I32),
        ],
    );
    let mut loader_calls_b2 = 0u32;
    {
        let mut g = b2.enter_filter_proof(FilterProofMask::NONE.with_clause(0));
        grp.update(&host, g.batch_mut(), |col_id, tag| {
            assert_eq!(col_id, 2);
            assert_eq!(tag, VecTag::I32);
            loader_calls_b2 += 1;
            Ok(ColVec::all_valid(ColData::I32(&actual_flag), 4))
        })?;
    }
    assert_eq!(loader_calls_b2, 1);
    assert_eq!(grp.stats().frozen_rows_diverted, 3);
    assert_eq!(grp.stats().frozen_cols_materialized, 1);

    let rows = grp.finalize(&host)?;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].keys, vec![GroupVal::I32(1)]);
    assert_eq!(rows[0].aggs[0], GroupVal::I64(35)); // 10 + 20 + 5
    assert_eq!(rows[1].keys, vec![GroupVal::I32(2)]);
    assert_eq!(rows[1].aggs[0], GroupVal::I64(100)); // row 2 (flag=0) filtered out on replay!
    assert_eq!(rows[2].keys, vec![GroupVal::I32(3)]);
    assert_eq!(rows[2].aggs[0], GroupVal::I64(77));
    Ok(())
}

#[test]
fn count_sum_avg_distinct_fast_and_spilled_phases_match_exact_reference() -> Result<(), SiftError> {
    let host = MemHost::new();

    for &budget in &[4 * 1024 * 1024usize, 18 * 1024usize] {
        let mut spec = GroupSpec::new(
            vec![KeySpec::i32_col(0)],
            vec![
                AggCallSpec::count_distinct(1, VecTag::I64),
                AggCallSpec::sum_distinct(1, VecTag::I64),
                AggCallSpec::avg_distinct(1, VecTag::I64),
            ],
        );
        spec.budget_bytes = budget;
        spec.twolevel_threshold = 32;
        spec.order_by = vec![SortKeySpec::asc_key(0)];

        let mut grp = AggGroup::new(spec)?;
        let mut ref_sets: HashMap<i32, HashSet<i64>> = HashMap::new();

        for b in 0..5i32 {
            let n = 400usize;
            let mut ks = Vec::with_capacity(n);
            let mut vs = Vec::with_capacity(n);
            for i in 0..n {
                let k = (b * 13 + i as i32) % 80;
                let v = i64::from((i * 7 + b as usize * 3) as i32 % 19);
                ks.push(k);
                vs.push(v);
                ref_sets.entry(k).or_default().insert(v);
            }
            let mut batch = ScanBatch::new(
                BatchSel::all(n as u16),
                vec![
                    BatchCol::ready(ColVec::all_valid(ColData::I32(&ks), n as u16)),
                    BatchCol::ready(ColVec::all_valid(ColData::I64(&vs), n as u16)),
                ],
            );
            grp.update(&host, &mut batch, |_, _| {
                Err(SiftError::Invariant {
                    msg: "no elided cols".to_owned(),
                })
            })?;
        }

        let rows = grp.finalize(&host)?;
        assert_eq!(rows.len(), ref_sets.len());
        for row in rows {
            let GroupVal::I32(k) = row.keys[0] else {
                return Err(SiftError::Invariant {
                    msg: "expected i32 key".to_owned(),
                });
            };
            let set = &ref_sets[&k];
            let ec = set.len() as i64;
            let es: i64 = set.iter().copied().sum();
            let eavg = (es as f64) / (ec as f64);
            assert_eq!(row.aggs[0], GroupVal::I64(ec));
            assert_eq!(row.aggs[1], GroupVal::I64(es));
            if let GroupVal::F64(a) = row.aggs[2] {
                assert!((a - eavg).abs() < 1e-12);
            } else {
                return Err(SiftError::Invariant {
                    msg: "expected f64 avg_distinct".to_owned(),
                });
            }
        }
    }
    Ok(())
}

#[test]
fn osa_mode_percentile_disc_cont_rank_and_tdigest_parity() -> Result<(), SiftError> {
    let host = MemHost::new();

    // Input for single group k=1: [10, 20, 20, 30, 30, 40]
    // - mode ASC: tie between 20 (2) and 30 (2) -> 20 wins
    // - mode DESC: tie between 20 (2) and 30 (2) -> 30 wins
    // - percentile_disc(0.5): ceil(0.5*6)=3 -> 1-based 3rd elem = 20
    // - percentile_cont(0.5): idx = 0.5*5 = 2.5 -> lerp(20, 30, 0.5) = 25.0
    // - rank(25): 3 elements < 25 -> rank = 4
    // - dense_rank(25): 2 distinct elements < 25 ({10, 20}) -> dense_rank = 3
    let mut spec = GroupSpec::new(
        vec![KeySpec::i32_col(0)],
        vec![
            AggCallSpec::osa(AggKind::Mode, 1, VecTag::I64).with_desc(false),
            AggCallSpec::osa(AggKind::Mode, 1, VecTag::I64).with_desc(true),
            AggCallSpec::osa(AggKind::PercentileDisc, 1, VecTag::I64).with_fraction(0.5),
            AggCallSpec::osa(AggKind::PercentileCont, 1, VecTag::I64).with_fraction(0.5),
            AggCallSpec::osa(AggKind::Rank, 1, VecTag::I64).with_hypothetical(GroupVal::I64(25)),
            AggCallSpec::osa(AggKind::DenseRank, 1, VecTag::I64)
                .with_hypothetical(GroupVal::I64(25)),
            AggCallSpec::osa(AggKind::ApproxPercentileCont, 1, VecTag::I64).with_fraction(0.5),
        ],
    );
    spec.enable_compact = false;

    let ks = [1i32; 6];
    let vs = [30i64, 10, 40, 20, 30, 20];
    let mut batch = ScanBatch::new(
        BatchSel::all(6),
        vec![
            BatchCol::ready(ColVec::all_valid(ColData::I32(&ks), 6)),
            BatchCol::ready(ColVec::all_valid(ColData::I64(&vs), 6)),
        ],
    );
    let mut grp = AggGroup::new(spec)?;
    grp.update(&host, &mut batch, |_, _| {
        Err(SiftError::Invariant {
            msg: "no elided cols".to_owned(),
        })
    })?;
    let rows = grp.finalize(&host)?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].aggs[0], GroupVal::I64(20));
    assert_eq!(rows[0].aggs[1], GroupVal::I64(30));
    assert_eq!(rows[0].aggs[2], GroupVal::I64(20));
    assert_eq!(rows[0].aggs[3], GroupVal::F64(25.0));
    assert_eq!(rows[0].aggs[4], GroupVal::I64(4));
    assert_eq!(rows[0].aggs[5], GroupVal::I64(3));
    if let GroupVal::F64(approx_p50) = rows[0].aggs[6] {
        assert!((approx_p50 - 25.0).abs() <= 5.0);
    }

    // Streaming T-Digest accuracy, merge associativity, ±Inf/NaN, and TDG1 wire round-trip.
    let mut td_a = TDigest::new(200.0);
    let mut td_b = TDigest::new(200.0);
    for i in 0..10_000 {
        let x = i as f64;
        if i % 2 == 0 {
            td_a.add(x);
        } else {
            td_b.add(x);
        }
    }
    td_a.merge(&td_b);
    assert_eq!(td_a.count(), 10_000);
    let p50 = td_a.quantile(0.5).unwrap_or(f64::NAN);
    let p95 = td_a.quantile(0.95).unwrap_or(f64::NAN);
    let p99 = td_a.quantile(0.99).unwrap_or(f64::NAN);
    assert!((p50 - 5000.0).abs() < 40.0, "p50={p50}");
    assert!((p95 - 9500.0).abs() < 40.0, "p95={p95}");
    assert!((p99 - 9900.0).abs() < 30.0, "p99={p99}");
    assert_eq!(td_a.quantile(0.0), Some(0.0));
    assert_eq!(td_a.quantile(1.0), Some(9999.0));

    // Wire encode/decode round-trip (including special values).
    td_a.add(f64::NEG_INFINITY);
    td_a.add(f64::INFINITY);
    td_a.add(f64::NAN);
    let wire = td_a.encode();
    let mut decoded = TDigest::decode(&wire)?;
    assert_eq!(decoded.count(), 10_003);
    assert_eq!(decoded.quantile(0.0), Some(f64::NEG_INFINITY));
    assert!(decoded.quantile(1.0).is_some_and(f64::is_nan));
    assert!((decoded.disc(0.5).unwrap_or(0.0) - p50).abs() < 100.0);
    Ok(())
}
