//! End-to-end push-pull `StepAction` tests for `sift-agg-two`:
//! - Multi-arm cohort partitioning & paired-arm rollup (`PairedRollup`)
//! - Multi-dim `INNER`, `DIM_LEFT`, `SPINE_LEFT` (unmatched spine emission), `SEMI`/`ANTI`
//! - `PostJoinFilter` above `LEFT JOIN`
//! - `SpineUniquenessVerifier` & `require_unique_spine` enforcement + `SpineKeyKind`
//! - `DisjointArmProof` isolated per-arm folding
//! - `TwoHash` 16-partition spill & replay parity (`Inner` and `SpineLeft`).

use std::collections::HashMap;

use sift_agg_exec::{ChildId, PollEngine, StepAction, TupleBatch};
use sift_agg_group::{AggCallSpec, GroupRow, GroupSpec, GroupVal, KeySpec, SortKeySpec};
use sift_agg_two::{
    ArmExecMode, CohortArmMeta, DisjointArmProof, PostJoinFilter, SpineUniqueness,
    SpineUniquenessVerifier, TwoDimKind, TwoDimSpec, TwoFoldSpec, TwoInputSource, TwoLevelEngine,
    TwoLevelSpec,
};
use sift_host::{MemHost, SiftError};
use sift_vec::{FilterClause, FilterPred, PredOp, SpineKeyKind, VecTag};

fn drive_two(
    engine: &mut TwoLevelEngine,
    host: &MemHost,
    children: &HashMap<ChildId, Vec<TupleBatch>>,
) -> Result<(Vec<GroupRow>, Vec<ChildId>), SiftError> {
    let mut cursors: HashMap<ChildId, usize> = HashMap::new();
    let mut pulled = Vec::new();
    let mut out = Vec::new();
    loop {
        match engine.step(host)? {
            StepAction::NeedChildBatch { child_id, .. } => {
                pulled.push(child_id);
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
            StepAction::EmitRows(eb) => out.extend(eb.rows),
            StepAction::Done => break,
            other => {
                return Err(SiftError::Invariant {
                    msg: format!("unexpected TwoLevelEngine action: {other:?}"),
                });
            }
        }
    }
    Ok((out, pulled))
}

#[test]
fn two_level_multi_arm_cohort_paired_rollup_and_multi_dim_join() -> Result<(), SiftError> {
    let host = MemHost::new();

    // Cell schema: [hotel_id(I32), cell_sum(I64)]
    let cell_tags = vec![VecTag::I32, VecTag::I64];
    // Dim 0 (SPINE_LEFT): [hotel_id(I32), brand(Str)] — hotel 3 has no cells -> unmatched spine!
    let spine_tags = vec![VecTag::I32, VecTag::Str];
    // Dim 1 (DIM_LEFT): [hotel_id(I32), tier(I32)] — hotel 2 has no tier -> NULL tier!
    let tier_tags = vec![VecTag::I32, VecTag::I32];

    let spine_batch = TupleBatch::from_rows(
        &spine_tags,
        &[
            vec![GroupVal::I32(1), GroupVal::Bytes(b"Alpha".to_vec())],
            vec![GroupVal::I32(2), GroupVal::Bytes(b"Beta".to_vec())],
            vec![GroupVal::I32(3), GroupVal::Bytes(b"Gamma".to_vec())],
        ],
    )?;
    let tier_batch =
        TupleBatch::from_rows(&tier_tags, &[vec![GroupVal::I32(1), GroupVal::I32(5)]])?;

    // Arm 0 & Arm 1 share source_rel_id=42 and compatible key signatures -> PairedRollup!
    let arm0_batch = TupleBatch::from_rows(
        &cell_tags,
        &[
            vec![GroupVal::I32(1), GroupVal::I64(100)],
            vec![GroupVal::I32(2), GroupVal::I64(50)],
        ],
    )?;
    // Arm 2 comes from a separate relation (source_rel_id=99).
    let arm2_batch =
        TupleBatch::from_rows(&cell_tags, &[vec![GroupVal::I32(1), GroupVal::I64(25)]])?;

    let mut a0 = CohortArmMeta::new(0, 100, "arm_a");
    a0.source_rel_id = 42;
    a0.key_signature = vec![0, 1];
    let mut a1 = CohortArmMeta::new(1, 101, "arm_b_rollup");
    a1.source_rel_id = 42;
    a1.key_signature = vec![0];
    let mut a2 = CohortArmMeta::new(2, 102, "arm_c");
    a2.source_rel_id = 99;
    a2.id_col = Some(0);

    let mut outer_gspec = GroupSpec::new(
        vec![KeySpec::str_col(0)],
        vec![
            AggCallSpec::sum(1, VecTag::I64),
            AggCallSpec::max(2, VecTag::I32),
        ],
    );
    outer_gspec.order_by = vec![SortKeySpec::asc_key(0)];

    let fold_spec = TwoFoldSpec {
        group_spec: outer_gspec,
        input_sources: vec![
            TwoInputSource::DimCol {
                dim_idx: 0,
                col_idx: 1,
            }, // brand
            TwoInputSource::CellCol(1), // cell_sum
            TwoInputSource::DimCol {
                dim_idx: 1,
                col_idx: 1,
            }, // tier
        ],
        input_tags: vec![VecTag::Str, VecTag::I64, VecTag::I32],
    };

    let mut spec = TwoLevelSpec::new(
        vec![a0, a1, a2],
        vec![
            TwoDimSpec::new(0, TwoDimKind::SpineLeft, vec![0], vec![0], spine_tags),
            TwoDimSpec::new(1, TwoDimKind::DimLeft, vec![0], vec![0], tier_tags),
        ],
        cell_tags,
        fold_spec,
    );
    spec.require_unique_spine = true;

    let mut engine = TwoLevelEngine::new(spec)?;
    assert_eq!(engine.cohorts().len(), 2);
    assert_eq!(engine.cohorts()[0].mode, ArmExecMode::PairedRollup);

    let mut children = HashMap::new();
    children.insert(0, vec![spine_batch]);
    children.insert(1, vec![tier_batch]);
    children.insert(100, vec![arm0_batch]);
    children.insert(101, vec![]); // NEVER polled thanks to PairedRollup!
    children.insert(102, vec![arm2_batch]);

    let (rows, pulled) = drive_two(&mut engine, &host, &children)?;
    assert!(!pulled.contains(&101)); // Paired child arm rolled up without second scan!
    assert_eq!(engine.stats().paired_rollups, 1);
    assert_eq!(engine.stats().spine_unique, Some(true));
    assert_eq!(engine.stats().unmatched_spine_rows, 1);

    // Alpha: arm0(100) + paired_arm1(100) + arm2(25) = 225, max(tier)=5
    // Beta:  arm0(50)  + paired_arm1(50) = 100, max(tier)=NULL
    // Gamma: unmatched SpineLeft -> sum=NULL, max(tier)=NULL
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].keys, vec![GroupVal::Bytes(b"Alpha".to_vec())]);
    assert_eq!(rows[0].aggs, vec![GroupVal::I64(225), GroupVal::I32(5)]);
    assert_eq!(rows[1].keys, vec![GroupVal::Bytes(b"Beta".to_vec())]);
    assert_eq!(rows[1].aggs, vec![GroupVal::I64(100), GroupVal::Null]);
    assert_eq!(rows[2].keys, vec![GroupVal::Bytes(b"Gamma".to_vec())]);
    assert_eq!(rows[2].aggs, vec![GroupVal::Null, GroupVal::Null]);

    let explain = engine.explain(true).format_text();
    assert!(explain.contains("Sift Two-Level Aggregate"));
    assert!(explain.contains("Paired Rollups: 1"));
    assert!(explain.contains("Spine Unique: true"));
    Ok(())
}

#[test]
fn two_level_spine_uniqueness_enforcement_and_disjoint_proof() -> Result<(), SiftError> {
    let host = MemHost::new();

    // 1. SpineKeyKind width validation prevents i32/i64 mismatches.
    assert!(SpineUniquenessVerifier::validate_key_kind(
        SpineKeyKind::DateI32,
        VecTag::I32
    ));
    assert!(!SpineUniquenessVerifier::validate_key_kind(
        SpineKeyKind::DateI32,
        VecTag::I64
    ));
    assert!(SpineUniquenessVerifier::validate_key_kind(
        SpineKeyKind::TimestampI64,
        VecTag::I64
    ));

    // 2. Duplicate spine key fails when `require_unique_spine = true`.
    let dup_spine = TupleBatch::from_rows(
        &[VecTag::I32],
        &[vec![GroupVal::I32(1)], vec![GroupVal::I32(1)]],
    )?;
    let mut spec = TwoLevelSpec::new(
        vec![CohortArmMeta::new(0, 10, "a0")],
        vec![TwoDimSpec::new(
            0,
            TwoDimKind::Inner,
            vec![0],
            vec![0],
            vec![VecTag::I32],
        )],
        vec![VecTag::I32, VecTag::I64],
        TwoFoldSpec {
            group_spec: GroupSpec::new(vec![KeySpec::i32_col(0)], vec![AggCallSpec::count_star()]),
            input_sources: vec![TwoInputSource::CellCol(0)],
            input_tags: vec![VecTag::I32],
        },
    );
    spec.require_unique_spine = true;
    let mut eng = TwoLevelEngine::new(spec)?;
    let mut children = HashMap::new();
    children.insert(0, vec![dup_spine]);
    children.insert(10, vec![]);
    let res = drive_two(&mut eng, &host, &children);
    assert!(res.is_err());
    assert_eq!(
        eng.spine_uniqueness(),
        Some(SpineUniqueness::Duplicate {
            first_row: 0,
            dup_row: 1
        })
    );

    // 3. Disjoint-arm proof isolated folding + PostJoinFilter test.
    let cell_tags = vec![VecTag::I32, VecTag::I64];
    let arm0 = TupleBatch::from_rows(
        &cell_tags,
        &[
            vec![GroupVal::I32(1), GroupVal::I64(10)],
            vec![GroupVal::I32(2), GroupVal::I64(5)],
        ],
    )?;
    let arm1 = TupleBatch::from_rows(&cell_tags, &[vec![GroupVal::I32(3), GroupVal::I64(30)]])?;

    let mut gspec = GroupSpec::new(
        vec![KeySpec::i32_col(0)],
        vec![AggCallSpec::sum(1, VecTag::I64)],
    );
    gspec.order_by = vec![SortKeySpec::asc_key(0)];
    let mut dspec = TwoLevelSpec::new(
        vec![
            CohortArmMeta::new(0, 10, "arm0"),
            CohortArmMeta::new(1, 11, "arm1"),
        ],
        vec![],
        cell_tags.clone(),
        TwoFoldSpec {
            group_spec: gspec,
            input_sources: vec![TwoInputSource::CellCol(0), TwoInputSource::CellCol(1)],
            input_tags: cell_tags.clone(),
        },
    );
    dspec.disjoint_proof = DisjointArmProof::all_disjoint(2);
    dspec.post_filter = Some(PostJoinFilter {
        clause: FilterClause::new(vec![FilterPred::cmp_i64(1, PredOp::Ge, 10)]),
        combined_tags: cell_tags,
    });
    let mut deng = TwoLevelEngine::new(dspec)?;
    let mut dch = HashMap::new();
    dch.insert(10, vec![arm0]);
    dch.insert(11, vec![arm1]);
    let (drows, _) = drive_two(&mut deng, &host, &dch)?;
    assert_eq!(deng.stats().disjoint_folds, 2);
    // Row (2, 5) filtered out by PostJoinFilter (>= 10); keys 1 and 3 remain.
    assert_eq!(drows.len(), 2);
    assert_eq!(drows[0].keys, vec![GroupVal::I32(1)]);
    assert_eq!(drows[0].aggs[0], GroupVal::I64(10));
    assert_eq!(drows[1].keys, vec![GroupVal::I32(3)]);
    assert_eq!(drows[1].aggs[0], GroupVal::I64(30));
    Ok(())
}

#[test]
fn two_level_hash_spill_and_replay_parity_spine_left() -> Result<(), SiftError> {
    let host = MemHost::new();
    let spine_tags = vec![VecTag::I32, VecTag::I32]; // [id, group_bucket]
    let cell_tags = vec![VecTag::I32, VecTag::I64]; // [id, amount]

    // 100 spine rows across 10 group buckets (id 0..100).
    let spine_rows: Vec<Vec<GroupVal>> = (0..100i32)
        .map(|id| vec![GroupVal::I32(id), GroupVal::I32(id % 10)])
        .collect();
    // Cells only cover even IDs (0, 2, ..., 98); odd IDs are unmatched SpineLeft!
    let cell_rows: Vec<Vec<GroupVal>> = (0..100i32)
        .filter(|id| id % 2 == 0)
        .map(|id| vec![GroupVal::I32(id), GroupVal::I64(i64::from(id) + 1)])
        .collect();

    let spine_batch = TupleBatch::from_rows(&spine_tags, &spine_rows)?;
    let cell_batch = TupleBatch::from_rows(&cell_tags, &cell_rows)?;

    let run_with_budget = |budget: usize| -> Result<(Vec<GroupRow>, u32), SiftError> {
        let mut gspec = GroupSpec::new(
            vec![KeySpec::i32_col(0)],
            vec![AggCallSpec::count_star(), AggCallSpec::sum(1, VecTag::I64)],
        );
        gspec.order_by = vec![SortKeySpec::asc_key(0)];
        let spec = TwoLevelSpec::new(
            vec![CohortArmMeta::new(0, 10, "arm0")],
            vec![
                TwoDimSpec::new(
                    0,
                    TwoDimKind::SpineLeft,
                    vec![0],
                    vec![0],
                    spine_tags.clone(),
                )
                .with_budget(budget),
            ],
            cell_tags.clone(),
            TwoFoldSpec {
                group_spec: gspec,
                input_sources: vec![
                    TwoInputSource::DimCol {
                        dim_idx: 0,
                        col_idx: 1,
                    },
                    TwoInputSource::CellCol(1),
                ],
                input_tags: vec![VecTag::I32, VecTag::I64],
            },
        );
        let mut eng = TwoLevelEngine::new(spec)?;
        let mut ch = HashMap::new();
        ch.insert(0, vec![spine_batch.clone()]);
        ch.insert(10, vec![cell_batch.clone()]);
        let (rows, _) = drive_two(&mut eng, &host, &ch)?;
        Ok((rows, eng.stats().dim_spills))
    };

    let (in_mem_rows, in_mem_spills) = run_with_budget(1024 * 1024)?;
    let (spilled_rows, spilled_cnt) = run_with_budget(256)?;

    assert_eq!(in_mem_spills, 0);
    assert_eq!(spilled_cnt, 1);
    assert_eq!(in_mem_rows.len(), 10);
    // Bit-exact parity between in-memory join and 16-partition spilled replay!
    assert_eq!(in_mem_rows, spilled_rows);
    // Every bucket has 10 spine rows (either matched or unmatched SpineLeft).
    for r in &spilled_rows {
        assert_eq!(r.aggs[0], GroupVal::I64(10));
    }
    Ok(())
}
