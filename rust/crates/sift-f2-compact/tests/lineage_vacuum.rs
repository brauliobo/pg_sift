//! Unit tests for safe Rust compaction lineage codecs, multi-hop
//! `ResolvedChainState`, planner hooks, hybrid distinct/skip remapping, and vacuum helpers.

use sift_f2_compact::digest::{
    CompactLineageDict, CompactLineageGran, CompactLineageSrc, SIFT_CLNG_DICT_IDENTITY,
    SIFT_CLNG_DICT_REMAPPED, SIFT_CLNG_DICT_UNMAPPED, SIFT_CLNG_GRAN_EXACT, SIFT_CLNG_GRAN_FOLDED,
    SIFT_CLNG_GRANULE_MAP, SIFT_CLNG_SRC_DICT_IDENTITY, SIFT_CLNG_WHOLE_PARTS,
};
use sift_f2_compact::lineage_codec::{
    DictMapLookup, HybridRunGran, LineageBlobCheck, RemappedDist, SourceGenMatch,
    build_concat_runs, coalesce_granule_runs, lineage_dict_map_lookup, lineage_gmap_is_concat,
    match_lineage_source_gens, remap_distinct_bitmap, remap_distinct_u32_list,
    remap_skip_dict_bitset, validate_lineage_blob,
};
use sift_f2_compact::plan::plan_compact_with_hooks;
use sift_f2_compact::resolved_chain::{
    EventSlices, ResolvedChainState, event_gran_bloom_lookup, extract_event_fold_state,
    init_gran_blooms_slice, run_maps_granules,
};
use sift_f2_compact::strays::{PlanHooks, PlanPhase};
use sift_f2_compact::vacuum::{
    vac_defer_l2_tiered, vac_fsm_reusable_total, vac_index_fold_due, vac_noted_sealable,
    vac_rewrite_output_budget, vac_select_settled_l0_mask,
};
use sift_f2_manifest::{SIFT_CDLA_TID_ONLY, SiftPartDesc};
use sift_f2_wire::transform_log::{
    SIFT_TRANSFORM_VERSION_V2, SIFT_XFORM_DICT_REMAPPED, SIFT_XFORM_F_ABORTED_REMOVED,
    SIFT_XFORM_F_COL_LINEAGE, SIFT_XFORM_F_EXACT_RUNS, SIFT_XFORM_F_WHOLE_UNION,
    SIFT_XFORM_PART_FOLDED, SIFT_XFORM_RUN_COL_LINEAGE, SIFT_XFORM_RUN_DELTA_FOLDED,
    SIFT_XFORM_RUN_DV_EXCISED, SIFT_XFORM_RUN_EXACT, SIFT_XFORM_STATE_GRAN_FOLD,
    SIFT_XFORM_STATE_PART_FOLD, SiftTransformDict, SiftTransformPart, SiftTransformRun,
    SiftTransformState,
};
use sift_host::SiftError;

#[test]
fn resolved_chain_multi_hop_compose_and_pack_roundtrip() {
    // Hop 1 (inner): gens [10, 11] -> out gen 20 (3 granules total), dict remaps [1, 0] for leaf 2.
    let inner_srcs = [
        SiftTransformPart {
            generation: 10,
            rows: 100,
            ndead: 0,
            dv_gen: 0,
            delta_digest: 0,
            ngranules: 2,
            flags: 0,
        },
        SiftTransformPart {
            generation: 11,
            rows: 50,
            ndead: 0,
            dv_gen: 0,
            delta_digest: 0,
            ngranules: 1,
            flags: 0,
        },
    ];
    let inner_outs = [SiftTransformPart {
        generation: 20,
        rows: 150,
        ndead: 0,
        dv_gen: 0,
        delta_digest: 0,
        ngranules: 3,
        flags: 0,
    }];
    let inner_runs = [
        SiftTransformRun {
            src_idx: 0,
            src_first: 0,
            dst_idx: 0,
            dst_first: 0,
            count: 2,
            flags: SIFT_XFORM_RUN_EXACT,
        },
        SiftTransformRun {
            src_idx: 1,
            src_first: 0,
            dst_idx: 0,
            dst_first: 2,
            count: 1,
            flags: SIFT_XFORM_RUN_EXACT,
        },
    ];
    let inner_dicts = [SiftTransformDict {
        src_idx: 0,
        dst_idx: 0,
        leaf: 2,
        flags: SIFT_XFORM_DICT_REMAPPED,
        ncodes: 2,
        code_off: 0,
        reserved: 0,
    }];
    let inner_codes = [1u32, 0u32];
    let inner_states = [SiftTransformState {
        src_idx: 0,
        granule: 1,
        dv_gen: 0,
        delta_cut: 7,
        delta_hash_lo: 0xAA,
        delta_hash_hi: 0,
        ndead: 0,
        flags: SIFT_XFORM_STATE_GRAN_FOLD,
    }];
    let pev = EventSlices {
        version: SIFT_TRANSFORM_VERSION_V2,
        flags: SIFT_XFORM_F_WHOLE_UNION | SIFT_XFORM_F_EXACT_RUNS | SIFT_XFORM_F_COL_LINEAGE,
        seq: 1,
        srcs: &inner_srcs,
        outs: &inner_outs,
        runs: &inner_runs,
        dicts: &inner_dicts,
        codes: &inner_codes,
        states: &inner_states,
    };

    // Hop 2 (outer): gen 20 -> out gen 30 (3 granules), outer dict maps [10, 20] for leaf 2.
    let outer_srcs = [SiftTransformPart {
        generation: 20,
        rows: 150,
        ndead: 0,
        dv_gen: 0,
        delta_digest: 0,
        ngranules: 3,
        flags: 0,
    }];
    let outer_outs = [SiftTransformPart {
        generation: 30,
        rows: 150,
        ndead: 0,
        dv_gen: 0,
        delta_digest: 0,
        ngranules: 3,
        flags: 0,
    }];
    let outer_runs = [SiftTransformRun {
        src_idx: 0,
        src_first: 0,
        dst_idx: 0,
        dst_first: 0,
        count: 3,
        flags: SIFT_XFORM_RUN_EXACT,
    }];
    let outer_dicts = [SiftTransformDict {
        src_idx: 0,
        dst_idx: 0,
        leaf: 2,
        flags: SIFT_XFORM_DICT_REMAPPED,
        ncodes: 2,
        code_off: 0,
        reserved: 0,
    }];
    let outer_codes = [10u32, 20u32];
    let ev = EventSlices {
        version: SIFT_TRANSFORM_VERSION_V2,
        flags: SIFT_XFORM_F_WHOLE_UNION | SIFT_XFORM_F_EXACT_RUNS | SIFT_XFORM_F_COL_LINEAGE,
        seq: 2,
        srcs: &outer_srcs,
        outs: &outer_outs,
        runs: &outer_runs,
        dicts: &outer_dicts,
        codes: &outer_codes,
        states: &[],
    };

    let mut rc = ResolvedChainState::init_from_event(&ev, 0, 3, 150).expect("init");
    assert_eq!(rc.sources().len(), 1);
    assert!(rc.expand_one_hop(0, &pev, 0));
    assert_eq!(rc.sources().len(), 2);
    assert_eq!(rc.sources()[0].src_gen, 10);
    assert_eq!(rc.sources()[1].src_gen, 11);

    let (hdr, buf, bloom_off) = rc.pack_wire();
    assert_eq!(hdr.nsources, 2);
    assert_eq!(hdr.ngranules, 3);
    assert!(bloom_off > 0);
    // Validate the wire prefix (before trailing bloom) with `validate_lineage_blob`.
    let core_len = 56
        + (hdr.nsources as usize) * 40
        + (hdr.ngranules as usize) * 16
        + (hdr.ndicts as usize) * 16
        + (hdr.ncodes as usize) * 4;
    assert!(matches!(
        validate_lineage_blob(&buf[..core_len]),
        LineageBlobCheck::Valid { .. }
    ));
    // Composed dict for src 0 leaf 2 should be outer[inner[code]] = [20, 10].
    let codes_off = 56
        + (hdr.nsources as usize) * 40
        + (hdr.ngranules as usize) * 16
        + (hdr.ndicts as usize) * 16;
    let c0 = u32::from_le_bytes(buf[codes_off..codes_off + 4].try_into().unwrap());
    let c1 = u32::from_le_bytes(buf[codes_off + 4..codes_off + 8].try_into().unwrap());
    assert_eq!([c0, c1], [20, 10]);
}

#[test]
fn lineage_concat_source_gens_and_dict_lookup() {
    let srcs = [
        CompactLineageSrc {
            src_gen: 100,
            ngranules: 2,
            ..CompactLineageSrc::default()
        },
        CompactLineageSrc {
            src_gen: 200,
            ngranules: 1,
            flags: SIFT_CLNG_SRC_DICT_IDENTITY,
            ..CompactLineageSrc::default()
        },
    ];
    assert_eq!(
        match_lineage_source_gens(&srcs, &[100, 200], 3),
        SourceGenMatch::Concat
    );
    match match_lineage_source_gens(&srcs, &[200, 100], 3) {
        SourceGenMatch::GranuleMap(gmap) => {
            assert_eq!(gmap.len(), 3);
            assert_eq!((gmap[0].src_idx, gmap[0].src_granule), (1, 0));
            assert_eq!((gmap[1].src_idx, gmap[1].src_granule), (0, 0));
            assert_eq!((gmap[2].src_idx, gmap[2].src_granule), (0, 1));
            assert!(!lineage_gmap_is_concat(
                SIFT_CLNG_WHOLE_PARTS | SIFT_CLNG_GRANULE_MAP,
                &srcs,
                &gmap
            ));
        }
        other => panic!("expected GranuleMap, got {other:?}"),
    }
    let id_gmap = [
        CompactLineageGran {
            src_idx: 0,
            src_granule: 0,
            flags: SIFT_CLNG_GRAN_EXACT,
            reserved: 0,
        },
        CompactLineageGran {
            src_idx: 0,
            src_granule: 1,
            flags: SIFT_CLNG_GRAN_EXACT,
            reserved: 0,
        },
        CompactLineageGran {
            src_idx: 1,
            src_granule: 0,
            flags: SIFT_CLNG_GRAN_EXACT,
            reserved: 0,
        },
    ];
    assert!(lineage_gmap_is_concat(
        SIFT_CLNG_WHOLE_PARTS | SIFT_CLNG_GRANULE_MAP,
        &srcs,
        &id_gmap
    ));

    let dicts = [
        CompactLineageDict {
            src_idx: 0,
            leaf: 3,
            ncodes: 4,
            off: 8,
            flags: 0,
        },
        CompactLineageDict {
            src_idx: 0,
            leaf: 4,
            ncodes: 0,
            off: 0,
            flags: SIFT_CLNG_DICT_UNMAPPED,
        },
    ];
    assert_eq!(
        lineage_dict_map_lookup(SIFT_CLNG_DICT_IDENTITY, &srcs, &dicts, 0, 3, false),
        DictMapLookup::Identity
    );
    assert_eq!(
        lineage_dict_map_lookup(SIFT_CLNG_DICT_REMAPPED, &srcs, &dicts, 1, 3, false),
        DictMapLookup::Identity
    );
    assert_eq!(
        lineage_dict_map_lookup(SIFT_CLNG_DICT_REMAPPED, &srcs, &dicts, 0, 3, false),
        DictMapLookup::Mapped { off: 8, ncodes: 4 }
    );
    assert_eq!(
        lineage_dict_map_lookup(SIFT_CLNG_DICT_REMAPPED, &srcs, &dicts, 0, 4, false),
        DictMapLookup::Unmapped
    );
    assert_eq!(
        lineage_dict_map_lookup(SIFT_CLNG_DICT_REMAPPED, &srcs, &[], 0, 3, false),
        DictMapLookup::Unmapped
    );
    assert_eq!(
        validate_lineage_blob(&[0u8; 10]),
        LineageBlobCheck::Truncated
    );
}

#[test]
fn coalesce_runs_and_hybrid_remapping() {
    let srcs = [
        SiftTransformPart {
            generation: 1,
            rows: 10,
            ndead: 2,
            dv_gen: 0,
            delta_digest: 0,
            ngranules: 3,
            flags: SIFT_XFORM_PART_FOLDED,
        },
        SiftTransformPart {
            generation: 2,
            rows: 10,
            ndead: 0,
            dv_gen: 0,
            delta_digest: 0,
            ngranules: 2,
            flags: 0,
        },
    ];
    let grans = [
        HybridRunGran {
            src_part: 0,
            src_g: 0,
            is_pass: true,
            has_col_lineage: false,
        },
        HybridRunGran {
            src_part: 0,
            src_g: 1,
            is_pass: true,
            has_col_lineage: false,
        },
        HybridRunGran {
            src_part: 0,
            src_g: 2,
            is_pass: false,
            has_col_lineage: true,
        },
        HybridRunGran {
            src_part: 1,
            src_g: 0,
            is_pass: false,
            has_col_lineage: false,
        },
    ];
    let runs = coalesce_granule_runs(&grans, &srcs, true);
    assert_eq!(runs.len(), 2);
    assert_eq!(
        (runs[0].src_idx, runs[0].count, runs[0].flags),
        (0, 2, SIFT_XFORM_RUN_EXACT)
    );
    assert_eq!(
        runs[1].flags,
        SIFT_XFORM_RUN_EXACT | SIFT_XFORM_RUN_COL_LINEAGE | SIFT_XFORM_RUN_DELTA_FOLDED
    );
    let concat = build_concat_runs(&srcs, 5).expect("concat runs");
    assert_eq!(concat.len(), 2);
    assert_eq!(concat[1].dst_first, 3);
    assert!(build_concat_runs(&srcs, 4).is_none());

    // Distinct list & bitmap remapping.
    let cmap = [5u32, 2, 9, 1, 100];
    let mut raw = Vec::new();
    for c in [0u32, 2, 1] {
        raw.extend_from_slice(&c.to_le_bytes());
    }
    let remapped = remap_distinct_u32_list(&raw, &cmap).expect("list ok");
    let got: Vec<u32> = remapped
        .chunks_exact(4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        .collect();
    assert_eq!(got, vec![2, 5, 9]);

    // Bitmap -> U32List when <= list_max, DictBitmap when > list_max, Overflow when >= bm_max_bits.
    let bm = [0b0000_0111u8]; // codes 0, 1, 2 -> 5, 2, 9
    assert!(matches!(
        remap_distinct_bitmap(&bm, &cmap, 4, 64),
        Some(RemappedDist::U32List(_))
    ));
    match remap_distinct_bitmap(&bm, &cmap, 1, 64).expect("bm ok") {
        RemappedDist::DictBitmap(nbm) => {
            assert_eq!(nbm.len(), 2);
            assert_eq!(nbm[0], (1 << 2) | (1 << 5));
            assert_eq!(nbm[1], 1 << (9 - 8));
        }
        other => panic!("expected DictBitmap, got {other:?}"),
    }
    let bm_big = [0b0001_0011u8]; // includes code 4 -> 100 >= 64
    assert_eq!(
        remap_distinct_bitmap(&bm_big, &cmap, 1, 64),
        Some(RemappedDist::Overflow)
    );

    // Skip-index dictionary bitset remap.
    let pay = (0b101u64).to_le_bytes(); // codes 0 and 2 -> 5 and 9
    let skip_out = remap_skip_dict_bitset(&pay, &cmap, 1).expect("skip ok");
    let word = u64::from_le_bytes(skip_out.try_into().unwrap());
    assert_eq!(word, (1u64 << 5) | (1u64 << 9));
}

#[test]
fn plan_hooks_and_vacuum_decisions() {
    struct CountingHooks {
        phases: Vec<PlanPhase>,
        join_allowed: bool,
    }
    impl PlanHooks for CountingHooks {
        fn group_joinable(&mut self, _idxs: &[usize]) -> Result<bool, SiftError> {
            Ok(self.join_allowed)
        }
        fn on_phase(&mut self, phase: PlanPhase) {
            self.phases.push(phase);
        }
    }
    let mut parts = vec![SiftPartDesc::default(); 6];
    for (i, p) in parts.iter_mut().enumerate() {
        p.part_gen = (i + 1) as u64;
        p.level = 0;
        p.nbytes = 64 * 1024;
        p.nrows = 100;
    }
    let mut hooks = CountingHooks {
        phases: Vec::new(),
        join_allowed: true,
    };
    let groups =
        plan_compact_with_hooks(&parts, None, 64 << 20, None, None, &mut hooks).expect("plan");
    assert_eq!(groups.len(), 1);
    assert!(hooks.phases.contains(&PlanPhase::PlanGroups));
    assert!(hooks.phases.contains(&PlanPhase::AddGroupEx));

    // Vacuum helpers.
    assert!(vac_defer_l2_tiered(8 << 20, 1000, 50, 120_000_000, 0));
    assert!(!vac_defer_l2_tiered(8 << 20, 1000, 600, 120_000_000, 0));
    assert!(vac_defer_l2_tiered(8 << 20, 1000, 600, 30_000_000, 0));
    assert!(!vac_defer_l2_tiered(1 << 20, 1000, 50, 120_000_000, 0));

    let levels = [0u8, 0, 0, 0, 0, 0, 0, 2];
    let settled = [true, true, true, true, true, true, false, true];
    let (mask, crowded) = vac_select_settled_l0_mask(&levels, &settled, 7).expect("filter");
    assert!(crowded);
    assert_eq!(mask, vec![true, true, true, true, true, true, false, true]);
    assert!(vac_select_settled_l0_mask(&levels[..5], &settled[..5], 24).is_none());

    assert_eq!(vac_rewrite_output_budget(1000, 100, 100), 8 * 8192);
    assert_eq!(vac_rewrite_output_budget(100, 200, 100), 0);
    assert!(vac_index_fold_due(10, 0, 100_000, 10, 4));
    assert!(vac_index_fold_due(4, 0, 100_000, 64, 4));
    assert!(!vac_index_fold_due(4, SIFT_CDLA_TID_ONLY, 100_000, 64, 4));
    assert!(vac_noted_sealable(&[(10, 5), (20, 9)], 20, 9));
    assert!(!vac_noted_sealable(&[(10, 5)], 20, 9));
    assert_eq!(vac_fsm_reusable_total(&[1, 2, 3, 4]), 10);

    // Fold state & gran bloom helpers.
    let states = [
        SiftTransformState {
            src_idx: 0,
            granule: 0,
            dv_gen: 0,
            delta_cut: 42,
            delta_hash_lo: 0x0F,
            delta_hash_hi: 0,
            ndead: 0,
            flags: SIFT_XFORM_STATE_PART_FOLD,
        },
        SiftTransformState {
            src_idx: 0,
            granule: 0,
            dv_gen: 0,
            delta_cut: 0,
            delta_hash_lo: 0xF0,
            delta_hash_hi: 0,
            ndead: 0,
            flags: SIFT_XFORM_STATE_GRAN_FOLD,
        },
    ];
    assert_eq!(extract_event_fold_state(&states), (true, 0x0F, 42));
    assert_eq!(
        event_gran_bloom_lookup(
            SIFT_TRANSFORM_VERSION_V2,
            SIFT_XFORM_F_COL_LINEAGE,
            &states,
            0,
            0
        ),
        (0xF0, true)
    );
    let mut gm = [
        CompactLineageGran {
            src_idx: 0,
            src_granule: 0,
            flags: SIFT_CLNG_GRAN_EXACT | SIFT_CLNG_GRAN_FOLDED,
            reserved: 0,
        },
        CompactLineageGran {
            src_idx: 0,
            src_granule: 1,
            flags: SIFT_CLNG_GRAN_EXACT | SIFT_CLNG_GRAN_FOLDED,
            reserved: 0,
        },
    ];
    let blooms = init_gran_blooms_slice(
        SIFT_TRANSFORM_VERSION_V2,
        SIFT_XFORM_F_COL_LINEAGE,
        &states,
        &mut gm,
    )
    .expect("blooms");
    assert_eq!(blooms, vec![0xF0, 0]);
    assert_ne!(gm[0].flags & SIFT_CLNG_GRAN_FOLDED, 0);
    assert_eq!(gm[1].flags & SIFT_CLNG_GRAN_FOLDED, 0);
    assert!(run_maps_granules(0, SIFT_XFORM_RUN_EXACT));
    assert!(!run_maps_granules(
        SIFT_XFORM_F_ABORTED_REMOVED,
        SIFT_XFORM_RUN_EXACT | SIFT_XFORM_RUN_DV_EXCISED
    ));
}
