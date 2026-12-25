#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_vec::{
    AFILT_EXPLORE, AFILT_WARMUP, AdaptiveFilter, BatchSel, BitMask2048, ColData, ColVec,
    ConjunctInit, CostClass, FilterClause, FilterPivot, FilterPred, FilterProofMask, FirstRaise,
    InSet, IntInSet, NanMask, OwnedDict, PredOp, StrView, Validity, check_clause_raises,
    clause_pred_reach, clause_union_rows, cost_class_ns, pivot_transpose64,
};

#[test]
fn inset_wide_dense_dict_and_3vl_null_parity() {
    // 1. IntInSet plain (<=16) vs bloom+hash (>16) including i64::MIN sentinel
    let small = IntInSet::build(&[5, 1, 9, 5, i64::MIN], None);
    assert!(!small.has_index());
    assert!(small.contains(i64::MIN));
    assert!(small.contains(5));
    assert!(!small.contains(2));

    let mut big_vals: Vec<i64> = (0..100).map(|i| i * 7 - 200).collect();
    big_vals.push(i64::MIN);
    let big = IntInSet::build(&big_vals, None);
    assert!(big.has_index());
    assert!(big.contains(i64::MIN));
    for &v in &big_vals {
        assert!(big.contains(v));
    }
    assert!(!big.contains(-199));
    assert!(!big.contains(i64::MAX));

    // Memory-capped IntInSet falls back to binary search with identical results
    let capped = IntInSet::build(&big_vals, Some(64));
    assert!(!capped.has_index());
    assert!(capped.contains(i64::MIN));
    assert!(capped.contains(big_vals[42]));

    // 2. InSet::I32 dense LUT (<4096 span) vs wide span (>=4096)
    let dense_i32 = InSet::from_i32(&[100, 105, 110, 150], false);
    let wide_i32 = InSet::from_i32(&(0..30).map(|i| i * 1000).collect::<Vec<_>>(), false);
    let i32_col_data: Vec<i32> = (95..160).collect();
    let i32_col = ColVec::all_valid(ColData::I32(&i32_col_data), i32_col_data.len() as u16);

    let c_dense = FilterClause::new(vec![FilterPred::in_set(0, dense_i32)]);
    let m_dense = c_dense.eval(&[i32_col], i32_col.len, None);
    assert_eq!(
        m_dense.iter_ones(i32_col.len).collect::<Vec<_>>(),
        vec![5, 10, 15, 55]
    );

    let wide_col_data = [
        0i32, 1000, 1500, 29_000, 30_000, 5000, 6000, 7000, 8000, 9000,
    ];
    let wide_col = ColVec::all_valid(ColData::I32(&wide_col_data), wide_col_data.len() as u16);
    let c_wide = FilterClause::new(vec![FilterPred::in_set(0, wide_i32)]);
    let m_wide = c_wide.eval(&[wide_col], wide_col.len, None);
    assert_eq!(
        m_wide.iter_ones(wide_col.len).collect::<Vec<_>>(),
        vec![0, 1, 3, 5, 6, 7, 8, 9]
    );

    // 3. InSet::Str over Dict32 (1-match SIMD vs multi-match LUT) & InSet::Dict32
    let dict = OwnedDict::from_entries(
        &[
            b"red".as_slice(),
            b"green".as_slice(),
            b"blue".as_slice(),
            b"yellow".as_slice(),
        ],
        1,
    )
    .unwrap();
    let codes = [0u32, 1, 2, 3, 0, 2, 1, 3, 2, 0];
    let dict_col = ColVec::all_valid(
        ColData::Dict32 {
            codes: &codes,
            dict: dict.as_view(),
        },
        codes.len() as u16,
    );
    let str_in = FilterClause::new(vec![FilterPred::in_set(
        0,
        InSet::from_bytes(&[b"green".as_slice(), b"yellow".as_slice()], false),
    )]);
    assert_eq!(
        str_in
            .eval(&[dict_col], dict_col.len, None)
            .iter_ones(dict_col.len)
            .collect::<Vec<_>>(),
        vec![1, 3, 6, 7]
    );
    let dict_in = FilterClause::new(vec![FilterPred::in_set(
        0,
        InSet::from_dict_codes(&[2], false),
    )]);
    assert_eq!(
        dict_in
            .eval(&[dict_col], dict_col.len, None)
            .iter_ones(dict_col.len)
            .collect::<Vec<_>>(),
        vec![2, 5, 8]
    );

    // 4. InSet::I128 & InSet::F64 (-0.0 == +0.0, NaN == NaN)
    let f_set = InSet::from_f64(&[-0.0, 2.5, f64::NAN], false);
    assert!(f_set.contains_f64(0.0));
    assert!(f_set.contains_f64(f64::NAN));
    assert!(!f_set.contains_f64(1.0));

    let i128_set = InSet::from_i128(&[i128::MIN, 0, i128::MAX], false, true);
    assert!(i128_set.contains_i128(i128::MAX));
    assert!(i128_set.has_nan());

    // 5. SQL 3VL IN / NOT IN with empty array and NULL element
    let vals = [1i64, 2, 3, 4, 5, 6, 7, 8, 9, 10];
    let mut valid = BitMask2048::all_set(10);
    valid.clear(2); // row 2 is NULL
    let col = ColVec::new(ColData::I64(&vals), Validity::Bitmap(&valid.words), 10);

    // NOT IN () is TRUE even for NULL rows (matching PG `x <> ALL('{}')`)
    let not_in_empty =
        FilterClause::new(vec![FilterPred::not_in_set(0, InSet::from_i64(&[], false))]);
    assert_eq!(not_in_empty.eval(&[col], 10, None).popcount(), 10);

    // IN (1, NULL) matches row 0; NOT IN (1, NULL) matches NO rows!
    let in_with_null = FilterClause::new(vec![FilterPred::in_set(0, InSet::from_i64(&[1], true))]);
    assert_eq!(
        in_with_null
            .eval(&[col], 10, None)
            .iter_ones(10)
            .collect::<Vec<_>>(),
        vec![0]
    );
    let not_in_with_null =
        FilterClause::new(vec![FilterPred::not_in_set(0, InSet::from_i64(&[1], true))]);
    assert_eq!(not_in_with_null.eval(&[col], 10, None).popcount(), 0);
}

#[test]
fn clause_pred_reach_3vl_short_circuit_and_raising_order_parity() {
    // Clause:
    //   pred 0 (conjunct):   col0 > 0
    //   pred 1 (OR grp 1):   col1 = 10
    //   pred 2 (OR grp 1):   col2 > 0   [MAY RAISE on col2]
    //   pred 3 (conjunct):   col3 = 1   [MAY RAISE on col3]
    //
    // Rows (n=8):
    //   r0: col0=0    (FALSE)          -> killed at pred 0; never reaches pred 1,2,3
    //   r1: col0=NULL (UNKNOWN)        -> killed at pred 0; never reaches pred 1,2,3
    //   r2: col0=5, col1=10            -> pred 1 TRUE; short-circuits OR -> skips pred 2! reaches pred 3!
    //   r3: col0=5, col1=0,  col2=1    -> pred 1 FALSE -> reaches pred 2 (TRUE) -> reaches pred 3
    //   r4: col0=5, col1=NULL, col2=0  -> pred 1 UNKNOWN -> MUST reach pred 2 (FALSE) -> killed before pred 3!
    //   r5: col0=5, col1=0,  col2=NULL -> pred 1 FALSE -> reaches pred 2 (UNKNOWN) -> killed before pred 3!
    //   r6: col0=5, col1=10, col3=1    -> pred 1 TRUE -> skips pred 2 -> reaches pred 3 (TRUE)
    //   r7: col0=5, col1=0,  col2=1    -> reaches pred 2 and pred 3
    let col0_d = [0i64, 0, 5, 5, 5, 5, 5, 5];
    let mut col0_v = BitMask2048::all_set(8);
    col0_v.clear(1);

    let col1_d = [10i64, 10, 10, 0, 0, 0, 10, 0];
    let mut col1_v = BitMask2048::all_set(8);
    col1_v.clear(4);

    let col2_d = [1i64, 1, 1, 1, 0, 0, 1, 1];
    let mut col2_v = BitMask2048::all_set(8);
    col2_v.clear(5);

    let col3_d = [1i64, 1, 0, 1, 1, 1, 1, 1];

    let cols = [
        ColVec::new(ColData::I64(&col0_d), Validity::Bitmap(&col0_v.words), 8),
        ColVec::new(ColData::I64(&col1_d), Validity::Bitmap(&col1_v.words), 8),
        ColVec::new(ColData::I64(&col2_d), Validity::Bitmap(&col2_v.words), 8),
        ColVec::all_valid(ColData::I64(&col3_d), 8),
    ];

    let clause = FilterClause::new(vec![
        FilterPred::cmp_i64(0, PredOp::Gt, 0),
        FilterPred::cmp_i64(1, PredOp::Eq, 10).in_or_group(1),
        FilterPred::cmp_i64(2, PredOp::Gt, 0)
            .in_or_group(1)
            .with_may_raise(true),
        FilterPred::cmp_i64(3, PredOp::Eq, 1).with_may_raise(true),
    ]);

    assert_eq!(
        clause_pred_reach(&clause, 0, &cols, 8, None)
            .iter_ones(8)
            .collect::<Vec<_>>(),
        vec![0, 1, 2, 3, 4, 5, 6, 7]
    );
    assert_eq!(
        clause_pred_reach(&clause, 1, &cols, 8, None)
            .iter_ones(8)
            .collect::<Vec<_>>(),
        vec![2, 3, 4, 5, 6, 7]
    );
    // Crucial 3VL OR short-circuit: r2 & r6 satisfied pred 1 (TRUE), so they DO NOT reach pred 2!
    // r4 had col1=NULL (UNKNOWN), so it MUST still reach pred 2!
    assert_eq!(
        clause_pred_reach(&clause, 2, &cols, 8, None)
            .iter_ones(8)
            .collect::<Vec<_>>(),
        vec![3, 4, 5, 7]
    );
    // r4 (col2=0) and r5 (col2=NULL) failed OR group 1, so they do NOT reach pred 3!
    assert_eq!(
        clause_pred_reach(&clause, 3, &cols, 8, None)
            .iter_ones(8)
            .collect::<Vec<_>>(),
        vec![2, 3, 6, 7]
    );
    // Final passing rows: r3, r6, r7
    assert_eq!(
        clause.eval(&cols, 8, None).iter_ones(8).collect::<Vec<_>>(),
        vec![3, 6, 7]
    );

    // Raising-order parity:
    // Case A: col2 would raise on short-circuited rows r0, r1, r2, r6 -> MUST NOT RAISE!
    let mut raise_col2 = BitMask2048::ZERO;
    for r in [0, 1, 2, 6] {
        raise_col2.set(r);
    }
    let no_raise = check_clause_raises(
        &clause,
        &cols,
        &[None, None, Some(&raise_col2), None],
        8,
        None,
    );
    assert_eq!(no_raise, None);

    // Case B: col2 raises on r4 (pred 2) AND col3 raises on r2 (pred 3).
    // Row-major PG order: r2 < r4, and r2 reaches pred 3 (short-circuiting pred 2) -> r2 MUST win!
    raise_col2.set(4);
    let mut raise_col3 = BitMask2048::ZERO;
    raise_col3.set(2);
    let first = check_clause_raises(
        &clause,
        &cols,
        &[None, None, Some(&raise_col2), Some(&raise_col3)],
        8,
        None,
    );
    assert_eq!(
        first,
        Some(FirstRaise {
            row: 2,
            pred_idx: 3,
            col: 3,
        })
    );
}

#[test]
fn filter_clause_simd_scalar_like_and_nan_parity() {
    // Test across SIMD threshold (<8 vs >=8 up to 2048) + LIKE/ILIKE + numeric NaN
    let n = 135u16;
    let ints: Vec<i64> = (0..i64::from(n)).collect();
    let floats: Vec<f64> = (0..n)
        .map(|i| if i == 100 { f64::NAN } else { f64::from(i) })
        .collect();
    let mut nan_mask = BitMask2048::ZERO;
    nan_mask.set(10);
    let mut num_valid = BitMask2048::all_set(n);
    num_valid.clear(10); // row 10 is numeric NaN
    num_valid.clear(11); // row 11 is SQL NULL

    let strs_owned: Vec<String> = (0..n).map(|i| format!("hotel_{i:03}_suite")).collect();
    let str_views: Vec<StrView<'_>> = strs_owned
        .iter()
        .map(|s| StrView::from_bytes(s.as_bytes()))
        .collect();

    let cols = [
        ColVec::all_valid(ColData::I64(&ints), n),
        ColVec::all_valid(ColData::F64(&floats), n),
        ColVec::new(
            ColData::Num64 {
                vals: &ints,
                scale: 2,
                nan: NanMask::Bitmap(&nan_mask.words),
            },
            Validity::Bitmap(&num_valid.words),
            n,
        ),
        ColVec::all_valid(ColData::Str(&str_views), n),
    ];

    // Numeric NaN: row 10 is NOT NULL, row 11 IS NULL, row 10 > 50 is TRUE!
    let c_nn = FilterClause::new(vec![FilterPred::not_null(2)]);
    let m_nn = c_nn.eval(&cols, n, None);
    assert!(m_nn.get(10));
    assert!(!m_nn.get(11));

    let c_gt = FilterClause::new(vec![FilterPred::cmp_i64(2, PredOp::Gt, 130)]);
    let m_gt = c_gt.eval(&cols, n, None);
    assert_eq!(
        m_gt.iter_ones(n).collect::<Vec<_>>(),
        vec![10, 131, 132, 133, 134]
    );

    // LIKE / ILIKE + f64 NaN > 100.0
    let c_like = FilterClause::new(vec![
        FilterPred::like(3, "hotel_10%_suite").unwrap(),
        FilterPred::cmp_f64(1, PredOp::Gt, 100.0),
    ]);
    // row 100 has NaN (> 100.0 in PG float8 order!), plus 101..=109
    assert_eq!(
        c_like.eval(&cols, n, None).iter_ones(n).collect::<Vec<_>>(),
        (100..=109u16).collect::<Vec<_>>()
    );
}

#[test]
fn filter_pivot_64_clauses_transpose_slice_and_proof_bypass() {
    // Verify 64x64 bit-matrix transpose directly
    let mut mat = [0u64; 64];
    for (f, row) in mat.iter_mut().enumerate() {
        *row = (1u64 << f) | (1u64 << ((f * 7 + 3) & 63));
    }
    let orig = mat;
    pivot_transpose64(&mut mat);
    for (r, &m_row) in mat.iter().enumerate() {
        for (f, &orig_row) in orig.iter().enumerate() {
            let expected = (orig_row >> r) & 1;
            let got = (m_row >> f) & 1;
            assert_eq!(got, expected, "transpose mismatch at r={r}, f={f}");
        }
    }

    // 64 clauses over 130 rows, with clause 3 proven all-true by FilterProofMask
    let n = 130u16;
    let col_data: Vec<i64> = (0..i64::from(n)).collect();
    let col = ColVec::all_valid(ColData::I64(&col_data), n);
    let clauses: Vec<FilterClause> = (0..64usize)
        .map(|f| FilterClause::new(vec![FilterPred::cmp_i64(0, PredOp::Eq, f as i64)]))
        .collect();

    let bs = BatchSel::all(n);
    let proof = FilterProofMask::NONE.with_clause(3);
    let mut pivot = FilterPivot::new(64).unwrap();
    let mut eval_called_for_3 = false;
    pivot.eval_with(&bs, proof, |f, active| {
        if f == 3 {
            eval_called_for_3 = true;
        }
        clauses[f].eval(&[col], n, Some(active))
    });
    assert!(!eval_called_for_3);
    assert_eq!(pivot.bits(3).popcount(), n);

    let rows = pivot.rows();
    assert_eq!(rows.len(), usize::from(n));
    for (r, &row_mask) in rows.iter().enumerate().take(usize::from(n)) {
        let mut expected_row_mask = 1u64 << 3; // clause 3 proven all-true
        if r < 64 {
            expected_row_mask |= 1u64 << r;
        }
        assert_eq!(
            row_mask, expected_row_mask,
            "row {r} transposed mask mismatch"
        );
    }

    // Slicing narrows to even rows only; union_rows combines clauses 2 and 4
    let mut even = BitMask2048::ZERO;
    for r in (0..usize::from(n)).step_by(2) {
        even.set(r);
    }
    let bs_even = BatchSel::from_mask(even, n);
    pivot.slice(&bs_even);
    assert_eq!(pivot.bits(1).popcount(), 0); // row 1 is odd -> sliced out
    assert_eq!(pivot.bits(2).popcount(), 1); // row 2 is even -> kept
    let union_sel = pivot.union_rows((1u64 << 2) | (1u64 << 4), &bs_even);
    assert_eq!(union_sel.iter().collect::<Vec<_>>(), vec![2, 4]);

    // clause_union_rows honors all_true shortcut
    let u = clause_union_rows(
        &clauses,
        &[col],
        n,
        &bs_even.mask,
        (1u64 << 3) | (1u64 << 5),
        proof,
    );
    assert_eq!(u, bs_even.mask);
}

#[test]
fn adaptive_filter_reorders_free_conjuncts_and_never_crosses_barriers() {
    assert_eq!(cost_class_ns(CostClass::Const), 0.1);
    assert_eq!(cost_class_ns(CostClass::StrBlock), 15.0);

    // Layout:
    //   slot 0: free (col 10), slow prior
    //   slot 1: free (col 20), fast prior
    //   slot 2: BARRIER (may raise, barrier_group = 1)
    //   slot 3: free (col 30), slow prior
    //   slot 4: free (col 40), fast prior
    let init = [
        ConjunctInit {
            col: 10,
            barrier_group: 0,
            pass_prior: 0.9,
            cpu_ns_row: 10.0,
            io_bytes_row: 8.0,
        },
        ConjunctInit {
            col: 20,
            barrier_group: 0,
            pass_prior: 0.1,
            cpu_ns_row: 1.0,
            io_bytes_row: 1.0,
        },
        ConjunctInit {
            col: 99,
            barrier_group: 1,
            pass_prior: 0.5,
            cpu_ns_row: 5.0,
            io_bytes_row: 4.0,
        },
        ConjunctInit {
            col: 30,
            barrier_group: 0,
            pass_prior: 0.9,
            cpu_ns_row: 10.0,
            io_bytes_row: 8.0,
        },
        ConjunctInit {
            col: 40,
            barrier_group: 0,
            pass_prior: 0.1,
            cpu_ns_row: 1.0,
            io_bytes_row: 1.0,
        },
    ];

    let mut af = AdaptiveFilter::new(&init, false);
    // Initial prior sort reorders within each free segment, NEVER crossing slot 2!
    assert_eq!(af.order(), &[1, 0, 2, 4, 3]);
    assert!(af.dense());

    // Now runtime measurements invert selectivity: slot 0 becomes super selective, slot 1 passes 99%
    for g in 0..AFILT_EXPLORE {
        af.record(0, 1000, 10, 500.0, 1000, 1000);
        af.record(1, 1000, 990, 5000.0, 8000, 1000);
        af.record(2, 10, 5, 50.0, 100, 1000);
        af.record(3, 5, 1, 10.0, 100, 1000);
        af.record(4, 5, 5, 500.0, 4000, 1000);
        af.granule_done(g < 10);

        // Invariant at EVERY single granule (including warmup, epoch resorts, and explore!):
        // barrier slot 2 MUST remain at index 2, {0,1} strictly before it, {3,4} strictly after it!
        let ord = af.order();
        assert_eq!(ord[2], 2, "raising barrier moved at granule {g}: {ord:?}");
        assert!(ord[0] < 2 && ord[1] < 2);
        assert!(ord[3] > 2 && ord[4] > 2);
        if g + 1 == AFILT_WARMUP {
            assert_eq!(af.base_order()[0], 0);
            assert_eq!(af.base_order()[3], 3);
        }
    }
    // At granule 64, exploration fires on a free non-front conjunct
    assert!(af.explore_slot().is_some());
    assert_ne!(af.explore_slot(), Some(2));
    // Last 32 granules all had survived == false -> dense() is now false
    assert!(!af.dense());
}
