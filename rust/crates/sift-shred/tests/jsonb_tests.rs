#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_abi::SiftStatus;
use sift_abi::hash::fmix64;
use sift_abi::pg::PG_MAX_ALLOC_SIZE;
use sift_shred::{
    JB_FARRAY, JB_FOBJECT, JB_FSCALAR, JENTRY_HAS_OFF, JENTRY_ISCONTAINER, JENTRY_ISNUMERIC,
    JENTRY_ISSTRING, JsonbContainer, JsonbOwned, JsonbValueRef, PgNumeric, PgNumericSpecial,
    crc32c, encode_pg_numeric_i64, encode_pg_numeric_str, shred_held_int, sift_term_hash64,
};

#[test]
fn crc32c_known_vectors() {
    assert_eq!(crc32c(b"123456789"), 0xE306_9283);
    assert_eq!(crc32c(b""), 0x0000_0000);
}

#[test]
fn term_hash64_deterministic_across_tail_lengths() {
    let mut hashes = Vec::new();
    for len in 0..=24 {
        let data: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
        let h = sift_term_hash64(&data);
        assert!(!hashes.contains(&h), "collision at len {len}");
        hashes.push(h);
    }
    assert_eq!(fmix64(0), 0);
    assert_ne!(fmix64(1), 0);
}

#[test]
fn pg_numeric_encode_decode_roundtrip() {
    let ints = [
        0i64,
        1,
        -1,
        42,
        -9999,
        10_000,
        -10_000,
        123_456_789_012,
        i64::MAX,
        i64::MIN,
    ];
    for &v in &ints {
        let raw = encode_pg_numeric_i64(v);
        let num = PgNumeric::parse_varlena(&raw).unwrap();
        assert_eq!(num.to_exact_i64(), Some(v));
        assert_eq!(num.to_decimal_string(), v.to_string());
    }

    let decimals = [
        ("0", "0", Some(0)),
        ("0.000", "0.000", Some(0)),
        ("3.0", "3.0", Some(3)),
        ("3.14159", "3.14159", None),
        ("-0.005", "-0.005", None),
        ("0.00005", "0.00005", None),
        ("-123456789.012345", "-123456789.012345", None),
        ("1e2", "100", Some(100)),
        ("1.5e-4", "0.00015", None),
        (
            "0.00000000000000000000000000000000000000000000000000000000000000000001",
            "0.00000000000000000000000000000000000000000000000000000000000000000001",
            None,
        ),
    ];
    for &(input, want_str, want_i64) in &decimals {
        let raw = encode_pg_numeric_str(input).unwrap();
        let num = PgNumeric::parse_varlena(&raw).unwrap();
        assert_eq!(num.to_decimal_string(), want_str, "input={input}");
        assert_eq!(num.to_exact_i64(), want_i64, "input={input}");
    }

    for &(hdr, want_sp, want_str) in &[
        (0xC000u16, PgNumericSpecial::Nan, "NaN"),
        (0xD000u16, PgNumericSpecial::PosInf, "Infinity"),
        (0xF000u16, PgNumericSpecial::NegInf, "-Infinity"),
    ] {
        let mut raw = Vec::new();
        raw.extend_from_slice(&((6u32) << 2).to_le_bytes());
        raw.extend_from_slice(&hdr.to_le_bytes());
        let num = PgNumeric::parse_varlena(&raw).unwrap();
        assert_eq!(num.special, Some(want_sp));
        assert_eq!(num.to_decimal_string(), want_str);
        assert_eq!(num.to_exact_i64(), None);
    }
}

#[test]
fn jsonb_binary_object_array_scalar_and_alignment_padding() {
    let doc = JsonbOwned::Object(vec![
        ("a".into(), JsonbOwned::String("x".into())),
        ("ab".into(), JsonbOwned::Int64(12345)),
        ("abc".into(), JsonbOwned::String("yy".into())),
        ("abcd".into(), JsonbOwned::NumericStr("99.5".into())),
        ("e".into(), JsonbOwned::String("zzz".into())),
        (
            "nested".into(),
            JsonbOwned::Array(vec![
                JsonbOwned::Null,
                JsonbOwned::Bool(true),
                JsonbOwned::Bool(false),
                JsonbOwned::String("hello".into()),
                JsonbOwned::Int64(-77),
                JsonbOwned::Object(vec![("k".into(), JsonbOwned::String("v".into()))]),
            ]),
        ),
    ]);
    let varlena = doc.to_varlena_bytes().unwrap();
    let root = JsonbContainer::from_varlena(&varlena).unwrap();
    assert!(root.is_object());
    assert_eq!(root.len(), 6);
    root.validate(32).unwrap();

    assert_eq!(
        root.get_key(b"a").unwrap(),
        Some(JsonbValueRef::String(b"x"))
    );
    match root.get_key(b"ab").unwrap() {
        Some(JsonbValueRef::Numeric(n)) => assert_eq!(n.to_exact_i64(), Some(12345)),
        other => panic!("unexpected: {other:?}"),
    }
    match root.get_key(b"abcd").unwrap() {
        Some(JsonbValueRef::Numeric(n)) => assert_eq!(n.to_decimal_string(), "99.5"),
        other => panic!("unexpected: {other:?}"),
    }
    assert_eq!(root.get_key(b"missing").unwrap(), None);

    let arr = root
        .get_key(b"nested")
        .unwrap()
        .unwrap()
        .as_container()
        .unwrap();
    assert!(arr.is_array());
    assert_eq!(arr.len(), 6);
    let elems: Vec<JsonbValueRef<'_>> = arr.array_iter().map(|r| r.unwrap()).collect();
    assert_eq!(elems[0], JsonbValueRef::Null);
    assert_eq!(elems[1], JsonbValueRef::Bool(true));
    assert_eq!(elems[2], JsonbValueRef::Bool(false));
    assert_eq!(elems[3], JsonbValueRef::String(b"hello"));
    match elems[4] {
        JsonbValueRef::Numeric(n) => assert_eq!(n.to_exact_i64(), Some(-77)),
        other => panic!("unexpected: {other:?}"),
    }
    let inner = elems[5].as_container().unwrap();
    assert_eq!(
        inner.get_key(b"k").unwrap(),
        Some(JsonbValueRef::String(b"v"))
    );

    for scalar in [
        JsonbOwned::Null,
        JsonbOwned::Bool(true),
        JsonbOwned::Bool(false),
        JsonbOwned::String("scalar_str".into()),
        JsonbOwned::Int64(9_876_543_210),
    ] {
        let bytes = scalar.to_varlena_bytes().unwrap();
        let c = JsonbContainer::from_varlena(&bytes).unwrap();
        assert!(c.is_scalar());
        assert!(c.is_array());
        assert_eq!(c.len(), 1);
        c.validate(8).unwrap();
        assert!(c.extract_scalar().unwrap().is_some());
    }
}

#[test]
fn jsonb_offset_stride_exceeding_32_entries() {
    let pairs: Vec<(String, JsonbOwned)> = (0..100)
        .map(|i| (format!("key_{i:03}"), JsonbOwned::Int64(i * 10)))
        .collect();
    let bytes = JsonbOwned::Object(pairs).to_container_bytes().unwrap();
    let c = JsonbContainer::parse(&bytes).unwrap();
    assert_eq!(c.len(), 100);
    c.validate(16).unwrap();

    for i in 0..100i64 {
        let k = format!("key_{i:03}");
        match c.get_key(k.as_bytes()).unwrap() {
            Some(JsonbValueRef::Numeric(n)) => assert_eq!(n.to_exact_i64(), Some(i * 10)),
            other => panic!("key {k} got {other:?}"),
        }
    }
    let mut seen = 0usize;
    for item in c.object_iter().unwrap() {
        let (_k, v) = item.unwrap();
        assert!(matches!(v, JsonbValueRef::Numeric(_)));
        seen += 1;
    }
    assert_eq!(seen, 100);
}

#[test]
fn jsonb_depth_bound_and_corrupt_bytes_never_panic() {
    let mut nested = JsonbOwned::Int64(1);
    for _ in 0..12 {
        nested = JsonbOwned::Array(vec![nested]);
    }
    let bytes = nested.to_container_bytes().unwrap();
    let c = JsonbContainer::parse(&bytes).unwrap();
    assert!(c.validate(16).is_ok());
    let err = c.validate(8).unwrap_err();
    assert_eq!(err.status(), SiftStatus::ErrLimit);

    let bad_containers: Vec<Vec<u8>> = vec![
        vec![],
        vec![1, 2, 3],
        0u32.to_le_bytes().to_vec(),
        (JB_FOBJECT | JB_FARRAY | 1).to_le_bytes().to_vec(),
        (JB_FARRAY | JB_FSCALAR | 2).to_le_bytes().to_vec(),
        (JB_FARRAY | 10).to_le_bytes().to_vec(),
        [
            (JB_FARRAY | 1).to_le_bytes(),
            (0x6000_0000u32).to_le_bytes(),
        ]
        .concat(),
        [
            (JB_FARRAY | 1).to_le_bytes(),
            (JENTRY_ISSTRING | 999).to_le_bytes(),
        ]
        .concat(),
        [
            (JB_FARRAY | 2).to_le_bytes(),
            (JENTRY_ISSTRING | 4).to_le_bytes(),
            (JENTRY_HAS_OFF | JENTRY_ISSTRING | 2).to_le_bytes(),
            *b"abcd",
        ]
        .concat(),
        [
            (JB_FARRAY | JB_FSCALAR | 1).to_le_bytes(),
            (JENTRY_ISCONTAINER | 4).to_le_bytes(),
            JB_FARRAY.to_le_bytes(),
        ]
        .concat(),
        {
            let mut num = Vec::new();
            num.extend_from_slice(&(8u32 << 2).to_le_bytes());
            num.extend_from_slice(&0x8000u16.to_le_bytes());
            num.extend_from_slice(&10_000u16.to_le_bytes());
            let mut buf = Vec::new();
            buf.extend_from_slice(&(JB_FARRAY | 1).to_le_bytes());
            buf.extend_from_slice(&(JENTRY_ISNUMERIC | (num.len() as u32)).to_le_bytes());
            buf.extend_from_slice(&num);
            buf
        },
    ];
    for (idx, bad) in bad_containers.iter().enumerate() {
        let res = JsonbContainer::parse(bad).and_then(|c| c.validate(16));
        assert!(
            res.is_err(),
            "corrupt fixture #{idx} unexpectedly succeeded"
        );
    }
}

#[test]
fn held_int_parity_with_c_unit_test() {
    assert_eq!(shred_held_int(None).unwrap(), None);

    let p42 = JsonbOwned::Int64(42).to_varlena_bytes().unwrap();
    assert_eq!(shred_held_int(Some(&p42)).unwrap(), Some(42));
    let p30 = JsonbOwned::NumericStr("3.0".into())
        .to_varlena_bytes()
        .unwrap();
    assert_eq!(shred_held_int(Some(&p30)).unwrap(), Some(3));
    let pfrac = JsonbOwned::NumericStr("3.5".into())
        .to_varlena_bytes()
        .unwrap();
    assert_eq!(shred_held_int(Some(&pfrac)).unwrap(), None);
    let pstr = JsonbOwned::String("42".into()).to_varlena_bytes().unwrap();
    assert_eq!(shred_held_int(Some(&pstr)).unwrap(), None);
    let pobj = JsonbOwned::Object(vec![]).to_varlena_bytes().unwrap();
    assert_eq!(shred_held_int(Some(&pobj)).unwrap(), None);

    let make_var = |hdr_len: u32, buf_len: usize| -> Vec<u8> {
        let mut v = vec![0u8; buf_len];
        if buf_len >= 4 {
            v[0..4].copy_from_slice(&(hdr_len << 2).to_le_bytes());
        }
        v
    };
    let make_root = |len: usize, root: u32, je: u32, word: u32| -> Vec<u8> {
        let mut v = vec![0u8; len];
        v[0..4].copy_from_slice(&((len as u32) << 2).to_le_bytes());
        v[4..8].copy_from_slice(&root.to_le_bytes());
        if len >= 12 {
            v[8..12].copy_from_slice(&je.to_le_bytes());
        }
        if len >= 16 {
            v[12..16].copy_from_slice(&word.to_le_bytes());
        }
        v
    };

    let bad_cases = vec![
        vec![],
        make_var(4, 4),
        make_var(7, 7),
        make_var(64, 16),
        make_var(12, 16),
        make_root(8, JB_FARRAY | JB_FSCALAR | 1, 0, 0),
        make_root(
            16,
            JB_FARRAY | JB_FSCALAR | JB_FOBJECT | 1,
            JENTRY_ISNUMERIC | 4,
            0,
        ),
        make_root(16, JB_FARRAY | JB_FSCALAR | 2, JENTRY_ISNUMERIC | 4, 0),
        make_root(16, JB_FARRAY | JB_FSCALAR | 1, JENTRY_ISSTRING | 5, 0),
        make_root(12, JB_FARRAY | JB_FSCALAR | 1, JENTRY_ISNUMERIC, 0),
        make_root(
            16,
            JB_FARRAY | JB_FSCALAR | 1,
            JENTRY_ISNUMERIC | 4,
            64 << 2,
        ),
        make_root(8, JB_FSCALAR | 1, 0, 0),
        make_root(16, JB_FARRAY | JB_FSCALAR | 1, JENTRY_ISNUMERIC | 4, 0),
        make_root(16, JB_FARRAY | JB_FSCALAR | 1, JENTRY_ISCONTAINER | 4, 0),
    ];
    for (i, payload) in bad_cases.iter().enumerate() {
        let err = shred_held_int(Some(payload)).unwrap_err();
        assert_eq!(
            err.status(),
            SiftStatus::ErrCorruptData,
            "held_int bad case #{i} got {err:?}"
        );
    }
    assert_eq!(PG_MAX_ALLOC_SIZE, 0x3FFF_FFFF);
}
