#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_shred::{
    BatchShredder, ColTag, GroupKind, JsonbContainer, JsonbOwned, NO_KEY, NodeKind, ShredDec,
    ShredLimits, ShredState, ShredType, Shredder, expand_parents, f8_exact_int, int_fits,
    minmax_f64, minmax_i64, ovf_flags, parse_spec, parse_spec_one_level, shred_held_int,
    state_bits, state_counts,
};

#[test]
fn path_spec_good_cases_and_fingerprint_parity() {
    let good = [
        (
            "attributes->locale text, metrics.* float4, items[]{category text, sku text, kind text, qty int4, price float4}, notes[]{type text, author_kind text}",
            "attributes.locale text, metrics.* float4, items[].category text, items[].sku text, items[].kind text, items[].qty int4, items[].price float4, notes[].type text, notes[].author_kind text",
        ),
        (
            "a.b int4, a.c text, a.d.e bool",
            "a.b int4, a.c text, a.d.e bool",
        ),
        (
            "A INT, b SmallInt, c BIGINT, d Real, e DOUBLE PRECISION, f double, g boolean, h Text",
            "A int4, b int2, c int8, d float4, e float8, f float8, g bool, h text",
        ),
        (
            "items[].sku text, items[]{qty int4}, items[].price float4",
            "items[].sku text, items[].qty int4, items[].price float4",
        ),
        (
            "doc.items[].{a text, b int4}",
            "doc.items[].a text, doc.items[].b int4",
        ),
        (
            "a[]{b[]{c int4, d text}, e float8}, f int8",
            "a[].b[].c int4, a[].b[].d text, a[].e float8, f int8",
        ),
        (
            "m[][] float4, t[] text(64), w.*{x int4, y[] text}",
            "m[][] float4, t[] text(64), w.*.x int4, w.*.y[] text",
        ),
        ("a.*.* int4", "a.*.* int4"),
        ("a.* [] text", "a.*[] text"),
        (
            " \"a.b\" -> \"c d\" text ,\"say \"\"hi\"\"\" int4",
            "\"a.b\".\"c d\" text, \"say \"\"hi\"\"\" int4",
        ),
        ("a\n->\tb[ ]\n  text", "a.b[] text"),
        ("naïve int4, ключ text", "naïve int4, ключ text"),
        ("$id int8, 2024 text", "$id int8, 2024 text"),
        (
            "a1.b2.c3.d4.e5.f6.g7.h8.i9.j10.k11.l12.m13.n14.o15.p16 int4",
            "a1.b2.c3.d4.e5.f6.g7.h8.i9.j10.k11.l12.m13.n14.o15.p16 int4",
        ),
    ];

    let a = parse_spec("a int4").unwrap();
    let b = parse_spec(" a   INT4 ").unwrap();
    assert_eq!(a.deparse(), "a int4");
    assert_eq!(a.deparse(), b.deparse());
    assert_eq!(a.fingerprint(), b.fingerprint());

    for (input, want) in good {
        let spec = parse_spec(input).unwrap_or_else(|e| panic!("failed on {input:?}: {e}"));
        assert_eq!(spec.deparse(), want, "input={input}");
    }

    let spec = parse_spec("doc.k text, doc.m.* float8, doc.items[]{a text, b int4}").unwrap();
    assert_eq!(spec.groups.len(), 3);
    assert_eq!(spec.groups[0].kind, GroupKind::Root);
    assert_eq!(spec.groups[0].parent, None);
    assert_eq!(spec.groups[1].kind, GroupKind::Map);
    assert_eq!(spec.groups[1].parent, Some(0));
    assert_eq!(spec.groups[1].name, "doc.m.*");
    assert_eq!(spec.groups[2].kind, GroupKind::List);
    assert_eq!(spec.groups[2].parent, Some(0));
    assert_eq!(spec.groups[2].name, "doc.items[]");
    assert_eq!(spec.find_col("doc.items[].b"), Some(3));
    let leaf = spec.match_path(&["doc", "m", "any_dynamic_key"]).unwrap();
    assert_eq!(leaf.kind, NodeKind::Leaf);
    assert_eq!(leaf.ty, ShredType::Float8);

    let one = parse_spec_one_level("a[].b[].c int4, a[].b[].d text, m[][] float4, x int4").unwrap();
    assert_eq!(one.deparse(), "a[].b astext, x int4");
}

#[test]
fn path_spec_bad_cases_and_limits_parity() {
    let bad = [
        (
            "",
            "sift shred paths: expected a key at the start of a path at position 1",
        ),
        (
            "a",
            "sift shred paths: expected a type after the path (bool, int2, int4, int8, float4, float8, text or astext) at position 2",
        ),
        (
            "a nope",
            "sift shred paths: unknown type \"nope\" (bool, int2, int4, int8, float4, float8, text or astext) at position 3",
        ),
        (
            "a int4,",
            "sift shred paths: expected a key at the start of a path at position 8",
        ),
        (
            "a int4 b text",
            "sift shred paths: expected \",\" or the end of the paths at position 8",
        ),
        (
            "a int4 junk",
            "sift shred paths: expected \",\" or the end of the paths at position 8",
        ),
        ("a.b.", "sift shred paths: expected a key at position 5"),
        (
            "a - b int4",
            "sift shred paths: unexpected \"-\" (a separator is \".\" or \"->\"; quote keys that contain it) at position 3",
        ),
        ("a[ int4", "sift shred paths: expected \"[]\" at position 2"),
        (
            "\"a int4",
            "sift shred paths: unterminated quoted key at position 1",
        ),
        (
            "a int4 #",
            "sift shred paths: unexpected character \"#\" at position 8",
        ),
        ("\"\" int4", "sift shred paths: empty key at position 1"),
        (
            "* int4",
            "sift shred paths: expected a key at the start of a path at position 1",
        ),
        (
            "[] int4",
            "sift shred paths: expected a key at the start of a path at position 1",
        ),
        (
            "a text(",
            "sift shred paths: expected the length in bytes at position 8",
        ),
        (
            "a text(x)",
            "sift shred paths: the length of a text is a number of bytes at position 8",
        ),
        (
            "a text(0)",
            "sift shred paths: the length of a text is between 1 and 1048576 bytes at position 8",
        ),
        (
            "a text(2000000)",
            "sift shred paths: the length of a text is between 1 and 1048576 bytes at position 8",
        ),
        (
            "a text(10",
            "sift shred paths: expected \")\" at position 10",
        ),
        (
            "a int4(10)",
            "sift shred paths: expected \",\" or the end of the paths at position 7",
        ),
        (
            "a {b int4}",
            "sift shred paths: a group of keys needs an array (key[]) or a wildcard (key.*) before it at position 3",
        ),
        ("a[] {}", "sift shred paths: expected a key at position 6"),
        (
            "a[] {b int4",
            "sift shred paths: expected \"}\" at position 12",
        ),
        (
            "a[] {b int4} c",
            "sift shred paths: expected \",\" or the end of the paths at position 14",
        ),
        (
            "a int4, a text",
            "sift shred paths: path \"a\" is declared twice at position 9",
        ),
        (
            "a int4, a.b text",
            "sift shred paths: path \"a\" is used as a value and as an object at position 9",
        ),
        (
            "a.b text, a int4",
            "sift shred paths: path \"a\" is used as an object and as a value at position 11",
        ),
        (
            "a.* int4, a.b int4",
            "sift shred paths: path \"a\" is used as a wildcard and as an object at position 11",
        ),
        (
            "a.b int4, a.* int4",
            "sift shred paths: path \"a\" is used as an object and as a wildcard at position 11",
        ),
        (
            "a[] int4, a.b int4",
            "sift shred paths: path \"a\" is used as an array and as an object at position 11",
        ),
        (
            "a[] int4, a.* int4",
            "sift shred paths: path \"a\" is used as an array and as a wildcard at position 11",
        ),
        (
            "a[].b int4, a[] int4",
            "sift shred paths: path \"a[]\" is used as an object and as a value at position 14",
        ),
        (
            "a[]{b int4, b text}",
            "sift shred paths: path \"a[].b\" is declared twice at position 13",
        ),
        (
            "a1.b2.c3.d4.e5.f6.g7.h8.i9.j10.k11.l12.m13.n14.o15.p16.q17 int4",
            "sift shred paths: a path has at most 16 steps at position 56",
        ),
    ];
    for (input, want) in bad {
        let err = parse_spec(input).unwrap_err();
        assert_eq!(err.to_string(), want, "input={input:?}");
    }

    let mut s_cols = String::new();
    for i in 1..=1025 {
        if i > 1 {
            s_cols.push_str(", ");
        }
        s_cols.push_str(&format!("c{i} int4"));
        if i == 256 {
            assert_eq!(parse_spec(&s_cols).unwrap().cols.len(), 256);
        }
    }
    assert_eq!(
        parse_spec(&s_cols).unwrap_err().to_string(),
        "sift shred paths: more than 1024 columns at position 11182"
    );

    let mut s_grps = String::new();
    for i in 1..=256 {
        if i > 1 {
            s_grps.push_str(", ");
        }
        s_grps.push_str(&format!("g{i}[] int4"));
        if i == 255 {
            assert_eq!(parse_spec(&s_grps).unwrap().groups.len(), 256);
        }
    }
    assert_eq!(
        parse_spec(&s_grps).unwrap_err().to_string(),
        "sift shred paths: more than 255 arrays and wildcards at position 3208"
    );

    let mut s_big = String::new();
    for _ in 0..20_000 {
        s_big.push_str("a int4,");
    }
    s_big.push_str("b int4");
    assert_eq!(
        parse_spec(&s_big).unwrap_err().to_string(),
        "sift shred paths: the spec has more than 65536 bytes"
    );
}

#[test]
fn dec_float_and_integral_edge_cases() {
    let cases = [
        ("1.2345678901234567", false),
        ("-0.000012345678901234567", false),
        ("123456789012345678e-3", false),
        ("3.4028234e38", true),
        ("1.1754944e-38", true),
        ("16777217", true),
    ];
    for (text, is4) in cases {
        let d = ShredDec::parse(text.as_bytes()).unwrap();
        let got = d.to_float(text.as_bytes(), is4).unwrap();
        let want: f64 = if is4 {
            f64::from(text.parse::<f32>().unwrap())
        } else {
            text.parse::<f64>().unwrap()
        };
        assert_eq!(got.to_bits(), want.to_bits(), "text={text}");
    }

    let mut wide = String::from("0.");
    for i in 2..600 {
        wide.push(char::from(b'0' + (i % 10) as u8));
    }
    let d = ShredDec::parse(wide.as_bytes()).unwrap();
    let got = d.to_float(wide.as_bytes(), false).unwrap();
    assert_eq!(got.to_bits(), wide.parse::<f64>().unwrap().to_bits());

    let under = ShredDec::parse(b"1e-500").unwrap();
    assert_eq!(under.to_float(b"1e-500", false), None);
    let neg_zero = ShredDec::parse(b"-0.0").unwrap();
    assert_eq!(
        neg_zero.to_float(b"-0.0", false).unwrap().to_bits(),
        0.0f64.to_bits()
    );

    let near_one = b"1.00000000000000000000001";
    let d_near = ShredDec::parse(near_one).unwrap();
    assert_eq!(d_near.to_float(near_one, false), None);
    assert!(f8_exact_int(42.0));
    assert!(!f8_exact_int(42.5));
    assert!(!f8_exact_int(9_007_199_254_740_992.0));

    assert_eq!(
        int_fits(ShredType::Int2, true, 32768),
        Some(i64::from(i16::MIN))
    );
    assert_eq!(int_fits(ShredType::Int2, false, 32768), None);
    assert_eq!(
        int_fits(ShredType::Int8, true, (i64::MAX as u64) + 1),
        Some(i64::MIN)
    );
    assert_eq!(
        int_fits(ShredType::Int8, false, (i64::MAX as u64) + 1),
        None
    );
}

#[test]
fn shredder_nested_arrays_maps_exceptions_and_batch() {
    let spec = parse_spec(
        "id int4, name text(8), flag bool, raw astext, metrics.* float8, items[]{sku text, qty int2, tags[] text}",
    )
    .unwrap();

    let doc0 = JsonbOwned::Object(vec![
        ("id".into(), JsonbOwned::Int64(101)),
        ("name".into(), JsonbOwned::String("alpha".into())),
        ("flag".into(), JsonbOwned::Bool(true)),
        ("raw".into(), JsonbOwned::NumericStr("12.50".into())),
        (
            "metrics".into(),
            JsonbOwned::Object(vec![
                ("cpu".into(), JsonbOwned::Float64(0.75)),
                ("mem".into(), JsonbOwned::Int64(512)),
            ]),
        ),
        (
            "items".into(),
            JsonbOwned::Array(vec![
                JsonbOwned::Object(vec![
                    ("sku".into(), JsonbOwned::String("A1".into())),
                    ("qty".into(), JsonbOwned::Int64(3)),
                    (
                        "tags".into(),
                        JsonbOwned::Array(vec![JsonbOwned::String("hot".into()), JsonbOwned::Null]),
                    ),
                ]),
                JsonbOwned::Object(vec![
                    ("sku".into(), JsonbOwned::String("B2".into())),
                    ("qty".into(), JsonbOwned::Int64(7)),
                    ("tags".into(), JsonbOwned::Array(vec![])),
                ]),
            ]),
        ),
    ])
    .to_varlena_bytes()
    .unwrap();

    let doc1 = JsonbOwned::Object(vec![
        ("id".into(), JsonbOwned::NumericStr("3.0".into())),
        ("name".into(), JsonbOwned::String("this_is_too_long".into())),
        ("flag".into(), JsonbOwned::Null),
        ("raw".into(), JsonbOwned::Bool(false)),
        (
            "metrics".into(),
            JsonbOwned::Array(vec![JsonbOwned::Int64(1)]),
        ),
        (
            "items".into(),
            JsonbOwned::Array(vec![JsonbOwned::Object(vec![
                ("sku".into(), JsonbOwned::String("C3".into())),
                ("qty".into(), JsonbOwned::Int64(50_000)),
            ])]),
        ),
    ])
    .to_varlena_bytes()
    .unwrap();

    let mut batch_shred = BatchShredder::new(spec, ShredLimits::default(), true);
    batch_shred.add_jsonb_varlena(&doc0).unwrap();
    batch_shred.add_jsonb_varlena(&doc1).unwrap();
    batch_shred.add_null_row();
    let batch = batch_shred.finish();

    assert_eq!(batch.nrows, 3);
    assert_eq!(
        batch.cols[0].state,
        vec![ShredState::Value, ShredState::Overflow, ShredState::Absent]
    );
    assert_eq!(batch.cols[0].data.as_i64().unwrap()[0], 101);
    assert_eq!(batch.cols[0].ovf, ovf_flags::TYPE);
    assert_eq!(batch.cols[0].state_counts(), [1, 0, 1, 1]);
    assert_eq!(batch.cols[0].minmax_i64(), Some((101, 101)));

    let exc_id = batch
        .exceptions
        .iter()
        .find(|e| e.row == 1 && e.key == 0)
        .unwrap();
    assert_eq!(exc_id.tag, ColTag::Number);
    assert_eq!(shred_held_int(Some(&exc_id.bytes)).unwrap(), Some(3));

    assert_eq!(batch.text_str(1, 0), Some("alpha"));
    assert_eq!(batch.cols[1].state[1], ShredState::Overflow);
    assert_eq!(batch.cols[1].ovf, ovf_flags::LENGTH);

    assert_eq!(
        batch.cols[2].state,
        vec![ShredState::Value, ShredState::Null, ShredState::Absent]
    );
    assert_eq!(batch.cols[2].tag[1], ColTag::JNull);
    assert_eq!(batch.cols[2].data.as_i64().unwrap()[0], 1);

    assert_eq!(batch.text_str(3, 0), Some("12.50"));
    assert_eq!(batch.cols[3].tag[0], ColTag::Number);
    assert_eq!(batch.text_str(3, 1), Some("false"));
    assert_eq!(batch.cols[3].tag[1], ColTag::Boolean);

    let g_map = &batch.groups[1];
    assert_eq!(g_map.n, 2);
    assert_eq!(
        g_map.lstate,
        vec![ShredState::Value, ShredState::Overflow, ShredState::Absent]
    );
    assert_eq!(g_map.range(0), 0..2);
    assert_eq!(g_map.range(1), 2..2);
    assert_eq!(batch.keys.get(g_map.keyid[0]), Some(b"cpu".as_slice()));
    assert_eq!(batch.keys.get(g_map.keyid[1]), Some(b"mem".as_slice()));
    assert_eq!(batch.cols[4].minmax_f64(), Some((0.75, 512.0)));

    let g_items = &batch.groups[2];
    assert_eq!(g_items.n, 3);
    assert_eq!(g_items.end, vec![2, 3, 3]);
    assert_eq!(g_items.expand_parents(), vec![0, 0, 1]);
    assert_eq!(batch.text_str(5, 0), Some("A1"));
    assert_eq!(batch.text_str(5, 1), Some("B2"));
    assert_eq!(batch.text_str(5, 2), Some("C3"));
    assert_eq!(
        batch.cols[6].state,
        vec![ShredState::Value, ShredState::Value, ShredState::Overflow]
    );
    assert_eq!(batch.cols[6].ovf, ovf_flags::RANGE);

    let g_tags = &batch.groups[3];
    assert_eq!(g_tags.n, 2);
    assert_eq!(
        g_tags.lstate,
        vec![ShredState::Value, ShredState::Value, ShredState::Absent]
    );
    assert_eq!(g_tags.range(0), 0..2);
    assert_eq!(g_tags.range(1), 2..2);
    assert_eq!(batch.text_str(7, 0), Some("hot"));
    assert_eq!(batch.cols[7].state[1], ShredState::Null);

    let (nulls, ovf) = batch.col_bitmaps(0).unwrap();
    assert_eq!(nulls, vec![0b110]);
    assert_eq!(ovf, vec![0b010]);
}

#[test]
fn shredder_wide_object_lookup_and_limits() {
    let spec = parse_spec("k00 int4, k50 text, m.* int4").unwrap();
    let limits = ShredLimits {
        max_elems: 4,
        max_bytes: 1024,
        max_keys: 2,
    };
    let mut sh = Shredder::new(spec, limits);

    let mut pairs: Vec<(String, JsonbOwned)> = (0..60)
        .map(|i| (format!("k{i:02}"), JsonbOwned::Int64(i)))
        .collect();
    pairs[50] = ("k50".into(), JsonbOwned::String("fifty".into()));
    pairs.push((
        "m".into(),
        JsonbOwned::Object(vec![
            ("a".into(), JsonbOwned::Int64(1)),
            ("b".into(), JsonbOwned::Int64(2)),
            ("c".into(), JsonbOwned::Int64(3)),
        ]),
    ));
    let raw = JsonbOwned::Object(pairs).to_container_bytes().unwrap();
    let c = JsonbContainer::parse(&raw).unwrap();
    sh.shred_jsonb(&c).unwrap();

    let doc = sh.doc();
    assert_eq!(doc.cols[0].data.as_i64().unwrap()[0], 0);
    assert_eq!(doc.text_str(1, 0), Some("fifty"));
    assert_eq!(doc.groups[1].n, 3);
    assert_eq!(doc.groups[1].keyid[2], NO_KEY);
    assert_eq!(doc.cols[2].state[2], ShredState::Overflow);
    assert_ne!(doc.cols[2].ovf & ovf_flags::KEYS, 0);

    let big_map = JsonbOwned::Object(vec![(
        "m".into(),
        JsonbOwned::Object(
            (0..10)
                .map(|i| (format!("k{i}"), JsonbOwned::Int64(i)))
                .collect(),
        ),
    )])
    .to_container_bytes()
    .unwrap();
    sh.reset_keys();
    sh.shred_jsonb(&JsonbContainer::parse(&big_map).unwrap())
        .unwrap();
    assert_eq!(sh.doc().groups[1].n, 4);
    assert_eq!(sh.doc().groups[1].lstate[0], ShredState::Overflow);
    assert_ne!(sh.doc().cols[2].ovf & ovf_flags::TRUNC, 0);

    let raw_str = JsonbOwned::String("k00".into())
        .to_container_bytes()
        .unwrap();
    sh.shred_jsonb(&JsonbContainer::parse(&raw_str).unwrap())
        .unwrap();
    assert_eq!(sh.doc().cols[0].state[0], ShredState::Overflow);
    assert_eq!(sh.doc().cols[0].tag[0], ColTag::None);
    assert_ne!(sh.doc().cols[0].ovf & ovf_flags::SHAPE, 0);
}

#[test]
fn shred_kernels_consistency() {
    let states = [
        ShredState::Absent,
        ShredState::Null,
        ShredState::Value,
        ShredState::Overflow,
        ShredState::Value,
        ShredState::Value,
    ];
    let ivals = [999, 888, -10, 777, 42, 5];
    let fvals = [999.0, 888.0, -3.5, 777.0, 12.25, 0.0];

    assert_eq!(state_counts(&states), [1, 1, 3, 1]);
    assert_eq!(minmax_i64(&states, &ivals), Some((-10, 42)));
    assert_eq!(minmax_f64(&states, &fvals), Some((-3.5, 12.25)));

    let mut nulls = [0u64; 1];
    let mut ovf = [0u64; 1];
    state_bits(&states, &mut nulls, &mut ovf);
    assert_eq!(nulls[0], 0b00_1011);
    assert_eq!(ovf[0], 0b00_1000);
    assert_eq!(expand_parents(&[2, 2, 5]), vec![0, 0, 2, 2, 2]);
}
