//! Behavioral tests for `SiftTournament` / `TopNEngine`, `SiftWindowEngine`
//! (rolling frames, `partsort`, spill, `date_bin`), `AggFirstEngine` (`DISTINCT ON` + spill),
//! `SiftStreamEngine`, `SiftSweepEngine`, `ColScanEngine`, `SipFilter` / `SipExecEngine`,
//! and `TSeriesFastEngine`.

use std::collections::HashMap;

use sift_agg_exec::{
    AggFirstEngine, ChildId, ColScanEngine, ColScanSpec, DateBin, DateBinStatus, FirstSpec,
    PollEngine, SIP_ADAPT_WARMUP_BATCHES, SIP_REPROBE_GRANULES, SiftStreamEngine, SiftStreamSpec,
    SiftSweepEngine, SiftSweepSpec, SiftTournSpec, SiftTournament, SiftWindowEngine,
    SiftWindowSpec, SipExecEngine, SipFilter, SipProbeState, SipStats, StepAction, SweepUnit,
    TSeriesFastEngine, TopNEngine, TopNEngineSpec, TopNWinRow, TournBound, TournKeyOrder,
    TournUnitKind, TupleBatch, WinBoundKind, WinExcludeKind, WinFrame, WinFrameMode, WinFuncKind,
    WinFuncSpec, WinSortKey, WinTopKCond, f64_order_i64, numavg_exact,
};
use sift_agg_group::{AggCallSpec, GroupRow, GroupSpec, GroupVal, KeySpec};
use sift_host::{MemHost, SiftError};
use sift_vec::{BitMask2048, FilterClause, FilterPred, Interval16, PredOp, VecTag};

fn drive_single<E: PollEngine>(
    engine: &mut E,
    host: &MemHost,
    batches: &[TupleBatch],
) -> Result<Vec<GroupRow>, SiftError> {
    let mut idx = 0usize;
    let mut out = Vec::new();
    loop {
        match engine.step(host)? {
            StepAction::NeedChildBatch { child_id, .. } => {
                let b = batches.get(idx).cloned().unwrap_or_else(TupleBatch::eof);
                if !b.eof {
                    idx += 1;
                }
                engine.push_child_batch(child_id, b)?;
            }
            StepAction::EmitRows(eb) => out.extend(eb.rows),
            StepAction::Done => break,
            other => {
                return Err(SiftError::Invariant {
                    msg: format!("unexpected action: {other:?}"),
                });
            }
        }
    }
    Ok(out)
}

#[test]
fn topn_tournament_with_ties_offset_and_zone_pruning() -> Result<(), SiftError> {
    // 1. Direct SiftTournament zone pruning + WITH TIES + OFFSET.
    let spec = SiftTournSpec::new(&[TournKeyOrder::asc()], 1, 2, true);
    let mut t = SiftTournament::new(spec);

    // Schedule 3 granules: g0 [10..20], g1 [5..15], g2 [100..200].
    assert!(t.push_unit(
        TournUnitKind::Granule,
        0,
        0,
        0,
        TournBound::range(10, 20),
        None
    ));
    assert!(t.push_unit(
        TournUnitKind::Granule,
        0,
        1,
        0,
        TournBound::range(5, 15),
        None
    ));
    assert!(t.push_unit(
        TournUnitKind::Granule,
        0,
        2,
        0,
        TournBound::range(100, 200),
        None
    ));

    // Best unit popped first is g1 (min=5).
    let Some(first_tok) = t.pop_unit() else {
        return Err(SiftError::Invariant {
            msg: "expected first unit".to_owned(),
        });
    };
    assert_eq!(first_tok.local_g, 1);

    // Feed rows: 5, 10, 10, 10 (fills keep=3 with theta=10, plus tie 10).
    for (i, v) in [5i64, 10, 10, 10].into_iter().enumerate() {
        assert!(t.offer(TopNWinRow::new(&[Some(v)], i as u64 + 1)));
    }
    assert_eq!(t.theta(), Some((10, false)));

    // g0 [10..20] can tie 10 (with_ties=true) so it pops; g2 [100..200] is zone-pruned!
    let Some(second_tok) = t.pop_unit() else {
        return Err(SiftError::Invariant {
            msg: "expected g0".to_owned(),
        });
    };
    assert_eq!(second_tok.local_g, 0);
    assert!(t.pop_unit().is_none());
    assert!(t.stats().early_terminated);
    assert_eq!(t.stats().granules_pruned, 1);

    // Finish: sorted = [5, 10, 10, 10]; OFFSET 1 LIMIT 2 WITH TIES -> [10, 10, 10]!
    let winners = t.finish();
    let vals: Vec<i64> = winners.iter().map(|w| w.key[0]).collect();
    assert_eq!(vals, vec![10, 10, 10]);

    // Float8 ordering check: -Inf < -1.0 < -0.0 == +0.0 < 1.0 < +Inf < NaN.
    assert!(f64_order_i64(f64::NEG_INFINITY) < f64_order_i64(-1.0));
    assert_eq!(f64_order_i64(-0.0), f64_order_i64(0.0));
    assert!(f64_order_i64(f64::INFINITY) < f64_order_i64(f64::NAN));

    // 2. Pollable TopNEngine test.
    let host = MemHost::new();
    let tags = [VecTag::I64, VecTag::Str];
    let b = TupleBatch::from_rows(
        &tags,
        &[
            vec![GroupVal::I64(30), GroupVal::Bytes(b"c".to_vec())],
            vec![GroupVal::I64(10), GroupVal::Bytes(b"a".to_vec())],
            vec![GroupVal::I64(20), GroupVal::Bytes(b"b".to_vec())],
            vec![GroupVal::I64(20), GroupVal::Bytes(b"b2".to_vec())],
        ],
    )?;
    let mut engine = TopNEngine::new(TopNEngineSpec {
        child_id: 0,
        tourn_spec: SiftTournSpec::new(&[TournKeyOrder::asc()], 0, 2, true),
        key_cols: vec![0],
        payload_cols: vec![1],
        where_clause: None,
        emit_chunk_rows: 16,
    });
    let rows = drive_single(&mut engine, &host, &[b])?;
    assert_eq!(rows.len(), 3); // 10, 20, 20 (tie retained)
    assert_eq!(rows[0].keys, vec![GroupVal::I64(10)]);
    Ok(())
}

#[test]
fn window_engine_rolling_frames_partsort_spill_and_datebin() -> Result<(), SiftError> {
    let host = MemHost::new();

    // 1. Streaming rolling ROWS frame + RANK + DENSE_RANK + LAG + EXCLUDE CURRENT ROW + partsort spill.
    // Input unsorted within partition 1, sorted by partition key (col 0).
    let tags = [VecTag::I32, VecTag::I64, VecTag::I64]; // [part, ord, val]
    let mut input_rows = Vec::new();
    for i in (0..60i64).rev() {
        input_rows.push(vec![
            GroupVal::I32(1),
            GroupVal::I64(i / 2), // creates 2-row peer groups
            GroupVal::I64(i + 1),
        ]);
    }
    let batch = TupleBatch::from_rows(&tags, &input_rows)?;

    let rolling_frame = WinFrame {
        mode: WinFrameMode::Rows,
        start_kind: WinBoundKind::OffsetPreceding,
        end_kind: WinBoundKind::CurrentRow,
        exclude: WinExcludeKind::None,
        start_off: 1,
        end_off: 0,
    };
    let excl_frame = WinFrame {
        mode: WinFrameMode::Range,
        start_kind: WinBoundKind::CurrentRow,
        end_kind: WinBoundKind::CurrentRow,
        exclude: WinExcludeKind::CurrentRow,
        start_off: 0,
        end_off: 0,
    };

    let mut wspec = SiftWindowSpec::streaming(
        0,
        vec![0],
        vec![WinSortKey::asc(1)],
        vec![
            WinFuncSpec::rank_fn(WinFuncKind::RowNumber),
            WinFuncSpec::rank_fn(WinFuncKind::Rank),
            WinFuncSpec::rank_fn(WinFuncKind::DenseRank),
            WinFuncSpec::agg(WinFuncKind::Sum, Some(2), rolling_frame),
            WinFuncSpec::agg(WinFuncKind::CountStar, None, excl_frame),
            WinFuncSpec::lag(2, 1, GroupVal::I64(-1)),
        ],
    );
    wspec.partsort = true;
    wspec.sort_budget_bytes = 4096; // force PartSort spill & k-way merge!
    wspec.topk = Some(WinTopKCond { func_idx: 0, k: 4 });

    let mut engine = SiftWindowEngine::new(wspec);
    let rows = drive_single(&mut engine, &host, &[batch])?;
    assert!(engine.spilled_runs > 0);
    assert_eq!(rows.len(), 4); // Top-K early stop at ROW_NUMBER <= 4
    // Row 0: ord=0, rn=1, rank=1, dense_rank=1, rolling_sum=val0, excl_cur_peer_cnt=1, lag=-1
    assert_eq!(rows[0].aggs[0], GroupVal::I64(1));
    assert_eq!(rows[0].aggs[1], GroupVal::I64(1));
    assert_eq!(rows[0].aggs[2], GroupVal::I64(1));
    assert_eq!(rows[0].aggs[4], GroupVal::I64(1)); // peer group of 2 excluding self => 1
    assert_eq!(rows[0].aggs[5], GroupVal::I64(-1));
    // Row 2: ord=1 -> rank=3, dense_rank=2
    assert_eq!(rows[2].aggs[1], GroupVal::I64(3));
    assert_eq!(rows[2].aggs[2], GroupVal::I64(2));

    // 2. DateBin + error checks + exact 128-bit numeric avg.
    let bad_month = DateBin::from_interval(
        Interval16 {
            time: 0,
            day: 0,
            month: 1,
        },
        0,
    );
    assert_eq!(bad_month.stride_status, DateBinStatus::StrideMonths);
    let bad_zero = DateBin::fixed_us(0, 0);
    assert_eq!(bad_zero.stride_status, DateBinStatus::StrideNotPositive);

    let bin5m = DateBin::fixed_us(300_000_000, 0);
    assert_eq!(bin5m.eval_one(300_000_001).ok(), Some(300_000_000));
    assert_eq!(bin5m.eval_one(-1).ok(), Some(-300_000_000));

    let Some(avg) = numavg_exact(10, 4, 0) else {
        return Err(SiftError::Invariant {
            msg: "numavg_exact returned None".to_owned(),
        });
    };
    assert!(!avg.neg);
    assert_eq!(avg.scale, 16);
    assert_eq!(avg.mag, 25_000_000_000_000_000);
    Ok(())
}

#[test]
fn agg_first_distinct_on_with_spill_and_tie_break() -> Result<(), SiftError> {
    let host = MemHost::new();
    let tags = [VecTag::I32, VecTag::I64, VecTag::I64]; // [grp, score, seq_tag]
    let mut rows = Vec::new();
    for g in 0..80i32 {
        rows.push(vec![GroupVal::I32(g), GroupVal::I64(50), GroupVal::I64(1)]);
        rows.push(vec![GroupVal::I32(g), GroupVal::I64(10), GroupVal::I64(2)]);
        // Tie on best score=10: first-seen (seq_tag=2) must win over seq_tag=3!
        rows.push(vec![GroupVal::I32(g), GroupVal::I64(10), GroupVal::I64(3)]);
    }
    let batch = TupleBatch::from_rows(&tags, &rows)?;

    // Tight budget forces multi-pass spill!
    let spec = FirstSpec::new(0, vec![0], vec![WinSortKey::asc(1)]).with_budget(1024);
    let mut engine = AggFirstEngine::new(spec);
    let out = drive_single(&mut engine, &host, &[batch])?;

    assert_eq!(out.len(), 80);
    assert!(engine.stats().passes > 1);
    assert!(engine.stats().spilled_rows > 0);
    for r in &out {
        assert_eq!(r.aggs[1], GroupVal::I64(10));
        assert_eq!(r.aggs[2], GroupVal::I64(2));
    }
    Ok(())
}

#[test]
fn stream_tseries_sweep_colscan_and_sip_exec() -> Result<(), SiftError> {
    let host = MemHost::new();

    // 1. SiftStreamEngine + TSeriesFastEngine with 1-hour DateBin.
    let ts_tags = [VecTag::I64, VecTag::I64];
    let hr = 3_600_000_000i64;
    let ts_batch = TupleBatch::from_rows(
        &ts_tags,
        &[
            vec![GroupVal::I64(100), GroupVal::I64(5)],
            vec![GroupVal::I64(hr - 1), GroupVal::I64(7)],
            vec![GroupVal::I64(hr + 10), GroupVal::I64(20)],
        ],
    )?;
    let mut tseries = TSeriesFastEngine::new(
        0,
        0,
        &[],
        DateBin::fixed_us(hr, 0),
        vec![AggCallSpec::sum(1, VecTag::I64)],
    );
    let ts_out = drive_single(&mut tseries, &host, std::slice::from_ref(&ts_batch))?;
    assert_eq!(ts_out.len(), 2);
    assert_eq!(ts_out[0].keys, vec![GroupVal::I64(0)]);
    assert_eq!(ts_out[0].aggs[0], GroupVal::I64(12));
    assert_eq!(ts_out[1].keys, vec![GroupVal::I64(hr)]);
    assert_eq!(ts_out[1].aggs[0], GroupVal::I64(20));

    // Also test SiftStreamEngine with a FILTER clause.
    let sspec = SiftStreamSpec::new(
        0,
        vec![0],
        vec![AggCallSpec::sum(1, VecTag::I64).with_filter(0)],
    )
    .with_filters(vec![FilterClause::new(vec![FilterPred::cmp_i64(
        1,
        PredOp::Gt,
        6,
    )])]);
    let mut stream = SiftStreamEngine::new(sspec);
    let s_out = drive_single(&mut stream, &host, &[ts_batch])?;
    assert_eq!(s_out.len(), 3);
    assert_eq!(s_out[0].aggs[0], GroupVal::Null);
    assert_eq!(s_out[1].aggs[0], GroupVal::I64(7));

    // 2. SiftSweepEngine over out-of-order zone units flushing finalized bands early.
    let u0 = TupleBatch::from_rows(
        &[VecTag::I64, VecTag::I64],
        &[vec![GroupVal::I64(20), GroupVal::I64(2)]],
    )?;
    let u1 = TupleBatch::from_rows(
        &[VecTag::I64, VecTag::I64],
        &[vec![GroupVal::I64(5), GroupVal::I64(10)]],
    )?;
    let mut sweep = SiftSweepEngine::new(SiftSweepSpec::new(
        vec![
            SweepUnit {
                child_id: 0,
                zmin: 20,
                zmax: 25,
            },
            SweepUnit {
                child_id: 1,
                zmin: 0,
                zmax: 10,
            },
        ],
        0,
        GroupSpec::new(
            vec![KeySpec::i64_col(0)],
            vec![AggCallSpec::sum(1, VecTag::I64)],
        ),
    ));
    let mut units: HashMap<ChildId, Vec<TupleBatch>> = HashMap::new();
    units.insert(0, vec![u0]);
    units.insert(1, vec![u1]);
    let mut cursors: HashMap<ChildId, usize> = HashMap::new();
    let mut sweep_out = Vec::new();
    loop {
        match sweep.step(&host)? {
            StepAction::NeedChildBatch { child_id, .. } => {
                let pos = cursors.entry(child_id).or_insert(0);
                let b = units
                    .get(&child_id)
                    .and_then(|v| v.get(*pos))
                    .cloned()
                    .unwrap_or_else(TupleBatch::eof);
                if !b.eof {
                    *pos += 1;
                }
                sweep.push_child_batch(child_id, b)?;
            }
            StepAction::EmitRows(eb) => sweep_out.extend(eb.rows),
            StepAction::Done => break,
            other => {
                return Err(SiftError::Invariant {
                    msg: format!("unexpected sweep action: {other:?}"),
                });
            }
        }
    }
    // Band for key=5 was flushed before unit 0 (key=20) was even finished!
    assert_eq!(sweep_out.len(), 2);
    assert_eq!(sweep_out[0].keys, vec![GroupVal::I64(5)]);
    assert_eq!(sweep_out[1].keys, vec![GroupVal::I64(20)]);
    assert_eq!(sweep.bands_flushed, 2);

    // 3. SipFilter exact + Bloom + adaptive EWMA auto-disable & periodic reprobe + SipExecEngine.
    let mut sip = SipFilter::new(10, 4096);
    sip.insert_i64(10);
    sip.insert_i64(20);
    sip.finalize();
    let mut sst = SipStats::default();
    assert!(!sip.probe_granule(11, 19, &mut sst)); // exact bisection prunes gap!
    assert!(sip.probe_granule(15, 25, &mut sst));
    assert_eq!(sst.granules_pruned, 1);

    // Adaptive auto-disable after warmup when hit rate = 1.0 > 0.70, then reprobe re-enables at 0.0 < 0.55.
    let mut pstate = SipProbeState::new();
    let hit_batch = TupleBatch::from_rows(
        &[VecTag::I64],
        &[vec![GroupVal::I64(10)], vec![GroupVal::I64(20)]],
    )?;
    for _ in 0..SIP_ADAPT_WARMUP_BATCHES {
        let mut m = BitMask2048::all_set(2);
        hit_batch.with_col_vecs(|cols| pstate.probe_vec_adapt(&sip, &cols[0], &mut m));
    }
    assert!(pstate.vec_disabled);
    assert_eq!(pstate.auto_disables, 1);

    for _ in 0..SIP_REPROBE_GRANULES {
        pstate.on_granule_end();
    }
    assert!(pstate.reprobing);
    let miss_batch = TupleBatch::from_rows(
        &[VecTag::I64],
        &[vec![GroupVal::I64(999)], vec![GroupVal::I64(888)]],
    )?;
    let mut m = BitMask2048::all_set(2);
    miss_batch.with_col_vecs(|cols| pstate.probe_vec_adapt(&sip, &cols[0], &mut m));
    pstate.on_granule_end();
    assert!(!pstate.vec_disabled);
    assert_eq!(pstate.auto_reenables, 1);

    // SipExecEngine end-to-end push-pull test + ColScanEngine test.
    let mut sip_exec = SipExecEngine::new(0, 1, 0, 0, 16, 4096);
    let mut sip_children = HashMap::new();
    sip_children.insert(0, vec![hit_batch]);
    sip_children.insert(
        1,
        vec![TupleBatch::from_rows(
            &[VecTag::I64],
            &[
                vec![GroupVal::I64(10)],
                vec![GroupVal::I64(999)],
                vec![GroupVal::I64(20)],
            ],
        )?],
    );
    let mut scurs: HashMap<ChildId, usize> = HashMap::new();
    let mut sip_rows = Vec::new();
    loop {
        match sip_exec.step(&host)? {
            StepAction::NeedChildBatch { child_id, .. } => {
                let pos = scurs.entry(child_id).or_insert(0);
                let b = sip_children
                    .get(&child_id)
                    .and_then(|v| v.get(*pos))
                    .cloned()
                    .unwrap_or_else(TupleBatch::eof);
                if !b.eof {
                    *pos += 1;
                }
                sip_exec.push_child_batch(child_id, b)?;
            }
            StepAction::EmitRows(eb) => sip_rows.extend(eb.rows),
            StepAction::Done => break,
            other => {
                return Err(SiftError::Invariant {
                    msg: format!("unexpected sip_exec action: {other:?}"),
                });
            }
        }
    }
    assert_eq!(sip_rows.len(), 2);

    let mut cspec = ColScanSpec::new(0, vec![0]);
    cspec.filters = vec![FilterClause::new(vec![FilterPred::cmp_i64(
        0,
        PredOp::Ge,
        15,
    )])];
    let mut cscan = ColScanEngine::new(cspec);
    let cbatch = TupleBatch::from_rows(
        &[VecTag::I64],
        &[vec![GroupVal::I64(10)], vec![GroupVal::I64(20)]],
    )?;
    let c_out = drive_single(&mut cscan, &host, &[cbatch])?;
    assert_eq!(c_out.len(), 1);
    assert_eq!(c_out[0].keys, vec![GroupVal::I64(20)]);
    Ok(())
}
