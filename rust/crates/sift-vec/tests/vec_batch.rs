#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_host::SiftError;
use sift_vec::{
    AggBudget, AggMemComp, BatchCol, BatchSel, BitMask2048, CellState, ColData, ColVec, ConstVal,
    FilterProofMask, NanMask, Num256, OwnedColVec, OwnedDict, STRVIEW_INLINE_MAX, ScanBatch,
    SpineKeyKind, StrView, Uuid16, VEC_LEN, Validity, VecTag,
};

#[test]
fn bitmask2048_ops_and_edge_lengths() {
    for &n in &[0u16, 1, 7, 63, 64, 65, 127, 128, 1000, 2047, 2048] {
        let all = BitMask2048::all_set(n);
        assert_eq!(all.popcount(), n);
        assert_eq!(all.popcount_prefix(n), n);
        let collected: Vec<u16> = all.iter_ones(n).collect();
        let expected: Vec<u16> = (0..n).collect();
        assert_eq!(collected, expected);

        let mut sel = vec![0u16; VEC_LEN + 8];
        let k = all.to_sel16(n, &mut sel);
        assert_eq!(k, n);
        assert_eq!(&sel[..usize::from(k)], expected.as_slice());
    }

    let mut a = BitMask2048::ZERO;
    let mut b = BitMask2048::ZERO;
    for r in [0usize, 5, 63, 64, 129, 2047] {
        a.set(r);
    }
    for r in [5usize, 64, 200, 2047] {
        b.set(r);
    }
    let mut inter = a;
    assert_eq!(inter.bitand_assign(&b, 2048), 3);
    assert_eq!(inter.iter_ones(2048).collect::<Vec<_>>(), vec![5, 64, 2047]);

    let mut diff = a;
    assert_eq!(diff.andnot_assign(&b, 2048), 3);
    assert_eq!(diff.iter_ones(2048).collect::<Vec<_>>(), vec![0, 63, 129]);

    let mut uni = a;
    uni.bitor_assign(&b, 2048);
    assert_eq!(
        uni.iter_ones(2048).collect::<Vec<_>>(),
        vec![0, 5, 63, 64, 129, 200, 2047]
    );
}

#[test]
fn batch_sel_dense_sparse_and_mask_iteration_parity() {
    let mut bs = BatchSel::all(130);
    assert!(bs.all_active);
    assert!(!bs.has_sel);
    assert_eq!(
        bs.iter().collect::<Vec<_>>(),
        (0..130u16).collect::<Vec<_>>()
    );

    let mut filter = BitMask2048::ZERO;
    let expected = vec![0u16, 1, 17, 63, 64, 65, 127, 129];
    for &r in &expected {
        filter.set(usize::from(r));
    }
    assert_eq!(bs.and_mask(&filter), expected.len() as u16);
    assert!(!bs.all_active);
    assert!(!bs.has_sel);
    // Mask-mode iteration
    assert_eq!(bs.iter().collect::<Vec<_>>(), expected);
    // Materialize sparse sel via SIMD mask_to_sel16
    assert_eq!(bs.ensure_sel(), expected.as_slice());
    assert!(bs.has_sel);
    // Sel-mode iteration
    assert_eq!(bs.iter().collect::<Vec<_>>(), expected);

    // Reject non-increasing or out-of-range sparse selections
    assert!(BatchSel::from_sel(&[1, 3, 3], 10).is_err());
    assert!(BatchSel::from_sel(&[1, 10], 10).is_err());
    let sparse = BatchSel::from_sel(&[2, 5, 9], 10).unwrap();
    assert_eq!(sparse.iter().collect::<Vec<_>>(), vec![2, 5, 9]);
}

#[test]
fn owned_col_vec_arc_arena_eliminates_dangling_strviews() {
    // Build a borrowed ColVec from temporary buffers, promote to OwnedColVec
    // (simulating insertion into TwoSharedScan.dim_cache), then drop and overwrite
    // the temporary source buffers. OwnedColVec must remain 100% valid.
    let owned: OwnedColVec = {
        let mut s_short = b"short".to_vec();
        let mut s_exact12 = b"twelve_bytes".to_vec();
        let mut s_long = b"this_string_is_definitely_longer_than_12_bytes".to_vec();
        let mut valid_mask = BitMask2048::ZERO;
        valid_mask.set(0);
        valid_mask.set(1);
        valid_mask.set(3);
        let views = [
            StrView::from_bytes(&s_short),
            StrView::from_bytes(&s_exact12),
            StrView::EMPTY, // row 2 is NULL
            StrView::from_bytes(&s_long),
        ];
        assert!(views[0].is_inline());
        assert!(views[1].is_inline());
        assert!(!views[3].is_inline());
        let borrowed = ColVec::new(ColData::Str(&views), Validity::Bitmap(&valid_mask.words), 4);
        let owned = borrowed.to_owned_vec().unwrap();

        // Clobber source memory before dropping!
        s_short.fill(b'X');
        s_exact12.fill(b'Y');
        s_long.fill(b'Z');
        owned
    };

    assert_eq!(owned.tag(), VecTag::Str);
    assert!(owned.try_as_col_vec().is_none()); // Str needs scratch_views
    let mut scratch = Vec::new();
    let col = owned.as_col_vec(&mut scratch);
    let mut buf = [0u8; STRVIEW_INLINE_MAX];
    assert_eq!(col.str_at(0, &mut buf), Some(b"short".as_slice()));
    assert_eq!(col.str_at(1, &mut buf), Some(b"twelve_bytes".as_slice()));
    assert_eq!(col.str_at(2, &mut buf), None);
    assert_eq!(
        col.str_at(3, &mut buf),
        Some(b"this_string_is_definitely_longer_than_12_bytes".as_slice())
    );
}

#[test]
fn col_data_variants_and_spine_key_width_safety() {
    assert_eq!(
        SpineKeyKind::from_oid(SpineKeyKind::DATE_OID).map(SpineKeyKind::vec_tag),
        Some(VecTag::I32)
    );
    assert_eq!(
        SpineKeyKind::from_oid(SpineKeyKind::TIMESTAMP_OID).map(SpineKeyKind::vec_tag),
        Some(VecTag::I64)
    );
    assert_eq!(
        SpineKeyKind::from_oid(SpineKeyKind::TIMESTAMPTZ_OID).map(SpineKeyKind::vec_tag),
        Some(VecTag::I64)
    );
    assert_eq!(SpineKeyKind::from_oid(23), None);

    // Num64 with NaN mask: valid[r]=0 && nan[r]=1 => CellState::Nan
    let vals = [100i64, 0, 300];
    let mut valid = BitMask2048::ZERO;
    valid.set(0);
    valid.set(2);
    let mut nan = BitMask2048::ZERO;
    nan.set(1);
    let num_col = ColVec::new(
        ColData::Num64 {
            vals: &vals,
            scale: 2,
            nan: NanMask::Bitmap(&nan.words),
        },
        Validity::Bitmap(&valid.words),
        3,
    );
    assert_eq!(num_col.state_at(0), CellState::Value);
    assert_eq!(num_col.state_at(1), CellState::Nan);
    assert_eq!(num_col.state_at(2), CellState::Value);
    assert_eq!(num_col.int_at(0), Some(100));
    assert_eq!(num_col.int_at(1), None);

    // Dict32 + Const variants
    let dict = OwnedDict::from_entries(&[b"alpha".as_slice(), b"beta_long_string"], 42).unwrap();
    let codes = [0u32, 1, 0];
    let dict_col = ColVec::all_valid(
        ColData::Dict32 {
            codes: &codes,
            dict: dict.as_view(),
        },
        3,
    );
    let mut buf = [0u8; STRVIEW_INLINE_MAX];
    assert_eq!(
        dict_col.str_at(1, &mut buf),
        Some(b"beta_long_string".as_slice())
    );

    let const_col = ColVec::all_valid(ColData::Const(ConstVal::I64(77)), 10);
    assert_eq!(const_col.int_at(9), Some(77));
    let const_null = ColVec::all_valid(ColData::Const(ConstVal::Null), 10);
    assert!(!const_null.valid_at(0));
    assert_eq!(const_null.state_at(0), CellState::Null);
}

#[test]
fn batch_col_elided_by_zone_proof_and_raii_guard() {
    let vals_col0 = [10i64, 20, 30];
    let vals_col1 = [1i32, 2, 3];
    let proof = FilterProofMask::NONE.with_clause(0);

    let mut batch = ScanBatch::new(
        BatchSel::all(3),
        vec![
            BatchCol::ready(ColVec::all_valid(ColData::I64(&vals_col0), 3)),
            BatchCol::elided(proof, 1, VecTag::I32),
        ],
    );

    // Direct read of an elided column is statically rejected!
    assert!(batch.cols[1].is_elided());
    assert!(batch.cols[1].require_ready().is_err());

    // RAII FilterAllTrueGuard sets proof inside scope and unconditionally clears on exit
    assert_eq!(batch.filter_all_true(), FilterProofMask::NONE);
    let early_err: Result<(), SiftError> = {
        let guard = batch.enter_filter_proof(proof);
        assert!(guard.batch().filter_all_true().contains_clause(0));
        Err(SiftError::Canceled)
    };
    assert_eq!(early_err, Err(SiftError::Canceled));
    assert_eq!(batch.filter_all_true(), FilterProofMask::NONE);

    // Lazy loader tag mismatch is rejected
    let wrong_tag =
        batch.cols[1].ensure_ready(|_id, _tag| Ok(ColVec::all_valid(ColData::I64(&vals_col0), 3)));
    assert!(wrong_tag.is_err());
    assert!(batch.cols[1].is_elided());

    // Frozen-group row spill calls materialize_all() to safely populate elided columns
    let materialized = batch
        .materialize_all(|col_id, tag| {
            assert_eq!(col_id, 1);
            assert_eq!(tag, VecTag::I32);
            Ok(ColVec::all_valid(ColData::I32(&vals_col1), 3))
        })
        .unwrap();
    assert_eq!(materialized.len(), 2);
    assert!(batch.cols[1].is_ready());
    assert_eq!(materialized[1].int_at(2), Some(3));
}

#[test]
fn num256_uuid16_and_agg_budget_basics() {
    let a = Num256::from_i128(i128::MAX);
    let b = Num256::from_i64(1);
    let c = a.checked_add(b).unwrap();
    assert!(!c.fits_i128());
    let neg_c = c.wrapping_neg();
    assert!(neg_c < Num256::ZERO);
    assert_eq!(c.checked_add(neg_c), Some(Num256::ZERO));

    let raw = [
        0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF, 0, 1, 2, 3, 4, 5, 6, 7,
    ];
    let u = Uuid16::from_bytes(raw);
    assert_eq!(u.to_bytes(), raw);
    let u2 = Uuid16::from_bytes([
        0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF, 0, 1, 2, 3, 4, 5, 6, 8,
    ]);
    assert!(u < u2);

    let mut budget = AggBudget::new(1024);
    assert!(budget.try_reserve(AggMemComp::Group, 600));
    assert!(!budget.try_reserve(AggMemComp::Dim, 500));
    assert_eq!(budget.room(0), 424);
    budget.release(AggMemComp::Group, 200);
    assert!(budget.try_reserve(AggMemComp::Dim, 500));
    assert_eq!(budget.peak_total, 900);
}
