#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_abi::col::SIFT_COLTAG_NUMBER;
use sift_abi::col::SIFT_COLTAG_OBJECT;
use sift_col_api::{
    ArrKind, ArrQuery, ColDef, ColDict, ColKind, ColOp, ColPred, ColRelMeta, ColSchema, ColSel,
    ColStore, ColTest, ColTestKind, ColType, ColValue, ColZone, ConnKeys, ConnStamp, ConnTags,
    ConnWhy, FormatFeatureFlags, HostRelId, SIFT_COL_FORMAT_MAX_READ, SIFT_COL_FORMAT_MIN_READ,
    SIFT_COL_FORMAT_WBUFKEY, SIFT_COL_MAX_COLS, SIFT_COL_META_FLAG, SIFT_COLD_FOUND,
    SIFT_COLD_SCOPE, SIFT_COLTAG_JNULL, SIFT_F2_MAX_COLS, SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST,
    SIFT_TBL_F2_MAX_COLS, col_format_supported, col_json_length_arg, col_json_length_leaf,
    col_json_length_n, col_json_length_strat, col_json_type_arg, col_json_type_leaf,
    col_json_type_mask, col_ovf_bit, f8_exact_int, f8_from_key, f8_to_key, format_ident,
    format_leaf_label, ident_list_has, ident_take, parse_connect_option, parse_ident_list,
    parse_key_order, parse_list_lookup_decl, resolve_leaf_list, str_matches_op, str_prefix_key,
};

#[test]
fn format_constants_and_feature_minor_floor() {
    assert_eq!(SIFT_COL_FORMAT_MIN_READ, 3);
    assert_eq!(SIFT_COL_FORMAT_MAX_READ, 55);
    assert_eq!(SIFT_COL_FORMAT_WBUFKEY, 55);
    assert_eq!(SIFT_COL_MAX_COLS, 128);
    assert_eq!(SIFT_F2_MAX_COLS, 1024);
    assert_eq!(SIFT_TBL_F2_MAX_COLS, 1600);
    assert_eq!(SIFT_COL_META_FLAG, 0x0001_0000);
    assert!(!col_format_supported(2));
    assert!(col_format_supported(3));
    assert!(col_format_supported(55));
    assert!(!col_format_supported(56));
    assert_eq!(col_ovf_bit(0), 1);
    assert_eq!(col_ovf_bit(5), 1 << 5);
    assert_eq!(col_ovf_bit(64), 1 << 31);

    let mut flags = FormatFeatureFlags::default();
    assert_eq!(flags.required_minor(), 3);
    flags.has_key_cut = true;
    assert_eq!(flags.required_minor(), 17);
    flags.has_tombdv = true;
    assert_eq!(flags.required_minor(), 52);
    flags.has_wbufkey = true;
    assert_eq!(flags.required_minor(), 55);
}

#[test]
fn ident_parsing_quoting_and_key_order() {
    let (name, rest) = ident_take("  \"Order \"\"Date\"\"\" , next ", ",").unwrap();
    assert_eq!(name, "Order \"Date\"");
    assert_eq!(rest, ", next ");

    assert!(ident_take("\"unclosed", ",").is_err());
    assert!(ident_take("\"quoted\" trailing", ",").is_err());

    let (auto, names) = parse_ident_list("auto: id, \"Order Date\", status").unwrap();
    assert!(auto);
    assert_eq!(names, vec!["id", "Order Date", "status"]);
    assert!(ident_list_has("auto: a, \"b, c\"", "b, c"));
    assert_eq!(format_ident("plain_col"), "plain_col");
    assert_eq!(format_ident("a \"b\""), "\"a \"\"b\"\"\"");

    let idx_ko = parse_key_order("tenant_id ASC, created_at DESC", false).unwrap();
    assert_eq!(idx_ko.len(), 2);
    assert_eq!(idx_ko[0].flags, 0);
    assert_eq!(
        idx_ko[1].flags,
        (SIFT_KEY_DESC | SIFT_KEY_NULLS_FIRST) as u8
    );

    let tbl_ko = parse_key_order("created_at DESC", true).unwrap();
    assert_eq!(tbl_ko[0].flags, SIFT_KEY_DESC as u8);
}

#[test]
fn schema_validation_group_children_and_wire_roundtrip() {
    let grp = ColDef::group(0, 1, "items[]", "doc");
    let mut c1 = ColDef::scalar(1, 1, ColStore::Str, ColType::Text, "doc");
    c1.parent = 0;
    c1.path = "items[].sku".to_owned();
    let mut c2 = ColDef::scalar(2, 1, ColStore::Int, ColType::Int8, "doc");
    c2.parent = 0;
    c2.path = "items[].qty".to_owned();
    let mut found = ColDef::scalar(3, 2, ColStore::Int, ColType::Bool, "parent_id");
    found.flags = SIFT_COLD_FOUND;
    found.path = "parent_id#found".to_owned();
    let mut scoped = ColDef::scalar(4, 3, ColStore::Int, ColType::Int8, "member_id");
    scoped.flags = SIFT_COLD_SCOPE;
    scoped.path = "tenant_id#scope".to_owned();

    let schema = ColSchema::create(vec![grp, c1, c2, found, scoped]).unwrap();
    assert_eq!(schema.ncols(), 5);
    assert_eq!(schema.ngroups, 1);
    assert_eq!(schema.children_of(0), &[1, 2]);
    assert!(schema.kinds);
    assert!(schema.connected);
    assert!(schema.scoped);
    assert_eq!(schema.nconn(), 1);
    assert_eq!(schema.nscope(), 1);
    assert_eq!(
        format_leaf_label(Some(&schema.cols[1])),
        "the sift_col column \"doc\", path items[].sku"
    );

    let wire = schema.serialize();
    let parsed = ColSchema::parse(&wire).unwrap();
    assert!(schema.same_leaves(&parsed));

    let mut corrupt = wire;
    corrupt[10] ^= 0xFF;
    assert!(ColSchema::parse(&corrupt).is_err());

    let mut sel = vec![false; schema.ncols()];
    resolve_leaf_list(
        "items[].sku, items[].qty",
        Some(&schema),
        &["doc", "doc", "doc", "parent_id", "member_id"],
        &mut sel,
        |_, d| d.kind == ColKind::Scalar,
        "must be scalar",
    )
    .unwrap();
    assert_eq!(sel, vec![false, true, true, false, false]);

    // Invalid parent (pointing forward) must be rejected.
    let mut bad = ColDef::scalar(0, 1, ColStore::Int, ColType::Int8, "x");
    bad.parent = 1;
    assert!(ColSchema::create(vec![bad]).is_err());
}

#[test]
fn predicate_ops_float_keys_and_zone_pruning() {
    for raw in 1u8..=(ColOp::COUNT as u8) {
        let op = ColOp::from_u8(raw).unwrap();
        assert_eq!(op as u8, raw);
    }
    assert!(ColOp::from_u8(0).is_none());
    assert!(ColOp::from_u8(24).is_none());
    assert!(ColOp::IPrefix.is_ext());
    assert!(ColOp::ArrContains.is_ext());
    assert!(!ColOp::JsonType.is_ext());
    assert!(ColOp::Contains.scans_dict());
    assert!(ColOp::Ge.is_bound());

    // Float key ordering: -Inf < -1.0 < -0.0 < +0.0 < +1.0 < +Inf < NaN.
    let vals = [
        f64::NEG_INFINITY,
        -1.0,
        -0.0,
        0.0,
        1.0,
        f64::INFINITY,
        f64::NAN,
    ];
    let keys: Vec<i64> = vals.iter().copied().map(f8_to_key).collect();
    for w in keys.windows(2) {
        assert!(w[0] < w[1]);
    }
    assert_eq!(f8_from_key(f8_to_key(-0.0)).to_bits(), (-0.0f64).to_bits());
    assert!(f8_exact_int(42.0));
    assert!(!f8_exact_int(42.5));
    assert!(str_prefix_key(b"alpha") < str_prefix_key(b"beta"));

    // Numeric ColTest compile + zone pruning.
    let def_i = ColDef::scalar(0, 1, ColStore::Int, ColType::Int8, "n");
    let test_in = ColTest::compile(
        &def_i,
        None,
        &ColPred::new(
            0,
            ColOp::In,
            vec![ColValue::int(10), ColValue::int(20), ColValue::int(30)],
        ),
    );
    assert_eq!(test_in.kind, ColTestKind::Set);
    assert!(test_in.eval_i64(20));
    assert!(!test_in.eval_i64(25));

    let z_miss = ColZone {
        min: 100,
        max: 200,
        nvals: 50,
        nnull: 0,
        ..ColZone::default()
    };
    assert!(!test_in.zone_may_pass(&z_miss, None));
    let z_hit = ColZone {
        min: 15,
        max: 25,
        nvals: 50,
        nnull: 0,
        ..ColZone::default()
    };
    assert!(test_in.zone_may_pass(&z_hit, None));

    // String dictionary LUT + zone fold pruning + case-insensitive ops.
    let def_s = ColDef::scalar(1, 2, ColStore::Str, ColType::Text, "s");
    let dict = ColDict::from_strings(1, &[b"Apple", b"apricot", b"Banana"]);
    let test_ip = ColTest::compile(
        &def_s,
        Some(&dict),
        &ColPred::new(1, ColOp::IPrefix, vec![ColValue::bytes(b"ap")]),
    );
    assert_eq!(test_ip.kind, ColTestKind::Lut);
    assert!(test_ip.eval_i64(0));
    assert!(test_ip.eval_i64(1));
    assert!(!test_ip.eval_i64(2));
    assert!(str_matches_op(
        ColOp::IContains,
        b"HelloWorld",
        &[ColValue::bytes(b"owo")]
    ));

    let aq = ArrQuery::from_ints(ArrKind::Int8, &[Some(3), None, Some(1), Some(3)]);
    assert!(aq.has_null);
    assert_eq!(aq.ints, vec![1, 3]);

    let lld = parse_list_lookup_decl("items[].product_id -> public.products(id)").unwrap();
    assert_eq!(lld.list_path, "items[]");
    assert_eq!(lld.fk, "product_id");
    assert_eq!(lld.schema[0].as_deref(), Some("public"));
    assert_eq!(lld.relation[0].as_deref(), Some("products"));
    assert_eq!(lld.key[0].as_deref(), Some("id"));
}

#[test]
fn selection_journal_stamps_and_rel_helpers() {
    let mut sel = ColSel::all(10);
    assert_eq!(sel.count, 10);
    sel.clear(3);
    sel.clear(7);
    assert_eq!(sel.to_indices(), vec![0, 1, 2, 4, 5, 6, 8, 9]);

    let mut stamp = ConnStamp {
        lineage: 99,
        xmin: 500,
        reserved: 0,
    };
    assert!(!stamp.is_clean());
    assert_eq!(stamp.inserted_since(100), None);
    stamp.set_clean(true);
    stamp.set_horizon(1000);
    assert!(stamp.is_clean());
    assert_eq!(stamp.inserted_since(1042), Some(42));

    let specs =
        parse_connect_option("auto: user_id -> auth.users(id); org_id -> orgs(id)").unwrap();
    assert!(specs.automatic);
    assert_eq!(specs.specs.len(), 2);
    assert_eq!(specs.specs[0].to_option_text(), "user_id -> auth.users(id)");
    assert_eq!(ConnWhy::Trimmed.as_str(), "trimmed");

    let mut ks = vec![30, 10, 20, 10];
    assert_eq!(ConnKeys::sort_unique(&mut ks), 3);
    let ck = ConnKeys {
        keys: ks,
        ..ConnKeys::default()
    };
    assert!(ck.has(20));
    assert!(!ck.has(25));

    let mut tags = ConnTags::new(2);
    tags.add_key(12345);
    assert!(tags.matches_tag(ConnTags::tag_of(12345)));
    assert!(tags.matches_tag(0));

    assert!(ColValue::json_null().tag_valid());
    assert!(ColValue::overflow_with(SIFT_COLTAG_OBJECT, None).tag_valid());
    let mut bad_tag = ColValue::int(1);
    bad_tag.tag = SIFT_COLTAG_JNULL;
    assert!(!bad_tag.tag_valid());
    let mut ok_tag = ColValue::bytes(b"123");
    ok_tag.tag = SIFT_COLTAG_NUMBER;
    assert!(ok_tag.tag_valid());

    let t_arg = col_json_type_arg(5, 0x001E);
    assert_eq!(col_json_type_leaf(t_arg), 5);
    assert_eq!(col_json_type_mask(t_arg), 0x001E);
    let l_arg = col_json_length_arg(3, 4, 12);
    assert_eq!(col_json_length_leaf(l_arg), 3);
    assert_eq!(col_json_length_strat(l_arg), 4);
    assert_eq!(col_json_length_n(l_arg), 12);

    let sc = ColSchema::create(vec![ColDef::scalar(
        0,
        1,
        ColStore::Int,
        ColType::Int8,
        "id",
    )])
    .unwrap();
    let rm = ColRelMeta::new(HostRelId(10), HostRelId(20), 1, sc);
    assert_eq!(rm.format_major, 1);
    assert_eq!(rm.derived_first, 1);
}
