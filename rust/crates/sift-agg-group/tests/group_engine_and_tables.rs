//! End-to-end tests for `AggGroup` across `CompactTable`, `SaltedHt`,
//! `TwoLevelHt` spill/replay, `GROUPING SETS` / `CUBE`, `LockSet`,
//! `CellBatch` merging, `absorb`, extended aggs, and Top-K / ordered emission.

use std::collections::HashMap;

use sift_agg_group::{
    AggCallSpec, AggGroup, AggKind, CellBatch, GroupAggState, GroupSpec, GroupVal, KeySpec,
    SortKeySpec, cube_masks,
};
use sift_host::{MemHost, SiftError};
use sift_vec::{
    AggAcc, BatchCol, BatchSel, BitMask2048, ColData, ColVec, OwnedColVec, ScanBatch, Validity,
    VecTag,
};

fn no_loader<'a>(_col: u16, _tag: VecTag) -> Result<ColVec<'a>, SiftError> {
    Err(SiftError::Invariant {
        msg: "unexpected lazy loader call".to_owned(),
    })
}

#[test]
fn compact_table_fast_path_and_auto_promotion_on_null() -> Result<(), SiftError> {
    let host = MemHost::new();
    let mut spec = GroupSpec::new(
        vec![KeySpec::i32_col(0)],
        vec![
            AggCallSpec::count_star(),
            AggCallSpec::sum(1, VecTag::I64),
            AggCallSpec::avg(1, VecTag::I64),
        ],
    );
    spec.order_by = vec![SortKeySpec::asc_key(0)];

    let mut grp = AggGroup::new(spec)?;
    assert!(grp.stats().used_compact);

    // Batch 1: all non-NULL -> stays in CompactTable.
    let k1 = [1i32, 2, 1, 3, 2];
    let v1 = [10i64, 20, 30, 40, 50];
    let mut b1 = ScanBatch::new(
        BatchSel::all(5),
        vec![
            BatchCol::ready(ColVec::all_valid(ColData::I32(&k1), 5)),
            BatchCol::ready(ColVec::all_valid(ColData::I64(&v1), 5)),
        ],
    );
    grp.update(&host, &mut b1, no_loader)?;
    assert!(!grp.stats().flushed_compact);

    // Batch 2: contains a NULL value -> automatically promotes CompactTable -> TwoLevelHt!
    let k2 = [1i32, 2];
    let v2 = [0i64, 100];
    let mut vm = BitMask2048::all_set(2);
    vm.clear(0);
    let mut b2 = ScanBatch::new(
        BatchSel::all(2),
        vec![
            BatchCol::ready(ColVec::all_valid(ColData::I32(&k2), 2)),
            BatchCol::ready(ColVec::new(
                ColData::I64(&v2),
                Validity::Bitmap(&vm.words),
                2,
            )),
        ],
    );
    grp.update(&host, &mut b2, no_loader)?;
    assert!(grp.stats().flushed_compact);

    let rows = grp.finalize(&host)?;
    assert_eq!(rows.len(), 3);
    // Key 1: 3 rows total (10, 30, NULL) -> count*=3, sum=40, avg=20.0
    assert_eq!(rows[0].keys, vec![GroupVal::I32(1)]);
    assert_eq!(rows[0].aggs[0], GroupVal::I64(3));
    assert_eq!(rows[0].aggs[1], GroupVal::I64(40));
    assert_eq!(rows[0].aggs[2], GroupVal::F64(20.0));
    // Key 2: 3 rows (20, 50, 100) -> count*=3, sum=170
    assert_eq!(rows[1].keys, vec![GroupVal::I32(2)]);
    assert_eq!(rows[1].aggs[0], GroupVal::I64(3));
    assert_eq!(rows[1].aggs[1], GroupVal::I64(170));
    // Key 3: 1 row (40)
    assert_eq!(rows[2].keys, vec![GroupVal::I32(3)]);
    assert_eq!(rows[2].aggs[0], GroupVal::I64(1));
    assert_eq!(rows[2].aggs[1], GroupVal::I64(40));
    Ok(())
}

#[test]
fn twolevel_escalation_and_tight_budget_spill_replay_parity() -> Result<(), SiftError> {
    let host = MemHost::new();
    let mut spec = GroupSpec::new(
        vec![KeySpec::i64_col(0)],
        vec![
            AggCallSpec::count_star(),
            AggCallSpec::sum(1, VecTag::I64),
            AggCallSpec::min(1, VecTag::I64),
            AggCallSpec::max(1, VecTag::I64),
        ],
    );
    spec.enable_compact = false;
    spec.twolevel_threshold = 64; // Escalate quickly to 256-bucket TwoLevelHt
    spec.budget_bytes = 24 * 1024; // Tight budget forces multiple spill cycles
    spec.order_by = vec![SortKeySpec::asc_key(0)];

    let mut grp = AggGroup::new(spec)?;
    let mut expected: HashMap<i64, (i64, i64, i64, i64)> = HashMap::new();

    for batch_no in 0..8i64 {
        let n = 500usize;
        let mut keys = Vec::with_capacity(n);
        let mut vals = Vec::with_capacity(n);
        for i in 0..n {
            let k = (batch_no * 131 + i as i64 * 17) % 300;
            let v = batch_no * 10 + (i as i64 % 50) - 20;
            keys.push(k);
            vals.push(v);
            expected
                .entry(k)
                .and_modify(|e| {
                    e.0 += 1;
                    e.1 += v;
                    e.2 = e.2.min(v);
                    e.3 = e.3.max(v);
                })
                .or_insert((1, v, v, v));
        }
        let mut batch = ScanBatch::new(
            BatchSel::all(n as u16),
            vec![
                BatchCol::ready(ColVec::all_valid(ColData::I64(&keys), n as u16)),
                BatchCol::ready(ColVec::all_valid(ColData::I64(&vals), n as u16)),
            ],
        );
        grp.update(&host, &mut batch, no_loader)?;
    }

    assert!(grp.stats().used_twolevel);
    assert!(grp.stats().spilled_partitions > 0);

    let rows = grp.finalize(&host)?;
    assert_eq!(rows.len(), expected.len());
    for row in rows {
        let GroupVal::I64(k) = row.keys[0] else {
            return Err(SiftError::Invariant {
                msg: "expected i64 key".to_owned(),
            });
        };
        let (ec, es, emin, emax) = expected[&k];
        assert_eq!(row.aggs[0], GroupVal::I64(ec));
        assert_eq!(row.aggs[1], GroupVal::I64(es));
        assert_eq!(row.aggs[2], GroupVal::I64(emin));
        assert_eq!(row.aggs[3], GroupVal::I64(emax));
    }
    Ok(())
}

#[test]
fn grouping_sets_cube_single_set_fold_and_grouping_bitmask() -> Result<(), SiftError> {
    let host = MemHost::new();
    let mut spec = GroupSpec::new(
        vec![KeySpec::i32_col(0), KeySpec::i32_col(1)],
        vec![
            AggCallSpec::sum(2, VecTag::I64),
            AggCallSpec::count_star(),
            AggCallSpec::grouping(vec![0, 1]),
        ],
    );
    spec.grouping_sets = cube_masks(2); // (0,1), (1), (0), ()
    let mut grp = AggGroup::new(spec)?;
    assert!(grp.stats().used_single_set_fold);

    let k0 = [1i32, 1, 2, 2];
    let k1 = [10i32, 20, 10, 20];
    let v = [5i64, 15, 25, 35];
    let mut batch = ScanBatch::new(
        BatchSel::all(4),
        vec![
            BatchCol::ready(ColVec::all_valid(ColData::I32(&k0), 4)),
            BatchCol::ready(ColVec::all_valid(ColData::I32(&k1), 4)),
            BatchCol::ready(ColVec::all_valid(ColData::I64(&v), 4)),
        ],
    );
    grp.update(&host, &mut batch, no_loader)?;
    let rows = grp.finalize(&host)?;

    // CUBE(2) over 2x2 grid produces: 4 detail + 2 (k0) + 2 (k1) + 1 grand total = 9 rows.
    assert_eq!(rows.len(), 9);

    // Find the grand total row (keys = [NULL, NULL], GROUPING(0,1) = 0b11 = 3).
    let grand = rows
        .iter()
        .find(|r| r.keys == vec![GroupVal::Null, GroupVal::Null])
        .ok_or_else(|| SiftError::Invariant {
            msg: "missing grand total row".to_owned(),
        })?;
    assert_eq!(grand.aggs[0], GroupVal::I64(80));
    assert_eq!(grand.aggs[1], GroupVal::I64(4));
    assert_eq!(grand.aggs[2], GroupVal::I64(3));

    // Check k0=2 subtotal (keys = [2, NULL], GROUPING(0,1) = 0b01 = 1).
    let sub_k0_2 = rows
        .iter()
        .find(|r| r.keys == vec![GroupVal::I32(2), GroupVal::Null])
        .ok_or_else(|| SiftError::Invariant {
            msg: "missing k0=2 subtotal".to_owned(),
        })?;
    assert_eq!(sub_k0_2.aggs[0], GroupVal::I64(60));
    assert_eq!(sub_k0_2.aggs[1], GroupVal::I64(2));
    assert_eq!(sub_k0_2.aggs[2], GroupVal::I64(1));
    Ok(())
}

#[test]
fn lock_k_bounds_groups_and_computes_exact_aggregates_for_locked_groups() -> Result<(), SiftError> {
    let host = MemHost::new();
    let mut spec = GroupSpec::new(
        vec![KeySpec::i64_col(0)],
        vec![AggCallSpec::count_star(), AggCallSpec::sum(1, VecTag::I64)],
    );
    spec.lock_k = Some(3);
    spec.order_by = vec![SortKeySpec::asc_key(0)];

    let mut grp = AggGroup::new(spec)?;

    // Batch 1 introduces groups 10, 20, 30 (locks at K=3) plus 40, 50 (rejected).
    let k1 = [10i64, 20, 30, 40, 50, 10];
    let v1 = [1i64, 2, 3, 4, 5, 10];
    let mut b1 = ScanBatch::new(
        BatchSel::all(6),
        vec![
            BatchCol::ready(ColVec::all_valid(ColData::I64(&k1), 6)),
            BatchCol::ready(ColVec::all_valid(ColData::I64(&v1), 6)),
        ],
    );
    grp.update(&host, &mut b1, no_loader)?;

    // Batch 2 triggers LockSet pre-filter: only 10, 20, 30 pass; 99 and 40 are pruned.
    let k2 = [99i64, 20, 40, 30];
    let v2 = [999i64, 200, 400, 300];
    let mut b2 = ScanBatch::new(
        BatchSel::all(4),
        vec![
            BatchCol::ready(ColVec::all_valid(ColData::I64(&k2), 4)),
            BatchCol::ready(ColVec::all_valid(ColData::I64(&v2), 4)),
        ],
    );
    grp.update(&host, &mut b2, no_loader)?;
    assert!(grp.stats().lock_k_active);

    let rows = grp.finalize(&host)?;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].keys, vec![GroupVal::I64(10)]);
    assert_eq!(rows[0].aggs, vec![GroupVal::I64(2), GroupVal::I64(11)]);
    assert_eq!(rows[1].keys, vec![GroupVal::I64(20)]);
    assert_eq!(rows[1].aggs, vec![GroupVal::I64(2), GroupVal::I64(202)]);
    assert_eq!(rows[2].keys, vec![GroupVal::I64(30)]);
    assert_eq!(rows[2].aggs, vec![GroupVal::I64(2), GroupVal::I64(303)]);
    Ok(())
}

#[test]
fn extended_aggs_string_agg_welford_argext_cells_absorb_and_topk() -> Result<(), SiftError> {
    let host = MemHost::new();
    let mut spec = GroupSpec::new(
        vec![KeySpec::str_col(0)],
        vec![
            AggCallSpec::base(AggKind::StddevPop, Some(1), VecTag::F64),
            AggCallSpec::base(AggKind::BoolAnd, Some(2), VecTag::Bool),
            AggCallSpec::base(AggKind::BoolOr, Some(2), VecTag::Bool),
            AggCallSpec::count_rows(),
            AggCallSpec::string_agg(3, ","),
            AggCallSpec::arg_ext(AggKind::ArgMax, 3, 1, VecTag::Str),
        ],
    );
    spec.order_by = vec![SortKeySpec::desc_agg(3)]; // Top-K by SAGG_COUNT_ROWS desc
    spec.topk = Some(2);

    let gkeys = OwnedColVec::from_str_options(&[
        Some("east"),
        Some("east"),
        Some("west"),
        Some("north"),
        Some("east"),
    ])?;
    let scores = [2.0f64, 4.0, 10.0, 5.0, 6.0];
    let flags = [1u8, 0, 1, 0, 1];
    let tags =
        OwnedColVec::from_str_options(&[Some("a"), Some("b"), Some("w1"), Some("n1"), Some("c")])?;

    let mut sc0 = Vec::new();
    let mut sc3 = Vec::new();
    let mut batch = ScanBatch::new(
        BatchSel::all(5),
        vec![
            BatchCol::ready(gkeys.as_col_vec(&mut sc0)),
            BatchCol::ready(ColVec::all_valid(ColData::F64(&scores), 5)),
            BatchCol::ready(ColVec::all_valid(ColData::Bool(&flags), 5)),
            BatchCol::ready(tags.as_col_vec(&mut sc3)),
        ],
    );

    let mut grp = AggGroup::new(spec)?;
    grp.update(&host, &mut batch, no_loader)?;
    let top2 = grp.finalize(&host)?;
    assert_eq!(top2.len(), 2);

    // Winner #1: "east" (3 rows: scores [2, 4, 6] => mean 4, var_pop 8/3, stddev_pop sqrt(8/3))
    assert_eq!(top2[0].keys, vec![GroupVal::Bytes(b"east".to_vec())]);
    if let GroupVal::F64(sd) = top2[0].aggs[0] {
        assert!((sd - (8.0f64 / 3.0).sqrt()).abs() < 1e-12);
    } else {
        return Err(SiftError::Invariant {
            msg: "expected f64 stddev_pop".to_owned(),
        });
    }
    assert_eq!(top2[0].aggs[1], GroupVal::Bool(false)); // bool_and([T, F, T]) = false
    assert_eq!(top2[0].aggs[2], GroupVal::Bool(true)); // bool_or([T, F, T]) = true
    assert_eq!(top2[0].aggs[3], GroupVal::I64(3)); // count_rows
    assert_eq!(top2[0].aggs[4], GroupVal::Bytes(b"a,b,c".to_vec())); // string_agg
    assert_eq!(top2[0].aggs[5], GroupVal::Bytes(b"c".to_vec())); // arg_max(tag, score=6.0)

    // Pre-aggregated CellBatch merging + parallel AggGroup::absorb parity!
    let mut cspec = GroupSpec::new(
        vec![KeySpec::i32_col(0)],
        vec![AggCallSpec::sum(1, VecTag::I64)],
    );
    cspec.order_by = vec![SortKeySpec::asc_key(0)];
    let mut g_a = AggGroup::new(cspec.clone())?;
    let mut g_b = AggGroup::new(cspec)?;

    let ck = [1i32, 2];
    let ck_vec = [ColVec::all_valid(ColData::I32(&ck), 2)];
    let cell_states = vec![
        vec![GroupAggState::Acc(AggAcc::SumI64 {
            count: 2,
            sum: 100,
            nan_count: 0,
        })],
        vec![GroupAggState::Acc(AggAcc::SumI64 {
            count: 3,
            sum: 250,
            nan_count: 0,
        })],
    ];
    g_a.merge_cells(&host, &ck_vec, &CellBatch::new(cell_states.clone()))?;
    g_b.merge_cells(&host, &ck_vec, &CellBatch::new(cell_states))?;
    g_a.absorb(&host, g_b)?;
    let merged = g_a.finalize(&host)?;
    assert_eq!(merged.len(), 2);
    assert_eq!(merged[0].aggs[0], GroupVal::I64(200));
    assert_eq!(merged[1].aggs[0], GroupVal::I64(500));
    Ok(())
}
