use sift_f2_wire::cost_est::{
    AmCostParams, CostPartCache, CostPartStats, NativeOrderCol, compute_am_cost, const_in_runs,
    estimate_parts_surv, is_integer_leaf, native_order_cols_match, point_cost_finish,
    point_cost_plan, scattered_in_mark_bound,
};
use sift_f2_wire::key_journal::dirty::{
    CaptureHashMode, DirtyCollector, FL_PREDICATE_CHANGED, MULTI_SPEC, MapSpecMemo, MapSpecSet,
    capture_map_mode, classify_map_edit, make_kind, make_spec, spec_key_mask,
};
use sift_f2_wire::key_journal::identity::{
    JournalIdStatus, named_att_conflicts, peek_jrnl_bound_att, peek_meta_jrnl_blk,
    resolve_sole_unique, select_named_att,
};
use sift_f2_wire::key_journal::{
    DOM_ENTITY, DOM_MAPPING, DOM_UNKEYED, Edit, FL_AFTER, FL_BEFORE, FL_COMPLETE, MAP, MAP_COV,
};
use sift_f2_wire::page::{
    BLCKSZ, PgPageHeader, SIFT_PAGE_CRC_FROM, SIFT_PAGE_CRC_OFF, SIFT_PAGE_DATA_OFFSET,
    SIFT_PAGE_SPECIAL_OFFSET, SiftPageOpaque, SiftPageType, crc32c,
};
use sift_f2_wire::tail_pass::collect::{
    RehomeListAction, TAIL_MOVE_BLOCKS, admit_holder_step, dv_extents_hi, holder_hi,
    movable_part_meta_hi, rehome_list_action, summarize_extents,
};
use sift_f2_wire::tail_plan::Extent;

#[test]
fn dirty_collector_entity_and_mapping_exactness() {
    let spec64 = make_spec(2, 3, 4);
    let mut col = DirtyCollector::new(77, spec64);
    // Entity edit with matching v2 spec
    col.push_edit(&Edit {
        xid: 10,
        flags: FL_BEFORE | FL_AFTER | FL_COMPLETE,
        operation: 2,
        domain: DOM_ENTITY,
        spec: spec64,
        before_key: 100,
        after_key: 200,
    });
    // Duplicate entity key & identical before/after
    col.push_edit(&Edit {
        xid: 11,
        flags: FL_BEFORE | FL_AFTER | FL_COMPLETE,
        operation: 2,
        domain: DOM_ENTITY,
        spec: spec64,
        before_key: 100,
        after_key: 100,
    });
    // Matching mapping edit
    col.push_edit(&Edit {
        xid: 12,
        flags: FL_BEFORE | FL_AFTER | FL_COMPLETE,
        operation: 2,
        domain: DOM_MAPPING,
        spec: spec64,
        before_key: 555,
        after_key: 444,
    });
    // Unrelated mapping edit ignored
    col.push_edit(&Edit {
        xid: 13,
        flags: FL_BEFORE | FL_COMPLETE,
        operation: 2,
        domain: DOM_MAPPING,
        spec: make_spec(9, 10, 0),
        before_key: 999,
        after_key: 0,
    });

    let res = col.finish();
    assert!(!res.has_unkeyed_add);
    assert!(res.map_exact);
    assert!(!res.unchanged);
    assert_eq!(res.keys, vec![100, 200]);
    assert_eq!(res.maps, vec![444, 555]);
}

#[test]
fn dirty_collector_multi_xid_coverage_and_unkeyed() {
    let spec64 = make_spec(2, 3, 0);
    let mut col = DirtyCollector::new(42, spec64);
    col.push_edit(&Edit {
        xid: 50,
        flags: FL_BEFORE | FL_COMPLETE,
        operation: 2,
        domain: DOM_ENTITY,
        spec: u64::from(MULTI_SPEC),
        before_key: 7,
        after_key: 0,
    });
    col.push_edit(&Edit {
        xid: 50,
        flags: FL_COMPLETE,
        operation: 2,
        domain: DOM_MAPPING,
        spec: 42,
        before_key: 0,
        after_key: 0,
    });
    let res = col.finish();
    assert!(res.map_exact);
    assert_eq!(res.keys, vec![7]);

    // Missing coverage xid invalidates map_exact
    let mut col2 = DirtyCollector::new(42, spec64);
    col2.push_edit(&Edit {
        xid: 60,
        flags: FL_BEFORE | FL_COMPLETE,
        operation: 2,
        domain: DOM_ENTITY,
        spec: u64::from(MULTI_SPEC),
        before_key: 9,
        after_key: 0,
    });
    let res2 = col2.finish();
    assert!(!res2.map_exact);

    // Unkeyed add invalidates map_exact and marks unchanged=false
    let mut col3 = DirtyCollector::new(42, spec64);
    col3.push_edit(&Edit {
        xid: 70,
        flags: FL_AFTER,
        operation: 1,
        domain: DOM_UNKEYED,
        spec: 0,
        before_key: 0,
        after_key: 1,
    });
    let res3 = col3.finish();
    assert!(res3.has_unkeyed_add);
    assert!(!res3.map_exact);
    assert!(!res3.unchanged);
}

#[test]
fn map_spec_set_memo_and_capture_classification() {
    let mut set = MapSpecSet::default();
    set.add(0, 2, 0, 1); // invalid lk_attr ignored
    set.add(1, 2, 3, 100);
    set.add(1, 2, 3, 100); // deduped
    assert_eq!(set.n, 1);
    assert!(!set.overflow);
    for i in 0..7 {
        set.add(1, (i + 3) as i16, 0, (200 + i) as u32);
    }
    assert_eq!(set.n, 8);
    assert!(!set.overflow);
    set.add(1, 99, 0, 300);
    assert!(set.overflow);

    let mut memo = MapSpecMemo::new();
    assert!(memo.get(10, 20, 1).is_none());
    memo.put(10, 20, 1, set);
    assert_eq!(memo.get(10, 20, 1), Some(set));
    assert!(memo.get(10, 20, 2).is_none());

    let mask = spec_key_mask(&set.specs[0]);
    assert_eq!(
        capture_map_mode(true, true, 0, mask),
        CaptureHashMode::SkipBoth
    );
    assert_eq!(
        capture_map_mode(true, true, 1u64 << 10, mask),
        CaptureHashMode::ReuseOld
    );
    assert_eq!(
        capture_map_mode(true, true, mask, mask),
        CaptureHashMode::HashBoth
    );

    let (kind, fl) = classify_map_edit(false, false, true, 1u64 << 10, mask, 100);
    assert_eq!(kind, make_kind(MAP_COV, 100));
    assert_eq!(fl, FL_COMPLETE | FL_PREDICATE_CHANGED);

    let (kind2, fl2) = classify_map_edit(true, true, true, mask, mask, 100);
    assert_eq!(kind2, make_kind(MAP, 100));
    assert_eq!(fl2, FL_COMPLETE | FL_BEFORE | FL_AFTER);
}

#[test]
fn cost_est_in_runs_am_cost_point_and_cache() {
    let mut local = [4, 1, 3, 2];
    assert_eq!(const_in_runs(&mut local, 1, 100_000, 1.0, 100.0), 1.0);
    let mut scattered = [10, 50_000, 90_000];
    assert_eq!(const_in_runs(&mut scattered, 1, 100_000, 1.0, 100.0), 3.0);

    let bound = scattered_in_mark_bound(0.01, 3.0, 1.0, 100.0);
    assert!((0.01..=1.0).contains(&bound));

    let (ps, units) = estimate_parts_surv(100_000.0, 0.2, 10, 2, 1, true);
    assert!(ps >= 1.0 && units == 11.0);

    let out = compute_am_cost(&AmCostParams {
        seq_page_cost: 1.0,
        random_page_cost: 4.0,
        shared_buffers: 16384.0,
        cpu_operator_cost: 0.0025,
        cpu_index_tuple_cost: 0.005,
        block_size: 8192.0,
        rows: 100_000.0,
        total_bytes: 8_000_000.0,
        total_granules: 13.0,
        parts_surv: ps,
        total_units: units,
        nparts: 10.0,
        f_time: 0.2,
        f_mark: 0.1,
        sel: 0.05,
        lead_sel: 0.1,
        filt_ops: 1.0,
        in_lists_cost: 0.0,
        loop_count: 1.0,
        io_reuse: 1.0,
        n_filt: 1,
        n_rest: 0,
        index_ncols: 4,
        index_only: true,
        has_pathkeys: true,
        pad: [0; 2],
    });
    assert!(out.total >= out.startup && out.bytes_read > 0.0);

    let plan = point_cost_plan(100_000.0, 0.001, 2, 0.25, 1000.0);
    let (st, tot) = point_cost_finish(&plan, 1.0, 4.0, 0.0025);
    assert!(tot >= st && plan.out_pages > 0.0);

    let mut cache = CostPartCache::new();
    let s = CostPartStats {
        nparts: 7,
        uncompacted: 2,
        tails: 1,
    };
    cache.put(1, 2, 3, 10, s);
    assert_eq!(cache.get(1, 2, 3, 10), Some(s));
    assert_eq!(cache.get(1, 2, 3, 11), None);

    assert!(is_integer_leaf(4, true, 0, 1, 0));
    assert!(!is_integer_leaf(8, true, 0, 1, 0));
    assert!(native_order_cols_match(&[NativeOrderCol {
        attno: 1,
        indkey: 1,
        indoption: 0x0001,
        flags: 0,
        cell_kind: 1,
        col_type: 4,
        lane: 0,
        col_kind: 1,
        sort_flags: 1,
        path_empty: true,
        pad: [0; 3],
    }]));
}

#[test]
fn tail_collect_spans_admission_and_rehome_actions() {
    assert_eq!(holder_hi(100, 150, 105, 2), 150);
    assert_eq!(holder_hi(100, 150, 20, 4), 24);

    let exts = [
        Extent {
            start: 10,
            nblocks: 5,
        },
        Extent {
            start: 102,
            nblocks: 2,
        },
    ];
    let span = summarize_extents(1, 100, 150, &exts, &[false, true]);
    assert_eq!(span.lo, 10);
    assert_eq!(span.hi, 150);
    assert_eq!(span.blocks, 5);

    assert_eq!(movable_part_meta_hi(100, 150, 20, &[30, 105]), 150);
    assert_eq!(
        dv_extents_hi(
            100,
            150,
            &[Extent {
                start: 40,
                nblocks: 3
            }]
        ),
        43
    );

    let a1 = admit_holder_step(0, 32, 0, 2, 0);
    assert!(a1.admitted && !a1.incomplete && a1.next_blocks == 3);
    let a2 = admit_holder_step(0, 32, TAIL_MOVE_BLOCKS, 0, 0);
    assert!(!a2.admitted && a2.incomplete);

    assert_eq!(
        rehome_list_action(50, u32::MAX, 40, 100, false),
        RehomeListAction::Skip
    );
    assert_eq!(
        rehome_list_action(120, u32::MAX, 40, 100, false),
        RehomeListAction::Relist
    );
    assert_eq!(
        rehome_list_action(120, u32::MAX, 40, 100, true),
        RehomeListAction::Skip
    );
    assert_eq!(
        rehome_list_action(50, 120, 40, 100, true),
        RehomeListAction::CommitManifestRelist
    );
    assert_eq!(
        rehome_list_action(50, u32::MAX, 120, 100, false),
        RehomeListAction::CommitManifest
    );
}
