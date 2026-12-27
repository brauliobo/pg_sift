use sift_f2_part::f2_check::{
    HeapTidAction, HeapTidTracker, PartKeyChecker, PartKeyErr, encode_int_key_bound,
};
use sift_f2_part::lookup::dict::LookupDictBuilder;
use sift_f2_part::lookup::dict::btree_last_distinct_key;
use sift_f2_part::lookup::dict::collect_granule_prefetch_fks;
use sift_f2_part::lookup::dict::extract_bypass_column;
use sift_f2_part::lookup::dict::lookup_hdr_attrs_mask;
use sift_f2_part::lookup::dict::lookup_ref_outputs_match;
use sift_f2_part::lookup::dict::raw_cube_within_limit;
use sift_f2_part::lookup::dict::score_lookup_btree;
use sift_f2_part::probe_write::{
    GranuleScanRunC, PendDelRecC, ProbeDeadHitC, ProbeEntryC, ProbeSlotRunC,
    cic_should_defer_slabs, plan_granule_scan_runs, probe_same_tid_end, probe_stream_next_span,
    should_probe_part, sort_and_group_probe_hits,
};
use sift_f2_part::rel_view::{
    LeafCensusC, TimeLeafMetaC, cell_tag, census_granule_hdrs, collect_exc_rows, def_hint,
    def_kind, def_map_key, def_top_key, expand_keyp_mask, parse_skip_decl, scatter_copy,
    select_time_leaves,
};
use sift_f2_part::tid_locate::{
    GranSlotC, POINT_MULTIPLE_GRANULES, POINT_NO_GRANULE, TidHashHitC, TidIndexEntryC, TidSlotC,
    build_tid_index_slots, fill_tid_slots_tree, pack_order_key, point_granule, query_gran_interval,
    tid_block_bit,
};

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
