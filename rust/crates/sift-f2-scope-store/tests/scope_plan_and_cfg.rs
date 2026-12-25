//! Unit tests for fused build planning, refresh policies, decode/overlay helpers,
//! hook execution utilities, scope cfg parsing, and journal validation planners.

use sift_f2_cube::SiftMeasMask;
use sift_f2_scope_store::cfg_plan::{
    CfgColMeta, SIFT_CHUNK_ALL_NULL, SIFT_CHUNK_ALL_VALID, SIFT_CHUNK_HAS_OVERFLOW,
    SIFT_COLD_CODED, SIFT_COLD_LOSSY, SIFT_COLK_SCALAR, SIFT_COLS_INT, SIFT_COLS_STR,
    SIFT_COLT_BOOL, SIFT_COLT_DATE, SIFT_COLT_FLOAT4, SIFT_COLT_FLOAT8, SIFT_COLT_INT4,
    SIFT_COLT_INT8, SIFT_COLT_NUMERIC, SIFT_COLT_TEXT, SIFT_COLT_TIMESTAMP, SIFT_COLTAG_WIDE_BLOB,
    SIFT_RING_KIND_DATE, SIFT_RING_KIND_ORDINAL, SIFT_RING_KIND_TIMESTAMP, apply_null_filter_rows,
    classify_ring_kind, eval_null_filter_chunk_fast, eval_null_match, is_measure_leaf,
    is_member_ok, is_path_leaf, is_plain_leaf, parse_measure_token, select_auto_cfg_cols,
    validate_measures_option,
};
use sift_f2_scope_store::delta_plan::SpanBounds;
use sift_f2_scope_store::dims_slot_ent_exec::{
    DecodeSelInput, SIFT_F2S_NEED_MEAS, SIFT_F2S_NEED_MEMBER, ent_owns_count_mem,
    invert_nulls_to_excluded, plan_decode_sel,
};
use sift_f2_scope_store::fuse_plan::{
    FuseSpecHoldCheck, compute_flush_order, fuse_builder_budget, fuse_can_use_phase3_shards,
    fuse_header_layout, fuse_part_align, fuse_spec_holds, plan_dim_pack_layout,
    verify_fuse_parts_covered,
};
use sift_f2_scope_store::hooks_exec2::{
    ScopeRefId, build_group_estart, compute_diff_bridged_rows, cow_dir_any_moved,
    cow_dir_patch_headers, filter_live_replaced_rows, finalize_diff_retired_and_absorbing,
    merge_unique_i64, pair_cache_entry_bytes, pair_pages_bsearch_span, replacement_row_limit,
    scope_refs_cas_match, scope_refs_superseded_pairs, select_delta_patch_rows,
};
use sift_f2_scope_store::over_exec::{
    collect_remote_prime_indices, filter_added_granule_members, slab_bounds_meets_span,
    slab_row_in_span,
};
use sift_f2_scope_store::refresh_exec::{
    RefreshObjMode, SIFT_SCOPE_FRESH, SIFT_SCOPE_REFRESH_DEFERRED, SIFT_SCOPE_REFRESH_FRONTIER,
    SIFT_SCOPE_REFRESH_MORE, SIFT_SCOPE_REFRESH_READY, SIFT_SCOPE_REFRESH_REBUILD,
    classify_storage_refresh_result, compute_rebuild_steps, plan_refresh_object,
    refresh_can_defer_rebuild, refresh_delta_journal_ok, refresh_overlay_skippable,
    refresh_preserve_flags, refresh_schema_compatible, stamps_differ,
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

    assert!(fuse_can_use_phase3_shards(
        true,
        true,
        true,
        true,
        true,
        2,
        2,
        3,
        3,
        &[1, 2, 3],
        &[1, 2, 3]
    ));
    assert!(!fuse_can_use_phase3_shards(
        true,
        true,
        true,
        true,
        true,
        2,
        2,
        3,
        3,
        &[1, 2, 3],
        &[1, 2, 4]
    ));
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

    assert!(refresh_delta_journal_ok(
        true, true, false, false, 0, 0, 0, 10
    ));
    assert!(!refresh_delta_journal_ok(
        true, true, false, false, 1, 0, 0, 10
    ));
    assert!(refresh_can_defer_rebuild(false, false, true, false));
    assert!(!refresh_can_defer_rebuild(true, false, true, true));

    assert!(refresh_schema_compatible(
        true, true, true, true, 4, 4, true, true, true, 2, 1, 1
    ));
    assert!(!refresh_schema_compatible(
        true, true, true, true, 4, 4, true, true, true, 1, 1, 1
    ));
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
fn ent_decode_sel_and_overlay_helpers() {
    let plan = plan_decode_sel(&DecodeSelInput {
        need: SIFT_F2S_NEED_MEMBER | SIFT_F2S_NEED_MEAS,
        dflags: 1 | 2 | 4,
        has_at: false,
        r_want_filter: true,
        excl_leaf: 3,
        em_needed: false,
        has_mem_gidx: true,
        g: 7,
        phys_first: 2,
        base: 100,
        mem_gidx: 105,
        has_pm: true,
        has_mem_codec: true,
        ndsets: 2,
        dset_filter_meas: 1,
        meas_mask: SiftMeasMask::new(1 << 1, 0),
        map_mask: SiftMeasMask::default(),
    });
    assert!(plan.want_filter);
    assert!(plan.reuse);
    assert!(plan.member_first);
    assert_eq!(plan.dset_p1, 2);
    assert_eq!(plan.project_need, SIFT_F2S_NEED_MEAS);

    let mut ex = [0u8; 4];
    invert_nulls_to_excluded(&[0, 1, 0, 1], &mut ex);
    assert_eq!(ex, [1, 0, 1, 0]);

    let members = [10i64, 20, 30];
    let offsets = [0u64, 2, 5, 6];
    let ords = [0u32, 2, 0, 1, 2, 1];
    let skeys = [100i64, 200, 300];
    assert_eq!(
        ent_owns_count_mem(&members, &offsets, &ords, &skeys, 20, &[100, 300], false),
        2
    );
    assert_eq!(
        ent_owns_count_mem(&members, &offsets, &ords, &skeys, 20, &[100, 300], true),
        1
    );
    assert_eq!(
        ent_owns_count_mem(&members, &offsets, &ords, &skeys, 10, &[200], false),
        0
    );

    let span = SpanBounds {
        lo: 100,
        hi: 200,
        all: false,
        hi_open: false,
    };
    assert!(slab_bounds_meets_span(
        span,
        2,
        1,
        [3, 0],
        1,
        [1, 2],
        [50, 0],
        [150, 0]
    ));
    assert!(!slab_bounds_meets_span(
        span,
        2,
        1,
        [3, 0],
        1,
        [1, 2],
        [200, 0],
        [250, 0]
    ));
    assert!(slab_row_in_span(span, true, false, 150, 1));
    assert!(!slab_row_in_span(span, true, true, 150, 1));

    let (ms, rs) = filter_added_granule_members::<()>(
        &[10, 20, 30, 40],
        &[0, 1, 0, 0],
        Some(&[0, 0, 1, 0]),
        Some(&[2, 5, 7, 9]),
        true,
        |m| Ok(m == 10 || m == 40),
    )
    .unwrap();
    assert_eq!(ms, vec![10, 40]);
    assert_eq!(rs, vec![2, 9]);

    let primed = collect_remote_prime_indices(
        &[false, true, false, false],
        &[false, false, true, false],
        &[true, true, true, true],
        &[false, false, false, true],
        &[true, true, true, true],
        true,
        false,
        2,
    );
    assert_eq!(primed, vec![3]);
}

#[test]
fn hooks_exec2_diff_patches_cas_and_cow_relocate() {
    let (ret, abs) = finalize_diff_retired_and_absorbing(
        &[10, 20, 30, 20, 0],
        &[true, false, false, false, false],
        &[30],
        &[5, 2, 5, 1],
    );
    assert_eq!(ret, vec![20]);
    assert_eq!(abs, vec![1, 2, 5]);
    assert_eq!(
        compute_diff_bridged_rows(&[1, 2, 3], &[100, 200, 300], &[1, 3], 50),
        350
    );

    assert_eq!(
        build_group_estart(&[2, 99, 3], &[false, true, false]),
        vec![0, 2, 2, 5]
    );
    let mut patched = [false; 4];
    let rows = select_delta_patch_rows(
        &[(0, 3), (2, 1), (2, 3)],
        5,
        false,
        &[],
        4,
        true,
        &[false, true, false, false],
        &mut patched,
    )
    .unwrap();
    assert_eq!(rows, vec![1, 3]);
    assert!(patched[1]);
    assert_eq!(
        select_delta_patch_rows(&[(1, 5)], 5, false, &[], 4, false, &[true; 4], &mut patched),
        Err(5)
    );

    let (enc, live) = filter_live_replaced_rows(3, &[1, 2, 4], &[2], Some(&[true, true, false]));
    assert_eq!(enc, vec![(3 << 16) | 1, (3 << 16) | 2, (3 << 16) | 4]);
    assert_eq!(live, vec![1]);
    assert_eq!(replacement_row_limit(100, 5000), 100);
    assert_eq!(replacement_row_limit(100, 100), 64);

    let r0 = ScopeRefId {
        scope_ord: 0,
        flags: 1,
        header_blk: 10,
        meta_gen: 100,
    };
    let r1 = ScopeRefId {
        scope_ord: 1,
        flags: 1,
        header_blk: 20,
        meta_gen: 200,
    };
    assert!(scope_refs_cas_match(&[r0, r1], &[r0]));
    assert!(!scope_refs_cas_match(
        &[r0],
        &[ScopeRefId {
            header_blk: 11,
            ..r0
        }]
    ));
    let r0_new = ScopeRefId {
        header_blk: 15,
        ..r0
    };
    assert_eq!(
        scope_refs_superseded_pairs(&[r0, r1], &[r0_new, r1], 1),
        vec![(0, 0)]
    );

    let mut blks = [10u32, 20, 30];
    assert!(cow_dir_patch_headers(
        &[100, 200, 300],
        &mut blks,
        &[200],
        &[99]
    ));
    assert_eq!(blks, [10, 99, 30]);
    assert!(cow_dir_any_moved(&[100, 200], &[200]));
    assert!(!cow_dir_any_moved(&[100, 200], &[300]));

    assert_eq!(merge_unique_i64(&[5, 1], &[3, 1, 2]), vec![1, 2, 3, 5]);
    assert_eq!(pair_pages_bsearch_span(&[10, 20, 30], 20), 1);
    assert_eq!(pair_pages_bsearch_span(&[10, 20, 30], 35), 3);
    assert!(pair_cache_entry_bytes(64, 10, 5, 20, 2, 1) > 64);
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

    let sel = select_auto_cfg_cols(
        &[int_col, f4_path, f8_path, bool_col, int_col],
        0,
        -1,
        true,
        true,
        0,
        0,
        10,
        8,
    );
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
