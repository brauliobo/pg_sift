use sift_f2_part::f2_check::{
    HeapTidAction, HeapTidTracker, PartKeyChecker, PartKeyErr, encode_int_key_bound,
};
use sift_f2_part::lookup_dict::{
    LookupDictBuilder, btree_last_distinct_key, collect_granule_prefetch_fks,
    extract_bypass_column, lookup_hdr_attrs_mask, lookup_ref_outputs_match, raw_cube_within_limit,
    score_lookup_btree,
};
use sift_f2_part::probe_write::{
    GranuleScanRunC, PendDelRecC, ProbeDeadHitC, ProbeEntryC, ProbeSlotRunC,
    cic_should_defer_slabs, plan_granule_scan_runs, probe_pack_entry, probe_same_tid_end,
    probe_sort_key_i64, probe_stream_next_span, probe_unpack_entry, probe_unsort_key_i64,
    should_probe_part, sort_and_group_probe_hits,
};
use sift_f2_part::rel_view::{
    LeafCensusC, TimeLeafMetaC, cell_tag, census_granule_hdrs, collect_exc_rows, def_hint,
    def_kind, def_map_key, def_top_key, expand_keyp_mask, find_overflow_groups, parse_skip_decl,
    plan_granule_hdr_ranges, scatter_copy, select_time_leaves,
};
use sift_f2_part::tid_locate::{
    GranSlotC, POINT_MULTIPLE_GRANULES, POINT_NO_GRANULE, TidHashHitC, TidIndexEntryC, TidSlotC,
    build_gran_interval, build_tid_index_slots, fill_tid_slots_tree, pack_order_key, point_granule,
    query_gran_interval, tid_block_bit, tree_leaves, validate_dedup_hash_hits,
};

#[test]
fn tid_locate_granule_and_part_interval_trees() {
    let mins = [100u64, 10, 50, 200];
    let maxes = [150u64, 60, 120, 250];
    let leaves = tree_leaves(mins.len());
    assert_eq!(leaves, 4);
    let mut slots = [GranSlotC::default(); 4];
    let mut tree = vec![0u64; (leaves as usize) * 2];
    build_gran_interval(&mins, &maxes, &mut slots, &mut tree, leaves);
    assert_eq!(slots[0].gid, 1);
    assert_eq!(tree[1], 250);

    let mut gids = [0u32; 4];
    let n = query_gran_interval(&slots, &tree, leaves, 55, 110, &mut gids);
    assert_eq!(&gids[..n], &[0, 1, 2]);
    let n2 = query_gran_interval(&slots, &tree, leaves, 300, 400, &mut gids);
    assert_eq!(n2, 0);

    // Part slots partition + tree
    let raw = [
        TidSlotC {
            tid_min: 50,
            tid_max: 90,
            partition: 0,
            part: 0,
        },
        TidSlotC {
            tid_min: 0,
            tid_max: 0,
            partition: 0,
            part: 1,
        },
        TidSlotC {
            tid_min: 10,
            tid_max: 40,
            partition: 1,
            part: 0,
        },
    ];
    let mut ps = [TidSlotC::default(); 3];
    let mut loose = [TidSlotC::default(); 3];
    let (ns, nl) = build_tid_index_slots(&raw, &mut ps, &mut loose);
    assert_eq!((ns, nl), (2, 1));
    assert_eq!(ps[0].tid_min, 10);
    assert_eq!(loose[0].part, 1);
    let mut ptree = vec![0u64; (tree_leaves(ns) as usize) * 2];
    fill_tid_slots_tree(&ps[..ns], tree_leaves(ns), &mut ptree);
    assert_eq!(ptree[1], 90);

    // Point granule + bloom filter
    let tid = (7u64 << 16) | 3;
    let tidx = [
        TidIndexEntryC {
            tid_min: 1,
            tid_max: tid + 10,
            blk_bloom: tid_block_bit(tid),
        },
        TidIndexEntryC {
            tid_min: 1,
            tid_max: tid + 10,
            blk_bloom: 0,
        },
    ];
    assert_eq!(point_granule(&tidx, tid), 0);
    assert_eq!(point_granule(&tidx[1..], tid), POINT_NO_GRANULE);
    let tidx_multi = [tidx[0], tidx[0]];
    assert_eq!(point_granule(&tidx_multi, tid), POINT_MULTIPLE_GRANULES);

    // Hash hit validation & dedup
    let hits = [
        TidHashHitC {
            row_idx: 10,
            granule_id: 0,
        },
        TidHashHitC {
            row_idx: 12,
            granule_id: 0,
        },
        TidHashHitC {
            row_idx: 105,
            granule_id: 1,
        },
    ];
    let mut hgids = [0u32; 3];
    let hn = validate_dedup_hash_hits(&hits, &[0, 100], &[50, 20], &mut hgids).unwrap();
    assert_eq!(&hgids[..hn], &[0, 1]);
    assert!(
        validate_dedup_hash_hits(
            &[TidHashHitC {
                row_idx: 99,
                granule_id: 0
            }],
            &[0],
            &[50],
            &mut hgids
        )
        .is_err()
    );

    assert_eq!(pack_order_key(2, 3, 5), (2u64 << 48) | (3u64 << 32) | 5);
}

#[test]
fn f2_check_part_key_and_heap_tid_tracker() {
    let k0 = encode_int_key_bound(&[Some(10)], &[0], Some(100));
    let k1 = encode_int_key_bound(&[Some(20)], &[0], Some(101));
    let mut chk = PartKeyChecker::new(k0, k1, k0, [0u8; 40]);
    let vals = [10i64, 20];
    let nulls = [false, false];
    let tids = [100u64, 101];
    assert!(
        chk.check_granule(1, &[0], false, &[&vals], &[&nulls], &tids)
            .is_ok()
    );
    assert!(chk.bounds_exact());

    // Descending prefix fails
    let mut chk2 = PartKeyChecker::new(k0, k1, k0, [0u8; 40]);
    let bad_vals = [20i64, 10];
    assert_eq!(
        chk2.check_granule(1, &[0], false, &[&bad_vals], &[&nulls], &tids),
        Err(PartKeyErr::NotAscending { row: 1 })
    );

    // Out of bounds fails
    let mut chk3 = PartKeyChecker::new(k0, k1, k0, [0u8; 40]);
    let oob_vals = [30i64];
    assert_eq!(
        chk3.check_granule(1, &[0], false, &[&oob_vals], &[&[false]], &[102]),
        Err(PartKeyErr::OutOfRange { row: 0 })
    );

    // HeapTidTracker with cut & recheck flush
    let mut ht = HeapTidTracker::new(4, 2);
    let batch: Vec<u64> = (0..6).map(|b| (b << 16) | 1).collect();
    ht.mark_live_batch(&batch, &[0b11_1111]);
    ht.finish_index_pass();
    assert!(ht.cut() < u32::MAX);
    assert_eq!(ht.check_heap_tid(1), HeapTidAction::Present);
    assert_eq!(ht.check_heap_tid(2), HeapTidAction::Missing);
    let hi1 = (10u64 << 16) | 2;
    let hi2 = (9u64 << 16) | 1;
    assert_eq!(ht.check_heap_tid(hi1), HeapTidAction::Queued);
    assert_eq!(ht.check_heap_tid(hi2), HeapTidAction::FlushRecheck);
    assert_eq!(ht.sort_recheck(), &[hi2, hi1]);
    ht.clear_recheck();
    assert!(ht.sort_recheck().is_empty());
}

#[test]
fn probe_write_sort_group_spans_and_granule_runs() {
    let mut hits = [
        ProbeDeadHitC {
            part_slot: 2,
            pad: [0; 6],
            rec: PendDelRecC {
                tid: 30,
                xmax: 1,
                cmax: 0,
            },
        },
        ProbeDeadHitC {
            part_slot: 1,
            pad: [0; 6],
            rec: PendDelRecC {
                tid: 20,
                xmax: 2,
                cmax: 0,
            },
        },
        ProbeDeadHitC {
            part_slot: 1,
            pad: [0; 6],
            rec: PendDelRecC {
                tid: 10,
                xmax: 3,
                cmax: 0,
            },
        },
    ];
    let mut recs = [PendDelRecC::default(); 3];
    let runs = sort_and_group_probe_hits(&mut hits, &mut recs);
    assert_eq!(
        runs,
        vec![
            ProbeSlotRunC {
                part_slot: 1,
                pad: 0,
                start: 0,
                count: 2
            },
            ProbeSlotRunC {
                part_slot: 2,
                pad: 0,
                start: 2,
                count: 1
            },
        ]
    );
    assert_eq!(recs[0].tid, 10);
    assert_eq!(recs[1].tid, 20);

    let entries = [
        ProbeEntryC {
            tid: (5u64 << 16) | 1,
            part_slot: 0,
            pad: [0; 6],
        },
        ProbeEntryC {
            tid: (5u64 << 16) | 1,
            part_slot: 1,
            pad: [0; 6],
        },
        ProbeEntryC {
            tid: (5u64 << 16) | 2,
            part_slot: 0,
            pad: [0; 6],
        },
        ProbeEntryC {
            tid: (8u64 << 16) | 1,
            part_slot: 0,
            pad: [0; 6],
        },
    ];
    assert_eq!(probe_stream_next_span(&entries, 0), Some((5, 0, 3)));
    assert_eq!(probe_stream_next_span(&entries, 3), Some((8, 3, 1)));
    assert_eq!(probe_stream_next_span(&entries, 4), None);
    assert_eq!(probe_same_tid_end(&entries, 0, 3), 2);

    let packed = probe_pack_entry(0x1234_5678, 42);
    assert_eq!(probe_unpack_entry(packed), (0x1234_5678, 42));
    assert_eq!(probe_unsort_key_i64(probe_sort_key_i64(packed)), packed);

    let (gruns, skipped) = plan_granule_scan_runs(&[false, false, false, true, false], 2);
    assert_eq!(skipped, 1);
    assert_eq!(
        gruns,
        vec![
            GranuleScanRunC { g0: 0, count: 2 },
            GranuleScanRunC { g0: 2, count: 1 },
            GranuleScanRunC { g0: 4, count: 1 },
        ]
    );
    assert!(cic_should_defer_slabs(70, 100));
    assert!(!cic_should_defer_slabs(80, 100));
    assert!(should_probe_part(true, false, 1, 1, 1, 4));
    assert!(!should_probe_part(true, false, 0, 1, 1, 4));
}

#[test]
fn rel_view_schema_skip_scatter_and_census() {
    assert_eq!(def_kind(1), 1);
    assert_eq!(def_kind(2), 3);
    assert_eq!(def_kind(4), 2);
    assert_eq!(def_hint(1, 7, 0, 0, false, false), 1);
    assert_eq!(def_hint(1, 1, 0, 0, true, true), 9);
    assert_eq!(def_hint(4, 13, 0, 0, false, false), 3);
    assert_eq!(
        def_top_key(-1, 0, 0, Some(b"doc"), b"doc.foo[]"),
        Some((4, 3))
    );
    assert_eq!(def_top_key(-1, 0, 0, Some(b"doc"), b"doc.a.b"), None);
    assert!(def_map_key(0, b"m#key"));
    assert!(!def_map_key(-1, b"m#key"));

    let metas = [
        TimeLeafMetaC {
            parent: -1,
            flags: 0,
            store: 1,
            lanes: 0,
            lane: 0,
            kind: 1,
            col_type: 10,
            path_empty: true,
            pad: [0; 2],
        },
        TimeLeafMetaC {
            parent: -1,
            flags: 0,
            store: 1,
            lanes: 0,
            lane: 0,
            kind: 1,
            col_type: 11,
            path_empty: true,
            pad: [0; 2],
        },
    ];
    let (tc, tu) = select_time_leaves(&[1], &metas);
    assert_eq!(tc, [2, 1]);
    assert_eq!(tu, [1, 86_400_000_000]);

    let decl = parse_skip_decl(
        "\"col a\":bloom, b:trigram",
        &[Some("col a"), Some("b")],
        &[true, true],
    )
    .unwrap()
    .unwrap();
    assert_eq!(decl, vec![1, 2]);
    assert_eq!(cell_tag(true, true, 0), 8);
    assert_eq!(cell_tag(true, false, 7), 7);

    let ovf = find_overflow_groups(
        &[2, 1],
        &[-1, 0],
        &[false, true],
        &[false, false],
        &[9000, 0],
    );
    assert_eq!(ovf, vec![(0, 4)]);

    let mut kp = [false; 4];
    expand_keyp_mask(2, &[0b0101], 4, &mut kp);
    assert_eq!(kp, [true, false, true, false]);

    let mut dst = [0i64; 5];
    scatter_copy(&[1, 4], &[11, 44], &mut dst);
    assert_eq!(dst, [0, 11, 0, 0, 44]);
    assert_eq!(collect_exc_rows(&[false, true, true], &[1, 1, 7]), vec![1]);

    let ranges = plan_granule_hdr_ranges(&[0, 64], &[64, 64], true, 100, 200, 48).unwrap();
    assert_eq!(ranges[1].off, 164);
    assert_eq!(ranges[1].dst_off, 48);

    // 1 granule, 2 chunks (_tid + 1 col), hdrlen = 16 + 32 = 48
    let mut gbuf = vec![0u8; 48];
    gbuf[0..4].copy_from_slice(&0x4752_4E32u32.to_le_bytes());
    gbuf[6..8].copy_from_slice(&2u16.to_le_bytes());
    // chunk 1 at offset 32: len=123, enc=4 (const)
    gbuf[36..40].copy_from_slice(&123u32.to_le_bytes());
    gbuf[40..42].copy_from_slice(&4u16.to_le_bytes());
    let mut census = [LeafCensusC::default(); 1];
    census_granule_hdrs(&gbuf, 1, 2, 48, &mut census).unwrap();
    assert_eq!(census[0].nconst, 1);
    assert_eq!(census[0].bytes, 123);
}

#[test]
fn lookup_dict_prefetch_btree_score_and_read_helpers() {
    let mut db = LookupDictBuilder::new(64);
    let c0 = db.intern(b"beta").unwrap();
    let c1 = db.intern(b"alpha").unwrap();
    assert_eq!(db.intern(b"beta"), Some(c0));
    assert_eq!((c0, c1), (0, 1));
    let (wire, rank) = db.finish_wire();
    assert_eq!(rank, vec![1, 0]);
    assert!(!wire.is_empty());

    let mut bnull = [false; 3];
    let mut bval = [0i64; 3];
    extract_bypass_column(
        Some(&[false, true, true]),
        Some(&[0, 0, 7]),
        3,
        &mut bnull,
        &mut bval,
    );
    assert_eq!(bnull, [false, true, false]);
    assert_eq!(bval, [1, 0, 1]);

    assert!(raw_cube_within_limit(32_000, 40_000, 20_000));
    assert!(!raw_cube_within_limit(100_000, 40_000, 20_000));

    let fks = collect_granule_prefetch_fks(
        &[10, 10, 20, 30, 30],
        Some(&[false, false, true, false, false]),
        false,
        None,
        None,
        Some(&[true, true, true, true, false]),
    );
    assert_eq!(fks, vec![10, 30]);

    assert_eq!(btree_last_distinct_key(&[0, -1, 1, 0, -1]), 2);
    let sc = score_lookup_btree(3, 3, true, false, 1, 3);
    assert!(sc.ok);
    assert_eq!(sc.score, 1000 + 200 + 20 + 5 - 3);
    assert!(!score_lookup_btree(1, 3, false, false, 0, 1).ok);

    let mask = lookup_hdr_attrs_mask(1, 2, 0, 1, 3, 0);
    assert_eq!(mask, 0b111);
    assert!(lookup_ref_outputs_match(
        2,
        [Some(b"x"), None],
        [Some(b"x"), None]
    ));
    assert!(!lookup_ref_outputs_match(
        2,
        [Some(b"x"), None],
        [Some(b"x"), Some(b"y")]
    ));
}
