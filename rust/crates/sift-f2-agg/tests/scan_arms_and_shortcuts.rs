//! Behavioral & parity tests for `sift-f2-agg::scan`:
//! - Deferred `BatchCol::ElidedByZoneProof` + fused `arms_sink()`
//! - Frozen-row spill materialization of zone-elided FILTER columns (`d0c3b6e4a4`)
//! - RAII `FilterAllTrueGuard` proof reset on both normal and error exits
//! - `ColPlanSynopsis` (`CPSY` v1), `TotalsShortcutAcc`, `TopNGranulePruner`
//! - `BatchRaises` 3VL raise reconciliation on JSONB array_length/casts

use std::collections::BTreeMap;

use sift_agg_group::{AggCallSpec, AggGroup, GroupSpec, GroupVal, KeySpec};
use sift_f2_agg::{
    BatchRaises, ColPlanSynopsis, ColPlanSynopsisCol, ColPlanSynopsisHdr, GranuleScanInput,
    JsonbMemberOp, MemberRaiseKind, SIFT_CSYN_ALL_PARTS, ScanArm, ScanColSpec, TopNGranulePruner,
    TotalsShortcutAcc, ZoneProof, arms_sink, build_deferred_scan_batch, decode_jsonb_member_batch,
    eval_pred_zone_proof, evaluate_granule_filter_proofs, plan_table_morsels,
    scan_granule_into_arms,
};
use sift_f2_part::{AggTotalsBuilder, AggTotalsKind, AggTotalsReader, SiftZone};
use sift_host::{MemHost, SiftError};
use sift_shred::JsonbOwned;
use sift_vec::{
    BatchSel, ColData, ColVec, FilterClause, FilterPred, FilterProofMask, PredOp, VecTag,
};

#[test]
fn scan_arms_sink_elided_zone_proof_frozen_spill_and_raii_reset() -> Result<(), SiftError> {
    let host = MemHost::new();

    // Query: SELECT k, SUM(v) FILTER (WHERE flag = 1) FROM t GROUP BY k
    // Col 0: k (i32), Col 1: v (i64), Col 2: flag (i32, FILTER-only!)
    let mut spec0 = GroupSpec::new(
        vec![KeySpec::i32_col(0)],
        vec![AggCallSpec::sum(1, VecTag::I64).with_filter(0)],
    );
    spec0.filters = vec![FilterClause::new(vec![FilterPred::cmp_i64(
        2,
        PredOp::Eq,
        1,
    )])];
    spec0.enable_compact = false;
    spec0.prefer_frozen_rows = true;

    let mut arm0_group = AggGroup::new(spec0.clone())?;
    let mut arm1_group = AggGroup::new(spec0)?;

    // Granule 0: flag is constantly 1 -> zone proves clause 0 AllTrue -> col 2 elided!
    let k_data = [1i32, 2, 1, 3, 2, 4];
    let v_data = [10i64, 20, 30, 40, 50, 60];
    let flag_data = [1i32, 1, 1, 1, 1, 1];

    let zones = vec![
        Some(SiftZone::from_ints(&[1, 2, 3, 4], None)),
        Some(SiftZone::from_ints(&[10, 60], None)),
        Some(SiftZone::from_ints(&[1, 1], None)),
    ];
    let (all_true, all_false) =
        evaluate_granule_filter_proofs(&arm0_group.spec().filters, &zones, k_data.len() as u32);
    assert!(all_true.contains_clause(0));
    assert!(all_false.is_empty());

    let col_specs = [
        ScanColSpec {
            col_id: 0,
            tag: VecTag::I32,
            filter_users: 0,
            non_filter_user: true,
        },
        ScanColSpec {
            col_id: 1,
            tag: VecTag::I64,
            filter_users: 0,
            non_filter_user: true,
        },
        ScanColSpec {
            col_id: 2,
            tag: VecTag::I32,
            filter_users: 1,
            non_filter_user: false,
        },
    ];
    assert!(col_specs[2].can_elide(all_true));

    // Seed arm0 with key=1, then freeze arm0 so unseen keys (2, 3, 4) divert to FrozenRowSpill!
    let mut seed_batch = build_deferred_scan_batch(
        BatchSel::all(1),
        &col_specs,
        FilterProofMask::NONE,
        |cid, _| match cid {
            0 => Ok(ColVec::all_valid(ColData::I32(&k_data[..1]), 1)),
            1 => Ok(ColVec::all_valid(ColData::I64(&v_data[..1]), 1)),
            2 => Ok(ColVec::all_valid(ColData::I32(&flag_data[..1]), 1)),
            _ => Err(SiftError::InvalidParam {
                msg: "bad col".to_owned(),
            }),
        },
    )?;
    arm0_group.update(&host, &mut seed_batch, |_, _| {
        Err(SiftError::Invariant {
            msg: "seed not elided".to_owned(),
        })
    })?;
    arm0_group.freeze(vec![VecTag::I32, VecTag::I64, VecTag::I32], vec![0, 0, 0]);

    // Build deferred batch over remaining rows 1..6 with col 2 ElidedByZoneProof!
    let mut batch =
        build_deferred_scan_batch(BatchSel::all(5), &col_specs, all_true, |cid, _| match cid {
            0 => Ok(ColVec::all_valid(ColData::I32(&k_data[1..]), 5)),
            1 => Ok(ColVec::all_valid(ColData::I64(&v_data[1..]), 5)),
            _ => Err(SiftError::Invariant {
                msg: "elided col should not decode eagerly".to_owned(),
            }),
        })?;
    assert!(batch.cols[2].is_elided());

    let mut arms = [
        ScanArm {
            arm_id: 0,
            group: &mut arm0_group,
            arm_where: None,
            filter_proof: all_true,
        },
        ScanArm {
            arm_id: 1,
            group: &mut arm1_group,
            arm_where: Some(FilterClause::new(vec![FilterPred::cmp_i64(
                0,
                PredOp::Ge,
                2,
            )])),
            filter_proof: all_true,
        },
    ];

    let stats = arms_sink(&host, &mut batch, &mut arms, |cid, _| {
        assert_eq!(cid, 2);
        Ok(ColVec::all_valid(ColData::I32(&flag_data[1..]), 5))
    })?;

    // Frozen spill in arm0 MUST have lazily materialized col 2!
    assert_eq!(stats.arms_fed, 2);
    assert_eq!(stats.lazy_loads, 1);
    assert!(batch.cols[2].is_ready());
    // RAII guards MUST have restored filter_all_true to NONE on exit!
    assert_eq!(batch.filter_all_true(), FilterProofMask::NONE);
    assert_eq!(arm0_group.filter_all_true(), FilterProofMask::NONE);
    assert_eq!(arm1_group.filter_all_true(), FilterProofMask::NONE);
    assert!(arm0_group.stats().frozen_rows_diverted > 0);
    assert!(arm0_group.stats().frozen_cols_materialized > 0);

    // Verify exact parity after replaying frozen rows!
    let rows0 = arm0_group.finalize(&host)?;
    let map0: BTreeMap<i32, i64> = rows0
        .into_iter()
        .filter_map(|r| match (&r.keys[0], &r.aggs[0]) {
            (GroupVal::I32(k), v) => v.as_i64().map(|s| (*k, s)),
            _ => None,
        })
        .collect();
    assert_eq!(map0, BTreeMap::from([(1, 40), (2, 70), (3, 40), (4, 60)]));

    let rows1 = arm1_group.finalize(&host)?;
    let map1: BTreeMap<i32, i64> = rows1
        .into_iter()
        .filter_map(|r| match (&r.keys[0], &r.aggs[0]) {
            (GroupVal::I32(k), v) => v.as_i64().map(|s| (*k, s)),
            _ => None,
        })
        .collect();
    assert_eq!(map1, BTreeMap::from([(2, 70), (3, 40), (4, 60)]));

    // Error-exit RAII reset test: failing lazy loader must STILL reset filter_all_true!
    let mut err_batch =
        build_deferred_scan_batch(BatchSel::all(2), &col_specs, all_true, |cid, _| match cid {
            0 => Ok(ColVec::all_valid(ColData::I32(&[9, 10]), 2)),
            1 => Ok(ColVec::all_valid(ColData::I64(&[1, 2]), 2)),
            _ => Err(SiftError::InvalidParam {
                msg: "unexpected".to_owned(),
            }),
        })?;
    let mut err_arms = [ScanArm {
        arm_id: 0,
        group: &mut arm0_group,
        arm_where: None,
        filter_proof: all_true,
    }];
    let err_res = arms_sink(&host, &mut err_batch, &mut err_arms, |_, _| {
        Err(SiftError::Canceled)
    });
    assert!(err_res.is_err());
    assert_eq!(err_batch.filter_all_true(), FilterProofMask::NONE);
    assert_eq!(arm0_group.filter_all_true(), FilterProofMask::NONE);
    Ok(())
}

#[test]
fn granule_scan_with_dead_mask_morsels_and_shortcuts_parity() -> Result<(), SiftError> {
    let host = MemHost::new();

    // Morsel planning over two parts.
    let morsels = plan_table_morsels(&[(10, 5), (20, 3)], 2);
    assert_eq!(morsels.len(), 5);
    assert_eq!(morsels[0].ngranules, 2);
    assert_eq!(morsels[2].ngranules, 1);

    // Granule scan skipping dead row 1.
    let ks = [10i32, 10, 20, 20];
    let vs = [100i64, 999, 50, 75];
    let g_in = GranuleScanInput {
        granule_id: 0,
        nrows: 4,
        zones: vec![
            Some(SiftZone::from_ints(&[10, 20], None)),
            Some(SiftZone::from_ints(&[50, 999], None)),
        ],
        dead_mask: Some(vec![1u64 << 1]),
    };
    let spec = GroupSpec::new(
        vec![KeySpec::i32_col(0)],
        vec![AggCallSpec::count_star(), AggCallSpec::sum(1, VecTag::I64)],
    );
    let mut grp = AggGroup::new(spec)?;
    let mut arms = [ScanArm {
        arm_id: 0,
        group: &mut grp,
        arm_where: None,
        filter_proof: FilterProofMask::NONE,
    }];
    let col_specs = [
        ScanColSpec {
            col_id: 0,
            tag: VecTag::I32,
            filter_users: 0,
            non_filter_user: true,
        },
        ScanColSpec {
            col_id: 1,
            tag: VecTag::I64,
            filter_users: 0,
            non_filter_user: true,
        },
    ];
    let _ = scan_granule_into_arms(
        &host,
        &g_in,
        &col_specs,
        &mut arms,
        |cid, _, off, len| match cid {
            0 => Ok(ColVec::all_valid(
                ColData::I32(&ks[off..off + len]),
                len as u16,
            )),
            1 => Ok(ColVec::all_valid(
                ColData::I64(&vs[off..off + len]),
                len as u16,
            )),
            _ => Err(SiftError::InvalidParam {
                msg: "bad".to_owned(),
            }),
        },
    )?;
    let rows = grp.finalize(&host)?;
    assert_eq!(rows.len(), 2);

    // SEC_AGG_TOTALS O(1) granule & part shortcut parity.
    let mut tb = AggTotalsBuilder::new(&[(1, AggTotalsKind::Int, 0)])?;
    tb.add_granule_col(0, 0, &[10, 20, 30], Some(&[false, false, false]), false)?;
    tb.add_granule_col(0, 1, &[40, 0, 60], Some(&[false, true, false]), false)?;
    let sec = tb.finish(2)?;
    let reader = AggTotalsReader::open(&sec, 2)?;

    let aggs = vec![
        AggCallSpec::count_star(),
        AggCallSpec::count(0, VecTag::I64),
        AggCallSpec::sum(0, VecTag::I64),
        AggCallSpec::min(0, VecTag::I64),
        AggCallSpec::max(0, VecTag::I64),
    ];
    let mut acc = TotalsShortcutAcc::try_new(&aggs).ok_or_else(|| SiftError::Invariant {
        msg: "expected eligible totals shortcut".to_owned(),
    })?;
    assert!(acc.try_answer_part(6, &reader, &[1]));
    let vals = acc.finish();
    assert_eq!(vals[0], GroupVal::I64(6));
    assert_eq!(vals[1], GroupVal::I64(5));
    assert_eq!(vals[2], GroupVal::I128 { val: 160, scale: 0 });
    assert_eq!(vals[3], GroupVal::I64(10));
    assert_eq!(vals[4], GroupVal::I64(60));

    // ColPlanSynopsis CPSY v1 round-trip & staleness check.
    let syn = ColPlanSynopsis {
        hdr: ColPlanSynopsisHdr {
            flags: SIFT_CSYN_ALL_PARTS,
            manifest_version: 42,
            schema_hash: 0xDEAD_BEEF,
            nfiles: 3,
            total_live_rows: 100_000,
            total_granules: 13,
            column_bytes: 512_000,
            ..ColPlanSynopsisHdr::default()
        },
        cols: vec![ColPlanSynopsisCol {
            ndv_est: 500.0,
            min_i64: -10,
            max_i64: 999,
            ..ColPlanSynopsisCol::default()
        }],
    };
    let encoded = syn.encode();
    let decoded = ColPlanSynopsis::decode_validated(&encoded, 42, 0xDEAD_BEEF)?;
    assert!(decoded.is_some());
    assert!(ColPlanSynopsis::decode_validated(&encoded, 43, 0xDEAD_BEEF)?.is_none());

    // Top-N granule pruner.
    let mut pruner = TopNGranulePruner::new(true, false, false, false);
    pruner.update_threshold_i64(500);
    assert!(pruner.can_prune_granule(&SiftZone::from_ints(&[1, 500], None)));
    assert!(!pruner.can_prune_granule(&SiftZone::from_ints(&[1, 501], None)));
    assert_eq!(
        eval_pred_zone_proof(
            &FilterPred::cmp_i64(0, PredOp::Gt, 100),
            &SiftZone::from_ints(&[101, 200], None),
            10
        ),
        ZoneProof::AllTrue
    );
    Ok(())
}

#[test]
fn jsonb_member_deferred_raises_reconcile_3vl_short_circuit() -> Result<(), SiftError> {
    // Row 0: {"arr": [1, 2, 3]} (valid array len = 3)
    // Row 1: {"arr": "oops"}   (non-array -> deferred raise in col 1!)
    // Row 2: {"arr": "oops2"}  (non-array -> deferred raise in col 1!)
    let doc0 = JsonbOwned::Object(vec![(
        "arr".to_owned(),
        JsonbOwned::Array(vec![
            JsonbOwned::Int64(1),
            JsonbOwned::Int64(2),
            JsonbOwned::Int64(3),
        ]),
    )])
    .to_container_bytes()?;
    let doc1 = JsonbOwned::Object(vec![(
        "arr".to_owned(),
        JsonbOwned::String("oops".to_owned()),
    )])
    .to_container_bytes()?;
    let doc2 = JsonbOwned::Object(vec![(
        "arr".to_owned(),
        JsonbOwned::String("oops2".to_owned()),
    )])
    .to_container_bytes()?;

    let docs = [
        Some(doc0.as_slice()),
        Some(doc1.as_slice()),
        Some(doc2.as_slice()),
    ];
    let mut raises = BatchRaises::with_cols(2);
    let len_vec = decode_jsonb_member_batch(
        &docs,
        &[sift_agg_vexpr::JsonbPathStep::Field(b"arr")],
        &JsonbMemberOp::ArrayLen,
        1,
        &mut raises,
    )?;
    assert!(raises.any());

    // Gate column 0: row 0 = 1, row 1 = 0 (short-circuits row 1!), row 2 = 1 (reaches raise!)
    let gate = [1i32, 0, 1];
    let mut scratch = Vec::new();
    let cols = [
        ColVec::all_valid(ColData::I32(&gate), 3),
        len_vec.as_col_vec(&mut scratch),
    ];
    let clause = FilterClause::new(vec![
        FilterPred::cmp_i64(0, PredOp::Eq, 1),
        FilterPred::cmp_i64(1, PredOp::Gt, 0),
    ]);
    let hit = raises.reconcile(&cols, &BatchSel::all(3), &[clause])?;
    // Row 1 was short-circuited by gate=0; row 2 is the lowest surviving raising row!
    assert_eq!(hit, Some((2, 1, MemberRaiseKind::JsonbNotArray)));
    Ok(())
}
