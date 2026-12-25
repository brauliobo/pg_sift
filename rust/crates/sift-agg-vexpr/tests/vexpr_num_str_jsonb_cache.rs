//! Tests for `NumExprSpec` (`Num64 -> Num128 -> Num256` promotion & prefix reuse),
//! string/COALESCE fast paths, zero-copy `JsonbSlice`, and `ValCache` auto-disable.

use std::cmp::Ordering;

use sift_agg_vexpr::{
    AffineFactor, CoalesceArg, JsonbPathStep, JsonbSlice, JsonbType, NumExprSpec,
    PgJsonNullCastMode, VAL_CACHE_MAX_ENTRIES, VAL_CACHE_PROBE_THRESHOLD, ValCache, VexprErrKind,
    derive_case_str, derive_strlen, derive_url_host, eval_coalesce, eval_num_expr, pg_substr,
    url_host, utf8_char_len,
};
use sift_host::SiftError;
use sift_shred::JsonbOwned;
use sift_vec::{
    BatchSel, BitMask2048, ColData, ColVec, ConstVal, NanMask, Num256, OwnedColData, OwnedColVec,
    STRVIEW_INLINE_MAX, Validity, VecTag,
};

#[test]
fn num_expr_auto_promotion_i64_to_i128_to_num256_and_prefix_reuse() -> Result<(), SiftError> {
    // TPC-H Q1 style: price * (1 - discount) * (1 + tax)
    let f_price = AffineFactor::col(0, 2);
    let f_disc = AffineFactor::affine(1, 2, 1, 0, true)?; // 1 - discount (scale 2)
    let f_tax = AffineFactor::affine(2, 2, 1, 0, false)?; // 1 + tax (scale 2)

    let disc_price = NumExprSpec::new(vec![f_price, f_disc])?;
    let charge = NumExprSpec::new(vec![f_price, f_disc, f_tax])?;
    assert!(disc_price.is_prefix_of(&charge));
    assert_eq!(disc_price.result_scale, 4);
    assert_eq!(charge.result_scale, 6);

    // Tier 1: small values stay in Num64.
    let p_small = [10_000i64, 25_000]; // 100.00, 250.00
    let d_small = [5i64, 10]; // 0.05, 0.10 -> (1-d) = 95, 90
    let t_small = [8i64, 2]; // 0.08, 0.02 -> (1+t) = 108, 102
    let cols_s = [
        ColVec::all_valid(
            ColData::Num64 {
                vals: &p_small,
                scale: 2,
                nan: NanMask::None,
            },
            2,
        ),
        ColVec::all_valid(
            ColData::Num64 {
                vals: &d_small,
                scale: 2,
                nan: NanMask::None,
            },
            2,
        ),
        ColVec::all_valid(
            ColData::Num64 {
                vals: &t_small,
                scale: 2,
                nan: NanMask::None,
            },
            2,
        ),
    ];
    let bs = BatchSel::all(2);
    let pre = eval_num_expr(&disc_price, &cols_s, None, &bs)?;
    let mut sc = Vec::new();
    let pre_cv = pre.as_col_vec(&mut sc);
    let chg_prefix = eval_num_expr(&charge, &cols_s, Some((&pre_cv, 2)), &bs)?;
    let chg_direct = eval_num_expr(&charge, &cols_s, None, &bs)?;

    match (&chg_prefix.data, &chg_direct.data) {
        (
            OwnedColData::Num64 {
                vals: a, scale: sa, ..
            },
            OwnedColData::Num64 {
                vals: b, scale: sb, ..
            },
        ) => {
            assert_eq!(*sa, 6);
            assert_eq!(*sb, 6);
            assert_eq!(&**a, &[10_000 * 95 * 108, 25_000 * 90 * 102]);
            assert_eq!(a, b);
        }
        other => {
            return Err(SiftError::Invariant {
                msg: format!("expected Num64 tier, got {other:?}"),
            });
        }
    }

    // Tier 2: overflows i64, promotes cleanly to Num128.
    let p_med = [1_000_000_000_000_000i64]; // 10^15
    let d_med = [0i64]; // 1 - 0 = 100
    let t_med = [0i64]; // 1 + 0 = 100
    let cols_m = [
        ColVec::all_valid(
            ColData::Num64 {
                vals: &p_med,
                scale: 2,
                nan: NanMask::None,
            },
            1,
        ),
        ColVec::all_valid(
            ColData::Num64 {
                vals: &d_med,
                scale: 2,
                nan: NanMask::None,
            },
            1,
        ),
        ColVec::all_valid(
            ColData::Num64 {
                vals: &t_med,
                scale: 2,
                nan: NanMask::None,
            },
            1,
        ),
    ];
    let res_128 = eval_num_expr(&charge, &cols_m, None, &BatchSel::all(1))?;
    match res_128.data {
        OwnedColData::Num128 { vals, scale, .. } => {
            assert_eq!(scale, 6);
            assert_eq!(vals[0], 1_000_000_000_000_000i128 * 100 * 100);
        }
        other => {
            return Err(SiftError::Invariant {
                msg: format!("expected Num128 promotion, got {other:?}"),
            });
        }
    }

    // Tier 3: overflows i128 (3 factors of ~10^17 => ~10^51), promotes cleanly to Num256!
    let big_spec = NumExprSpec::new(vec![
        AffineFactor::col(0, 0),
        AffineFactor::col(1, 0),
        AffineFactor::col(2, 0),
    ])?;
    let big = [100_000_000_000_000_000i64]; // 10^17
    let cols_b = [
        ColVec::all_valid(
            ColData::Num64 {
                vals: &big,
                scale: 0,
                nan: NanMask::None,
            },
            1,
        ),
        ColVec::all_valid(
            ColData::Num64 {
                vals: &big,
                scale: 0,
                nan: NanMask::None,
            },
            1,
        ),
        ColVec::all_valid(
            ColData::Num64 {
                vals: &big,
                scale: 0,
                nan: NanMask::None,
            },
            1,
        ),
    ];
    let res_256 = eval_num_expr(&big_spec, &cols_b, None, &BatchSel::all(1))?;
    match res_256.data {
        OwnedColData::Num256 { vals, .. } => {
            assert!(!vals[0].is_zero());
            assert!(!vals[0].is_negative());
            assert_ne!(vals[0], Num256::ZERO);
            assert!(!vals[0].fits_i128());
        }
        other => {
            return Err(SiftError::Invariant {
                msg: format!("expected Num256 promotion, got {other:?}"),
            });
        }
    }

    // NULL beats NaN, while finite * NaN = NaN.
    let v0 = [10i64, 20];
    let v1 = [5i64, 5];
    let mut v0_valid = BitMask2048::all_set(2);
    v0_valid.clear(0); // row 0: NULL
    let mut vec1_valid = BitMask2048::all_set(2);
    vec1_valid.clear(0);
    vec1_valid.clear(1);
    let mut vec1_nan = BitMask2048::ZERO;
    vec1_nan.set(0); // row 0: NULL * NaN -> NULL
    vec1_nan.set(1); // row 1: 20 * NaN -> NaN
    let two_fac = NumExprSpec::new(vec![AffineFactor::col(0, 0), AffineFactor::col(1, 0)])?;
    let cols_nan = [
        ColVec::new(
            ColData::Num64 {
                vals: &v0,
                scale: 0,
                nan: NanMask::None,
            },
            Validity::Bitmap(&v0_valid.words),
            2,
        ),
        ColVec::new(
            ColData::Num64 {
                vals: &v1,
                scale: 0,
                nan: NanMask::Bitmap(&vec1_nan.words),
            },
            Validity::Bitmap(&vec1_valid.words),
            2,
        ),
    ];
    let nan_out = eval_num_expr(&two_fac, &cols_nan, None, &BatchSel::all(2))?;
    let mut sc2 = Vec::new();
    let cv = nan_out.as_col_vec(&mut sc2);
    assert!(!cv.valid_at(0) && !cv.nan_at(0)); // NULL
    assert!(!cv.valid_at(1) && cv.nan_at(1)); // NaN
    Ok(())
}

#[test]
fn string_derives_and_coalesce() -> Result<(), SiftError> {
    assert_eq!(utf8_char_len("héllo 🌍".as_bytes()), 7);
    assert_eq!(
        pg_substr("héllo".as_bytes(), 2, Some(2)),
        Ok("él".as_bytes())
    );
    assert_eq!(pg_substr(b"abcdef", -1, Some(4)), Ok(&b"ab"[..]));
    assert_eq!(
        url_host(b"https://www.example.com/path/to?x=1"),
        (&b"example.com"[..], true)
    );
    assert_eq!(url_host(b"not-a-url"), (&b"not-a-url"[..], false));

    let urls = OwnedColVec::from_str_options(&[
        Some("https://www.hotel.io/rooms"),
        Some("http://api.datafq.com/v1"),
        None,
    ])?;
    let mut sc = Vec::new();
    let url_cv = urls.as_col_vec(&mut sc);
    let bs = BatchSel::all(3);

    let lens = derive_strlen(&url_cv, &bs, true);
    if let OwnedColData::I64(v) = lens.data {
        assert_eq!(v[0], 26);
        assert_eq!(v[1], 24);
    }
    assert!(lens.valid.as_ref().is_some_and(|m| !m.get(2)));

    let hosts = derive_url_host(&url_cv, &bs)?;
    let mut hsc = Vec::new();
    let hcv = hosts.as_col_vec(&mut hsc);
    let mut tmp = [0u8; STRVIEW_INLINE_MAX];
    assert_eq!(hcv.str_at(0, &mut tmp), Some(&b"hotel.io"[..]));
    assert_eq!(hcv.str_at(1, &mut tmp), Some(&b"api.datafq.com"[..]));
    assert_eq!(hcv.str_at(2, &mut tmp), None);

    let cond = [1i64, 2, 1];
    let cond_cv = ColVec::all_valid(ColData::I64(&cond), 3);
    let cased = derive_case_str(&hcv, &[cond_cv], &[1], b"other", &bs)?;
    let mut csc = Vec::new();
    let ccv = cased.as_col_vec(&mut csc);
    assert_eq!(ccv.str_at(0, &mut tmp), Some(&b"hotel.io"[..]));
    assert_eq!(ccv.str_at(1, &mut tmp), Some(&b"other"[..]));
    assert_eq!(ccv.str_at(2, &mut tmp), None);

    // Vectorized COALESCE(col_a, col_b, 99)
    let ca = [10i64, 0, 0, 40];
    let mut va = BitMask2048::all_set(4);
    va.clear(1);
    va.clear(2);
    let cb = [0i64, 20, 0, 0];
    let mut vb = BitMask2048::ZERO;
    vb.set(1);
    let res = eval_coalesce(
        &[
            CoalesceArg::Col(ColVec::new(
                ColData::I64(&ca),
                Validity::Bitmap(&va.words),
                4,
            )),
            CoalesceArg::Col(ColVec::new(
                ColData::I64(&cb),
                Validity::Bitmap(&vb.words),
                4,
            )),
            CoalesceArg::Const(ConstVal::I64(99)),
        ],
        VecTag::I64,
        0,
        &BatchSel::all(4),
    )?;
    if let OwnedColData::I64(v) = res.data {
        assert_eq!(&*v, &[10, 20, 99, 40]);
    }
    assert!(res.valid.is_none());
    Ok(())
}

#[test]
fn jsonb_slice_ops_ordering_and_pg17_vs_pg18_null_cast() -> Result<(), SiftError> {
    let arr = JsonbOwned::Array(vec![
        JsonbOwned::String("alpha".to_owned()),
        JsonbOwned::Int64(42),
        JsonbOwned::Null,
    ]);
    let doc = JsonbOwned::Object(vec![
        ("items".to_owned(), arr),
        ("name".to_owned(), JsonbOwned::String("grand".to_owned())),
        ("score".to_owned(), JsonbOwned::NumericStr("9.5".to_owned())),
        ("empty".to_owned(), JsonbOwned::Null),
        ("ok".to_owned(), JsonbOwned::Bool(true)),
    ])
    .to_container_bytes()?;

    let jb = JsonbSlice::parse(&doc)?;
    assert_eq!(jb.typeof_val()?, JsonbType::Object);
    assert_eq!(jb.typeof_val()?.as_str(), "object");
    // jsonb_array_length on an object raises SQLSTATE 22023!
    let arr_err = jb.array_len().err().ok_or_else(|| SiftError::Invariant {
        msg: "expected 22023 error on object array_len".to_owned(),
    })?;
    assert_eq!(arr_err.sqlstate(), "22023");

    // ->> text extraction
    assert_eq!(
        jb.extract_field_text(b"name")?.as_deref(),
        Some(&b"grand"[..])
    );
    assert_eq!(
        jb.extract_field_text(b"score")?.as_deref(),
        Some(&b"9.5"[..])
    );
    assert_eq!(jb.extract_field_text(b"ok")?.as_deref(), Some(&b"true"[..]));
    assert_eq!(jb.extract_field_text(b"empty")?, None);
    assert_eq!(jb.extract_field_text(b"missing")?, None);

    // Path walk + negative array index + array_len on nested array.
    let items_val = jb
        .get_field(b"items")?
        .ok_or_else(|| SiftError::Invariant {
            msg: "missing items".to_owned(),
        })?;
    let items_slice = JsonbSlice::from_container(items_val.as_container().ok_or_else(|| {
        SiftError::Invariant {
            msg: "items not container".to_owned(),
        }
    })?);
    assert_eq!(items_slice.typeof_val()?, JsonbType::Array);
    assert_eq!(items_slice.array_len(), Ok(3));
    assert_eq!(
        items_slice.extract_index_text(-2)?.as_deref(),
        Some(&b"42"[..])
    );

    let walked = jb.walk_path(&[JsonbPathStep::Field(b"items"), JsonbPathStep::Index(0)])?;
    assert!(matches!(
        walked,
        Some(sift_shred::JsonbValueRef::String(b"alpha"))
    ));

    // PG17 vs PG18+ JSON null cast semantics!
    let jnull = JsonbOwned::Null.to_container_bytes()?;
    let jnull_slice = JsonbSlice::parse(&jnull)?;
    assert_eq!(
        jnull_slice.cast_to_i64(PgJsonNullCastMode::Pg18SqlNull),
        Ok(None)
    );
    let pg17_err = jnull_slice
        .cast_to_i64(PgJsonNullCastMode::Pg17Raise)
        .err()
        .ok_or_else(|| SiftError::Invariant {
            msg: "expected PG17 raise on JSON null".to_owned(),
        })?;
    assert_eq!(pg17_err.sqlstate(), "22023");
    assert!(matches!(pg17_err, VexprErrKind::InvalidParameterValue(_)));

    // Exact PG JSONB ordering: Null < String < Numeric < Bool < Array < Object.
    let ordered = [
        JsonbOwned::Null.to_container_bytes()?,
        JsonbOwned::String("a".to_owned()).to_container_bytes()?,
        JsonbOwned::Int64(1).to_container_bytes()?,
        JsonbOwned::Bool(false).to_container_bytes()?,
        JsonbOwned::Array(vec![]).to_container_bytes()?,
        JsonbOwned::Object(vec![]).to_container_bytes()?,
    ];
    for w in ordered.windows(2) {
        let a = JsonbSlice::parse(&w[0])?;
        let b = JsonbSlice::parse(&w[1])?;
        assert_eq!(a.cmp_pg(&b)?, Ordering::Less);
        assert!(!a.eq_pg(&b)?);
    }
    assert!(jb.eq_pg(&jb)?);
    Ok(())
}

#[test]
fn val_cache_hits_freeze_and_auto_disable_below_ten_percent() -> Result<(), SiftError> {
    // 1. High hit rate stays active and serves cached values without recomputing.
    let mut cache = ValCache::<i64>::new();
    let mut calls = 0u32;
    for i in 0..5000 {
        let key = (i % 16) as i64;
        let v = cache.get_or_insert_i64(key, 8, || -> Result<Option<i64>, SiftError> {
            calls += 1;
            Ok(Some(key * 10))
        })?;
        assert_eq!(v, Some(key * 10));
    }
    assert_eq!(calls, 16);
    assert!(!cache.is_disabled());
    assert!(cache.stats().hits > 4900);

    // NULL key caching.
    let mut null_calls = 0;
    for _ in 0..10 {
        let v = cache.get_or_insert_null(|| -> Result<Option<i64>, SiftError> {
            null_calls += 1;
            Ok(Some(-1))
        })?;
        assert_eq!(v, Some(-1));
    }
    assert_eq!(null_calls, 1);

    // 2. Auto-disable when < 10% hit rate at 4096 probes.
    let mut low_hit = ValCache::<i64>::new();
    for i in 0..VAL_CACHE_PROBE_THRESHOLD {
        let _ =
            low_hit.get_or_insert_i64(i64::from(i), 8, || -> Result<Option<i64>, SiftError> {
                Ok(Some(i64::from(i)))
            })?;
    }
    assert!(low_hit.is_disabled());
    assert_eq!(low_hit.stats().entries, 0);
    assert_eq!(low_hit.stats().mem_bytes, 0);

    // 3. Freeze at 4096 entries when hit rate stays >= 10%.
    let mut capped = ValCache::<i64>::new();
    for i in 0..(VAL_CACHE_MAX_ENTRIES + 50) {
        let k = i as i64;
        // Repeatedly hit key 0 to stay well above 10% hit rate so we test the 4096-entry freeze cap.
        let _ =
            capped.get_or_insert_i64(0, 8, || -> Result<Option<i64>, SiftError> { Ok(Some(0)) })?;
        let _ =
            capped.get_or_insert_i64(k, 8, || -> Result<Option<i64>, SiftError> { Ok(Some(k)) })?;
    }
    assert!(!capped.is_disabled());
    assert!(capped.is_frozen());
    assert_eq!(capped.stats().entries, VAL_CACHE_MAX_ENTRIES);
    Ok(())
}
