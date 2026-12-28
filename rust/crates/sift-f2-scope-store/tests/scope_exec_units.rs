//! Unit tests covering safe Rust scope execution engines migrated from C.

use std::collections::HashSet;

use sift_f2_cube::SiftMeasMask;
use sift_f2_scope_store::chunk_wire::{SIFT_SCOPE_CTREE_MAGIC, SIFT_SCOPE_CTREE_VER_OPT_SPLIT};
use sift_f2_scope_store::ctree_flip_exec::{
    CtreeChunkWire, CtreeHdrWire, FastFlipInplaceSpanArgs, P1DimCandidate, P1DimColStats,
    PackedRangeWire, fast_flip_find_meta_hdr_in_hraw, fast_flip_inplace_span, handoff_gen_stays,
    select_p1_dim_candidates, validate_ctree_hdr_prefix,
};
use sift_f2_scope_store::cur_twohop_exec::{
    BridgeLookupRec, LocatorKey, RangeResumeState, ScopeRootRingCache, WatermarkState,
    apply_layout_base_bins, filter_unkept_edits, walk_bridge_coverage,
};
use sift_f2_scope_store::delta_plan::SpanBounds;
use sift_f2_scope_store::dims_slot_ent_exec::{
    DimColMeta, DimInferAction, EntColumns, MarkProjectWantBaseArgs, check_single_day_time_zone,
    classify_dim_candidate, dim_needs_zones, dim_reads_leaf, mark_project_want_base,
    plan_header_batch, scan_ring_entries, scan_stride_entries, select_granule_cube_rows,
    validate_explicit_dim_list,
};
use sift_f2_scope_store::hooks_exec::{
    ApplyPairImpactArgs, ComputeBaseImpactArgs, ImpactPartInfo, InputSliceSummary, L1NodeShift,
    LineageEvalRetiredLosslessArgs, MapKeyCount, SIFT_L1_CELL_REL, SIFT_L1_REL_OFF,
    SIFT_SCOPE_MEAS_CAP, apply_pair_impact, compute_base_impact, fast_flip_plan_fill,
    handoff_patch_l1_node, handoff_remap_l0_slices_bytes, input_slice_accum_part,
    lineage_check_has_folded, lineage_eval_retired_lossless, lineage_prune_keep_mask,
    map_key_try_append, plan_input_slice_take, rank_and_finalize_map_measures, validate_map_key,
};
use sift_f2_scope_store::hooks_exec2::{
    AbsorbedCellRec, CowExtentRef, CowValidateRootHdrArgs, V3ManifestItem, V3PartDirItem,
    absorb_fresh_dead_rows, build_obj_from_meta_flat, classify_readiness_retired,
    cow_select_unretained_extents, cow_validate_root_hdr, diff_absorbed_cells,
    is_plain_measure_leaf, match_granule_member_batch, pair_pages_index_layout,
    pair_share_scan_stats, plan_v3_partition_scan, sort_dedup_member_keys, verify_absorbed_subset,
};
use sift_f2_scope_store::over_exec::{
    SpanMeetsEntryBoundsArgs, collect_unique_sorted_nonnull_i64, match_cached_slab_tids,
    probe_members_against_keys, rowset_next_cap, span_meets_entry_bounds,
};
use sift_f2_scope_store::refresh_exec::{
    compute_maint_lru_slots, compute_storage_refresh_cap, find_restamp_hdr_offset,
    parse_restamp_trailer, rebuild_smaller_precheck,
};

#[test]
fn test_map_measures_ranking_raw_count_and_append() {
    assert!(validate_map_key(b"").is_none());
    assert!(validate_map_key(&[b'a'; 64]).is_none());
    assert!(validate_map_key(&[0xff, 0xfe]).is_none());
    let k_ok = validate_map_key(b"usd").unwrap();
    assert_eq!(&k_ok[..3], b"usd");

    let items = vec![
        MapKeyCount {
            val_leaf: 4,
            key_leaf: 3,
            key: validate_map_key(b"beta").unwrap(),
            count: 5,
            inexact_marker: false,
        },
        MapKeyCount {
            val_leaf: 4,
            key_leaf: 3,
            key: validate_map_key(b"alpha").unwrap(),
            count: 5,
            inexact_marker: false,
        },
        MapKeyCount {
            val_leaf: 4,
            key_leaf: 3,
            key: validate_map_key(b"alpha").unwrap(),
            count: 3,
            inexact_marker: false,
        },
    ];
    let (mut entries, built_n) = rank_and_finalize_map_measures(&items, &[], 2, true, |vl| {
        if vl == 4 { Some([10.0, 20.0]) } else { None }
    });
    assert_eq!(built_n, 3); // 2 real + 1 spare empty-key slot for complete leaf 4
    assert_eq!(entries[0].slot, 2);
    assert_eq!(&entries[0].key[..5], b"alpha");
    assert_eq!(entries[0].complete, 1);
    assert_eq!(entries[0].has_bins, 1);
    assert_eq!(entries[2].key[0], 0); // spare slot

    let rep = entries[0];
    let mut slot_cuts = [[0.0f64; 2]; SIFT_SCOPE_MEAS_CAP];
    // Existing key succeeds even when append disallowed.
    assert!(map_key_try_append(
        &mut entries,
        &mut slot_cuts,
        &rep,
        b"alpha",
        false
    ));
    // New key fills spare slot first.
    assert!(map_key_try_append(
        &mut entries,
        &mut slot_cuts,
        &rep,
        b"gamma",
        true
    ));
    assert_eq!(entries.len(), 3);
    assert_eq!(&entries[2].key[..5], b"gamma");
    // Next new key allocates a fresh slot.
    assert!(map_key_try_append(
        &mut entries,
        &mut slot_cuts,
        &rep,
        b"delta",
        true
    ));
    assert_eq!(entries.len(), 4);
    assert_eq!(entries[3].slot, 5);
    assert_eq!(slot_cuts[5], [10.0, 20.0]);
}

#[test]
fn test_handoff_l1_node_patch_and_l0_remap() {
    let mut blk = [0u8; 64];
    // Write one 12-byte SiftScopeMonthCell at month_dir_off = 24 (month=1, cube_off=36, cube_len=8)
    blk[24..28].copy_from_slice(&1i32.to_le_bytes());
    blk[28..32].copy_from_slice(&36u32.to_le_bytes());
    blk[32..36].copy_from_slice(&8u32.to_le_bytes());
    let mut nd = L1NodeShift {
        flags: 0,
        nmonths: 1,
        ref_off: 100,
        ref_len: 12,
        bloom_off: 112,
        bloom_len: 8,
        all_cube_off: 120,
        all_cube_len: 4,
        month_dir_off: 124,
        day_off: 136,
        day_len: 8,
        excl_off: 144,
        excl_len: 16,
    };
    // Shift by +4 (orig_slen=60, blk_len=64, orig_ref_len=12 -> new ref_len=16)
    let mut blk_shifted = vec![0u8; 64];
    blk_shifted[28..32].copy_from_slice(&1i32.to_le_bytes());
    blk_shifted[32..36].copy_from_slice(&136u32.to_le_bytes());
    blk_shifted[36..40].copy_from_slice(&8u32.to_le_bytes());
    let (hi, is64) = handoff_patch_l1_node(&mut nd, &mut blk_shifted, 60, 12, 1000).unwrap();
    assert_eq!((hi, is64), (0, false));
    assert_eq!(nd.ref_off, 1000);
    assert_eq!(nd.ref_len, 16);
    assert_eq!(nd.bloom_off, 1016);
    assert_eq!(nd.all_cube_off, 1024);
    assert_eq!(nd.month_dir_off, 1028);
    assert_eq!(
        nd.flags & (SIFT_L1_REL_OFF | SIFT_L1_CELL_REL),
        SIFT_L1_CELL_REL
    );
    let patched_cube_off = u32::from_le_bytes(blk_shifted[32..36].try_into().unwrap());
    assert_eq!(patched_cube_off, 40); // (136 - 100) + 4

    let mut l0_buf = vec![0u8; 64];
    l0_buf[0..4].copy_from_slice(&1u32.to_le_bytes());
    l0_buf[32..36].copy_from_slice(&0u32.to_le_bytes());
    handoff_remap_l0_slices_bytes(&mut l0_buf, &[7, 42]);
    assert_eq!(u32::from_le_bytes(l0_buf[0..4].try_into().unwrap()), 42);
    assert_eq!(u32::from_le_bytes(l0_buf[32..36].try_into().unwrap()), 7);
}

#[test]
fn test_lineage_folded_lossless_prune_and_flip_fill() {
    let (found, rows) = lineage_check_has_folded(
        &[10, 20],
        &[1, 2, 4],
        &[&[5], &[10], &[20]],
        &[3, 7, 11],
        2 | 4,
        true,
    );
    assert!(found);
    assert_eq!(rows, 18);

    assert!(lineage_eval_retired_lossless(
        LineageEvalRetiredLosslessArgs {
            retired: &[1, 2],
            added: &[10, 11],
            xform_flags: &[0],
            xform_srcs: &[&[1]],
            xform_bad_mask: 0x7,
            legacy_flags: &[0],
            legacy_olds: &[&[2]],
            legacy_news: &[&[11]],
            legacy_bad_mask: 0x7
        }
    ));
    assert!(!lineage_eval_retired_lossless(
        LineageEvalRetiredLosslessArgs {
            retired: &[1],
            added: &[10],
            xform_flags: &[1],
            xform_srcs: &[&[1]],
            xform_bad_mask: 0x7,
            legacy_flags: &[],
            legacy_olds: &[],
            legacy_news: &[],
            legacy_bad_mask: 0x7
        }
    ));

    let (keep, kept) = lineage_prune_keep_mask(&[1], &[&[1], &[2], &[99]], &[&[2], &[3], &[100]]);
    assert_eq!(keep, vec![true, true, false]);
    assert_eq!(kept, 2);

    let mut cur = 0usize;
    let ops = fast_flip_plan_fill(10, 20, &[(40, 100, 15)], &mut cur, 5, 45).unwrap();
    assert_eq!(ops.len(), 4);
    assert_eq!((ops[0].kind, ops[0].src_off, ops[0].len), (0, 5, 5));
    assert_eq!((ops[1].kind, ops[1].src_off, ops[1].len), (1, 0, 20));
    assert_eq!((ops[2].kind, ops[2].len), (2, 10));
    assert_eq!((ops[3].kind, ops[3].src_off, ops[3].len), (3, 100, 10));
}

#[test]
fn test_impact_and_input_slice_budget() {
    let parts = vec![
        ImpactPartInfo {
            part_gen: 10,
            ngranules: 4,
            dirty_granules: 0,
            nrows: 100,
            ndead: 0,
            nbytes: 4096,
            has_col_delta: false,
        },
        ImpactPartInfo {
            part_gen: 5,
            ngranules: 4,
            dirty_granules: 2,
            nrows: 200,
            ndead: 10,
            nbytes: 8000,
            has_col_delta: false,
        },
    ];
    let b = compute_base_impact(ComputeBaseImpactArgs {
        all_added_gens: &[10],
        dirty_added_gens: &[10],
        parts: &parts,
        have_handoff: false,
        nretired: 0,
        any_col_delta: false,
        meta_part_dir_len: 0,
        meta_hdr_bytes: 128,
        ledger_first_nbytes: 0,
    });
    assert_eq!(b.dirty_parts, 2);
    assert_eq!(b.dirty_granules, 6);
    assert_eq!(b.dirty_rows, 110);
    assert_eq!(b.est_rewrite_bytes, 4096 + 4000);

    let (tc, dc, dg, dr, eb) = apply_pair_impact(ApplyPairImpactArgs {
        cur_dirty_granules: 6,
        cur_dirty_rows: 110,
        cur_est_bytes: 8096,
        kind: 1,
        changed_n: 5,
        ocr_nchunks: 20,
        marked_dirty_chunks: 3,
        marked_est_bytes: 2048,
        ndirty_keys: 4,
        meta_nkeys: 100,
        total_linked_rows: 1000,
        total_derived_bytes: 65536,
    });
    assert_eq!((tc, dc, dg, dr, eb), (20, 3, 9, 150, 10144));

    let (take, bytes) = plan_input_slice_take(&[4096, 16384, 16384], 8192, 25000);
    assert_eq!((take, bytes), (2, 8192 + 16384));

    let mut acc = InputSliceSummary::default();
    assert_eq!(
        input_slice_accum_part(&mut acc, 5, 100, 8152, 2, 1, 8152),
        0
    );
    assert_eq!(
        input_slice_accum_part(&mut acc, 9, 200, 16304, 3, 2, 8152),
        2
    );
    assert_eq!(acc.rows, 300);
    assert_eq!(acc.pages, 3);
    assert_eq!(acc.max_gen, 9);
    assert_eq!(acc.granules, 5);
    assert!(acc.multi_part_ids);
    assert_eq!(acc.ndistinct_parts, 2);
}

#[test]
fn test_absorb_cow_v3_scan_pairs_and_readiness() {
    let fresh = absorb_fresh_dead_rows(&[1, 3, 5], &[true, false, true], &[1], true);
    assert_eq!(fresh, vec![0, 5]);
    assert_eq!(verify_absorbed_subset(&[1, 5], &[1, 3, 5]), None);
    assert_eq!(verify_absorbed_subset(&[1, 4], &[1, 3, 5]), Some(4));

    let old_c = [AbsorbedCellRec {
        granule: 0,
        row: 2,
        attnum: 1,
        flags: 0,
        val: 10,
    }];
    let new_c = [
        AbsorbedCellRec {
            granule: 0,
            row: 2,
            attnum: 1,
            flags: 0,
            val: 11,
        },
        AbsorbedCellRec {
            granule: 1,
            row: 3,
            attnum: 1,
            flags: 0,
            val: 7,
        },
    ];
    let moved = diff_absorbed_cells(&old_c, &new_c);
    assert_eq!(moved, vec![2, (1u64 << 16) | 3]);

    assert!(is_plain_measure_leaf(5, 0, 1, 2, &[3], &[4]));
    assert!(!is_plain_measure_leaf(4, 0, 1, 2, &[3], &[4]));

    let drop = cow_select_unretained_extents(
        &[
            CowExtentRef {
                chunk_gen: 10,
                len: 100,
                header_blk: 5,
            },
            CowExtentRef {
                chunk_gen: 11,
                len: 200,
                header_blk: 6,
            },
        ],
        &[CowExtentRef {
            chunk_gen: 10,
            len: 100,
            header_blk: 5,
        }],
        true,
        9,
        9,
        10,
    );
    assert_eq!(drop, vec![1]);
    assert_eq!(
        cow_validate_root_hdr(CowValidateRootHdrArgs {
            magic: 1,
            expected_magic: 1,
            nextents: 4,
            min_ext: 2,
            max_ext: 16,
            first_gen: 1,
            owner_gen: 1,
            hdr_bytes: 32,
            ext_bytes: 24,
            sec_len: 32 + 96
        }),
        0
    );
    assert_eq!(
        cow_validate_root_hdr(CowValidateRootHdrArgs {
            magic: 2,
            expected_magic: 1,
            nextents: 4,
            min_ext: 2,
            max_ext: 16,
            first_gen: 1,
            owner_gen: 1,
            hdr_bytes: 32,
            ext_bytes: 24,
            sec_len: 32 + 96
        }),
        1
    );
    assert_eq!(
        cow_validate_root_hdr(CowValidateRootHdrArgs {
            magic: 1,
            expected_magic: 1,
            nextents: 4,
            min_ext: 2,
            max_ext: 16,
            first_gen: 1,
            owner_gen: 1,
            hdr_bytes: 32,
            ext_bytes: 24,
            sec_len: 64
        }),
        2
    );

    let pdirs = [
        V3PartDirItem {
            partition_id: 1,
            generation_runs_off: 100,
            generation_runs_count: 2,
        },
        V3PartDirItem {
            partition_id: 2,
            generation_runs_off: 200,
            generation_runs_count: 3,
        },
    ];
    let mr = [
        V3ManifestItem {
            part_id: 1,
            manifest_gen: 5,
            total_rows: 50,
            nparts: 2,
            at_watermark: true,
        },
        V3ManifestItem {
            part_id: 2,
            manifest_gen: 9,
            total_rows: 80,
            nparts: 3,
            at_watermark: true,
        },
    ];
    let sp = plan_v3_partition_scan(&pdirs, &mr, &[], true, 6);
    assert_eq!(sp.mr_dirty, vec![false, true]);
    assert_eq!(sp.skipped_parts, 1);
    assert_eq!(sp.skipped_rows, 50);
    assert_eq!(sp.dirty_parts, 1);
    assert_eq!(sp.read_batches, vec![(200, 3)]);

    let mut pairs = [(2, 10), (1, 5), (2, 10), (1, 3)];
    assert_eq!(sort_dedup_member_keys(&mut pairs), 3);
    assert_eq!(&pairs[..3], &[(1, 3), (1, 5), (2, 10)]);

    let flat =
        build_obj_from_meta_flat(&[1, 2], &[0, 1, 2], &[0, 1], &[100, 200], &[1], &[(1, 999)]);
    assert_eq!(flat, vec![(2, 200), (1, 999)]);

    let (top, cnt, base) = pair_pages_index_layout(300, 128);
    assert_eq!(top, 1);
    assert_eq!(cnt[0], 300);
    assert_eq!(cnt[1], 3);
    assert_eq!(base[1], 3);

    assert_eq!(pair_share_scan_stats(&[0, 1, 3], &[0, 1, 1]), (1, true));

    let (sm, rw, ow) =
        match_granule_member_batch(&[10, 20], &[5, 20, 10, 20], &[0, 0, 1, 0], None, &[3]);
    assert_eq!((sm, rw, ow), (vec![20], vec![1], vec![1]));

    let (ret, need) = classify_readiness_retired(&[1, 2], &[1, 3], 1);
    assert_eq!(ret, vec![3]);
    assert!(need);
}

#[test]
fn test_refresh_ctree_cur_over_and_dims_helpers() {
    assert_eq!(compute_storage_refresh_cap(100, 40), 60);
    assert_eq!(compute_storage_refresh_cap(10, 40), 1);
    assert_eq!(compute_maint_lru_slots(64 * 1024, 64 * 1024, 16), 2);
    assert!(rebuild_smaller_precheck(4, 4));
    assert!(!rebuild_smaller_precheck(3, 4));

    let mut tr = [0u8; 16];
    tr[0..4].copy_from_slice(&0x5343_4D36u32.to_le_bytes());
    tr[4..8].copy_from_slice(&1u32.to_le_bytes());
    tr[8..16].copy_from_slice(&1024u64.to_le_bytes());
    assert_eq!(parse_restamp_trailer(&tr), Some((1, 1024)));

    let mut dir = [0u8; 24];
    dir[0..2].copy_from_slice(&1025u16.to_le_bytes());
    dir[8..16].copy_from_slice(&64u64.to_le_bytes());
    dir[16..24].copy_from_slice(&256u64.to_le_bytes());
    assert_eq!(find_restamp_hdr_offset(&dir, 1, 128), Some(64));

    assert!(handoff_gen_stays(&[(1, 2), (2, 1)], 1));
    assert!(!handoff_gen_stays(&[(1, 2)], 1));

    let loc = LocatorKey {
        spc_oid: 1,
        db_oid: 2,
        rel_number: 3,
    };
    let mut wm = WatermarkState::default();
    let st = [[7u8; 16], [0u8; 16], [0u8; 16]];
    wm.update(loc, 42, st);
    assert!(wm.ahead_of_meta(loc, 42, &[[0u8; 16]; 3], 1));
    assert_eq!(wm.resolve_stamps(loc, 42, &[[0u8; 16]; 3], 1), st);

    let mut rr = RangeResumeState::default();
    rr.record(loc, 0, 42, 100, Some(st));
    assert_eq!(rr.match_start(loc, 0, 42), Some((101, st)));
    rr.invalidate();
    assert_eq!(rr.match_start(loc, 0, 42), None);

    let mut cache = ScopeRootRingCache::new();
    cache.insert(loc, 10, 1, 5, true, b"hdr", b"root");
    assert_eq!(
        cache.lookup(loc, 10, 1, 5),
        Some((true, &b"hdr"[..], &b"root"[..]))
    );

    let mut edit_keys = [10i64, 20, 30];
    assert_eq!(
        filter_unkept_edits(&mut edit_keys, Some(&[true, false, true]), 1),
        1
    );
    assert_eq!(&edit_keys[..1], &[20]);

    let live: HashSet<u64> = [2].into_iter().collect();
    let named: HashSet<u64> = [1].into_iter().collect();
    let res = walk_bridge_coverage::<()>(&[1], &live, &named, 4, |g| {
        if g == 1 {
            Ok(Some(BridgeLookupRec {
                old_gens: vec![(1, 10)],
                new_gens: vec![2],
            }))
        } else {
            Ok(None)
        }
    })
    .unwrap();
    assert_eq!(res, Some((vec![2], 0)));

    let mut cfg_bm = SiftMeasMask::ZERO;
    let mut cfg_cuts = [[0.0; 2]; 2];
    apply_layout_base_bins(
        2,
        true,
        SiftMeasMask::from_u32(1),
        &[[1.0, 2.0], [3.0, 4.0]],
        &mut cfg_bm,
        &mut cfg_cuts,
    );
    assert!(cfg_bm.test(0));
    assert_eq!(cfg_cuts[0], [1.0, 2.0]);

    assert_eq!(rowset_next_cap(0, 0, 10), Some(10));
    assert!(span_meets_entry_bounds(SpanMeetsEntryBoundsArgs {
        span: SpanBounds {
            all: false,
            hi_open: false,
            lo: 10,
            hi: 20
        },
        time_leaf: 0,
        time_unit: 1,
        time_cols: [1, 0],
        entry_flags: 1,
        has_time_flags: [1, 2],
        dirty_time_flags: [4, 8],
        time_min: [5, 0],
        time_max: [15, 0],
        has_col_delta: false,
        cd_flags: 0
    }));
    assert_eq!(
        match_cached_slab_tids(&[100, 300], &[100, 200, 300]),
        Ok(vec![0, 2])
    );
    let uniq = collect_unique_sorted_nonnull_i64(&[5, 2, 5, 1], &[false, false, false, true]);
    assert_eq!(uniq, vec![2, 5]);
    let keep: Vec<bool> = probe_members_against_keys::<(), _, _>(
        &[10],
        &[1],
        &[1, 2],
        |_, _| Ok(true),
        |_, _| Ok(false),
    )
    .unwrap();
    assert_eq!(keep, vec![true, false]);

    let bool_col = DimColMeta {
        parent: -1,
        kind: 1,
        store: 1,
        col_type: 1,
        kept: true,
        plain_leaf: true,
        ..Default::default()
    };
    assert!(!dim_needs_zones(&bool_col, 2, 0, 1, false, false));
    assert!(dim_reads_leaf(&bool_col, false));
    assert!(validate_explicit_dim_list(&[bool_col], &[0]));
    assert_eq!(
        classify_dim_candidate(&[bool_col], 0, false, false, 9, 8, -1),
        DimInferAction::EmitBoolInt
    );
    assert_eq!(
        check_single_day_time_zone(0, 0, 0, 100, 1),
        Some((0, 100, 0, 0))
    );
    let ranges = plan_header_batch(100, 32, 2, 1024, &[(0, 64, true), (64, 64, true)]).unwrap();
    assert_eq!(ranges.len(), 2);
    let mut want = [false; 4];
    mark_project_want_base(MarkProjectWantBaseArgs {
        want: &mut want,
        member_leaf: 0,
        time_leaf: 1,
        excl_phys: -1,
        need_member: true,
        need_time: true,
        need_meas: true,
        meas_mask: SiftMeasMask::from_u32(1),
        base_meas_leaves: &[2],
        ring_leaves: &[],
        want_extra: 0,
    });
    assert_eq!(want, [true, true, true, false]);
    let sel = select_granule_cube_rows(2, i32::MIN, None, &[0, 1], &[0, 1]);
    assert_eq!(sel, vec![0, 1]);
    let cols = EntColumns {
        vals: &[10, 30, 11, 12, 13],
        val_null: &[0, 0, 1, 0, 0],
        excluded: Some(&[0, 0, 0, 1, 0]),
        dead: &[4],
        members: &[5, 6, 5, 5, 5],
        member_null: &[0; 5],
    };
    let st_out = scan_stride_entries::<()>(0, 0, false, &cols, |_| Ok(true)).unwrap();
    assert_eq!(st_out, [(10, 0, 0), (30, 0, 1)]);
    let owned = scan_stride_entries::<()>(0, 0, true, &cols, |m| Ok(m == 6)).unwrap();
    assert_eq!(owned, [(30, 0, 1)]);
    let rg_out = scan_ring_entries::<()>(0, false, 0, 20, &cols, |_| Ok(true)).unwrap();
    assert_eq!(rg_out, [(10, 0, 0)]);

    let p1_cands = select_p1_dim_candidates(&[bool_col], &[P1DimColStats::default()], 10, 9, 8, -1);
    assert_eq!(p1_cands, vec![P1DimCandidate::Int { leaf: 0, card: 3 }]);
    let hdr_in = CtreeHdrWire {
        magic: SIFT_SCOPE_CTREE_MAGIC,
        version: SIFT_SCOPE_CTREE_VER_OPT_SPLIT,
        nchunks: 1,
        hot_hdr_off: 400,
        hot_hdr_len: 16,
        hot_hdr_raw_len: 16,
        hot_hdr_crc: 0,
        cold_stream_off: 416,
        raw_total_len: 512,
        chunks_off: 64,
        reserved: [0, 0],
    };
    let (hdr, _) = validate_ctree_hdr_prefix(&hdr_in.encode(), 512, true, 0).unwrap();
    assert_eq!(hdr.nchunks, 1);
    let _ = fast_flip_inplace_span(FastFlipInplaceSpanArgs {
        hdr: &CtreeHdrWire {
            hot_hdr_off: 64,
            hot_hdr_len: 16,
            cold_stream_off: 128,
            ..Default::default()
        },
        chunks: &[CtreeChunkWire::default()],
        em_off: 0,
        em_len: 0,
        dict_off: 0,
        dict_len: 0,
        dset: PackedRangeWire::default(),
        lazy: PackedRangeWire::default(),
        opt_dir: PackedRangeWire::default(),
        sec_off: 0,
        sec_len: 128,
        sec_inline: true,
        part_inline: true,
        total_extents: 0,
        stream_bytes: 0,
        new_len: 16,
    });
    assert!(fast_flip_find_meta_hdr_in_hraw(&[0u8; 32], 0, 16, 16, 32, 8).is_none());
}
