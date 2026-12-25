//! Behavioral & parity tests for `sift-f2-agg::{scope, two_scope, unnest, proj}`:
//! - O(1) monthly -> quarterly/yearly scope summary, `jsonb_each`, bin bands, Top-N, window
//! - Two-level scope summary (`two_scope`) spine-joined fold into outer `AggGroup`
//! - `LATERAL` unnest with O(1) `DictBitmaskTest`, fused arms, and two-stream unnest
//! - Sorted projection choice, O(log granules) ASC/DESC seek, IN-seek, k-way merge + TopK, `SortIos`

use std::collections::{BTreeMap, HashMap};

use sift_agg_group::{AggCallSpec, AggGroup, GroupSpec, GroupVal, KeySpec};
use sift_f2_agg::{
    DictBitmaskTest, FusedUnnestArm, GranuleMark, ProjCandidate, ProjCostModel, ProjMerge,
    ProjPredOp, ProjQuery, ProjQueryPred, ProjRow, ProjTopK, ScopeMetric, ScopeMonthWindow,
    ScopeRunSpec, ScopeTimeGrain, SeekKeyVal, SeekPred, SeekPredKind, SortIosVetCache,
    TwoScopeAggMap, TwoScopePlan, TwoStreamBatch, UnnestArrayBatch, UnnestElemPred, VecProjStream,
    choose_projection, cmp_proj_rows, compute_sort_use, emit_scope_bin_bands, emit_scope_map_each,
    in_seek_distinct_values, in_seek_pred_index, in_seek_stream_preds, pick_sort_projection,
    proj_key, pull_unnest_into_group, run_fused_unnest_arms, run_scope_monthly_slices,
    run_scope_summary, run_two_scope_monthly, run_two_stream_unnest, scope_topn,
    scope_window_over_buckets, seek_granule_range, sort_ios_can_reconstruct, sort_ios_type_ok,
    two_scope_eligible,
};
use sift_f2_cube::shape::{ScopeRowInput, SiftScopeCubeAcc, SiftScopeNeedMask, SiftScopeShape};
use sift_f2_derived::{PartDesc, ProjColumn, ProjPartServe, ProjServe, ProjSpec, ProjWhy};
use sift_f2_l0::Cell;
use sift_f2_scope_store::{
    BridgePin, PairProbe, PairRow, ScopeAbsorbed, ScopeMemberLookup, ScopeOverlay,
};
use sift_f2_wire::meas_mask::SiftMeasMask;
use sift_granule::ColKind;
use sift_host::{MemHost, SiftError};
use sift_vec::{OwnedDict, VecTag};

fn make_scope_shape() -> SiftScopeShape {
    SiftScopeShape {
        nmeas: 2,
        ndims: 0,
        float_meas: SiftMeasMask::ZERO,
        bin_meas: SiftMeasMask::bit(0), // measure 0 has 5-bin bands
        nrollups: 0,
        ndsets: 0,
        minmax: true,
        dim_bins: false,
        rollup: Default::default(),
    }
}

fn add_scope_val(acc: &mut SiftScopeCubeAcc, m0: i64, m1: i64, cuts: &[[f64; 2]]) {
    acc.add_row(
        &ScopeRowInput {
            time: Some(0),
            meas: &[Some(Ok(m0)), Some(Ok(m1))],
            dims: &[],
            dsets: &[],
        },
        Some(cuts),
    );
}

#[test]
fn scope_and_two_scope_quarterly_map_each_bins_topn_window() -> Result<(), SiftError> {
    let host = MemHost::new();
    let shape = make_scope_shape();
    let cuts = [[3.0, 5.0], [0.0, 0.0]];

    // Build monthly slices for scope keys 10 and 20 across Q1 (months 0, 1, 2) and Q2 (month 3).
    let mut slices: BTreeMap<(i64, i32), SiftScopeCubeAcc> = BTreeMap::new();
    let mut c10_m0 = SiftScopeCubeAcc::new(shape)?;
    add_scope_val(&mut c10_m0, 2, 100, &cuts);
    add_scope_val(&mut c10_m0, 5, 200, &cuts);
    let mut c10_m1 = SiftScopeCubeAcc::new(shape)?;
    add_scope_val(&mut c10_m1, 6, 300, &cuts);
    let mut c10_m3 = SiftScopeCubeAcc::new(shape)?;
    add_scope_val(&mut c10_m3, 3, 50, &cuts);

    let mut c20_m0 = SiftScopeCubeAcc::new(shape)?;
    add_scope_val(&mut c20_m0, 4, 400, &cuts);

    slices.insert((10, 0), c10_m0.clone());
    slices.insert((10, 1), c10_m1.clone());
    slices.insert((10, 3), c10_m3.clone());
    slices.insert((20, 0), c20_m0.clone());

    // Quarterly rollup over months 0..=3.
    let spec = ScopeRunSpec {
        keys: vec![10, 20],
        grain: ScopeTimeGrain::Quarter,
        window: ScopeMonthWindow::months(0, 3),
        need: SiftScopeNeedMask::ALL,
        merge_all_keys: false,
    };
    let (qrows, stats) = run_scope_monthly_slices(&slices, shape, &spec)?;
    assert_eq!(stats.slices_read, 4);
    assert_eq!(qrows.len(), 3); // (10, Q0), (10, Q1), (20, Q0)

    // Verify (10, Q0) merged m0 + m1: 3 rows, m0 sum=13, m1 sum=600.
    assert_eq!(qrows[0].0, 10);
    assert_eq!(qrows[0].1, 0);
    assert_eq!(qrows[0].2.row_count, 3);
    assert_eq!(qrows[0].2.leaf[0].sum, 13);
    assert_eq!(qrows[0].2.leaf[1].sum, 600);

    // jsonb_each map emission & bin-band emission on (10, Q0).
    let map_rows = emit_scope_map_each(
        10,
        0,
        &qrows[0].2,
        &[(0, "rating".to_owned()), (1, "revenue".to_owned())],
    );
    assert_eq!(map_rows.len(), 2);
    assert_eq!(map_rows[1].map_key, "revenue");
    assert_eq!(map_rows[1].sum_i128, 600);

    let bands = emit_scope_bin_bands(10, 0, &qrows[0].2.leaf[0], true);
    // values 2 (<3 -> bin0), 5 (==5 -> bin3), 6 (>5 -> bin4)
    assert_eq!(bands.len(), 3);
    assert_eq!(bands.iter().map(|b| b.count).sum::<u64>(), 3);

    // Scope Top-N by SumInt(1) DESC LIMIT 2.
    let top2 = scope_topn(qrows.clone(), ScopeMetric::SumInt(1), true, false, 2, 0);
    assert_eq!(top2.len(), 2);
    assert_eq!(top2[0].0, 10); // sum=600
    assert_eq!(top2[1].0, 20); // sum=400

    // Scope Window over buckets (key 10 has Q0=600, Q1=50 -> running sum 600, 650).
    let win = scope_window_over_buckets(&qrows, ScopeMetric::SumInt(1));
    assert_eq!(win[0].row_number, 1);
    assert_eq!(win[0].running_sum, 600.0);
    assert_eq!(win[1].row_number, 2);
    assert_eq!(win[1].running_sum, 650.0);

    // Live ScopeOverlay O(1) whole-key query.
    let mut base = BTreeMap::new();
    base.insert(10, c10_m0);
    let overlay = ScopeOverlay::from_cubes(
        shape,
        base,
        None,
        ScopeAbsorbed::default(),
        BridgePin::default(),
        ScopeMemberLookup::new(PairProbe::from_pairs(vec![PairRow {
            member: 1,
            scope_key: 10,
        }])),
    );
    let (ov_rows, ov_stats) = run_scope_summary(
        &overlay,
        shape,
        &ScopeRunSpec {
            keys: vec![10],
            grain: ScopeTimeGrain::All,
            window: ScopeMonthWindow::ALL,
            need: SiftScopeNeedMask::ALL,
            merge_all_keys: false,
        },
    )?;
    assert!(ov_stats.exact);
    assert_eq!(ov_rows.len(), 1);
    assert_eq!(ov_rows[0].2.leaf[1].sum, 300);

    // Two-Level Scope Summary folding monthly slices into spine-mapped outer AggGroup!
    let outer_aggs = vec![AggCallSpec::count_star(), AggCallSpec::sum(1, VecTag::I64)];
    assert!(two_scope_eligible(&outer_aggs, false));
    assert!(!two_scope_eligible(&outer_aggs, true));
    let mut outer_grp = AggGroup::new(GroupSpec::new(vec![KeySpec::i64_col(0)], outer_aggs))?;
    let plan = TwoScopePlan {
        scope_keys: vec![10, 20],
        grain: ScopeTimeGrain::All,
        window: ScopeMonthWindow::months(0, 3),
        need: SiftScopeNeedMask::ALL,
        spine_key_map: Some(HashMap::from([(10, 777), (20, 777)])),
        agg_maps: vec![TwoScopeAggMap::RowCount, TwoScopeAggMap::MeasureSumInt(1)],
    };
    let tstats = run_two_scope_monthly(&host, &slices, shape, &plan, &mut outer_grp)?;
    assert_eq!(tstats.buckets_matched_spine, 2);
    let out = outer_grp.finalize(&host)?;
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].keys[0], GroupVal::I64(777));
    assert_eq!(out[0].aggs[0], GroupVal::I64(5)); // 3 + 1 + 1 rows
    assert_eq!(out[0].aggs[1].as_i64(), Some(1050)); // 600 + 50 + 400
    Ok(())
}

#[test]
fn unnest_dict_bitmask_fused_arms_and_two_stream_parity() -> Result<(), SiftError> {
    let host = MemHost::new();

    // Dict: 0="clean", 1="wifi", 2="pool", 3="staff"
    let dict = OwnedDict::from_entries(&["clean", "wifi", "pool", "staff"], 1)?;
    let bm = DictBitmaskTest::from_dict_matches(&dict, &[b"wifi", b"pool"], false);
    assert!(!bm.matches_code(0));
    assert!(bm.matches_code(1) && bm.matches_code(2));
    assert!(!bm.matches_code(3));

    // 3 parent rows:
    // p0 (key=1, val=10): elems [0("clean"), 1("wifi")]
    // p1 (key=1, val=20): elems [2("pool"), 3("staff")]
    // p2 (key=2, val=30): elems [0("clean")]
    let batch = UnnestArrayBatch {
        parent_keys: vec![1, 1, 2],
        parent_vals: vec![10, 20, 30],
        elem_offsets: vec![0, 2, 4, 5],
        elem_vals: vec![Some(0), Some(1), Some(2), Some(3), Some(0)],
        elem_dict_codes: Some(vec![Some(0), Some(1), Some(2), Some(3), Some(0)]),
    };

    let spec = GroupSpec::new(
        vec![KeySpec::i64_col(0)],
        vec![AggCallSpec::count_star(), AggCallSpec::sum(2, VecTag::I64)],
    );
    let mut g_single = AggGroup::new(spec.clone())?;
    let pred = UnnestElemPred::DictMask(bm.clone());
    let st = pull_unnest_into_group(&host, &batch, None, Some(&pred), &mut g_single)?;
    assert_eq!(st.pairs_emitted, 2); // (p0, wifi) and (p1, pool)
    let r = g_single.finalize(&host)?;
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].keys[0], GroupVal::I64(1));
    assert_eq!(r[0].aggs[1].as_i64(), Some(30)); // 10 + 20

    // Fused multi-arm unnest (arm0 filters wifi/pool, arm1 filters clean).
    let mut g_a0 = AggGroup::new(spec.clone())?;
    let mut g_a1 = AggGroup::new(spec.clone())?;
    let bm_clean = DictBitmaskTest::from_dict_matches(&dict, &[b"clean"], false);
    let mut arms = [
        FusedUnnestArm {
            arm_id: 0,
            elem_pred: Some(UnnestElemPred::DictMask(bm)),
            group: &mut g_a0,
        },
        FusedUnnestArm {
            arm_id: 1,
            elem_pred: Some(UnnestElemPred::DictMask(bm_clean)),
            group: &mut g_a1,
        },
    ];
    let fstats = run_fused_unnest_arms(&host, &batch, &mut arms)?;
    assert_eq!(fstats.arms_fed, 2);
    assert_eq!(fstats.total_pairs_emitted, 4);

    // Two-stream unnest: gate stream requires elem == 99 (passes p0 & p2), emit stream expands batch.
    let gate_stream = UnnestArrayBatch {
        parent_keys: vec![1, 1, 2],
        parent_vals: vec![10, 20, 30],
        elem_offsets: vec![0, 1, 2, 3],
        elem_vals: vec![Some(99), Some(1), Some(99)],
        elem_dict_codes: None,
    };
    let mut g_ts = AggGroup::new(spec)?;
    let ts_stats = run_two_stream_unnest(
        &host,
        &TwoStreamBatch {
            gate_stream: &gate_stream,
            gate_pred: &UnnestElemPred::IntEq(99),
            emit_stream: &batch,
            emit_pred: None,
        },
        &mut g_ts,
    )?;
    assert_eq!(ts_stats.parents_passed_gate, 2); // p0 (2 elems) + p2 (1 elem)
    assert_eq!(ts_stats.emit_stats.pairs_emitted, 3);
    Ok(())
}

#[test]
fn proj_choose_seek_in_seek_merge_and_sort_ios_parity() {
    let cols = vec![
        ProjColumn {
            name: "tenant".to_owned(),
            kind: ColKind::Int as u8,
            usable: true,
            ..ProjColumn::default()
        },
        ProjColumn {
            name: "ts".to_owned(),
            kind: ColKind::Int as u8,
            usable: true,
            ..ProjColumn::default()
        },
        ProjColumn {
            name: "score".to_owned(),
            kind: ColKind::F8 as u8,
            usable: true,
            ..ProjColumn::default()
        },
    ];
    let p_spec = ProjSpec {
        keys: vec![proj_key(0, false, false), proj_key(1, true, false)],
        all_columns: true,
        include: vec![2],
    };

    // Query: WHERE tenant IN (10, 20) ORDER BY ts DESC LIMIT 3
    let q = ProjQuery {
        preds: vec![ProjQueryPred {
            leaf: 0,
            op: ProjPredOp::In,
            nvals: 2,
            sel: 0.05,
        }],
        order: vec![proj_key(1, true, false)],
        limit: Some(3),
        read_leaves: vec![0, 1, 2],
    };
    let su = compute_sort_use(&p_spec, &q);
    assert_eq!(su.prefix, 1);
    assert!(su.order_matched);
    assert!(su.in_merge);
    assert_eq!(su.in_key_idx, Some(0));
    assert_eq!(pick_sort_projection(&[&p_spec], &cols, &q), Some(0));

    let base_parts = vec![
        PartDesc::new_derived_payload(1, 0, 50_000, 4 * 1024 * 1024, 7),
        PartDesc::new_derived_payload(2, 0, 50_000, 4 * 1024 * 1024, 7),
    ];
    let serves = vec![
        ProjPartServe {
            serve: ProjServe::Exact,
            why: ProjWhy::Served,
            proj_gen: 101,
        },
        ProjPartServe {
            serve: ProjServe::Exact,
            why: ProjWhy::Served,
            proj_gen: 102,
        },
    ];
    let choice = choose_projection(
        &q,
        &ProjCostModel::default(),
        None,
        &base_parts,
        &cols,
        &[ProjCandidate {
            spec: &p_spec,
            serve: &serves,
        }],
    );
    assert_eq!(choice.cand_idx, Some(0));
    assert_eq!(choice.served_parts, 2);
    assert!(choice.cost < choice.base_cost);

    // O(log granules) ASC seek & IN-seek stream planning.
    let marks = vec![
        GranuleMark {
            granule_id: 0,
            first_key: SeekKeyVal::I64(1),
            last_key: SeekKeyVal::I64(10),
        },
        GranuleMark {
            granule_id: 1,
            first_key: SeekKeyVal::I64(11),
            last_key: SeekKeyVal::I64(20),
        },
        GranuleMark {
            granule_id: 2,
            first_key: SeekKeyVal::I64(21),
            last_key: SeekKeyVal::I64(30),
        },
    ];
    let preds = vec![SeekPred {
        leaf: 0,
        op: SeekPredKind::In(vec![
            SeekKeyVal::I64(20),
            SeekKeyVal::I64(10),
            SeekKeyVal::I64(10),
        ]),
    }];
    let in_idx = in_seek_pred_index(&p_spec, &su, &preds);
    assert_eq!(in_idx, Some(0));
    let vals = in_seek_distinct_values(&[
        SeekKeyVal::I64(20),
        SeekKeyVal::I64(10),
        SeekKeyVal::I64(10),
    ]);
    assert_eq!(vals, vec![SeekKeyVal::I64(10), SeekKeyVal::I64(20)]);
    let p_stream0 = in_seek_stream_preds(&preds, 0, &vals[0]);
    let p_stream1 = in_seek_stream_preds(&preds, 0, &vals[1]);
    let r0 = seek_granule_range(&marks, 0, false, &p_stream0);
    let r1 = seek_granule_range(&marks, 0, false, &p_stream1);
    assert_eq!(r0.map(|r| (r.first_gran, r.last_gran)), Some((0, 0)));
    assert_eq!(r1.map(|r| (r.first_gran, r.last_gran)), Some((1, 1)));

    // Multi-way ProjMerge + unordered ProjTopK parity vs full sort on `ORDER BY ts DESC LIMIT 3`!
    let merge_spec = ProjSpec {
        keys: vec![proj_key(1, true, false)],
        all_columns: true,
        include: Vec::new(),
    };
    let mk_row = |tid: u64, tenant: i64, ts: i64| ProjRow {
        tid,
        cells: vec![Cell::int(tenant), Cell::int(ts), Cell::f8(ts as f64)],
        stale: false,
    };
    let s1 = vec![mk_row(1, 10, 500), mk_row(2, 10, 200)];
    let s2 = vec![mk_row(3, 20, 600), mk_row(4, 20, 100)];
    let unordered = vec![mk_row(5, 10, 300), mk_row(6, 20, 700), mk_row(7, 10, 50)];

    let mut topk = ProjTopK::new(merge_spec.clone(), cols.clone(), Some(3));
    for r in &unordered {
        if topk.accepts(r) {
            topk.offer(r.clone());
        }
    }

    let mut merger = ProjMerge::new(merge_spec.clone(), cols.clone(), Some(3));
    merger.add_stream(VecProjStream::new(s1.clone()));
    merger.add_stream(VecProjStream::new(s2.clone()));
    merger.add_stream(topk.into_sorted_stream());

    let mut merged = Vec::new();
    while let Some(r) = merger.next_row() {
        merged.push(r);
    }

    let mut expected = [s1, s2, unordered].concat();
    expected.sort_by(|a, b| cmp_proj_rows(&merge_spec, &cols, a, b));
    expected.truncate(3);
    assert_eq!(merged, expected);
    assert_eq!(
        merged.iter().map(|r| r.cells[1].i).collect::<Vec<_>>(),
        vec![700, 600, 500]
    );

    // SortIos type check, exact reconstruction check, and 64-entry vet cache.
    assert!(sort_ios_type_ok(20)); // int8
    assert!(!sort_ios_type_ok(3802)); // jsonb requires heap/special decode
    assert!(sort_ios_can_reconstruct(&merged[0], &[0, 1, 2]));
    let mut vcache = SortIosVetCache::new();
    vcache.put(merged[0].tid, merged[0].clone());
    assert_eq!(vcache.take(merged[0].tid), Some(merged[0].clone()));
    assert_eq!(vcache.take(merged[0].tid), None);
}

#[test]
fn or_jnull_only_matches_jnull_not_value_or_absent() {
    use sift_f2_agg::unnest::exec::{SIFT_ELEM_KIND_JNULL, or_jnull_chunk};
    use sift_vec::{ELEM_KIND_ABSENT, ELEM_KIND_VALUE};

    assert_eq!(SIFT_ELEM_KIND_JNULL, 7);
    let mut bits = [0b0100u64];
    let kinds = [
        ELEM_KIND_ABSENT,
        ELEM_KIND_VALUE,
        ELEM_KIND_VALUE,
        SIFT_ELEM_KIND_JNULL,
        SIFT_ELEM_KIND_JNULL,
    ];
    // Mask out index 4 as invalid; only index 3 should be OR'd in, never VALUE (1).
    or_jnull_chunk(&kinds, Some(&[0b01111u64]), &mut bits);
    assert_eq!(bits[0], 0b01100u64);
}

#[test]
fn dict_ne_with_single_and_zero_matches() {
    use sift_f2_agg::unnest::exec::{SCMP_NE, SIFT_ELEM_KIND_JNULL, XTestConj, or_jnull_chunk};
    use sift_vec::{ELEM_KIND_ABSENT, ELEM_KIND_VALUE};

    let mut cj = XTestConj {
        vcol: 0,
        kcol: Some(1),
        op: SCMP_NE as u32,
        is_text: true,
        str_val: b"val".to_vec(),
        i64_val: 0,
        dict_gen: 0,
        nmatch: 0,
        match_code: 0,
        lut: Vec::new(),
    };
    cj.prepare_dict(2, &[0, 3, 8], b"valother", 1);
    let mut bits = [0u64; 1];
    // Elem 0: "val" (VALUE), Elem 1: "other" (VALUE), Elem 2: NULL (ABSENT), Elem 3: NULL (JNULL)
    cj.eval_dict_chunk(&[0, 1, 0, 0], 2, Some(&[0b0011]), &mut bits);
    or_jnull_chunk(
        &[
            ELEM_KIND_VALUE,
            ELEM_KIND_VALUE,
            ELEM_KIND_ABSENT,
            SIFT_ELEM_KIND_JNULL,
        ],
        None,
        &mut bits,
    );
    assert_eq!(bits[0], 0b1010);

    // New granule without "val": every valid string + JNULL matches, ABSENT does not.
    cj.prepare_dict(1, &[0, 5], b"other", 2);
    cj.eval_dict_chunk(&[0, 0, 0], 1, Some(&[0b001]), &mut bits);
    or_jnull_chunk(
        &[ELEM_KIND_VALUE, ELEM_KIND_ABSENT, SIFT_ELEM_KIND_JNULL],
        None,
        &mut bits,
    );
    assert_eq!(bits[0], 0b101);
}
