//! Behavioral push-pull `StepAction` tests for `SiftAggEngine`, `AggPipe`,
//! `UnkeyedDimCache` / `KeyedDimCache`, lazy `raise_jexpr` 3VL gate,
//! `VetState`, partition pruning & `rescan()`, and fused cohort arms.

use std::collections::HashMap;

use sift_agg_exec::{
    AggPipe, BatchRaiseMasks, ChildId, CohortArmSpec, DimJoinKind, KeyedDimCache, MemVisibility,
    PartitionBound, PartitionPruneRange, PartitionSpec, PgExprResult, PipeDimSpec, PipeGate,
    PipeRaiseSpec, PollEngine, SiftAggEngine, SiftAggEngineSpec, StepAction, TupleBatch,
    UnkeyedDimCache, VetState, VetWhy, pack_tid,
};
use sift_agg_group::{AggCallSpec, GroupRow, GroupSpec, GroupVal, KeySpec, SortKeySpec};
use sift_host::{MemHost, SiftError};
use sift_vec::{BitMask2048, FilterClause, FilterPred, PredOp, VecTag};

type PullLog = Vec<(ChildId, bool)>;

/// Generic control-flow-inverted driver simulating the C `CustomScan` shell.
fn drive_engine<E: PollEngine>(
    engine: &mut E,
    host: &MemHost,
    children: &HashMap<ChildId, Vec<TupleBatch>>,
) -> Result<(Vec<GroupRow>, PullLog), SiftError> {
    let mut cursors: HashMap<ChildId, usize> = HashMap::new();
    let mut pull_log = Vec::new();
    let mut out = Vec::new();
    loop {
        match engine.step(host)? {
            StepAction::NeedChildBatch {
                child_id,
                reset_child,
                ..
            } => {
                if reset_child {
                    cursors.insert(child_id, 0);
                }
                pull_log.push((child_id, reset_child));
                let pos = cursors.entry(child_id).or_insert(0);
                let batch = children
                    .get(&child_id)
                    .and_then(|v| v.get(*pos))
                    .cloned()
                    .unwrap_or_else(TupleBatch::eof);
                if !batch.eof {
                    *pos += 1;
                }
                engine.push_child_batch(child_id, batch)?;
            }
            StepAction::EmitRows(eb) => out.extend(eb.rows),
            StepAction::Done => break,
            other => {
                return Err(SiftError::Invariant {
                    msg: format!("unexpected StepAction in drive_engine: {other:?}"),
                });
            }
        }
    }
    Ok((out, pull_log))
}

#[test]
fn agg_engine_partition_pruning_rescan_and_fused_cohorts() -> Result<(), SiftError> {
    let host = MemHost::new();
    let tags = [VecTag::I32, VecTag::I64];

    // Partition 0: keys [0..=99], Partition 1: keys [100..=199], Partition 2: keys [200..=299].
    let p0 = TupleBatch::from_rows(
        &tags,
        &[
            vec![GroupVal::I32(10), GroupVal::I64(5)],
            vec![GroupVal::I32(20), GroupVal::I64(15)],
        ],
    )?;
    let p1 = TupleBatch::from_rows(
        &tags,
        &[
            vec![GroupVal::I32(110), GroupVal::I64(100)],
            vec![GroupVal::I32(120), GroupVal::I64(200)],
        ],
    )?;
    let p2 = TupleBatch::from_rows(&tags, &[vec![GroupVal::I32(250), GroupVal::I64(999)]])?;

    let mut children = HashMap::new();
    children.insert(0, vec![p0]);
    children.insert(1, vec![p1]);
    children.insert(2, vec![p2]);

    let mut arm0_spec = GroupSpec::new(
        vec![KeySpec::i32_col(0)],
        vec![AggCallSpec::sum(1, VecTag::I64)],
    );
    arm0_spec.order_by = vec![SortKeySpec::asc_key(0)];
    let arm1_spec = GroupSpec::new(vec![], vec![AggCallSpec::count_star()]);

    let mut spec = SiftAggEngineSpec::single_child(0, arm0_spec.clone());
    spec.partitions = vec![
        PartitionSpec::new(0, "p0", Some(PartitionBound::range(0, 99))),
        PartitionSpec::new(1, "p1", Some(PartitionBound::range(100, 199))),
        PartitionSpec::new(2, "p2", Some(PartitionBound::range(200, 299))),
    ];
    spec.prune_range = Some(PartitionPruneRange::new(0, 150));
    spec.cohort_arms = vec![
        CohortArmSpec::new(10, "by_key", arm0_spec),
        CohortArmSpec::new(20, "high_val", arm1_spec).with_filter(FilterClause::new(vec![
            FilterPred::cmp_i64(1, PredOp::Ge, 100),
        ])),
    ];

    let mut engine = SiftAggEngine::new(spec)?;
    let (rows1, pulls1) = drive_engine(&mut engine, &host, &children)?;
    // Partition 2 was pruned; only children 0 and 1 were polled.
    assert!(pulls1.iter().all(|&(cid, _)| cid != 2));
    assert_eq!(engine.stats().partitions_pruned, 1);

    let arm20_rows: Vec<&GroupRow> = rows1.iter().filter(|r| r.set_idx == 20).collect();
    assert_eq!(rows1.iter().filter(|r| r.set_idx == 10).count(), 4);
    assert_eq!(arm20_rows.len(), 1);
    assert_eq!(arm20_rows[0].aggs[0], GroupVal::I64(2));

    // Rescan with a new prune range targeting only partition 2!
    engine.rescan(Some(PartitionPruneRange::new(200, 299)))?;
    let (rows2, pulls2) = drive_engine(&mut engine, &host, &children)?;
    assert!(pulls2.iter().any(|&(cid, reset)| cid == 2 && reset));
    assert_eq!(engine.stats().rescan_count, 1);
    let arm10_r2: Vec<&GroupRow> = rows2.iter().filter(|r| r.set_idx == 10).collect();
    assert_eq!(arm10_r2.len(), 1);
    assert_eq!(arm10_r2[0].keys, vec![GroupVal::I32(250)]);
    assert_eq!(arm10_r2[0].aggs[0], GroupVal::I64(999));

    let txt = engine.explain(true).format_text();
    assert!(txt.contains("Sift Aggregate"));
    assert!(txt.contains("Cohort Arms: 2"));
    assert!(txt.contains("Rescans: 1"));
    Ok(())
}

#[test]
fn agg_pipe_inner_left_join_dim_caches_and_lazy_raise_jexpr() -> Result<(), SiftError> {
    let host = MemHost::new();

    // Fact schema: [fact_id(I32), dim_key(I32), val(I64), bad_col(I32)]
    let fact_tags = vec![VecTag::I32, VecTag::I32, VecTag::I64, VecTag::I32];
    // Dim 0 (INNER): [dim_key(I32), region(Str)]
    let dim0_tags = vec![VecTag::I32, VecTag::Str];
    // Dim 1 (LEFT): [dim_key(I32), bonus(I64)]
    let dim1_tags = vec![VecTag::I32, VecTag::I64];

    let dim0_batch = TupleBatch::from_rows(
        &dim0_tags,
        &[
            vec![GroupVal::I32(1), GroupVal::Bytes(b"NA".to_vec())],
            vec![GroupVal::I32(2), GroupVal::Bytes(b"EU".to_vec())],
        ],
    )?;
    let dim1_batch =
        TupleBatch::from_rows(&dim1_tags, &[vec![GroupVal::I32(1), GroupVal::I64(50)]])?;

    // Fact rows:
    // row 0: dim_key=99 (dropped by INNER dim0!) -> marked raising on bad_col, MUST NOT RAISE!
    // row 1: dim_key=1 (matches dim0="NA", dim1=50) -> clean
    // row 2: dim_key=2 (matches dim0="EU", dim1=NULL) -> marked raising on bad_col -> triggers lazy EvalPgExprBatch!
    let fact_batch = TupleBatch::from_rows(
        &fact_tags,
        &[
            vec![
                GroupVal::I32(100),
                GroupVal::I32(99),
                GroupVal::I64(10),
                GroupVal::Null,
            ],
            vec![
                GroupVal::I32(101),
                GroupVal::I32(1),
                GroupVal::I64(20),
                GroupVal::I32(7),
            ],
            vec![
                GroupVal::I32(102),
                GroupVal::I32(2),
                GroupVal::I64(30),
                GroupVal::Null,
            ],
        ],
    )?;

    let mut d0 = PipeDimSpec::inner(10, vec![1], vec![0], dim0_tags, vec![1]);
    d0.cache_identity = Some("dim_regions".to_owned());
    let d1 = PipeDimSpec::left(11, vec![1], vec![0], dim1_tags, vec![1]);
    // Joined slots: 0..4 fact, 4=region(Str), 5=bonus(I64), 6=lazy_jexpr(I64)
    let gate = PipeGate::new(vec![PipeRaiseSpec::lazy_jexpr(3, 42)]);
    let pipe = AggPipe::new(fact_tags, vec![d0, d1], None, gate);

    let mut gspec = GroupSpec::new(
        vec![KeySpec::str_col(4)],
        vec![
            AggCallSpec::sum(2, VecTag::I64),
            AggCallSpec::sum(5, VecTag::I64),
        ],
    );
    gspec.order_by = vec![SortKeySpec::asc_key(0)];

    let mut spec = SiftAggEngineSpec::single_child(0, gspec);
    spec.pipe = Some(pipe);
    let mut engine = SiftAggEngine::new(spec)?;
    engine.set_dim_cache(UnkeyedDimCache::new(64 * 1024), 7);

    // Mark rows 0 and 2 as raising on fact column 3.
    let mut raises = BatchRaiseMasks::new();
    let mut rmask = BitMask2048::ZERO;
    rmask.set(0);
    rmask.set(2);
    raises.set_col_mask(3, rmask);
    engine.set_next_batch_raises(raises);

    let mut children = HashMap::new();
    children.insert(0, vec![fact_batch]);
    children.insert(10, vec![dim0_batch]);
    children.insert(11, vec![dim1_batch]);

    let mut cursors: HashMap<ChildId, usize> = HashMap::new();
    let mut expr_calls = 0usize;
    let mut out = Vec::new();
    loop {
        match engine.step(&host)? {
            StepAction::NeedChildBatch { child_id, .. } => {
                let pos = cursors.entry(child_id).or_insert(0);
                let b = children
                    .get(&child_id)
                    .and_then(|v| v.get(*pos))
                    .cloned()
                    .unwrap_or_else(TupleBatch::eof);
                if !b.eof {
                    *pos += 1;
                }
                engine.push_child_batch(child_id, b)?;
            }
            StepAction::EvalPgExprBatch {
                expr_id,
                active_mask,
            } => {
                assert_eq!(expr_id, 42);
                expr_calls += 1;
                // Row 0 was eliminated by INNER join -> surviving joined rows are [row1 (idx 0), row2 (idx 1)].
                // Only joined row index 1 (original fact row 2) must be set in active_mask!
                assert!(!active_mask.get(0));
                assert!(active_mask.get(1));
                // Simulate short-circuiting jexpr that evaluates cleanly without raising!
                let col = sift_agg_exec::build_owned_col(
                    VecTag::I64,
                    &[vec![GroupVal::I64(1)], vec![GroupVal::Null]],
                    0,
                )?;
                engine.push_expr_result(expr_id, PgExprResult::ok(col))?;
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

    assert_eq!(expr_calls, 1);
    assert_eq!(out.len(), 2);
    // EU: sum(val)=30, sum(bonus)=NULL (unmatched LEFT dim1)
    assert_eq!(out[0].keys, vec![GroupVal::Bytes(b"EU".to_vec())]);
    assert_eq!(out[0].aggs[0], GroupVal::I64(30));
    assert_eq!(out[0].aggs[1], GroupVal::Null);
    // NA: sum(val)=20, sum(bonus)=50
    assert_eq!(out[1].keys, vec![GroupVal::Bytes(b"NA".to_vec())]);
    assert_eq!(out[1].aggs[0], GroupVal::I64(20));
    assert_eq!(out[1].aggs[1], GroupVal::I64(50));

    // Verify KeyedDimCache caching, negative lookup caching, and epoch invalidation.
    let mut kcache = KeyedDimCache::new("dim_keyed_1", 10, 16);
    assert!(kcache.get(&[GroupVal::I32(1)]).is_none());
    kcache.put(&[GroupVal::I32(1)], Some(vec![GroupVal::I64(99)]));
    kcache.put(&[GroupVal::I32(2)], None);
    assert_eq!(
        kcache.get(&[GroupVal::I32(1)]),
        Some(Some(&[GroupVal::I64(99)][..]))
    );
    assert_eq!(kcache.get(&[GroupVal::I32(2)]), Some(None));
    assert!(!kcache.check_epoch(11));
    assert!(kcache.is_empty());
    Ok(())
}

#[test]
fn pipe_direct_raise_gate_and_right_unmatched_and_vet_state() -> Result<(), SiftError> {
    // 1. Test direct raise lowest-row precedence + RIGHT unmatched dim rows.
    let fact_tags = vec![VecTag::I32];
    let dim_tags = vec![VecTag::I32, VecTag::I64];
    let mut pipe = AggPipe::new(
        fact_tags.clone(),
        vec![
            PipeDimSpec::inner(1, vec![0], vec![0], dim_tags.clone(), vec![1])
                .with_join_kind(DimJoinKind::Right),
        ],
        None,
        PipeGate::new(vec![PipeRaiseSpec::direct(0, "22012", "division by zero")]),
    );
    let dim_b = TupleBatch::from_rows(
        &dim_tags,
        &[
            vec![GroupVal::I32(1), GroupVal::I64(10)],
            vec![GroupVal::I32(2), GroupVal::I64(20)],
        ],
    )?;
    pipe.push_dim_batch(0, &dim_b)?;

    let fact_b = TupleBatch::from_rows(
        &fact_tags,
        &[vec![GroupVal::I32(1)], vec![GroupVal::I32(999)]],
    )?;
    let mut raises = BatchRaiseMasks::new();
    let mut rm = BitMask2048::ZERO;
    rm.set(0);
    rm.set(1);
    raises.set_col_mask(0, rm);
    let out = pipe.run_batch(&fact_b, &raises)?;
    let Some(err) = out.raised else {
        return Err(SiftError::Invariant {
            msg: "expected direct raise on surviving joined row 0".to_owned(),
        });
    };
    assert_eq!(err.row, 0);
    assert_eq!(err.sqlstate, "22012");

    // Unmatched RIGHT dim row (key=2, payload=20) emits with NULL fact column.
    let unmatched = pipe.finish_unmatched()?;
    assert_eq!(unmatched.len(), 1);
    assert_eq!(
        unmatched[0].to_rows(),
        vec![vec![GroupVal::Null, GroupVal::I64(20)]]
    );

    // 2. Test VetState: all-visible skip, dead TID removal, broken VM fence, and HOT tid_range_mask.
    let mut vis = MemVisibility::new(true);
    vis.mark_all_visible(1);
    vis.mark_dead(pack_tid(2, 1));
    vis.map_hot_tid(pack_tid(3, 1), pack_tid(3, 9));

    let tids = vec![
        pack_tid(1, 1), // all-visible block -> skipped fetch
        pack_tid(2, 1), // dead -> cleared
        pack_tid(2, 2), // live -> kept
        pack_tid(3, 1), // HOT chain -> visible ctid (3, 9)
    ];
    let mut vet = VetState::new(true);
    let mut st = sift_agg_exec::ScanStats::default();
    let mut bs = sift_vec::BatchSel::all(4);
    let kept = vet.vet_mask(&vis, &tids, 0, VetWhy::Unsettled, &mut bs, &mut st);
    assert_eq!(kept, 3);
    assert_eq!(st.heap_vet_rows, 3); // block 1 skipped via VM
    assert_eq!(st.heap_rows_dead, 1);
    assert!(!bs.mask.get(1));

    // Range [pack_tid(2, 2), pack_tid(3, 5)) excludes (1,1), (2,1), and HOT target (3,9).
    let mut bs2 = sift_vec::BatchSel::all(4);
    let kept2 = vet.tid_range_mask(
        &vis,
        pack_tid(2, 2),
        pack_tid(3, 5),
        &tids,
        0,
        &mut bs2,
        &mut st,
    );
    assert_eq!(kept2, 1);
    assert!(bs2.mask.get(2));
    Ok(())
}
