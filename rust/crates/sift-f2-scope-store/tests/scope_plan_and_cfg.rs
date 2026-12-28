//! Unit tests for fused build planning, refresh policies, decode/overlay helpers,
//! hook execution utilities, scope cfg parsing, and journal validation planners.

use sift_f2_cube::SiftMeasMask;
use sift_f2_scope_store::cfg_plan::{
    CfgColMeta, SIFT_CHUNK_ALL_NULL, SIFT_CHUNK_ALL_VALID, SIFT_CHUNK_HAS_OVERFLOW,
    SIFT_COLD_CODED, SIFT_COLD_LOSSY, SIFT_COLK_SCALAR, SIFT_COLS_INT, SIFT_COLS_STR,
    SIFT_COLT_BOOL, SIFT_COLT_DATE, SIFT_COLT_FLOAT4, SIFT_COLT_FLOAT8, SIFT_COLT_INT4,
    SIFT_COLT_INT8, SIFT_COLT_NUMERIC, SIFT_COLT_TEXT, SIFT_COLT_TIMESTAMP, SIFT_COLTAG_WIDE_BLOB,
    SIFT_RING_KIND_DATE, SIFT_RING_KIND_ORDINAL, SIFT_RING_KIND_TIMESTAMP, SelectAutoCfgColsArgs,
    apply_null_filter_rows, classify_ring_kind, eval_null_filter_chunk_fast, eval_null_match,
    is_measure_leaf, is_member_ok, is_path_leaf, is_plain_leaf, parse_measure_token,
    select_auto_cfg_cols, validate_measures_option,
};
use sift_f2_scope_store::delta_plan::SpanBounds;
use sift_f2_scope_store::dims_slot_ent_exec::{
    DecodeSelInput, SIFT_F2S_NEED_MEAS, SIFT_F2S_NEED_MEMBER, ent_owns_count_mem,
    invert_nulls_to_excluded, plan_decode_sel,
};
use sift_f2_scope_store::fuse_plan::{
    FuseCanUsePhase3ShardsArgs, FuseSpecHoldCheck, compute_flush_order, fuse_builder_budget,
    fuse_can_use_phase3_shards, fuse_header_layout, fuse_part_align, fuse_spec_holds,
    plan_dim_pack_layout, verify_fuse_parts_covered,
};
use sift_f2_scope_store::hooks_exec2::{
    ScopeRefId, SelectDeltaPatchRowsArgs, build_group_estart, cow_dir_any_moved,
    cow_dir_patch_headers, filter_live_replaced_rows, merge_unique_i64, pair_cache_entry_bytes,
    pair_pages_bsearch_span, replacement_row_limit, scope_refs_cas_match,
    scope_refs_superseded_pairs, select_delta_patch_rows,
};
use sift_f2_scope_store::over_exec::{
    SlabBoundsMeetsSpanArgs, filter_added_granule_members, slab_bounds_meets_span, slab_row_in_span,
};
use sift_f2_scope_store::refresh_exec::{
    RefreshDeltaJournalOkArgs, RefreshObjMode, RefreshSchemaCompatibleArgs, SIFT_SCOPE_FRESH,
    SIFT_SCOPE_REFRESH_DEFERRED, SIFT_SCOPE_REFRESH_FRONTIER, SIFT_SCOPE_REFRESH_MORE,
    SIFT_SCOPE_REFRESH_READY, SIFT_SCOPE_REFRESH_REBUILD, classify_storage_refresh_result,
    compute_rebuild_steps, plan_refresh_object, refresh_can_defer_rebuild,
    refresh_delta_journal_ok, refresh_overlay_skippable, refresh_preserve_flags,
    refresh_schema_compatible, stamps_differ,
};
use sift_f2_scope_store::scope_journal::{
    PendingJournalState, is_managed_journal_comment, journal_worker_range_start,
    order_and_group_journals_by_heap, plan_journal_fill,
};

#[test]
fn fuse_layout_budget_flush_order_and_coverage() {
    let (offs, lens_off, total) =
        fuse_header_layout(64, 128, 2, 4, &[100, 200], 1 << 20).expect("fits");
    assert_eq!(offs, vec![320, 424]);
    assert_eq!(lens_off, 624);
    assert_eq!(total, 624 + 2 * 4 * 8);

    let (dim_total, dim_offs) =
        plan_dim_pack_layout(total, &[0, 3], &[0, 17], 1 << 20).expect("dim fits");
    assert_eq!(dim_offs[0], (0, 0));
    assert_eq!(dim_offs[1], (total, total + 16));
    assert_eq!(dim_total, total + 16 + 24);
    assert!(plan_dim_pack_layout(total, &[10], &[100], total + 16).is_none());

    assert_eq!(
        fuse_builder_budget(1 << 30, 4096, 4, 2, 8192),
        ((1u64 << 30) - ((1u64 << 30) / 4 + 4096)) / 8
    );
    assert_eq!(fuse_builder_budget(1024, 2048, 2, 2, 8192), 8192 * 16);

    assert_eq!(compute_flush_order(&[50, 10, 10, 30]), vec![1, 2, 3, 0]);
    assert!(fuse_part_align(6, 6, true, 16));
    assert!(fuse_part_align(1, 6, false, 8));
    assert!(!fuse_part_align(1, 6, false, 9));
    assert!(!fuse_part_align(1, 6, true, 4));

    assert!(verify_fuse_parts_covered(
        &[10, 20, 30],
        &[4, 8, 2],
        &[(20, 8), (10, 4), (30, 2)]
    ));
    assert!(!verify_fuse_parts_covered(
        &[10, 20],
        &[4, 8],
        &[(10, 4), (10, 4)]
    ));
    assert!(!verify_fuse_parts_covered(
        &[10, 20],
        &[4, 8],
        &[(10, 4), (20, 7)]
    ));
    assert!(!verify_fuse_parts_covered(&[10], &[4], &[(0, 4)]));

    let chk = FuseSpecHoldCheck {
        excl: 2,
        fs_excl: 2,
        spec_flags: 0x10,
        fs_flags: 0x10,
        spec_ntopk_rings: 1,
        fs_ntopk_rings: 1,
        spec_ndsets: 1,
        fs_ndsets: 1,
        spec_dset_filter_meas: -1,
        fs_dset_filter_meas: -1,
        spec_extra_leaf: [-1, 3, -1],
        fs_extra_leaf: [-1, 3, -1],
        parts_rows: 1000,
        fs_nrows: 1000,
        dims_hold: true,
    };
    assert!(fuse_spec_holds(&chk));
    let mut bad = chk;
    bad.parts_rows = 999;
    assert!(!fuse_spec_holds(&bad));

    assert!(fuse_can_use_phase3_shards(FuseCanUsePhase3ShardsArgs {
        has_sfs: true,
        has_dsa: true,
        phase3_ready: true,
        merge_active: true,
        merge_parts_valid: true,
        merge_nparts: 2,
        nparts: 2,
        nsrc: 3,
        plan_nsrc: 3,
        parts_bytes: &[1, 2, 3],
        merge_parts_bytes: &[1, 2, 3]
    }));
    assert!(!fuse_can_use_phase3_shards(FuseCanUsePhase3ShardsArgs {
        has_sfs: true,
        has_dsa: true,
        phase3_ready: true,
        merge_active: true,
        merge_parts_valid: true,
        merge_nparts: 2,
        nparts: 2,
        nsrc: 3,
        plan_nsrc: 3,
        parts_bytes: &[1, 2, 3],
        merge_parts_bytes: &[1, 2, 4]
    }));
}

#[test]
fn refresh_policies_and_classification() {
    assert_eq!(
        plan_refresh_object(true, 5, false, true),
        (RefreshObjMode::Combined, true)
    );
    assert_eq!(
        plan_refresh_object(true, 0, true, true),
        (RefreshObjMode::Parts, false)
    );
    assert_eq!(
        plan_refresh_object(false, 2, false, true),
        (RefreshObjMode::Dirty, false)
    );
    assert_eq!(refresh_preserve_flags(u32::MAX) & (1 << 5), 0);
    assert_ne!(refresh_preserve_flags(1 << 24), 0);

    assert!(refresh_delta_journal_ok(RefreshDeltaJournalOkArgs {
        has_build: true,
        opt_stream_v2: true,
        ranged: false,
        partial: false,
        nchanged: 0,
        nretired: 0,
        excl_len: 0,
        nkeys: 10
    }));
    assert!(!refresh_delta_journal_ok(RefreshDeltaJournalOkArgs {
        has_build: true,
        opt_stream_v2: true,
        ranged: false,
        partial: false,
        nchanged: 1,
        nretired: 0,
        excl_len: 0,
        nkeys: 10
    }));
    assert!(refresh_can_defer_rebuild(false, false, true, false));
    assert!(!refresh_can_defer_rebuild(true, false, true, true));

    assert!(refresh_schema_compatible(RefreshSchemaCompatibleArgs {
        schema_hash_eq: true,
        base_bins_ok: true,
        maps_ok: true,
        lists_ok: true,
        stored_measures: 4,
        cfg_nmeas: 4,
        map_cuts_ok: true,
        lists_buckets_ok: true,
        old_has_dsets: true,
        cfg_ndsets: 2,
        old_dset_filter: 1,
        cfg_dset_filter: 1
    }));
    assert!(!refresh_schema_compatible(RefreshSchemaCompatibleArgs {
        schema_hash_eq: true,
        base_bins_ok: true,
        maps_ok: true,
        lists_ok: true,
        stored_measures: 4,
        cfg_nmeas: 4,
        map_cuts_ok: true,
        lists_buckets_ok: true,
        old_has_dsets: true,
        cfg_ndsets: 1,
        old_dset_filter: 1,
        cfg_dset_filter: 1
    }));
    assert_eq!(compute_rebuild_steps(&[100, 150], 100), 3);
    assert_eq!(compute_rebuild_steps(&[], 100), 1);
    assert_eq!(compute_rebuild_steps(&[500], 0), 1);

    let a = [[1u8; 16], [2u8; 16]];
    let mut b = a;
    assert!(!stamps_differ(&a, &b, 2));
    b[1][0] = 9;
    assert!(stamps_differ(&a, &b, 2));
    assert!(!stamps_differ(&a, &b, 1));

    assert!(refresh_overlay_skippable(
        false,
        false,
        false,
        0,
        0,
        false,
        SIFT_SCOPE_FRESH
    ));
    assert!(!refresh_overlay_skippable(
        false,
        false,
        false,
        1,
        0,
        false,
        SIFT_SCOPE_FRESH
    ));
    assert!(!refresh_overlay_skippable(
        false,
        false,
        false,
        2,
        1,
        false,
        SIFT_SCOPE_FRESH
    ));

    assert_eq!(
        classify_storage_refresh_result(true, true, true, false, false),
        SIFT_SCOPE_REFRESH_DEFERRED
    );
    assert_eq!(
        classify_storage_refresh_result(false, false, true, false, false),
        SIFT_SCOPE_REFRESH_REBUILD
    );
    assert_eq!(
        classify_storage_refresh_result(false, true, false, false, false),
        SIFT_SCOPE_REFRESH_DEFERRED
    );
    assert_eq!(
        classify_storage_refresh_result(false, true, true, true, true),
        SIFT_SCOPE_REFRESH_MORE
    );
    assert_eq!(
        classify_storage_refresh_result(false, true, true, false, true),
        SIFT_SCOPE_REFRESH_FRONTIER
    );
    assert_eq!(
        classify_storage_refresh_result(false, true, true, false, false),
        SIFT_SCOPE_REFRESH_READY
    );
}

#[test]
fn cfg_plan_and_scope_journal_planners() {
    let int_col = CfgColMeta {
        parent: -1,
        flags: 0,
        lanes: 1,
        lane: 0,
        kind: SIFT_COLK_SCALAR,
        store: SIFT_COLS_INT,
        col_type: SIFT_COLT_INT8,
        has_path: false,
        kept: true,
        is_key_order: false,
    };
    assert!(is_plain_leaf(&int_col));
    assert!(is_measure_leaf(&int_col));
    assert_eq!(classify_ring_kind(&int_col), SIFT_RING_KIND_ORDINAL);
    assert!(is_member_ok(true, &int_col));

    let ts_col = CfgColMeta {
        col_type: SIFT_COLT_TIMESTAMP,
        ..int_col
    };
    assert_eq!(classify_ring_kind(&ts_col), SIFT_RING_KIND_TIMESTAMP);
    let date_col = CfgColMeta {
        col_type: SIFT_COLT_DATE,
        ..int_col
    };
    assert_eq!(classify_ring_kind(&date_col), SIFT_RING_KIND_DATE);
    let str_mem = CfgColMeta {
        store: SIFT_COLS_STR,
        col_type: SIFT_COLT_TEXT,
        ..int_col
    };
    assert!(!is_member_ok(true, &str_mem));
    assert!(is_member_ok(false, &str_mem));
    let coded_mem = CfgColMeta {
        flags: u32::from(SIFT_COLD_CODED),
        ..str_mem
    };
    assert!(!is_member_ok(false, &coded_mem));

    let f4_path = CfgColMeta {
        has_path: true,
        col_type: SIFT_COLT_FLOAT4,
        ..int_col
    };
    let f8_path = CfgColMeta {
        has_path: true,
        col_type: SIFT_COLT_FLOAT8,
        ..int_col
    };
    let bool_col = CfgColMeta {
        col_type: SIFT_COLT_BOOL,
        ..int_col
    };
    let lossy_path = CfgColMeta {
        flags: u32::from(SIFT_COLD_LOSSY),
        ..f8_path
    };
    assert!(is_path_leaf(&f4_path));
    assert!(!is_path_leaf(&lossy_path));

    let sel = select_auto_cfg_cols(SelectAutoCfgColsArgs {
        cols: &[int_col, f4_path, f8_path, bool_col, int_col],
        member_leaf: 0,
        time_leaf: -1,
        auto_dims: true,
        auto_meas: true,
        cur_nmeas: 0,
        cur_ndims: 0,
        meas_cap: 10,
        dims_cap: 8,
    });
    // Plain measures first (4), then non-f4 path (2), then f4 path (1).
    assert_eq!(sel.meas_leaves, vec![4, 2, 1]);
    assert_eq!(sel.bool_dim_leaves, vec![3]);

    let raw = b" amount : [10, 50] , score ";
    let t1 = parse_measure_token(raw, 0).expect("tok1");
    assert_eq!(&raw[t1.name_start..t1.name_start + t1.name_len], b"amount");
    assert!(t1.has_bins);
    assert_eq!(t1.cut, [10.0, 50.0]);
    let t2 = parse_measure_token(raw, t1.next_pos).expect("tok2");
    assert_eq!(&raw[t2.name_start..t2.name_start + t2.name_len], b"score");
    assert!(!t2.has_bins);
    assert!(validate_measures_option(Some(b"auto"), 2));
    assert!(validate_measures_option(Some(b"a,b:[1,2]"), 2));
    assert!(!validate_measures_option(Some(b"a,b,c"), 2));
    assert!(!validate_measures_option(Some(b"a,"), 2));

    assert_eq!(
        eval_null_filter_chunk_fast(SIFT_CHUNK_ALL_NULL, true),
        Some(true)
    );
    assert_eq!(
        eval_null_filter_chunk_fast(SIFT_CHUNK_ALL_VALID, true),
        Some(false)
    );
    assert_eq!(
        eval_null_filter_chunk_fast(SIFT_CHUNK_ALL_NULL | SIFT_CHUNK_HAS_OVERFLOW, true),
        None
    );
    assert_eq!(
        eval_null_match(SIFT_COLT_INT4, false, true, true, 0),
        Ok(true)
    );
    assert_eq!(
        eval_null_match(SIFT_COLT_TEXT, true, false, false, SIFT_COLTAG_WIDE_BLOB),
        Ok(true)
    );
    assert_eq!(
        eval_null_match(SIFT_COLT_NUMERIC, false, false, false, 2),
        Ok(true)
    );
    assert!(eval_null_match(SIFT_COLT_INT4, false, true, true, 2).is_err());

    let mut ex_out = [0u8; 3];
    let any = apply_null_filter_rows(
        SIFT_COLT_INT4,
        false,
        true,
        Some(&[1, 0, 0]),
        &[false, false, true],
        None,
        &mut ex_out,
    )
    .unwrap();
    assert!(any);
    assert_eq!(ex_out, [1, 0, 1]);

    // Pending journal state machine & fill planner
    assert!(is_managed_journal_comment(Some(
        "Journal of the pairs of \"t\" (a, b)"
    )));
    assert!(!is_managed_journal_comment(Some("Custom comment")));
    let mut pj = PendingJournalState::new();
    pj.add(101, 2);
    pj.add(102, 3);
    assert!(pj.contains(101));
    pj.on_subxact(true, 3, 2);
    assert!(!pj.contains(102));
    pj.on_subxact(false, 2, 1);
    assert!(pj.contains(101));
    assert_eq!(pj.active_oids(), vec![101]);

    let (joids, heaps, starts) =
        order_and_group_journals_by_heap(&[(10, 500), (11, 200), (12, 500)]);
    assert_eq!(joids, vec![11, 10, 12]);
    assert_eq!(heaps, vec![200, 500]);
    assert_eq!(starts, vec![0, 1, 3]);

    let jplan = plan_journal_fill(&[[5, 2], [2, 8]], 100, true, 6, 4, 65536);
    assert_eq!(jplan.attrs, vec![2, 5, 8]);
    assert_eq!(jplan.lanes, vec![[3, 2], [2, 4]]);
    assert_eq!(jplan.workers, 4);
    assert_eq!(jplan.work_kb, 65536 / 3);
    assert_eq!(journal_worker_range_start(100, 4, 2), 50);
    assert_eq!(journal_worker_range_start(100, 4, 4), 100);
}
