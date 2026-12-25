#![forbid(unsafe_code)]

use sift_col_am::{
    BT_EQ_STRATEGY, BT_GE_STRATEGY, BT_GT_STRATEGY, BT_LE_STRATEGY, BT_LT_STRATEGY, BuildHeapLock,
    COL_STRAT_ARR_CONTAINS, COL_STRAT_IEQ, COL_STRAT_ILIKE, COL_STRAT_LIKE, COL_STRAT_NOT_LIKE,
    COL_STRAT_RANGE_FIRST, COL_STRAT_STARTS_WITH, ColKeysContext, ColTriState, CompressionAlgo,
    FormatMajor, IndexAttrDesc, IossHandoff, IossWant, LikeShape, OptionNotice, PlanRelCache,
    PlannerClauseIr, PreaggSpec, SK_ISNULL, SK_SEARCHARRAY, SK_SEARCHNOTNULL, SK_SEARCHNULL,
    ScanArg, ScanKeyIr, SiftColRel, SketchSpec, SkipIndexKind, TimeSliceUnit, USECS_PER_DAY,
    classify_like, compile_clauses, compile_scan_keys, order_parent_prelocks, parse_col_options,
    plan_build_heap_lock, same_leaves_across_rename, warn_f2_deprecated_relopts,
};
use sift_col_api::{
    COL_ORDERED_MARK, COL_ORDERED_PAIR_MARK, COL_STRAT_ARRAY_OVERLAP, COL_STRAT_JSONB_EXISTS,
    COL_STRAT_JSONB_LENGTH, COL_STRAT_JSONB_TYPE, ColDef, ColKind, ColOp, ColPred, ColSchema,
    ColStore, ColType, ColValue, HostRelId, SIFT_COLD_SHAPE,
};

#[test]
fn reloptions_full_round_trip_and_invalid_rejection() -> Result<(), Box<dyn std::error::Error>> {
    let input = [
        ("paths", "auto: doc.price float8, doc.tag text"),
        ("preagg", "cube(region, day: amount, qty)"),
        ("buckets", "doc.price: [10.0, 50.0]"),
        ("key_order", "tenant_id, created_at DESC NULLS LAST"),
        ("key_cut", "tenant_id"),
        (
            "scope",
            "org: user_id -> app.memberships(uid, org_id) cols(amount) max_multiplicity(8)",
        ),
        ("connect", "user_id -> public.users(id)"),
        ("list_lookup", "items.sku -> catalog.products(sku)"),
        ("track_changes", "\"Order Id\""),
        ("compression", "auto; payload=zstd:9; title=lz4"),
        ("format", "2"),
        ("cold_tier", "s3://archive-bucket/prefix"),
        ("sketches", "kll(latency, size(k=400)); hll(user_id)"),
        ("skip_index", "user_id: bloom, title: trigram"),
        ("time_slice", "7 day"),
        ("compact_l0_threshold", "8"),
        ("dead_scale_factor", "0.25"),
        ("write_buffer_limit", "8192"),
        ("dead_rewrite_pct", "20"),
        ("vacuum_truncate", "false"),
        ("superunit", "32"),
        ("array_lengths", "on"),
        ("dict_lookup", "off"),
        ("return_columns", "title"),
        ("projection", "daily_rev, weekly_rev"),
    ];

    let (opts, notices) = parse_col_options(&input, true)?;
    assert!(notices.is_empty());
    assert!(opts.paths_auto());
    assert_eq!(opts.paths_spec(), "doc.price float8, doc.tag text");
    assert_eq!(opts.track_changes, "Order Id");
    assert_eq!(opts.format, Some(FormatMajor::F2));
    assert_eq!(opts.array_lengths, ColTriState::On);
    assert_eq!(opts.dict_lookup, ColTriState::Off);
    assert_eq!(opts.compression_parsed.default, CompressionAlgo::Auto);
    assert_eq!(opts.compression_parsed.per_column.len(), 2);
    assert!(matches!(opts.preagg_parsed, PreaggSpec::Cube(ref a) if a.len() == 1));
    assert_eq!(opts.scope_parsed.len(), 1);
    assert_eq!(opts.scope_parsed[0].max_multiplicity, Some(8));
    assert_eq!(opts.connect_parsed.specs.len(), 1);
    assert_eq!(opts.list_lookup_parsed.len(), 1);
    assert_eq!(opts.key_order_expanded.items.len(), 2);
    assert_eq!(opts.key_order_expanded.group.as_deref(), Some("tenant_id"));
    assert_eq!(opts.key_order_expanded.last.as_deref(), Some("created_at"));
    assert_eq!(opts.skip_index_parsed.len(), 2);
    assert_eq!(opts.skip_index_parsed[0].kind, SkipIndexKind::Bloom);
    assert_eq!(opts.skip_index_parsed[1].kind, SkipIndexKind::Trigram);
    assert_eq!(
        opts.time_slice_parsed.map(|t| (t.count, t.unit)),
        Some((7, TimeSliceUnit::Day))
    );
    assert_eq!(
        opts.sketches_parsed,
        vec![
            SketchSpec::Kll {
                column: "latency".to_owned(),
                k: 400
            },
            SketchSpec::Hll {
                column: "user_id".to_owned()
            }
        ]
    );

    // Canonical round-trip must reproduce identical parsed options.
    let canonical = opts.to_canonical_pairs();
    let borrowed: Vec<(&str, &str)> = canonical
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let (round_tripped, rt_notices) = parse_col_options(&borrowed, true)?;
    assert!(rt_notices.is_empty());
    assert_eq!(round_tripped, opts);
    assert!(!opts.to_canonical_string().is_empty());

    // Deprecated aliases & F2 warnings.
    let (aliased, alias_notices) = parse_col_options(
        &[
            ("rollup", "a, b"),
            ("rollup_dims", "c: d"),
            ("key_cut_rows", "100"),
        ],
        true,
    )?;
    assert_eq!(aliased.rollup_leaves, "a, b");
    assert_eq!(aliased.rollup_columns, "c: d");
    assert_eq!(alias_notices.len(), 3);
    assert!(matches!(
        alias_notices[0],
        OptionNotice::Alias {
            old: "rollup",
            new: "rollup_leaves"
        }
    ));
    let f2_warns = warn_f2_deprecated_relopts(
        &[
            ("key_cut", "id"),
            ("superunit", "16"),
            ("compression", "lz4"),
        ],
        &[("superunit", "16")],
    );
    assert_eq!(f2_warns, vec!["key_cut".to_owned()]);

    // Invalid option rejection matrix.
    let invalid_cases = [
        ("compact_l0_threshold", "1"),
        ("dead_scale_factor", "1.5"),
        ("write_buffer_limit", "16"),
        ("dead_rewrite_pct", "101"),
        ("superunit", "1"),
        ("superunit", "512"),
        ("compression", "zstd:99"),
        ("skip_index", "a: invalid"),
        ("time_slice", "0 day"),
        ("time_slice", "5 centuries"),
        ("track_changes", "a, b"),
        ("sketches", "kll(lat, size(k=16))"),
        ("cold_tier", "ftp://bad/url"),
        ("format", "3"),
        ("projection", "123bad"),
        ("buckets", "a: [10, 5]"),
        ("nonexistent_opt", "1"),
    ];
    for (k, v) in invalid_cases {
        assert!(
            parse_col_options(&[(k, v)], true).is_err(),
            "expected ({k}={v}) to be rejected"
        );
    }
    Ok(())
}

fn sample_schema() -> Result<ColSchema, Box<dyn std::error::Error>> {
    let mut num = ColDef::scalar(3, 4, ColStore::Int, ColType::Numeric, "price");
    num.scale = 2;

    let mut j_price = ColDef::scalar(5, 6, ColStore::F8, ColType::Float8, "doc");
    j_price.path = "doc.price".to_owned();
    let mut j_present = ColDef::scalar(6, 6, ColStore::Int, ColType::Bool, "doc");
    j_present.path = "doc#present".to_owned();

    let mut range_col = ColDef::scalar(7, 7, ColStore::Int, ColType::Varlena, "span");
    range_col.flags = SIFT_COLD_SHAPE;
    range_col.lanes = 3;

    let grp = ColDef::group(8, 8, "items[]", "items");
    let mut grp_child = ColDef::scalar(9, 8, ColStore::Int, ColType::Int4, "items");
    grp_child.parent = 8;
    grp_child.path = "items[].qty".to_owned();

    let schema = ColSchema::create(vec![
        ColDef::scalar(0, 1, ColStore::Int, ColType::Int8, "id"),
        ColDef::scalar(1, 2, ColStore::Str, ColType::Text, "title"),
        ColDef::scalar(2, 3, ColStore::Int, ColType::Date, "day"),
        num,
        ColDef::scalar(4, 5, ColStore::Var, ColType::Varlena, "tags"),
        j_price,
        j_present,
        range_col,
        grp,
        grp_child,
    ])?;
    Ok(schema)
}

#[test]
fn predicate_compilation_covers_all_23_ops_and_edge_cases() -> Result<(), Box<dyn std::error::Error>>
{
    let schema = sample_schema()?;
    let mut ctx = ColKeysContext::from_schema(&schema);
    ctx.infix = true;

    // 1. Scalar comparisons, IN list narrowing, and unsatisfiable intersection.
    let compiled = compile_scan_keys(
        &ctx,
        &[
            ScanKeyIr {
                flags: SK_SEARCHARRAY,
                ..ScanKeyIr::scalar(
                    1,
                    BT_EQ_STRATEGY,
                    ColType::Int8,
                    ScanArg::Array(vec![
                        Some(ScanArg::Int(10)),
                        Some(ScanArg::Int(20)),
                        Some(ScanArg::Int(30)),
                        None,
                    ]),
                )
            },
            ScanKeyIr::scalar(1, BT_GT_STRATEGY, ColType::Int8, ScanArg::Int(15)),
            ScanKeyIr::scalar(1, BT_LE_STRATEGY, ColType::Int8, ScanArg::Int(25)),
        ],
    );
    assert!(!compiled.unsatisfiable);
    assert_eq!(compiled.preds[0].op, ColOp::In);
    assert_eq!(compiled.preds[0].vals, vec![ColValue::int(20)]);

    let empty = compile_scan_keys(
        &ctx,
        &[
            ScanKeyIr::scalar(1, BT_EQ_STRATEGY, ColType::Int8, ScanArg::Int(10)),
            ScanKeyIr::scalar(1, BT_EQ_STRATEGY, ColType::Int8, ScanArg::Int(99)),
        ],
    );
    assert!(empty.unsatisfiable);

    // 2. `< ANY(ARRAY[...])` collapses to `< max`, strict NULL is unsatisfiable.
    let lt_any = compile_scan_keys(
        &ctx,
        &[ScanKeyIr {
            flags: SK_SEARCHARRAY,
            ..ScanKeyIr::scalar(
                1,
                BT_LT_STRATEGY,
                ColType::Int8,
                ScanArg::Array(vec![Some(ScanArg::Int(5)), Some(ScanArg::Int(42))]),
            )
        }],
    );
    assert_eq!(lt_any.preds[0].op, ColOp::Lt);
    assert_eq!(lt_any.preds[0].vals, vec![ColValue::int(42)]);

    let strict_null = compile_scan_keys(
        &ctx,
        &[ScanKeyIr {
            flags: SK_ISNULL,
            ..ScanKeyIr::scalar(1, BT_EQ_STRATEGY, ColType::Int8, ScanArg::Null)
        }],
    );
    assert!(strict_null.unsatisfiable);

    // 3. LIKE, ILIKE, NOT LIKE, starts_with, Suffix, Contains, Infix.
    assert_eq!(
        classify_like(b"abc%", true),
        LikeShape::Prefix(b"abc".to_vec())
    );
    assert_eq!(
        classify_like(b"%xyz", true),
        LikeShape::Suffix(b"xyz".to_vec())
    );
    assert_eq!(
        classify_like(b"%mid%", true),
        LikeShape::Contains(b"mid".to_vec())
    );
    assert_eq!(
        classify_like(b"exact", true),
        LikeShape::Equal(b"exact".to_vec())
    );
    assert_eq!(
        classify_like(b"bad\\", true),
        LikeShape::InvalidTrailingEscape
    );

    let like_res = compile_scan_keys(
        &ctx,
        &[
            ScanKeyIr::scalar(
                2,
                COL_STRAT_LIKE,
                ColType::Text,
                ScanArg::Text("pre%".to_owned()),
            ),
            ScanKeyIr::scalar(
                2,
                COL_STRAT_ILIKE,
                ColType::Text,
                ScanArg::Text("pre%".to_owned()),
            ),
            ScanKeyIr::scalar(
                2,
                COL_STRAT_LIKE,
                ColType::Text,
                ScanArg::Text("%suf".to_owned()),
            ),
            ScanKeyIr::scalar(
                2,
                COL_STRAT_ILIKE,
                ColType::Text,
                ScanArg::Text("%mid%".to_owned()),
            ),
            ScanKeyIr::scalar(
                2,
                COL_STRAT_NOT_LIKE,
                ColType::Text,
                ScanArg::Text("%bad%".to_owned()),
            ),
            ScanKeyIr::scalar(
                2,
                COL_STRAT_STARTS_WITH,
                ColType::Text,
                ScanArg::Text("go".to_owned()),
            ),
            ScanKeyIr::scalar(
                2,
                COL_STRAT_IEQ,
                ColType::Text,
                ScanArg::Text("Hi".to_owned()),
            ),
        ],
    );
    let ops: Vec<ColOp> = like_res.preds.iter().map(|p| p.op).collect();
    assert_eq!(
        ops,
        vec![
            ColOp::Prefix,
            ColOp::IPrefix,
            ColOp::Suffix,
            ColOp::IContains,
            ColOp::NotContains,
            ColOp::Prefix,
            ColOp::IEq,
        ]
    );
    assert!(!like_res.recheck);

    // 4. Fixed-scale numeric rounding: `price >= 12.345` on scale 2 -> `>= 1235` (ceil),
    //    `price = 12.345` with typmod_held -> unsatisfiable!
    let num_ge = compile_scan_keys(
        &ctx,
        &[ScanKeyIr::scalar(
            4,
            BT_GE_STRATEGY,
            ColType::Numeric,
            ScanArg::Numeric {
                unscaled: 12345,
                scale: 3,
                is_nan: false,
            },
        )],
    );
    assert_eq!(num_ge.preds[0].op, ColOp::Ge);
    assert_eq!(num_ge.preds[0].vals, vec![ColValue::int(1235)]);

    let num_eq_inexact = compile_scan_keys(
        &ctx,
        &[ScanKeyIr::scalar(
            4,
            BT_EQ_STRATEGY,
            ColType::Numeric,
            ScanArg::Numeric {
                unscaled: 12345,
                scale: 3,
                is_nan: false,
            },
        )],
    );
    assert!(num_eq_inexact.unsatisfiable);

    // 5. Cross-type `date >= timestamp` (midday rounds up to next day).
    let xtime = compile_scan_keys(
        &ctx,
        &[ScanKeyIr {
            arg_type: ColType::Timestamp,
            ..ScanKeyIr::scalar(
                3,
                BT_GE_STRATEGY,
                ColType::Date,
                ScanArg::Timestamp(10 * USECS_PER_DAY + 1),
            )
        }],
    );
    assert_eq!(xtime.preds[0].op, ColOp::Ge);
    assert_eq!(xtime.preds[0].vals, vec![ColValue::int(11)]);

    // 6. JSONB KEY_EXISTS, JSON_TYPE, JSON_LENGTH, `#present` NULL test, Shape, Array ops, GroupPred.
    let complex = compile_clauses(
        &ctx,
        &[
            PlannerClauseIr::ScanKey(ScanKeyIr::scalar(
                6,
                COL_STRAT_JSONB_EXISTS,
                ColType::Jsonb,
                ScanArg::Text("price".to_owned()),
            )),
            PlannerClauseIr::ScanKey(ScanKeyIr::scalar(
                6,
                COL_STRAT_JSONB_TYPE,
                ColType::Jsonb,
                ScanArg::JsonbTypeMask {
                    leaf: 5,
                    mask: 0x04,
                },
            )),
            PlannerClauseIr::ScanKey(ScanKeyIr::scalar(
                6,
                COL_STRAT_JSONB_LENGTH,
                ColType::Jsonb,
                ScanArg::JsonbLength {
                    leaf: 5,
                    strategy: BT_GE_STRATEGY,
                    length: 2,
                },
            )),
            PlannerClauseIr::ScanKey(ScanKeyIr::is_null(6, ColType::Jsonb)),
            PlannerClauseIr::ScanKey(ScanKeyIr::scalar(
                7,
                COL_STRAT_RANGE_FIRST,
                ColType::Varlena,
                ScanArg::ShapePayload(vec![1, 2, 3]),
            )),
            PlannerClauseIr::ScanKey(ScanKeyIr::scalar(
                5,
                COL_STRAT_ARRAY_OVERLAP,
                ColType::Varlena,
                ScanArg::Array(vec![Some(ScanArg::Text("a".to_owned()))]),
            )),
            PlannerClauseIr::ScanKey(ScanKeyIr::scalar(
                5,
                COL_STRAT_ARR_CONTAINS,
                ColType::Varlena,
                ScanArg::Array(vec![Some(ScanArg::Text("b".to_owned()))]),
            )),
            PlannerClauseIr::Direct(ColPred::new(
                1,
                ColOp::IIn,
                vec![ColValue::bytes(b"foo"), ColValue::bytes(b"bar")],
            )),
            PlannerClauseIr::Direct(ColPred::new(0, ColOp::NotIn, vec![ColValue::int(9)])),
            PlannerClauseIr::Group {
                group_leaf: 8,
                clauses: vec![PlannerClauseIr::JsonbPath {
                    attno: 8,
                    path: "items[].qty".to_owned(),
                    op: ColOp::Gt,
                    vals: vec![ColValue::int(3)],
                }],
                negate: false,
            },
        ],
    );
    assert!(!complex.unsatisfiable);
    assert_eq!(complex.preds[0].op, ColOp::KeyExists);
    assert_eq!(complex.preds[0].col, 5);
    assert_eq!(complex.preds[1].op, ColOp::JsonType);
    assert_eq!(complex.preds[2].op, ColOp::Ge);
    assert!(complex.preds[2].exc_pass);
    assert_eq!(complex.preds[3].op, ColOp::IsNull);
    assert_eq!(complex.preds[3].col, 6); // `#present` leaf!
    assert_eq!(complex.preds[4].op, ColOp::Shape);
    assert_eq!(complex.preds[5].op, ColOp::ArrOverlap);
    assert_eq!(complex.preds[6].op, ColOp::ArrContains);
    assert_eq!(complex.preds[7].op, ColOp::IIn);
    assert_eq!(complex.preds[8].op, ColOp::NotIn);
    assert_eq!(complex.group_preds.len(), 1);
    assert_eq!(complex.group_preds[0].group, 8);
    assert_eq!(complex.group_preds[0].preds[0].col, 9);

    // Ensure IS NOT NULL flag also maps cleanly.
    let nn_key = ScanKeyIr::not_null(1, ColType::Int8);
    assert_eq!(nn_key.flags & SK_SEARCHNOTNULL, SK_SEARCHNOTNULL);
    assert_eq!(
        ScanKeyIr::is_null(1, ColType::Int8).flags & SK_SEARCHNULL,
        SK_SEARCHNULL
    );
    let nn = compile_scan_keys(&ctx, &[nn_key]);
    assert_eq!(nn.preds[0].op, ColOp::NotNull);
    Ok(())
}

#[test]
fn rel_cache_ios_rename_and_build_lock_planning() -> Result<(), Box<dyn std::error::Error>> {
    let attrs = vec![
        IndexAttrDesc {
            attno: 1,
            name: "tenant_id".to_owned(),
            col_type: ColType::Int8,
            is_jsonb: false,
            is_expression: false,
            is_nullable: false,
            heap_attno: 1,
            is_fk: true,
            is_unique: false,
            attlen: 8,
            attbyval: true,
        },
        IndexAttrDesc {
            attno: 2,
            name: "title".to_owned(),
            col_type: ColType::Text,
            is_jsonb: false,
            is_expression: false,
            is_nullable: true,
            heap_attno: 2,
            is_fk: false,
            is_unique: false,
            attlen: -1,
            attbyval: false,
        },
    ];
    let defs = vec![
        ColDef::scalar(0, 1, ColStore::Int, ColType::Int8, "tenant_id"),
        ColDef::scalar(1, 2, ColStore::Str, ColType::Text, "title"),
    ];
    let (opts_f1, _) = parse_col_options(&[("key_order", "tenant_id")], true)?;
    let rel_f1 = SiftColRel::build(
        HostRelId(100),
        HostRelId(10),
        FormatMajor::F1,
        opts_f1,
        attrs.clone(),
        defs.clone(),
        None,
        false,
    )?;
    // F1 returns int column directly, but text column requires `return_columns`.
    assert!(rel_f1.can_return_att(1));
    assert!(!rel_f1.can_return_att(2));
    assert_eq!(rel_f1.auto_key_candidates(), vec![1]);
    assert_eq!(rel_f1.resolve_key_order_leaves()?, vec![(0, 0)]);

    // F2 returns both int and text columns directly.
    let (opts_f2, _) = parse_col_options(&[("track_changes", "off")], true)?;
    let rel_f2 = SiftColRel::build(
        HostRelId(101),
        HostRelId(10),
        FormatMajor::F2,
        opts_f2.clone(),
        attrs,
        defs,
        None,
        false,
    )?;
    assert!(rel_f2.can_return_att(1));
    assert!(rel_f2.can_return_att(2));

    // IOS handoff queue (ordered + ordpair + single-take semantics).
    let mut handoff = IossHandoff::new();
    handoff.pend(IossWant::from_plan(
        HostRelId(101),
        &[1, 2, 3],
        Some(COL_ORDERED_PAIR_MARK),
    ));
    handoff.pend(IossWant::from_plan(
        HostRelId(102),
        &[1, 2],
        Some(COL_ORDERED_MARK),
    ));
    assert_eq!(handoff.pending_count(), 2);
    assert!(handoff.activate(HostRelId(101)));
    let taken = handoff.take(HostRelId(101));
    assert!(
        taken
            .as_ref()
            .is_some_and(|w| w.ordered && w.ordpair && w.want_attrs.len() == 2)
    );
    assert!(handoff.take(HostRelId(101)).is_none()); // second take returns None
    handoff.clear_current();

    // Schema leaf equivalence across column rename (`doc` -> `payload`).
    let mut old_leaf = ColDef::scalar(0, 1, ColStore::F8, ColType::Float8, "doc");
    old_leaf.path = "doc.amount".to_owned();
    let mut new_leaf = ColDef::scalar(0, 1, ColStore::F8, ColType::Float8, "payload");
    new_leaf.path = "payload.amount".to_owned();
    let old_sc = ColSchema::create(vec![old_leaf])?;
    let new_sc = ColSchema::create(vec![new_leaf])?;
    assert!(same_leaves_across_rename(&old_sc, &new_sc, &["payload"]));

    // PlanRelCache invalidation + BuildLockPlan + parent prelock ordering.
    let mut pcache = PlanRelCache::new();
    let _ = pcache.begin_plan(10, 1);
    pcache.insert(rel_f2, 10, 1);
    assert!(pcache.get(HostRelId(101), 10, 1).is_some());
    assert!(pcache.get(HostRelId(101), 11, 1).is_none());

    assert_eq!(
        plan_build_heap_lock(FormatMajor::F2, &opts_f2, false, true),
        BuildHeapLock::ShareLock
    );
    assert_eq!(
        plan_build_heap_lock(FormatMajor::F1, &opts_f2, false, true),
        BuildHeapLock::ShareRowExclusiveLock
    );
    assert_eq!(
        order_parent_prelocks(
            HostRelId(500),
            &[
                HostRelId(700),
                HostRelId(300),
                HostRelId(100),
                HostRelId(300)
            ]
        ),
        vec![HostRelId(100), HostRelId(300)]
    );
    assert!(ColKind::Scalar != ColKind::Group);
    Ok(())
}
