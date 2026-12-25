//! Unit tests for Wave-13B safe Rust `xform_wire`, `hybrid_codecs`, and `skip_splice`.

use sift_f2_compact::hybrid_codecs::{
    HybColStatsBuilder, PassPartColStat, SIFT_CENC_DICT_CODE, SIFT_CENC_INT_FOR,
    SIFT_CENC_STR_BLOCK, SIFT_ENC_PART_DICT, UnionDictOutcome, build_union_str_dict,
    hyb_granule_codec_bad, prune_compact_out_idx, sort_hyb_class_order, splice_key_marks_bytes,
};
use sift_f2_compact::lineage_codec::{LineageBlobCheck, validate_lineage_blob};
use sift_f2_compact::skip_splice::{
    GenericDraftPartIn, LineageDictInput, LineageGranInput, LineageSrcInput, SIFT_SKIP_DICT_BITSET,
    SIFT_SKIP_GRAN_PRESENT, SIFT_SKIP_MAGIC, SIFT_SKIP_VERSION, SkipInPart, SkipOutGran,
    build_lineage_section_wire, capture_generic_draft_parts, splice_skip_index_section,
};
use sift_f2_compact::vacuum::{VacCompactReqClass, vac_classify_compact_request};
use sift_f2_compact::xform_wire::{
    OutIdxEntry, XformEvCache, build_root_part_wire, compact_par_share_slices,
    compact_pick_dominant, compact_slice_rows, encode_event_wire_bytes, find_output_entry,
    merge_out_idx_entries, parse_event_bytes_layout, parse_root_bytes_layout,
};
use sift_f2_wire::transform_log::{SIFT_XFORM_F_COL_LINEAGE, SIFT_XFORM_F_EXACT_RUNS};

#[test]
fn xform_wire_encode_parse_root_and_cache() {
    let src_raw = vec![0u8; 48];
    let out_raw = vec![0u8; 48];
    let wire = encode_event_wire_bytes(
        SIFT_XFORM_F_EXACT_RUNS | SIFT_XFORM_F_COL_LINEAGE,
        42,
        10,
        11,
        7,
        1,
        1,
        0,
        0,
        0,
        0,
        0,
        1,
        [&src_raw, &out_raw, &[], &[], &[], &[]],
        &[0u8; 24],
    );
    let parsed = parse_event_bytes_layout(&wire).expect("parse v2");
    assert_eq!(parsed.nsrc, 1);
    assert_eq!(parsed.nout, 1);
    assert_eq!(parsed.ncol_digests, 1);

    let prev_out = [
        OutIdxEntry {
            out_gen: 10,
            dir_idx: 0,
            dst_idx: 0,
        },
        OutIdxEntry {
            out_gen: 30,
            dir_idx: 1,
            dst_idx: 0,
        },
    ];
    let new_out = [OutIdxEntry {
        out_gen: 20,
        dir_idx: 2,
        dst_idx: 0,
    }];
    let merged = merge_out_idx_entries(&prev_out, &new_out);
    assert_eq!(find_output_entry(&merged, 20), Some((2, 0)));
    assert_eq!(find_output_entry(&merged, 99), None);

    let root_wire =
        build_root_part_wire(99, 5, 1, &[0u8; 64], 2, &[0u8; 32], 1, &prev_out, &new_out);
    let rlayout = parse_root_bytes_layout(&root_wire).expect("root");
    assert_eq!((rlayout.ndir, rlayout.nout_idx), (3, 3));

    let mut cache = XformEvCache::new();
    cache.put([1, 2, 3], 10, 5, &wire);
    assert_eq!(cache.get([1, 2, 3], 10, 5), Some(wire.as_slice()));
    assert_eq!(cache.get([1, 2, 3], 11, 5), None);
}

#[test]
fn hybrid_union_dict_col_stats_marks_and_skip_splice() {
    let p0 = vec![b"alpha".as_slice(), b"gamma".as_slice()];
    let p1 = vec![b"beta".as_slice(), b"gamma".as_slice()];
    match build_union_str_dict(
        &[Some(p0), Some(p1)],
        &[b"delta".as_slice()],
        &[true, true],
        16,
        true,
        false,
    )
    .expect("union dict")
    {
        UnionDictOutcome::Built {
            offsets, part_maps, ..
        } => {
            assert_eq!(offsets.len(), 4);
            let (m0, id0) = part_maps[0].as_ref().expect("p0 map");
            assert_eq!(m0, &vec![0, 3]);
            assert!(!id0);
            let (m1, id1) = part_maps[1].as_ref().expect("p1 map");
            assert_eq!(m1, &vec![1, 3]);
            assert!(!id1);
        }
        other => panic!("expected Built, got {other:?}"),
    }

    assert!(hyb_granule_codec_bad(
        &[SIFT_CENC_STR_BLOCK | SIFT_ENC_PART_DICT],
        &[10],
        &[1]
    ));
    assert!(hyb_granule_codec_bad(
        &[SIFT_CENC_DICT_CODE | SIFT_ENC_PART_DICT],
        &[10],
        &[2]
    ));
    assert!(!hyb_granule_codec_bad(&[SIFT_CENC_INT_FOR], &[10], &[1]));

    let marks =
        splice_key_marks_bytes(1, 8, &[[1u8; 40], [2u8; 40]], &[[1u8; 40], [3u8; 40]], true)
            .expect("marks");
    assert_eq!(marks.len(), 16 + 2 * 16);

    let mut sb = HybColStatsBuilder::new(2, 2);
    sb.add_rows(100);
    sb.add_pass_nulls(0, 5);
    sb.add_rew_chunk(1, 10, 4096, SIFT_CENC_INT_FOR);
    sb.merge_pass_part_col(
        0,
        &PassPartColStat {
            total_bytes: 8000,
            est_ndv: 50,
            dominant_enc: SIFT_CENC_INT_FOR,
            chunks: [0, 4, 0, 0, 0],
        },
        1,
        4,
    );
    let stats_wire = sb.finish(&[Some(12), None]);
    assert_eq!(stats_wire.len(), 16 + 2 * 40 + 2 * 8);

    // Build a 1-entry DICT_BITSET skip section and splice with remap [2, 0].
    let mut src_skip = Vec::new();
    src_skip.extend_from_slice(&SIFT_SKIP_MAGIC.to_le_bytes());
    src_skip.extend_from_slice(&SIFT_SKIP_VERSION.to_le_bytes());
    src_skip.extend_from_slice(&0u16.to_le_bytes());
    src_skip.extend_from_slice(&1u32.to_le_bytes());
    src_skip.extend_from_slice(&1u32.to_le_bytes());
    src_skip.extend_from_slice(&[0u8; 16]);
    // Desc: col=0, kind=DICT_BITSET, flags=0, param=1, meta_off=48, data_off=64
    src_skip.extend_from_slice(&0u16.to_le_bytes());
    src_skip.push(SIFT_SKIP_DICT_BITSET);
    src_skip.push(0);
    src_skip.extend_from_slice(&1u16.to_le_bytes());
    src_skip.extend_from_slice(&0u16.to_le_bytes());
    src_skip.extend_from_slice(&48u32.to_le_bytes());
    src_skip.extend_from_slice(&64u32.to_le_bytes());
    // Meta (16 bytes aligned): off=[0, 8], flags=[PRESENT]
    src_skip.extend_from_slice(&0u32.to_le_bytes());
    src_skip.extend_from_slice(&8u32.to_le_bytes());
    src_skip.push(SIFT_SKIP_GRAN_PRESENT);
    src_skip.resize(64, 0);
    // Data: bit 0 set (code 0 -> remaps to 2)
    src_skip.extend_from_slice(&1u64.to_le_bytes());

    let cmap: &[u32] = &[2, 0];
    let spliced = splice_skip_index_section(
        &[SkipInPart {
            skip_blob: &src_skip,
            ngranules: 1,
        }],
        0,
        &[SkipOutGran {
            is_pass: true,
            src_part: 0,
            src_g: 0,
            rew_skip_sec: &[],
        }],
        1,
        &[Some(3)],
        &[cmap],
        None,
        u64::from(u32::MAX),
        1 << 20,
        1 << 20,
    )
    .expect("splice ok")
    .expect("non-empty");
    let word = u64::from_le_bytes(spliced[spliced.len() - 8..].try_into().unwrap());
    assert_eq!(word, 1u64 << 2);

    // Lineage section builder + generic draft + par shares + dominant + slice_rows + prune.
    let lwire = build_lineage_section_wire(
        &[LineageSrcInput {
            part_gen: 1,
            dv_gen: 0,
            nrows: 100,
            ndead: 0,
            ngranules: 2,
            has_dv: false,
            dv_settled: false,
            folded: false,
        }],
        &[LineageDictInput {
            src_idx: 0,
            leaf: 0,
            codes: Some(&[1, 0]),
        }],
        Some(&[LineageGranInput {
            src_part: 0,
            src_g: 0,
            is_pass: true,
        }]),
        true,
        false,
        100,
        0,
        0,
    );
    assert!(matches!(
        validate_lineage_blob(&lwire),
        LineageBlobCheck::Valid { .. }
    ));

    let gd = capture_generic_draft_parts(
        &[
            GenericDraftPartIn {
                part_gen: 2,
                nrows: 50,
                ndead: 0,
                dv_gen: 0,
                ngranules: 1,
                dv_settled: false,
                key_lo: [2u8; 40],
            },
            GenericDraftPartIn {
                part_gen: 1,
                nrows: 50,
                ndead: 0,
                dv_gen: 0,
                ngranules: 1,
                dv_settled: false,
                key_lo: [1u8; 40],
            },
        ],
        &[GenericDraftPartIn {
            part_gen: 10,
            nrows: 100,
            ndead: 0,
            dv_gen: 0,
            ngranules: 2,
            dv_settled: false,
            key_lo: [1u8; 40],
        }],
        true,
        0,
        0,
        false,
    );
    assert_eq!(gd.srcs[0].generation, 1);
    assert_eq!(gd.runs.len(), 2);

    let slices = compact_par_share_slices(&[4, 6], 10, 1, 2);
    assert_eq!(slices.len(), 1);
    assert_eq!((slices[0].input_idx, slices[0].lo, slices[0].hi), (1, 1, 6));
    assert_eq!(
        compact_pick_dominant(&[0, 2, 2], &[500, 100, 300], &[false, false, false]),
        Some(2)
    );
    assert!(
        compact_slice_rows(
            1000,
            1000,
            false,
            false,
            64,
            1 << 20,
            2 << 20,
            0,
            0,
            10000,
            0,
            0
        ) == 1000
    );
    let order = sort_hyb_class_order(&[([2; 40], [2; 40], 0, 0), ([1; 40], [1; 40], 0, 0)], 8);
    assert_eq!(order, vec![1, 0]);
    let (kept_i, kout) = prune_compact_out_idx(
        &[false, true],
        &[
            OutIdxEntry {
                out_gen: 1,
                dir_idx: 0,
                dst_idx: 0,
            },
            OutIdxEntry {
                out_gen: 2,
                dir_idx: 1,
                dst_idx: 0,
            },
        ],
    );
    assert_eq!(kept_i, vec![1]);
    assert_eq!(kout[0].dir_idx, 0);
    assert_eq!(
        vac_classify_compact_request(30, 6, false, false, false, 0, 64, false),
        VacCompactReqClass::L0UrgentP0 { urgency: 30 }
    );
}
