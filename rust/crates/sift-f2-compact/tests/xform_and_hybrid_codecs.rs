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
    OutIdxEntry, XformEvCache, build_root_part_wire, compact_par_share_slices, compact_slice_rows,
    encode_event_wire_bytes, find_output_entry, merge_out_idx_entries, parse_event_bytes_layout,
    parse_root_bytes_layout,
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
