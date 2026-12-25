#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_vec::{
    AccWide, AggAcc, ArgDir, ArgExt, ArgExtI64Acc, ArgExtVal, BatchSel, BitMask2048, ColData,
    ColVec, FSumState, FloatSumAcc, FloatSumMode, MinMaxVal, MomKind, NanFoldTable, NanOp, Num256,
    Validity, WelfordAcc, argext_cmp_key, f8_cmp, f8_takes, i128_to_pg_digits, ord_u64_of_f64,
    ord_u64_of_i64, wide_to_pg_digits,
};

#[test]
fn pg_float8_total_order_zero_and_nan_parity() {
    let qnan1 = f64::from_bits(0x7FF8_0000_0000_0001);
    let qnan2 = f64::from_bits(0xFFF8_0000_0000_0042);

    // PG float8 order: -Inf < -1.0 < -0.0 == +0.0 < +1.0 < +Inf < NaN == NaN
    assert_eq!(f8_cmp(-0.0, 0.0), 0);
    assert_eq!(f8_cmp(qnan1, qnan2), 0);
    assert!(f8_cmp(f64::INFINITY, qnan1) < 0);
    assert!(f8_cmp(qnan1, f64::INFINITY) > 0);
    assert!(f8_cmp(f64::NEG_INFINITY, -1.0) < 0);

    // f8_takes matches PG float8smaller / float8larger: later of equal values wins!
    assert!(f8_takes(-0.0, 0.0, true));
    assert!(f8_takes(0.0, -0.0, true));
    assert!(f8_takes(-0.0, 0.0, false));
    assert!(f8_takes(qnan2, qnan1, false));

    // MIN / MAX batch folding preserves PG -0.0/+0.0 last-winner and NaN > +Inf
    let vals = [1.0, f64::INFINITY, -0.0, 0.0, qnan1];
    let col = ColVec::all_valid(ColData::F64(&vals), vals.len() as u16);
    let sel = BatchSel::all(vals.len() as u16);

    let mut mn = AggAcc::min();
    let mut mx = AggAcc::max();
    mn.fold_batch(&col, &sel).unwrap();
    mx.fold_batch(&col, &sel).unwrap();

    if let AggAcc::Min(m) = mn {
        match m.val {
            Some(MinMaxVal::F64(x)) => {
                assert_eq!(x, 0.0);
                // 0.0 came after -0.0, so +0.0 wins as the later equal minimum.
                assert!(x.is_sign_positive());
            }
            other => panic!("unexpected min: {other:?}"),
        }
    }
    if let AggAcc::Max(m) = mx {
        match m.val {
            Some(MinMaxVal::F64(x)) => assert!(x.is_nan()),
            other => panic!("unexpected max: {other:?}"),
        }
    }

    // Reverse order of zeros: -0.0 comes after +0.0 -> -0.0 wins!
    let vals_rev = [5.0, 0.0, -0.0];
    let col_rev = ColVec::all_valid(ColData::F64(&vals_rev), 3);
    let sel_rev = BatchSel::all(3);
    let mut mn2 = AggAcc::min();
    mn2.fold_batch(&col_rev, &sel_rev).unwrap();
    if let AggAcc::Min(m) = mn2 {
        match m.val {
            Some(MinMaxVal::F64(x)) => {
                assert_eq!(x, 0.0);
                assert!(x.is_sign_negative());
            }
            other => panic!("unexpected min: {other:?}"),
        }
    }
}

#[test]
fn sum_f64_exact_vs_compensated_vs_fast_tree_parity() {
    // Classic catastrophic cancellation: 1e16 + 1.0 + 1.0 - 1e16
    let cancel = [1e16, 1.0, 1.0, -1e16];
    let col = ColVec::all_valid(ColData::F64(&cancel), cancel.len() as u16);
    let sel = BatchSel::all(cancel.len() as u16);

    let mut fsum = AggAcc::sum_f64(FloatSumMode::FSumGrid, false);
    let mut neum = AggAcc::sum_f64(FloatSumMode::Neumaier, false);
    let mut exact_row = AggAcc::sum_f64(FloatSumMode::ExactRowOrder, false);
    let mut fast_tree = AggAcc::sum_f64(FloatSumMode::FastTree, false);

    fsum.fold_batch(&col, &sel).unwrap();
    neum.fold_batch(&col, &sel).unwrap();
    exact_row.fold_batch(&col, &sel).unwrap();
    fast_tree.fold_batch(&col, &sel).unwrap();

    let v_fsum = match fsum {
        AggAcc::SumF64(s) => s.value().unwrap().unwrap(),
        _ => unreachable!(),
    };
    let v_neum = match neum {
        AggAcc::SumF64(s) => s.value().unwrap().unwrap(),
        _ => unreachable!(),
    };
    let v_row = match exact_row {
        AggAcc::SumF64(s) => s.value().unwrap().unwrap(),
        _ => unreachable!(),
    };
    let v_fast = match fast_tree {
        AggAcc::SumF64(s) => s.value().unwrap().unwrap(),
        _ => unreachable!(),
    };

    // Both FSumGrid and Neumaier recover exact 2.0 despite 1e16 cancellation!
    assert_eq!(v_fsum, 2.0);
    assert_eq!(v_neum, 2.0);
    // Strict row-order matches (((1e16 + 1.0) + 1.0) + (-1e16)) == 0.0
    assert_eq!(v_row, (((1e16f64 + 1.0) + 1.0) + (-1e16)));
    // FastTree adds lanes (0: 1e16, 1: 1.0, 2: 1.0, 3: -1e16) -> (1e16+1) + (1-1e16) == 0.0
    assert_eq!(v_fast, 0.0);

    // FSumGrid order independence & parallel combine + RawAcc32 roundtrip
    let data = [1e15, -1e15, 0.125, 1e-6, 42.5, -42.5, 3.25, -1e-6];
    let mut serial = FSumState::EMPTY;
    for &x in &data {
        serial.add(x, NanOp::Pl8, NanFoldTable::DEFAULT);
    }
    let mut left = FSumState::EMPTY;
    let mut right = FSumState::EMPTY;
    for (i, &x) in data.iter().rev().enumerate() {
        if i % 2 == 0 {
            left.add(x, NanOp::Pl8, NanFoldTable::DEFAULT);
        } else {
            right.add(x, NanOp::Pl8, NanFoldTable::DEFAULT);
        }
    }
    let raw_l = left.to_raw32();
    let mut unpacked_l = FSumState::from_raw32(raw_l);
    unpacked_l.combine(&right, NanOp::Pl8, NanFoldTable::DEFAULT);
    assert_eq!(
        serial.value().unwrap().to_bits(),
        unpacked_l.value().unwrap().to_bits()
    );
    assert_eq!(serial.value().unwrap(), 3.375);

    // Special values: -0.0 identity, +Inf + -Inf => NaN, finite overflow => Err
    let mut neg_zeros = FloatSumAcc::new(FloatSumMode::FSumGrid, NanOp::Pl8);
    neg_zeros.add(-0.0).unwrap();
    neg_zeros.add(-0.0).unwrap();
    assert!(neg_zeros.value().unwrap().unwrap().is_sign_negative());
    neg_zeros.add(0.0).unwrap();
    assert!(neg_zeros.value().unwrap().unwrap().is_sign_positive());

    let mut inf_cancel = FloatSumAcc::new(FloatSumMode::FSumGrid, NanOp::Pl8);
    inf_cancel.add(f64::INFINITY).unwrap();
    inf_cancel.add(f64::NEG_INFINITY).unwrap();
    assert!(inf_cancel.value().unwrap().unwrap().is_nan());

    let mut ovf = FloatSumAcc::new(FloatSumMode::FSumGrid, NanOp::Pl8);
    ovf.add(f64::MAX).unwrap();
    ovf.add(f64::MAX).unwrap();
    assert!(ovf.value().is_err());
}

#[test]
fn acc_wide_192bit_and_pg_wire_digits() {
    let mut a = AccWide::ZERO;
    let mut b = AccWide::ZERO;
    a.add_i128(i128::MAX).unwrap();
    b.add_i128(i128::MAX).unwrap();
    b.add_i64(2).unwrap();
    a.combine(&b).unwrap();
    assert_eq!(a.count, 3);
    assert!(!a.fits_i128());
    // 2 * (2^127 - 1) + 2 = 2^128 => l0=0, l1=0, l2=1
    assert_eq!((a.l0, a.l1, a.l2), (0, 0, 1));

    // Subtract back to fit i128
    a.add_num256(&Num256::from_i128(i128::MIN)).unwrap();
    a.add_num256(&Num256::from_i128(i128::MIN)).unwrap();
    assert!(a.fits_i128());
    assert_eq!(a.to_i128(), Some(0));

    // Base-10000 wire digits for -12345.67 (scaled by 10^2 => -1234567)
    let wire = i128_to_pg_digits(-1_234_567, 2).unwrap();
    assert!(wire.neg);
    assert_eq!(wire.weight, 1);
    assert_eq!(wire.dscale, 2);
    assert_eq!(wire.digits, vec![1, 2345, 6700]);
    let bytes = wire.encode_wire();
    assert_eq!(bytes.len(), 8 + 3 * 2);

    let wide_wire = wide_to_pg_digits((-1_234_567i64) as u64, u64::MAX, -1, 2);
    assert_eq!(wide_wire, wire);

    // NaN contagion in AccWide
    let mut w_nan = AccWide::ZERO;
    w_nan.add_i64(10).unwrap();
    w_nan.add_nan();
    w_nan.add_i64(20).unwrap();
    assert!(w_nan.is_nan());
    assert!(w_nan.to_pg_digits(2).is_nan);

    // 192-bit overflow error
    let mut w_ovf = AccWide {
        count: 1,
        l0: u64::MAX,
        l1: u64::MAX,
        l2: i64::MAX,
    };
    assert!(w_ovf.add_i64(1).is_err());
}

#[test]
fn welford_variance_stddev_and_bool_agg_parity() {
    let samples = [2.0, 4.0, 4.0, 4.0, 5.0, 5.0, 7.0, 9.0];
    let mut serial = WelfordAcc::EMPTY;
    for &x in &samples {
        serial.add(x);
    }
    assert!((serial.finalize(MomKind::VarPop).unwrap().unwrap() - 4.0).abs() < 1e-12);
    assert!((serial.finalize(MomKind::StddevPop).unwrap().unwrap() - 2.0).abs() < 1e-12);
    assert!((serial.finalize(MomKind::VarSamp).unwrap().unwrap() - (32.0 / 7.0)).abs() < 1e-12);

    // Parallel merge matches serial
    let mut p1 = WelfordAcc::EMPTY;
    let mut p2 = WelfordAcc::EMPTY;
    for &x in &samples[..3] {
        p1.add(x);
    }
    for &x in &samples[3..] {
        p2.add(x);
    }
    p1.merge(&p2);
    assert!((p1.finalize(MomKind::VarPop).unwrap().unwrap() - 4.0).abs() < 1e-12);

    // Single row: var_samp / stddev_samp => NULL (None), var_pop => 0.0
    let mut one = WelfordAcc::EMPTY;
    one.add(42.0);
    assert_eq!(one.finalize(MomKind::VarSamp).unwrap(), None);
    assert_eq!(one.finalize(MomKind::StddevSamp).unwrap(), None);
    assert_eq!(one.finalize(MomKind::VarPop).unwrap(), Some(0.0));

    // BoolAnd / BoolOr via AggAcc::fold_batch + combine
    let bools = [1u8, 0, 1, 1];
    let mut valid = BitMask2048::ZERO;
    valid.set(0);
    valid.set(2);
    valid.set(3); // row 1 (false) is NULL -> skipped!
    let col = ColVec::new(ColData::Bool(&bools), Validity::Bitmap(&valid.words), 4);
    let sel = BatchSel::all(4);

    let mut ba = AggAcc::bool_and();
    let mut bo = AggAcc::bool_or();
    ba.fold_batch(&col, &sel).unwrap();
    bo.fold_batch(&col, &sel).unwrap();
    assert!(matches!(
        ba,
        AggAcc::BoolAnd {
            count: 3,
            val: true
        }
    ));
    assert!(matches!(
        bo,
        AggAcc::BoolOr {
            count: 3,
            val: true
        }
    ));
}

#[test]
fn argext_tie_breaking_null_semantics_and_order_keys() {
    // Order-preserving key monotonicity
    assert!(ord_u64_of_i64(i64::MIN) < ord_u64_of_i64(-1));
    assert!(ord_u64_of_i64(-1) < ord_u64_of_i64(0));
    assert!(ord_u64_of_i64(0) < ord_u64_of_i64(i64::MAX));

    assert!(ord_u64_of_f64(f64::NEG_INFINITY) < ord_u64_of_f64(-1.0));
    assert!(ord_u64_of_f64(-1.0) < ord_u64_of_f64(-0.0));
    assert_eq!(ord_u64_of_f64(-0.0), ord_u64_of_f64(0.0));
    assert!(ord_u64_of_f64(0.0) < ord_u64_of_f64(1.0));
    assert!(ord_u64_of_f64(1.0) < ord_u64_of_f64(f64::INFINITY));
    assert!(ord_u64_of_f64(f64::INFINITY) < ord_u64_of_f64(f64::NAN));

    // Compact 32-byte ArgExtI64Acc: tie keeps FIRST offered; NULL val on winner stays NULL
    let mut acc_max = ArgExtI64Acc::EMPTY;
    acc_max.offer(ArgDir::Max, ord_u64_of_i64(10), Some(100));
    acc_max.offer(ArgDir::Max, ord_u64_of_i64(20), Some(200));
    acc_max.offer(ArgDir::Max, ord_u64_of_i64(20), Some(999)); // tie -> 200 stays!
    assert_eq!(acc_max.result(), Some(200));
    acc_max.offer(ArgDir::Max, ord_u64_of_i64(30), None); // new winner has NULL val!
    assert_eq!(acc_max.result(), None);

    // Batch folding with NULL cmp ignored, tie-breaking first-wins, and float cmp keys
    let vals = [10i64, 20, 30, 40, 50];
    let cmps = [1.5f64, f64::NAN, -0.0, 0.0, 100.0];
    let mut cmp_valid = BitMask2048::all_set(5);
    cmp_valid.clear(1); // row 1 (NaN) is NULL -> must be ignored!

    let val_col = ColVec::all_valid(ColData::I64(&vals), 5);
    let cmp_col = ColVec::new(ColData::F64(&cmps), Validity::Bitmap(&cmp_valid.words), 5);
    assert_eq!(argext_cmp_key(&cmp_col, 1), None);

    let sel = BatchSel::all(5);
    let mut amax = ArgExt::new(ArgDir::Max);
    let mut amin = ArgExt::new(ArgDir::Min);
    amax.fold_batch(&val_col, &cmp_col, &sel);
    amin.fold_batch(&val_col, &cmp_col, &sel);

    assert_eq!(amax.result(), Some(&ArgExtVal::Int(50)));
    // -0.0 (row 2 -> val 30) ties with +0.0 (row 3 -> val 40): FIRST offered (30) wins!
    assert_eq!(amin.result(), Some(&ArgExtVal::Int(30)));
}
