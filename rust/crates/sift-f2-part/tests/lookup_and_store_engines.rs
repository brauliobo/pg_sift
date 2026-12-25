use sift_f2_part::lookup::RawCubeShape;
use sift_f2_part::lookup_cache::{
    DirtyViewCache, EntitySetAssocCache, GranuleRefDeduper, LookupCacheKey, LookupLruCache,
    PlanPayloadCache, StrPoolIndex, assemble_derived_list_section, collect_ref_prefetch_fks,
    derive_granule_tags_ok, derived_hdr_matches_view, lookup_bloom_union, mark_bit_range,
    rdep_range_has_hit,
};
use sift_f2_part::lookup_decl::{
    LOOKUP_IMPACT_ENTITY, LOOKUP_IMPACT_FULL, LOOKUP_IMPACT_MAPPING, LOOKUP_IMPACT_ROUTE_ONLY,
    LOOKUP_IMPACT_UNUSED, SchemaLeafMeta, base_part_zones_pruned, is_bypass_suffix,
    lookup_impact_label, lookup_stage_name, match_schema_leaf, parse_lookup_decl,
    remap_derived_cube_leaves,
};
use sift_f2_part::lookup_deps_writer::{
    DepsWriterEngine, GranDepsSummary, SIFT_LDEP_CODEC_PACKED_OFF, SrcStringPool, unpack_packed_fks,
};
use sift_f2_part::lookup_raw_cube::{assemble_raw_cube_section, deduplicate_raw_cubes};
use sift_f2_part::lookup_route_engine::{
    RouteHdrIdentity, RouteLeafData, RouteViewEngine, build_route_leaf_section,
    collect_unique_live_payloads, plan_route_finish,
};
use sift_f2_part::prune::SIFT_ZONE_FLOAT;
use sift_f2_part::store_ops::{
    RowAggCheckItem, SAGG_KIND_COUNT, SAGG_KIND_COUNT_STAR, SAGG_KIND_SUM_OR_AVG, ScopeMemoKey,
    ScopePlanMemo, StoreCacheProbe, StoreCacheSlot, StoreCacheTable, StorePackKind,
    classify_pack_kind, cube_granule_coverage_ratio, cube_matches_row_spec,
    merge_scope_time_windows, preagg_part_clean_fraction, scale_preagg_stored_read_pages,
    twohop_dirty_lookup_pages_cost,
};
use sift_f2_part::store_scan::{
    JpathColMeta, SIFT_COLK_SCALAR, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLT_INT8,
    build_phys_col_bitmap, cd_att_bloom, col_float8_all_bounded, col_tags_all_exact,
    dyn_granules_aligned_check, find_jsonb_leaf_at, find_jsonb_map_value_leaf,
    float8_col_zones_bounded, has_unsure_live_row, jpath_hash_words, order_granules_by_bound,
    plan_ensure_want_chunks, pred_ops_likely_selective,
};

#[test]
fn lookup_decl_parser_leaf_match_and_zones() {
    let decl = parse_lookup_decl(
        "items:ent_id -> public.entities(id, kind) | maps(kind, k0=raw_k) -> (cat, sub) bypass is_local",
        None,
    )
    .unwrap();
    assert_eq!(decl.list_path, "items");
    assert_eq!(decl.fk, "ent_id");
    assert_eq!(decl.schema[0].as_deref(), Some("public"));
    assert_eq!(decl.relation, ["entities", "maps"]);
    assert_eq!(decl.out[0].as_deref(), Some("cat"));
    assert_eq!(decl.out[1].as_deref(), Some("sub"));
    assert_eq!(decl.bypass.as_deref(), Some("is_local"));
    assert!(is_bypass_suffix("bypass flag"));
    assert!(is_bypass_suffix("bypass \"my\"\"flag\""));
    assert!(!is_bypass_suffix("bypass"));

    let cols = [
        SchemaLeafMeta {
            parent: -1,
            lane: 0,
            derived: false,
            att_name: "doc",
            path: "items",
        },
        SchemaLeafMeta {
            parent: 0,
            lane: 0,
            derived: false,
            att_name: "doc",
            path: "items.code",
        },
    ];
    assert_eq!(match_schema_leaf(&cols, "doc.items", -1), Some(0));
    assert_eq!(match_schema_leaf(&cols, "code", 0), Some(1));

    assert!(base_part_zones_pruned(
        &[(0, 10, 20), (0, 30, 40)],
        &[5, 25, 50]
    ));
    assert!(!base_part_zones_pruned(&[(0, 10, 20)], &[15]));
    for (kinds, label) in [
        (
            LOOKUP_IMPACT_ENTITY | LOOKUP_IMPACT_MAPPING,
            "entity+mapping",
        ),
        (LOOKUP_IMPACT_ENTITY | LOOKUP_IMPACT_UNUSED, "entity"),
        (LOOKUP_IMPACT_MAPPING, "mapping"),
        (LOOKUP_IMPACT_ROUTE_ONLY, "route-only"),
        (LOOKUP_IMPACT_UNUSED, "unused"),
        (LOOKUP_IMPACT_FULL, "lookup"),
    ] {
        assert_eq!(lookup_impact_label(kinds), label);
    }
    assert_eq!(lookup_stage_name(1), "lock acquisition");

    let mut dleaves = [0xFF00u16, 2];
    remap_derived_cube_leaves(&mut dleaves, 2, 10);
    assert_eq!(dleaves, [10, 2]);
}

#[test]
fn lookup_deps_writer_route_and_raw_cube_roundtrip() {
    let mut w = DepsWriterEngine::new(2, 1, true, 0x1234, 1 << 28);
    let gd = GranDepsSummary {
        fk_min: 10,
        fk_max: 20,
        fk_bloom: 1,
        map_bloom: 2,
        n_fks: 2,
        n_maps: 1,
    };
    let mut raw_ref = Vec::new();
    raw_ref.extend_from_slice(&10i64.to_le_bytes());
    raw_ref.extend_from_slice(&3u32.to_le_bytes());
    raw_ref.extend_from_slice(&u32::MAX.to_le_bytes());
    raw_ref.extend_from_slice(&2u32.to_le_bytes());
    raw_ref.extend_from_slice(&u32::MAX.to_le_bytes());
    raw_ref.extend_from_slice(b"abcok");
    let sp0 = w.add_granule(
        0,
        0,
        gd,
        &[10, 20],
        &[99],
        &raw_ref,
        false,
        1,
        SrcStringPool::default(),
    );
    assert!(!sp0.is_empty());
    w.mark_candidate(1);
    assert_eq!(w.candidate_granules(2), vec![1]);
    let pool = w.take_pool_wire(2, sp0.len() as u64);
    assert!(!pool.is_empty());
    let plan = w.finalize(2, (sp0.len() + pool.len()) as u64, 0);
    assert!(plan.any_refs);
    assert!(plan.total_len > 32 + 128);
    let mut prefix = vec![0u8; 32];
    let (wr, _, rem) = w.fill_prefix(0, &mut prefix);
    assert_eq!((wr, rem), (32, 0));

    let packed = [2u8, 0b00_11_10_01];
    assert_eq!(unpack_packed_fks(&packed, 100, 4), vec![101, 102, 103, 100]);
    let _ = SIFT_LDEP_CODEC_PACKED_OFF;

    let id = RouteHdrIdentity {
        spec64: 7,
        entity_relid: 1,
        entity_jrnl_oid: 2,
        lookup_relid: 3,
        lookup_jrnl_oid: 4,
        view_hash: 99,
        ..Default::default()
    };
    let live = collect_unique_live_payloads(&[(20, 1), (10, 0), (20, 2)]);
    assert_eq!(live, vec![(10, 0), (20, 1)]);
    let fp = plan_route_finish(&live, &[], 4);
    let sec =
        build_route_leaf_section(id, &fp, &[], &[(0, Some(None)), (1, None)], 1 << 20).unwrap();
    let leaf = RouteLeafData::from_section(&sec, &id).unwrap();
    let mut rv = RouteViewEngine::default();
    rv.push_leaf(leaf);
    let (exact, bm) = rv.affected_bitmap(&[0u8; 32], true, true, false, true, true, &[], &[]);
    assert!(exact);
    let bm = bm.unwrap().to_vec();
    assert!(rv.payload_clean(&bm, 10));
    assert!(!rv.payload_clean(&bm, 20));

    let shape = RawCubeShape {
        ndims: 1,
        nmeasures: 0,
        ndistinct: 0,
        nsketches: 0,
        flags: 0,
        bin_meas: 0,
        enum_leaf: 0,
        bin_cut: [0.0; 2],
        dim_leaf: [0; 16],
        dim_kind: [1; 16],
        meas_kind: [0; 16],
        meas_leaf: [0; 16],
    };
    let (kept, _) = deduplicate_raw_cubes(&[(shape, 10, false), (shape, 20, true)]);
    assert_eq!(kept, vec![(0, 20, true)]);
    let raw_sec = assemble_raw_cube_section(1, 1, &[b"dict"], b"pag2");
    assert!(raw_sec.len() >= 40 + 4 + 4);
}

#[test]
fn lookup_caches_deduper_and_section_assembly() {
    let mut ec = EntitySetAssocCache::new();
    ec.put(10, 100, |_| true);
    ec.put(20, 200, |_| true);
    assert_eq!(ec.find(10), 100);
    let mut fks = [20, 5, 10, 5, 3];
    let n = ec.filter_missing_fks(&mut fks, Some(3));
    assert_eq!(&fks[..n], &[5]);
    ec.erase(10);
    assert_eq!(ec.find(10), 0);

    let mut sp = StrPoolIndex::new();
    sp.insert(b"hello", 77);
    assert_eq!(sp.find(b"hello"), 77);

    let mut lru = LookupLruCache::new();
    let k1 = LookupCacheKey::from_slices(Some(b"a"), Some(b"b"), None);
    let k2 = LookupCacheKey::from_slices(Some(b"c"), Some(b"d"), None);
    lru.insert(k1.clone(), 1, 64, true);
    lru.insert(k2, 2, 64, true);
    assert_eq!(lru.find(&k1, true), 1);
    assert_eq!(lru.evict_lru(), Some(2));

    let mut ded = GranuleRefDeduper::new();
    assert!(ded.record(1, Some(b"k"), None, Some(b"v"), None, 0, 1024));
    assert!(!ded.record(1, Some(b"k"), None, Some(b"v"), None, 0, 1024));
    let pref = collect_ref_prefetch_fks(&ded.buf, false, 1, false, false, &[]).unwrap();
    assert_eq!(pref, vec![1]);

    let mut dv = DirtyViewCache::new();
    dv.insert([1u8; 32], 55, 128);
    assert_eq!(dv.find(&[1u8; 32]), 55);

    let mut pc = PlanPayloadCache::new();
    let (e, _) = pc.get_or_insert(42);
    e.phys_ng = 4;
    e.view_ok = true;
    e.rdep_ready = true;
    e.rdep_ok = true;
    e.rdep_dirty_bm = vec![0b0100];
    e.rdep_nchanged = 1;
    assert_eq!(pc.fast_range_clean(42, &[0; 16], &[0; 16], 0, 2), Some(2));
    assert_eq!(pc.fast_range_clean(42, &[0; 16], &[0; 16], 2, 2), None);

    let mut bits = [0u64; 2];
    mark_bit_range(&mut bits, 62, 4);
    assert_eq!(bits[0], 3u64 << 62);
    assert_eq!(bits[1], 3u64);
    assert!(rdep_range_has_hit(&[0b0100], 1, 2));
    assert!(derive_granule_tags_ok(2, None, &[0, 1, 2], [None; 5]));
    assert!(derived_hdr_matches_view(
        &[0; 168],
        &[0; 168],
        Some(b"x=1"),
        Some(b"x=1")
    ));
    assert_ne!(lookup_bloom_union(&[1, 2, 3]), 0);
    let sec = assemble_derived_list_section(&[0; 168], Some(b"x=1"), &[b"d0"], Some(&[1]), b"pag2");
    assert!(sec.len() >= 168 + 4);
}

#[test]
fn store_ops_and_scan_helpers() {
    let mut sc = StoreCacheTable::new();
    sc.insert(StoreCacheSlot {
        relid: 10,
        handle: 100,
        ctx: 1000,
        tick: 1,
        relhash: 77,
        att_gen: 1,
        idx_gen: 1,
        att_sig: 5,
        idx_sig: 6,
        is_index: false,
    });
    assert_eq!(sc.probe(10, 1, 1), StoreCacheProbe::Hit(100));
    assert!(matches!(
        sc.probe(10, 2, 1),
        StoreCacheProbe::NeedsVerify { need_att: true, .. }
    ));
    assert_eq!(sc.invalidate(77).len(), 1);
    assert_eq!(
        classify_pack_kind(true, false, false, 0, false, -1),
        StorePackKind::Num64
    );

    let mut memo = ScopePlanMemo::new();
    let mk = ScopeMemoKey {
        base_oid: 1,
        summary_oid: 2,
        ord: 0,
        keys: vec![1, 2],
    };
    memo.store_rows(1, mk.clone(), 5, 1, true, 99);
    assert_eq!(memo.lookup_rows(1, &mk, 5, 1), Some((true, 99)));
    assert_eq!(memo.lookup_rows(2, &mk, 5, 1), None);
    assert!(twohop_dirty_lookup_pages_cost(10.0, 20.0, 1000.0, 100.0, 3) > 40.0);
    assert_eq!(
        merge_scope_time_windows(&[(10, 20), (15, 25)], 1),
        (15, 21, false, false)
    );
    assert_eq!(
        scale_preagg_stored_read_pages(100.0, 500.0, 0.5, Some(0.5), 0, None, None),
        (25.0, 250.0)
    );
    assert_eq!(preagg_part_clean_fraction(100, 5, false, 8192), 1.0);
    assert_eq!(cube_granule_coverage_ratio(&[0, 5, 5, 10], 3), 2.0 / 3.0);
    assert!(cube_matches_row_spec(
        0,
        &[1],
        &[1],
        &[2],
        &[3],
        &[],
        &[(1, false)],
        &[],
        &[
            RowAggCheckItem {
                kind: SAGG_KIND_COUNT_STAR,
                phys_leaf: -1,
                is_text: false,
                is_f64: false,
                is_numeric_non_jleaf: false
            },
            RowAggCheckItem {
                kind: SAGG_KIND_COUNT,
                phys_leaf: 1,
                is_text: false,
                is_f64: false,
                is_numeric_non_jleaf: false
            },
            RowAggCheckItem {
                kind: SAGG_KIND_SUM_OR_AVG,
                phys_leaf: 2,
                is_text: false,
                is_f64: true,
                is_numeric_non_jleaf: false
            },
        ],
        false,
    ));

    let jcols = [
        JpathColMeta {
            attno: 1,
            parent: -1,
            lane: 0,
            kind: SIFT_COLK_SCALAR,
            store: SIFT_COLS_INT,
            col_type: SIFT_COLT_INT8,
            name: "doc",
            path: "doc.a",
        },
        JpathColMeta {
            attno: 1,
            parent: -1,
            lane: 0,
            kind: 2,
            store: SIFT_COLS_INT,
            col_type: SIFT_COLT_INT8,
            name: "doc",
            path: "doc.m.*",
        },
        JpathColMeta {
            attno: 1,
            parent: 1,
            lane: 0,
            kind: SIFT_COLK_SCALAR,
            store: SIFT_COLS_STR,
            col_type: 0,
            name: "doc",
            path: "doc.m.*#key",
        },
        JpathColMeta {
            attno: 1,
            parent: 1,
            lane: 0,
            kind: SIFT_COLK_SCALAR,
            store: SIFT_COLS_F8,
            col_type: 0,
            name: "doc",
            path: "doc.m.*",
        },
    ];
    assert_eq!(
        find_jsonb_leaf_at(&jcols, Some(0), 1, &["a"], "", true),
        Some(0)
    );
    assert_eq!(
        find_jsonb_map_value_leaf(&jcols, Some(0), 1, &["m", "x"]),
        Some(3)
    );
    assert!(col_tags_all_exact(&[0, 7], false));
    assert!(!col_tags_all_exact(&[0, 7], true));
    assert!(col_float8_all_bounded(&[1.0, -5.0], None, None, 10.0));
    assert!(float8_col_zones_bounded(
        &[(SIFT_ZONE_FLOAT, -2.0, 2.0, 0, 10)],
        true,
        5.0
    ));
    assert_ne!(jpath_hash_words(0, &[1, 2, 3]), 0);
    assert_eq!(cd_att_bloom(&[1, 3]), (1u64 << 1) | (1u64 << 3));
    assert!(dyn_granules_aligned_check(2, 15, 2, 15, &[10, 5]));
    assert!(pred_ops_likely_selective(true, &[1]));
    let (pw, cnt) = build_phys_col_bitmap(&[true, false], None, &[-1, -1], 2);
    assert_eq!((pw, cnt), (vec![true, false], 1));
    assert_eq!(
        build_phys_col_bitmap(&[true, false], None, &[], 2),
        (vec![true, false], 1)
    );
    assert_eq!(
        plan_ensure_want_chunks(Some(&[true]), &[false], None, &[], true, 0),
        vec![0, 1]
    );
    assert!(has_unsure_live_row(
        2,
        &[0b10],
        &[(&[false, true], &[0, 8])]
    ));
    assert_eq!(
        order_granules_by_bound(&[(0, 3)], |g| 10 - i64::from(g)),
        (vec![2, 1, 0], 8)
    );
}
