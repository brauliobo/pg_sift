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

#[test]
fn resolved_chain_multi_hop_bench_and_parity() {
    use sift_f2_compact::xform::{ResolveHost, RootDirData, XformEventData, resolve_preagg_chain};
    use sift_f2_compact::xform_wire::OutIdxEntry;
    use sift_f2_wire::page::crc32c;
    use sift_f2_wire::transform_log::{
        SIFT_XFORM_DICT_IDENTITY, SIFT_XFORM_DICT_UNAVAILABLE, SiftTransformDirEntry,
    };
    use std::time::Instant;

    const NSOURCES: usize = 32;
    const NLEAVES: usize = 16;
    const NDICT_CODES: usize = 64;
    const NGRAN_PER_SRC: u32 = 2;

    // Build a 3-hop chain with 32 sources per hop, 16 dict leaves per source, 64 codes per dict.
    // Level 3 (root output): gen 4000 <- level 2 gens [3000..3032] (seq 100)
    // Level 2: each gen (3000 + i) <- level 1 gen (2000 + i) (seq 50 + i)
    // Level 1: each gen (2000 + i) <- level 0 gen (1000 + i) (seq 1 + i)
    // Every hop permutes codes deterministically:
    //   hop1[i][leaf][c] = (c + i + leaf + 1) % 64
    //   hop2[i][leaf][c] = (c * 3 + i + leaf + 5) % 64
    //   hop3[i][leaf][c] = (c * 5 + i + leaf + 7) % 64
    // Special cases on leaf 14 (identity in hop2) and leaf 15 (unavailable in hop1 for i % 4 == 0).
    let make_part = |generation: u64, ngranules: u32| SiftTransformPart {
        generation,
        rows: u64::from(ngranules) * 100,
        ngranules,
        ..Default::default()
    };
    let make_dict = |src_idx: u32, leaf: u16, flags: u16, ncodes: u32, code_off: u32| {
        SiftTransformDict {
            src_idx,
            dst_idx: 0,
            leaf,
            flags,
            ncodes,
            code_off,
            reserved: 0,
        }
    };
    let exact_run = |src_idx: u32, dst_first: u32, count: u32| SiftTransformRun {
        src_idx,
        src_first: 0,
        dst_idx: 0,
        dst_first,
        count,
        flags: SIFT_XFORM_RUN_EXACT,
    };
    let ev_flags = SIFT_XFORM_F_WHOLE_UNION | SIFT_XFORM_F_EXACT_RUNS | SIFT_XFORM_F_COL_LINEAGE;
    let dir_flags = u32::from(SIFT_XFORM_F_WHOLE_UNION | SIFT_XFORM_F_EXACT_RUNS);

    let mut dir = Vec::new();
    let mut out_idx = Vec::new();
    let mut events = Vec::new();

    // Hop 1 events: gen (1000 + i) -> gen (2000 + i), seq = 1 + i
    for i in 0..NSOURCES {
        let mut dicts = Vec::with_capacity(NLEAVES);
        let mut codes = Vec::with_capacity(NLEAVES * NDICT_CODES);
        for leaf in 0..NLEAVES {
            if leaf == 15 && i % 4 == 0 {
                dicts.push(make_dict(0, leaf as u16, SIFT_XFORM_DICT_UNAVAILABLE, 0, 0));
                continue;
            }
            let off = codes.len() as u32;
            for c in 0..NDICT_CODES {
                codes.push(((c + i + leaf + 1) % NDICT_CODES) as u32);
            }
            dicts.push(make_dict(0, leaf as u16, SIFT_XFORM_DICT_REMAPPED, NDICT_CODES as u32, off));
        }
        let seq = (1 + i) as u64;
        let dir_idx = dir.len() as u32;
        dir.push(SiftTransformDirEntry {
            seq,
            event_gen: 2000 + i as u64,
            header_blk: (100 + i) as u32,
            flags: dir_flags,
            manifest_after: seq,
        });
        out_idx.push(OutIdxEntry { out_gen: 2000 + i as u64, dir_idx, dst_idx: 0 });
        events.push(XformEventData {
            version: SIFT_TRANSFORM_VERSION_V2,
            flags: ev_flags,
            seq,
            srcs: vec![make_part(1000 + i as u64, NGRAN_PER_SRC)],
            outs: vec![make_part(2000 + i as u64, NGRAN_PER_SRC)],
            runs: vec![exact_run(0, 0, NGRAN_PER_SRC)],
            states: vec![SiftTransformState {
                src_idx: 0,
                granule: 0,
                delta_cut: seq,
                delta_hash_lo: 1u64 << (i % 60),
                flags: SIFT_XFORM_STATE_GRAN_FOLD,
                ..Default::default()
            }],
            dicts,
            codes,
            ..Default::default()
        });
    }

    // Hop 2 events: gen (2000 + i) -> gen (3000 + i), seq = 50 + i
    for i in 0..NSOURCES {
        let mut dicts = Vec::with_capacity(NLEAVES);
        let mut codes = Vec::with_capacity(NLEAVES * NDICT_CODES);
        for leaf in 0..NLEAVES {
            if leaf == 14 {
                dicts.push(make_dict(0, leaf as u16, SIFT_XFORM_DICT_IDENTITY, 0, 0));
                continue;
            }
            let off = codes.len() as u32;
            for c in 0..NDICT_CODES {
                codes.push(((c * 3 + i + leaf + 5) % NDICT_CODES) as u32);
            }
            dicts.push(make_dict(0, leaf as u16, SIFT_XFORM_DICT_REMAPPED, NDICT_CODES as u32, off));
        }
        let seq = (50 + i) as u64;
        let dir_idx = dir.len() as u32;
        dir.push(SiftTransformDirEntry {
            seq,
            event_gen: 3000 + i as u64,
            header_blk: (200 + i) as u32,
            flags: dir_flags,
            manifest_after: seq,
        });
        out_idx.push(OutIdxEntry { out_gen: 3000 + i as u64, dir_idx, dst_idx: 0 });
        events.push(XformEventData {
            version: SIFT_TRANSFORM_VERSION_V2,
            flags: ev_flags,
            seq,
            srcs: vec![make_part(2000 + i as u64, NGRAN_PER_SRC)],
            outs: vec![make_part(3000 + i as u64, NGRAN_PER_SRC)],
            runs: vec![exact_run(0, 0, NGRAN_PER_SRC)],
            dicts,
            codes,
            ..Default::default()
        });
    }

    // Hop 3 (outermost) event: gens [3000..3032] -> gen 4000, seq = 100
    let mut outer_srcs = Vec::with_capacity(NSOURCES);
    let mut outer_runs = Vec::with_capacity(NSOURCES);
    let mut outer_dicts = Vec::with_capacity(NSOURCES * NLEAVES);
    let mut outer_codes = Vec::with_capacity(NSOURCES * NLEAVES * NDICT_CODES);
    for i in 0..NSOURCES {
        outer_srcs.push(make_part(3000 + i as u64, NGRAN_PER_SRC));
        outer_runs.push(exact_run(i as u32, (i as u32) * NGRAN_PER_SRC, NGRAN_PER_SRC));
        for leaf in 0..NLEAVES {
            let off = outer_codes.len() as u32;
            for c in 0..NDICT_CODES {
                outer_codes.push(((c * 5 + i + leaf + 7) % NDICT_CODES) as u32);
            }
            outer_dicts.push(make_dict(
                i as u32,
                leaf as u16,
                SIFT_XFORM_DICT_REMAPPED,
                NDICT_CODES as u32,
                off,
            ));
        }
    }
    let out_ng = (NSOURCES as u32) * NGRAN_PER_SRC;
    let out_nrows = u64::from(out_ng) * 100;
    let root_dir_idx = dir.len() as u32;
    dir.push(SiftTransformDirEntry {
        seq: 100,
        event_gen: 4000,
        header_blk: 300,
        flags: dir_flags,
        manifest_after: 100,
    });
    out_idx.push(OutIdxEntry { out_gen: 4000, dir_idx: root_dir_idx, dst_idx: 0 });
    events.push(XformEventData {
        version: SIFT_TRANSFORM_VERSION_V2,
        flags: ev_flags,
        seq: 100,
        srcs: outer_srcs,
        outs: vec![make_part(4000, out_ng)],
        runs: outer_runs,
        dicts: outer_dicts,
        codes: outer_codes,
        ..Default::default()
    });

    struct BenchHost {
        root: RootDirData,
        events: Vec<XformEventData>,
    }
    impl ResolveHost for BenchHost {
        fn read_cached_part_event(
            &mut self,
            _part_gen: u64,
            _header_blk: u32,
        ) -> Result<Option<XformEventData>, SiftError> {
            Ok(None)
        }
        fn read_root(&mut self) -> Result<Option<RootDirData>, SiftError> {
            Ok(Some(self.root.clone()))
        }
        fn read_event(
            &mut self,
            entry: &SiftTransformDirEntry,
            _load_corrs: bool,
        ) -> Result<Option<XformEventData>, SiftError> {
            let pos = self.events.iter().position(|e| e.seq == entry.seq);
            Ok(pos.map(|idx| self.events[idx].clone()))
        }
        fn read_part_event(&mut self) -> Result<Option<XformEventData>, SiftError> {
            Ok(None)
        }
        fn ledger_has_src(&mut self, src_gen: u64) -> Result<bool, SiftError> {
            Ok((1000..1000 + NSOURCES as u64).contains(&src_gen))
        }
    }

    let mut host = BenchHost {
        root: RootDirData {
            next_seq: 101,
            retired_seq: 0,
            dir,
            out_idx,
        },
        events,
    };

    const ITERS: usize = 5;
    let t0 = Instant::now();
    let mut last_out = None;
    for _ in 0..ITERS {
        let resolved = resolve_preagg_chain(&mut host, 4000, 300, out_ng, out_nrows, true, true)
            .expect("resolve ok")
            .expect("resolved");
        last_out = Some(resolved);
    }
    let elapsed_us = t0.elapsed().as_micros();
    let res = last_out.expect("output");
    let wire_crc = crc32c(&res.backing);
    eprintln!(
        "multi_hop_bench: {} iters in {} us ({} us/iter), backing={} B, crc32c={:#010x}",
        ITERS,
        elapsed_us,
        elapsed_us / ITERS as u128,
        res.backing.len(),
        wire_crc
    );

    assert_eq!(wire_crc, 0xd9f97a69, "pack_wire must be byte-identical");
    assert_eq!(res.hdr.nsources, NSOURCES as u32);
    assert_eq!(res.hdr.ngranules, out_ng);
    assert_eq!(res.hdr.ndicts, (NSOURCES * NLEAVES) as u32);
    assert!(res.bloom_off > 0);

    // Verify exact composed dictionary values for every (src_idx, leaf) and every code.
    let core_len = 56
        + (res.hdr.nsources as usize) * 40
        + (res.hdr.ngranules as usize) * 16
        + (res.hdr.ndicts as usize) * 16
        + (res.hdr.ncodes as usize) * 4;
    assert!(matches!(
        validate_lineage_blob(&res.backing[..core_len]),
        LineageBlobCheck::Valid { .. }
    ));

    let dicts_off = 56 + (res.hdr.nsources as usize) * 40 + (res.hdr.ngranules as usize) * 16;
    let codes_off = dicts_off + (res.hdr.ndicts as usize) * 16;
    for d in 0..(res.hdr.ndicts as usize) {
        let base = dicts_off + d * 16;
        let si = u16::from_le_bytes(res.backing[base..base + 2].try_into().unwrap()) as usize;
        let leaf = u16::from_le_bytes(res.backing[base + 2..base + 4].try_into().unwrap()) as usize;
        let ncodes = u32::from_le_bytes(res.backing[base + 4..base + 8].try_into().unwrap());
        let off = u32::from_le_bytes(res.backing[base + 8..base + 12].try_into().unwrap()) as usize;
        let dflags = u32::from_le_bytes(res.backing[base + 12..base + 16].try_into().unwrap());
        if leaf == 15 && si % 4 == 0 {
            assert_eq!(dflags, SIFT_CLNG_DICT_UNMAPPED);
            assert_eq!(ncodes, 0);
            continue;
        }
        assert_eq!(dflags, 0);
        assert_eq!(ncodes, NDICT_CODES as u32);
        for c in 0..NDICT_CODES {
            let h1 = (c + si + leaf + 1) % NDICT_CODES;
            let h2 = if leaf == 14 {
                h1
            } else {
                (h1 * 3 + si + leaf + 5) % NDICT_CODES
            };
            let expect = ((h2 * 5 + si + leaf + 7) % NDICT_CODES) as u32;
            let co = codes_off + (off + c) * 4;
            let got = u32::from_le_bytes(res.backing[co..co + 4].try_into().unwrap());
            assert_eq!(got, expect, "mismatch at si={si} leaf={leaf} c={c}");
        }
    }
}

#[test]
fn resolve_host_with_root_zero_copy_and_lineage_cache() {
    use sift_f2_compact::digest::CompactLineageHdr;
    use sift_f2_compact::xform::{
        CachedResolvedLineage, ResolveHost, ResolvedLineageCache, ResolvedLineageKey, RootDirData,
        RootDirSlices, XformEventData, resolve_preagg_chain,
    };
    use sift_f2_compact::xform_wire::OutIdxEntry;
    use sift_f2_wire::transform_log::SiftTransformDirEntry;

    // 1. Verify `with_root` avoids calling `read_root` (no Vec copies of dir/out_idx).
    struct BorrowRootHost {
        dir: Vec<SiftTransformDirEntry>,
        out_idx: Vec<OutIdxEntry>,
        ev: XformEventData,
        with_root_calls: usize,
    }
    impl ResolveHost for BorrowRootHost {
        fn read_cached_part_event(
            &mut self,
            _part_gen: u64,
            _header_blk: u32,
        ) -> Result<Option<XformEventData>, SiftError> {
            Ok(None)
        }
        fn read_root(&mut self) -> Result<Option<RootDirData>, SiftError> {
            panic!("read_root must not be called when with_root is overridden");
        }
        fn with_root<R, F>(&mut self, f: F) -> Result<R, SiftError>
        where
            F: FnOnce(&mut Self, Option<RootDirSlices<'_>>) -> Result<R, SiftError>,
        {
            self.with_root_calls += 1;
            let dir = self.dir.clone();
            let out_idx = self.out_idx.clone();
            let slices = RootDirSlices {
                next_seq: 2,
                retired_seq: 0,
                dir: &dir,
                out_idx: &out_idx,
            };
            f(self, Some(slices))
        }
        fn read_event(
            &mut self,
            _entry: &SiftTransformDirEntry,
            _load_corrs: bool,
        ) -> Result<Option<XformEventData>, SiftError> {
            Ok(Some(self.ev.clone()))
        }
        fn read_part_event(&mut self) -> Result<Option<XformEventData>, SiftError> {
            Ok(None)
        }
        fn ledger_has_src(&mut self, _src_gen: u64) -> Result<bool, SiftError> {
            Ok(true)
        }
    }

    let part_src = SiftTransformPart {
        generation: 10,
        rows: 50,
        ngranules: 1,
        ..Default::default()
    };
    let part_out = SiftTransformPart {
        generation: 20,
        rows: 50,
        ngranules: 1,
        ..Default::default()
    };
    let mut host = BorrowRootHost {
        dir: vec![SiftTransformDirEntry {
            seq: 1,
            event_gen: 20,
            header_blk: 5,
            flags: u32::from(SIFT_XFORM_F_WHOLE_UNION | SIFT_XFORM_F_EXACT_RUNS),
            manifest_after: 1,
        }],
        out_idx: vec![OutIdxEntry {
            out_gen: 20,
            dir_idx: 0,
            dst_idx: 0,
        }],
        ev: XformEventData {
            version: SIFT_TRANSFORM_VERSION_V2,
            flags: SIFT_XFORM_F_WHOLE_UNION | SIFT_XFORM_F_EXACT_RUNS,
            seq: 1,
            srcs: vec![part_src],
            outs: vec![part_out],
            runs: vec![SiftTransformRun {
                src_idx: 0,
                src_first: 0,
                dst_idx: 0,
                dst_first: 0,
                count: 1,
                flags: SIFT_XFORM_RUN_EXACT,
            }],
            ..Default::default()
        },
        with_root_calls: 0,
    };
    let res = resolve_preagg_chain(&mut host, 20, 5, 1, 50, true, true)
        .expect("resolve")
        .expect("some");
    assert_eq!(host.with_root_calls, 1);
    assert_eq!(res.hdr.nsources, 1);

    // 2. Verify `ResolvedLineageCache` hit/miss, key differentiation, and bounded eviction.
    let mut cache = ResolvedLineageCache::new();
    let k1 = ResolvedLineageKey {
        locator: [1, 2, 3],
        part_gen: 20,
        header_blk: 5,
        ngranules: 1,
        nrows: 50,
        prev_ptr: 0x1000,
        prev_n: 10,
        ..Default::default()
    };
    assert!(cache.get(&k1).is_none());
    cache.put(
        k1,
        CachedResolvedLineage {
            hdr: res.hdr,
            backing: res.backing.clone(),
            bloom_off: res.bloom_off,
            folded_gs: None,
        },
    );
    assert_eq!(cache.len(), 1);
    let hit = cache.get(&k1).expect("cache hit");
    assert_eq!(hit.backing, res.backing);

    // Different ledger metadata misses.
    let k2 = ResolvedLineageKey { prev_n: 11, ..k1 };
    assert!(cache.get(&k2).is_none());

    // Eviction respects max entry cap (256).
    for g in 100u64..400u64 {
        let kg = ResolvedLineageKey { part_gen: g, ..k1 };
        cache.put(
            kg,
            CachedResolvedLineage {
                hdr: CompactLineageHdr::default(),
                backing: vec![0u8; 64],
                bloom_off: 0,
                folded_gs: None,
            },
        );
    }
    assert!(cache.len() <= 256);
    assert!(cache.get(&k1).is_none());
    assert!(
        cache
            .get(&ResolvedLineageKey {
                part_gen: 399,
                ..k1
            })
            .is_some()
    );
}
